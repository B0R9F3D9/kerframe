//! Converts FFmpeg `AVFrame`s into the pinned [`VideoFrame`] contract.
//!
//! Hardware frames are transferred to system memory first (`AVFrame::hwframe_transfer_data`).
//! Native layouts (`YUV420P`, `YUVJ420P`, `NV12`, `YUVA420P`, `P010LE`, `RGBA/BGRA/ARGB/ABGR`,
//! `GRAY8`) capture a zero-copy reference-counted [`crate::contract::OwnedAvFrame`] when backed
//! by valid `AVBufferRef` storage; `YUV420P10LE -> P010` repacking and `libswscale -> RGBA8`
//! fallbacks reuse caller [`ByteBufferPool`] allocations without churning the heap.
//! Color metadata (matrix, range, primaries, transfer, bit depth) is read from the original
//! decoded frame before hardware transfer (falling back to the software frame and then metadata).
//!
//! P010 storage keeps 16-bit little-endian words per sample with the stride rules from
//! [`crate::contract::FrameMeta`]: the 10-bit sample is MSB-aligned as `sample << 6` (low
//! 6 bits zero), matching FFmpeg's native P010LE representation without GPU normalization.
#![expect(
    unsafe_code,
    reason = "AVFrame plane access, pixel-format descriptors and swscale colorspace configuration require FFmpeg FFI isolated in kerframe-media"
)]

use kerframe_core::{
    ChromaLocation, ColorMatrix, ColorMetadata, ColorPrimaries, ColorRange, PixelFormat, TimeUs,
    TransferFunction,
};
use rsmpeg::avutil::AVFrame;
use rsmpeg::ffi;
use rsmpeg::swscale::SwsContext;

use crate::contract::{ByteBufferPool, PooledPlane};
use crate::contract::{CpuPlanes, FrameMeta, MediaError, VideoFrame};
use crate::contract::{
    FrameOwnerError, OwnedAvFrame, cpu_planes_from_av_frame, cpu_planes_from_pooled,
};

/// Converts a decoded FFmpeg frame into a [`VideoFrame`], reusing `pool` only for fallback paths.
pub(crate) fn video_frame_from_av_frame(
    frame: &AVFrame,
    fallback_color: ColorMetadata,
    pts_us: TimeUs,
    pool: &ByteBufferPool,
) -> Result<VideoFrame, MediaError> {
    if !crate::util::within_frame_budget(i64::from(frame.width), i64::from(frame.height)) {
        return Err(MediaError::Decode(
            "decoded dimensions exceed the frame budget".to_owned(),
        ));
    }
    if frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || frame.decode_error_flags != 0 {
        tracing::warn!(
            pts_us,
            corrupt = frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0,
            decode_error_flags = frame.decode_error_flags,
            "FFmpeg reported decoded frame errors"
        );
    }
    let software;
    let source: &AVFrame = if frame_is_hardware(frame) {
        let mut transferred = AVFrame::new();
        transferred
            .hwframe_transfer_data(frame)
            .map_err(|err| MediaError::Decode(format!("hardware frame transfer failed: {err}")))?;
        if !crate::util::within_frame_budget(
            i64::from(transferred.width),
            i64::from(transferred.height),
        ) {
            return Err(MediaError::Decode(
                "transferred hardware frame exceeds the frame budget".to_owned(),
            ));
        }
        software = transferred;
        &software
    } else {
        frame
    };
    let width = u32::try_from(source.width)
        .ok()
        .filter(|width| *width > 0)
        .ok_or_else(|| MediaError::Decode("decoded frame has invalid width".to_owned()))?;
    let height = u32::try_from(source.height)
        .ok()
        .filter(|height| *height > 0)
        .ok_or_else(|| MediaError::Decode("decoded frame has invalid height".to_owned()))?;
    let color = color_from_frames(
        frame,
        software_or_none(frame_is_hardware(frame), source),
        fallback_color,
    )?;
    let (format, planes, color) = convert_planes(source, color, pool)?;
    let decoded =
        VideoFrame::from_cpu_planes(FrameMeta::new(width, height, format, color, pts_us), planes);
    decoded.validate_layout()?;
    Ok(decoded)
}

fn software_or_none(is_hardware: bool, source: &AVFrame) -> Option<&AVFrame> {
    if is_hardware { Some(source) } else { None }
}

fn frame_is_hardware(frame: &AVFrame) -> bool {
    pixfmt_descriptor(frame.format)
        .is_some_and(|descriptor| descriptor.flags & u64::from(ffi::AV_PIX_FMT_FLAG_HWACCEL) != 0)
}

fn pixfmt_descriptor(format: ffi::AVPixelFormat) -> Option<&'static ffi::AVPixFmtDescriptor> {
    // SAFETY: `av_pix_fmt_desc_get` accepts any pixel-format id and returns either null or a
    // pointer to a static immutable descriptor owned by libavutil.
    let descriptor = unsafe { ffi::av_pix_fmt_desc_get(format) };
    if descriptor.is_null() {
        return None;
    }
    // SAFETY: `descriptor` is non-null and points to a valid static descriptor.
    Some(unsafe { &*descriptor })
}

fn descriptor_depth(format: ffi::AVPixelFormat) -> u8 {
    pixfmt_descriptor(format)
        .and_then(|descriptor| descriptor.comp.first())
        .and_then(|component| u8::try_from(component.depth).ok())
        .unwrap_or(0)
}

pub(crate) fn chroma_location(location: ffi::AVChromaLocation) -> Option<ChromaLocation> {
    match location {
        ffi::AVCHROMA_LOC_LEFT => Some(ChromaLocation::Left),
        ffi::AVCHROMA_LOC_CENTER => Some(ChromaLocation::Center),
        ffi::AVCHROMA_LOC_TOPLEFT => Some(ChromaLocation::TopLeft),
        ffi::AVCHROMA_LOC_TOP => Some(ChromaLocation::Top),
        ffi::AVCHROMA_LOC_BOTTOMLEFT => Some(ChromaLocation::BottomLeft),
        ffi::AVCHROMA_LOC_BOTTOM => Some(ChromaLocation::Bottom),
        _ => None,
    }
}

fn matrix_from_frame(frame: &AVFrame) -> Option<ColorMatrix> {
    match frame.colorspace {
        ffi::AVCOL_SPC_BT709 => Some(ColorMatrix::Bt709),
        ffi::AVCOL_SPC_BT470BG | ffi::AVCOL_SPC_SMPTE170M => Some(ColorMatrix::Bt601),
        ffi::AVCOL_SPC_BT2020_CL => Some(ColorMatrix::Bt2020Cl),
        ffi::AVCOL_SPC_BT2020_NCL => Some(ColorMatrix::Bt2020Ncl),
        _ => None,
    }
}

fn range_from_frame(frame: &AVFrame) -> Option<ColorRange> {
    if is_full_range_format(frame.format) {
        return Some(ColorRange::Full);
    }
    match frame.color_range {
        ffi::AVCOL_RANGE_MPEG => Some(ColorRange::Limited),
        ffi::AVCOL_RANGE_JPEG => Some(ColorRange::Full),
        _ => None,
    }
}

fn primaries_from_frame(frame: &AVFrame) -> Option<ColorPrimaries> {
    match frame.color_primaries {
        ffi::AVCOL_PRI_BT709 => Some(ColorPrimaries::Bt709),
        ffi::AVCOL_PRI_BT470BG | ffi::AVCOL_PRI_SMPTE170M => Some(ColorPrimaries::Bt601),
        ffi::AVCOL_PRI_BT2020 => Some(ColorPrimaries::Bt2020),
        ffi::AVCOL_PRI_SMPTE432 => Some(ColorPrimaries::DisplayP3),
        _ => None,
    }
}

fn transfer_from_frame(frame: &AVFrame) -> Option<TransferFunction> {
    match frame.color_trc {
        ffi::AVCOL_TRC_BT709
        | ffi::AVCOL_TRC_SMPTE170M
        | ffi::AVCOL_TRC_SMPTE240M
        | ffi::AVCOL_TRC_GAMMA28 => Some(TransferFunction::Bt709),
        ffi::AVCOL_TRC_IEC61966_2_1 => Some(TransferFunction::Srgb),
        ffi::AVCOL_TRC_SMPTE2084 => Some(TransferFunction::Smpte2084),
        ffi::AVCOL_TRC_ARIB_STD_B67 => Some(TransferFunction::Hlg),
        _ => None,
    }
}

fn depth_from_frame(frame: &AVFrame) -> u8 {
    let depth = descriptor_depth(frame.format);
    if (1..=16).contains(&depth) { depth } else { 0 }
}

/// Merges color metadata from the original decoded frame (which may still be a hardware frame),
/// then the transferred/content frame, then the probed asset fallback metadata.
fn color_from_frames(
    primary: &AVFrame,
    secondary: Option<&AVFrame>,
    fallback: ColorMetadata,
) -> Result<ColorMetadata, MediaError> {
    let matrix = matrix_from_frame(primary)
        .or_else(|| secondary.and_then(matrix_from_frame))
        .unwrap_or(fallback.matrix);
    if matrix == ColorMatrix::Bt2020Cl {
        return Err(MediaError::Unsupported("BT.2020 constant luminance".into()));
    }

    let range = range_from_frame(primary)
        .or_else(|| secondary.and_then(range_from_frame))
        .unwrap_or(fallback.range);
    let primaries = primaries_from_frame(primary)
        .or_else(|| secondary.and_then(primaries_from_frame))
        .unwrap_or(fallback.primaries);
    let transfer = transfer_from_frame(primary)
        .or_else(|| secondary.and_then(transfer_from_frame))
        .unwrap_or(fallback.transfer);
    let primary_depth = depth_from_frame(primary);
    let secondary_depth = secondary.map_or(0, depth_from_frame);
    let bit_depth = if primary_depth > 0 {
        primary_depth
    } else if secondary_depth > 0 {
        secondary_depth
    } else {
        fallback.bit_depth
    };
    let chroma_location = chroma_location(primary.chroma_location)
        .or_else(|| secondary.and_then(|frame| chroma_location(frame.chroma_location)))
        .unwrap_or(fallback.chroma_location);
    Ok(ColorMetadata {
        chroma_location,
        matrix,
        range,
        primaries,
        transfer,
        bit_depth,
    })
}

fn is_full_range_format(format: ffi::AVPixelFormat) -> bool {
    matches!(
        format,
        ffi::AV_PIX_FMT_YUVJ420P | ffi::AV_PIX_FMT_YUVJ422P | ffi::AV_PIX_FMT_YUVJ444P
    )
}

/// Deprecated `YUVJ*` formats encode full-range YUV; libswscale logs a warning when they are
/// passed directly. Use the planar equivalent and carry the full-range flag through color details.
fn sws_compatible_format(format: ffi::AVPixelFormat) -> ffi::AVPixelFormat {
    match format {
        ffi::AV_PIX_FMT_YUVJ420P => ffi::AV_PIX_FMT_YUV420P,
        ffi::AV_PIX_FMT_YUVJ422P => ffi::AV_PIX_FMT_YUV422P,
        ffi::AV_PIX_FMT_YUVJ444P => ffi::AV_PIX_FMT_YUV444P,
        _ => format,
    }
}

/// True when the pixel format is a YUV format with chroma components (not RGB, gray or gray+alpha).
fn is_yuv_source_format(format: ffi::AVPixelFormat) -> bool {
    let Some(descriptor) = pixfmt_descriptor(format) else {
        return false;
    };
    if descriptor.flags & u64::from(ffi::AV_PIX_FMT_FLAG_RGB) != 0
        || descriptor.flags & u64::from(ffi::AV_PIX_FMT_FLAG_HWACCEL) != 0
    {
        return false;
    }
    descriptor.nb_components >= 3
}

fn native_color(mut color: ColorMetadata, format: ffi::AVPixelFormat) -> ColorMetadata {
    let depth = descriptor_depth(format);
    if (1..=16).contains(&depth) {
        color.bit_depth = depth;
    }
    if is_full_range_format(format) {
        color.range = ColorRange::Full;
    }
    color
}

fn swscale_rgba_color(color: ColorMetadata) -> ColorMetadata {
    ColorMetadata {
        chroma_location: ChromaLocation::Unspecified,
        matrix: ColorMatrix::Unknown,
        range: ColorRange::Full,
        primaries: color.primaries,
        transfer: color.transfer,
        bit_depth: 8,
    }
}

fn checked_mul(left: usize, right: usize, what: &str) -> Result<usize, MediaError> {
    left.checked_mul(right)
        .ok_or_else(|| MediaError::Decode(format!("{what} overflow")))
}

fn native_planes(
    frame: &AVFrame,
    layout: &[(usize, usize, usize)],
    pool: &ByteBufferPool,
) -> Result<CpuPlanes, MediaError> {
    let owned_attempt =
        OwnedAvFrame::try_from_av_frame(frame, layout).map_err(|err| match err {
            FrameOwnerError::InvalidData(msg) => MediaError::InvalidData(msg),
            FrameOwnerError::Decode(msg) => MediaError::Decode(msg),
        })?;
    if let Some(owned) = owned_attempt {
        return Ok(cpu_planes_from_av_frame(owned));
    }
    let mut pooled = Vec::with_capacity(layout.len());
    for (index, &(row_bytes, rows, _)) in layout.iter().enumerate() {
        pooled.push(pooled_plane(frame, index, row_bytes, rows, pool)?);
    }
    Ok(cpu_planes_from_pooled(pooled))
}

fn convert_planes(
    frame: &AVFrame,
    color: ColorMetadata,
    pool: &ByteBufferPool,
) -> Result<(PixelFormat, CpuPlanes, ColorMetadata), MediaError> {
    let width = usize::try_from(frame.width)
        .map_err(|_| MediaError::Decode("negative frame width".to_owned()))?;
    let height = usize::try_from(frame.height)
        .map_err(|_| MediaError::Decode("negative frame height".to_owned()))?;
    let chroma_width = width.div_ceil(2);
    let chroma_height = height.div_ceil(2);
    let format = frame.format;
    match format {
        ffi::AV_PIX_FMT_YUV420P | ffi::AV_PIX_FMT_YUVJ420P => Ok((
            PixelFormat::Yuv420p,
            native_planes(
                frame,
                &[
                    (width, height, 1),
                    (chroma_width, chroma_height, 1),
                    (chroma_width, chroma_height, 1),
                ],
                pool,
            )?,
            native_color(color, format),
        )),
        ffi::AV_PIX_FMT_NV12 => {
            let uv_row = checked_mul(chroma_width, 2, "NV12 chroma row size")?;
            Ok((
                PixelFormat::Nv12,
                native_planes(
                    frame,
                    &[(width, height, 1), (uv_row, chroma_height, 1)],
                    pool,
                )?,
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_YUVA420P => Ok((
            PixelFormat::Yuva420p,
            native_planes(
                frame,
                &[
                    (width, height, 1),
                    (chroma_width, chroma_height, 1),
                    (chroma_width, chroma_height, 1),
                    (width, height, 1),
                ],
                pool,
            )?,
            native_color(color, format),
        )),
        ffi::AV_PIX_FMT_P010LE => {
            let luma_row = checked_mul(width, 2, "P010 luma row size")?;
            let chroma_row = checked_mul(chroma_width, 4, "P010 chroma row size")?;
            Ok((
                PixelFormat::P010,
                native_planes(
                    frame,
                    &[(luma_row, height, 2), (chroma_row, chroma_height, 4)],
                    pool,
                )?,
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_YUV420P10LE => {
            let planes =
                yuv420p10le_to_p010(frame, width, height, chroma_width, chroma_height, pool)?;
            Ok((
                PixelFormat::P010,
                planes,
                native_color(color, ffi::AV_PIX_FMT_YUV420P10LE),
            ))
        }
        ffi::AV_PIX_FMT_RGBA
        | ffi::AV_PIX_FMT_BGRA
        | ffi::AV_PIX_FMT_ARGB
        | ffi::AV_PIX_FMT_ABGR => {
            let Some((pixel_format, row_label)) = packed_rgba_format(format) else {
                return convert_to_rgba(frame, format, color, pool);
            };
            let row = checked_mul(width, 4, row_label)?;
            Ok((
                pixel_format,
                native_planes(frame, &[(row, height, 1)], pool)?,
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_GRAY8 => Ok((
            PixelFormat::Gray,
            native_planes(frame, &[(width, height, 1)], pool)?,
            native_color(color, format),
        )),
        other => convert_to_rgba(frame, other, color, pool),
    }
}

fn packed_rgba_format(format: ffi::AVPixelFormat) -> Option<(PixelFormat, &'static str)> {
    match format {
        ffi::AV_PIX_FMT_RGBA => Some((PixelFormat::Rgba, "RGBA row size")),
        ffi::AV_PIX_FMT_BGRA => Some((PixelFormat::Bgra, "BGRA row size")),
        ffi::AV_PIX_FMT_ARGB => Some((PixelFormat::Argb, "ARGB row size")),
        ffi::AV_PIX_FMT_ABGR => Some((PixelFormat::Abgr, "ABGR row size")),
        _ => None,
    }
}

/// Packs a 10-bit sample into FFmpeg's MSB-aligned P010 little-endian word (`sample << 6`).
pub(crate) const fn p010_word(sample: u16) -> u16 {
    (sample & 0x03ff) << 6
}

fn plane_row_params(
    frame: &AVFrame,
    index: usize,
    row_bytes: usize,
    rows: usize,
) -> Result<(*const u8, isize), MediaError> {
    let data = frame
        .data
        .get(index)
        .copied()
        .unwrap_or(std::ptr::null_mut());
    let linesize = frame.linesize.get(index).copied().unwrap_or(0);
    if data.is_null() || rows == 0 || row_bytes == 0 {
        return Err(MediaError::Decode(
            "frame plane is missing or empty".to_owned(),
        ));
    }
    if linesize == 0 {
        return Err(MediaError::Decode(
            "frame plane has a zero linesize".to_owned(),
        ));
    }
    let stride = usize::try_from(linesize.unsigned_abs())
        .map_err(|_| MediaError::Decode("invalid frame linesize".to_owned()))?;
    if stride < row_bytes {
        return Err(MediaError::Decode(format!(
            "frame linesize {stride} is smaller than row size {row_bytes}"
        )));
    }
    let line_isize = isize::try_from(linesize)
        .map_err(|_| MediaError::Decode("invalid frame linesize".to_owned()))?;
    Ok((data, line_isize))
}

/// Reads row `row` from a validated FFmpeg plane pointer (`row_bytes` bytes long).
fn read_plane_row<'a>(
    data: *const u8,
    line_isize: isize,
    row: usize,
    row_bytes: usize,
) -> Result<&'a [u8], MediaError> {
    let row_isize = isize::try_from(row)
        .map_err(|_| MediaError::Decode("frame row index overflow".to_owned()))?;
    let row_offset = row_isize
        .checked_mul(line_isize)
        .ok_or_else(|| MediaError::Decode("frame row offset overflow".to_owned()))?;
    // SAFETY: Caller verified `data` and `line_isize` cover `row_bytes` bytes per row within `frame`.
    let source = unsafe { data.offset(row_offset) };
    // SAFETY: `source` holds at least `row_bytes` readable bytes for row `row`.
    Ok(unsafe { std::slice::from_raw_parts(source, row_bytes) })
}

fn yuv420p10le_to_p010(
    frame: &AVFrame,
    width: usize,
    height: usize,
    chroma_width: usize,
    chroma_height: usize,
    pool: &ByteBufferPool,
) -> Result<CpuPlanes, MediaError> {
    let luma_row = checked_mul(width, 2, "P010 luma row size")?;
    let luma_total = checked_mul(luma_row, height, "P010 luma plane size")?;
    let (y_ptr, y_line) = plane_row_params(frame, 0, luma_row, height)?;
    // SAFETY: `luma_total == luma_row * height` and `plane_row_params` rejected `0`; each row
    // is `luma_row = width * 2` bytes, so `chunks_exact_mut(luma_row)` and `as_chunks_mut::<2>()`
    // visit and initialize every byte of `dst` with zero remainder before returning `Ok(())`.
    let luma = unsafe {
        pool.checkout_init(luma_total, |dst| {
            for (row, dst_row) in dst.chunks_exact_mut(luma_row).enumerate() {
                let src_row = read_plane_row(y_ptr, y_line, row, luma_row)?;
                for (src_pair, dst_pair) in src_row
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<2>().0.iter_mut())
                {
                    let word = p010_word(u16::from_le_bytes(*src_pair) & 0x03ff).to_le_bytes();
                    dst_pair[0].write(word[0]);
                    dst_pair[1].write(word[1]);
                }
            }
            Ok::<(), MediaError>(())
        })
    }?;

    let chroma_row_input = checked_mul(chroma_width, 2, "P010 chroma input row size")?;
    let (u_ptr, u_line) = plane_row_params(frame, 1, chroma_row_input, chroma_height)?;
    let (v_ptr, v_line) = plane_row_params(frame, 2, chroma_row_input, chroma_height)?;
    let row_bytes = checked_mul(chroma_width, 4, "P010 chroma row size")?;
    let total = checked_mul(row_bytes, chroma_height, "P010 chroma plane size")?;
    // SAFETY: `total == row_bytes * chroma_height` with `row_bytes = chroma_width * 4` and
    // `chroma_row_input = chroma_width * 2` (> 0); `chunks_exact_mut(row_bytes)` and
    // `as_chunks_mut::<4>()` initialize all `total` bytes with zero remainder before `Ok(())`.
    let chroma = unsafe {
        pool.checkout_init(total, |dst| {
            for (row, dst_row) in dst.chunks_exact_mut(row_bytes).enumerate() {
                let u_row = read_plane_row(u_ptr, u_line, row, chroma_row_input)?;
                let v_row = read_plane_row(v_ptr, v_line, row, chroma_row_input)?;
                for ((u_pair, v_pair), dst_quad) in u_row
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(v_row.as_chunks::<2>().0.iter())
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    let u_bytes = p010_word(u16::from_le_bytes(*u_pair) & 0x03ff).to_le_bytes();
                    let v_bytes = p010_word(u16::from_le_bytes(*v_pair) & 0x03ff).to_le_bytes();
                    dst_quad[0].write(u_bytes[0]);
                    dst_quad[1].write(u_bytes[1]);
                    dst_quad[2].write(v_bytes[0]);
                    dst_quad[3].write(v_bytes[1]);
                }
            }
            Ok::<(), MediaError>(())
        })
    }?;
    Ok(cpu_planes_from_pooled(vec![
        PooledPlane::new(luma, luma_row),
        PooledPlane::new(chroma, row_bytes),
    ]))
}

fn convert_to_rgba(
    frame: &AVFrame,
    source_format: ffi::AVPixelFormat,
    color: ColorMetadata,
    pool: &ByteBufferPool,
) -> Result<(PixelFormat, CpuPlanes, ColorMetadata), MediaError> {
    let width = frame.width;
    let height = frame.height;
    let sws_source_format = sws_compatible_format(source_format);
    let mut scaler = SwsContext::get_context(
        width,
        height,
        sws_source_format,
        width,
        height,
        ffi::AV_PIX_FMT_RGBA,
        ffi::SWS_BILINEAR,
        None,
        None,
        None,
    )
    .ok_or_else(|| {
        MediaError::Decode(format!(
            "failed to create swscale context for pixel format id {source_format}"
        ))
    })?;
    let width_usize = usize::try_from(width)
        .map_err(|_| MediaError::Decode("negative frame width".to_owned()))?;
    let height_usize = usize::try_from(height)
        .map_err(|_| MediaError::Decode("negative frame height".to_owned()))?;
    configure_swscale_colorspace(&mut scaler, source_format, color, width_usize, height_usize)?;

    let mut destination = AVFrame::new();
    destination.set_width(width);
    destination.set_height(height);
    destination.set_format(ffi::AV_PIX_FMT_RGBA);
    destination
        .alloc_buffer()
        .map_err(|err| MediaError::Decode(format!("failed to allocate RGBA frame: {err}")))?;
    scaler
        .scale_frame(frame, 0, height, &mut destination)
        .map_err(|err| MediaError::Decode(format!("swscale conversion failed: {err}")))?;
    let row_bytes = checked_mul(width_usize, 4, "frame width")?;
    let rgba_plane = pooled_plane(&destination, 0, row_bytes, height_usize, pool)?;
    Ok((
        PixelFormat::Rgba,
        cpu_planes_from_pooled(vec![rgba_plane]),
        swscale_rgba_color(color),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RgbaScalerKey {
    src_width: i32,
    src_height: i32,
    src_format: i32,
    dst_width: u32,
    dst_height: u32,
    color: ColorMetadata,
    fast_filter: bool,
}

/// Reusable `swscale` context and destination frame for repeated same-stream thumbnail tiles.
#[derive(Default)]
pub(crate) struct RgbaScaler {
    key: Option<RgbaScalerKey>,
    context: Option<SwsContext>,
    destination: Option<AVFrame>,
    row_bytes: usize,
    height: usize,
    fast_filter: bool,
}

impl RgbaScaler {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Uses `SWS_FAST_BILINEAR` for latency-sensitive previews while keeping the default
    /// `SWS_BILINEAR` filter for filmstrip tiles.
    pub(crate) fn set_fast_filter(&mut self) {
        self.fast_filter = true;
    }

    fn rebuild_scaler(
        &mut self,
        source: &AVFrame,
        key: RgbaScalerKey,
        dst_width: u32,
        dst_height: u32,
    ) -> Result<(), MediaError> {
        let dst_width_i32 = i32::try_from(dst_width)
            .map_err(|_| MediaError::Decode("thumbnail width overflow".to_owned()))?;
        let dst_height_i32 = i32::try_from(dst_height)
            .map_err(|_| MediaError::Decode("thumbnail height overflow".to_owned()))?;
        let filter = if self.fast_filter {
            ffi::SWS_FAST_BILINEAR
        } else {
            ffi::SWS_BILINEAR
        };
        let mut scaler = SwsContext::get_context(
            source.width,
            source.height,
            key.src_format,
            dst_width_i32,
            dst_height_i32,
            ffi::AV_PIX_FMT_RGBA,
            filter,
            None,
            None,
            None,
        )
        .ok_or_else(|| {
            MediaError::Decode(format!(
                "failed to create thumbnail swscale context for pixel format id {}",
                source.format
            ))
        })?;
        let src_width = usize::try_from(source.width)
            .map_err(|_| MediaError::Decode("negative frame width".to_owned()))?;
        let src_height = usize::try_from(source.height)
            .map_err(|_| MediaError::Decode("negative frame height".to_owned()))?;
        configure_swscale_colorspace(&mut scaler, source.format, key.color, src_width, src_height)?;
        let mut destination = AVFrame::new();
        destination.set_width(dst_width_i32);
        destination.set_height(dst_height_i32);
        destination.set_format(ffi::AV_PIX_FMT_RGBA);
        destination
            .alloc_buffer()
            .map_err(|err| MediaError::Decode(format!("failed to allocate RGBA frame: {err}")))?;
        let width = usize::try_from(dst_width)
            .map_err(|_| MediaError::Decode("thumbnail width overflow".to_owned()))?;
        let height = usize::try_from(dst_height)
            .map_err(|_| MediaError::Decode("thumbnail height overflow".to_owned()))?;
        self.row_bytes = checked_mul(width, 4, "RGBA row size")?;
        self.height = height;
        self.context = Some(scaler);
        self.destination = Some(destination);
        self.key = Some(key);
        Ok(())
    }

    /// Converts and scales one decoded frame to straight RGBA8 at `(dst_width, dst_height)`.
    pub(crate) fn scale(
        &mut self,
        frame: &AVFrame,
        dst_width: u32,
        dst_height: u32,
        fallback_color: ColorMetadata,
    ) -> Result<Vec<u8>, MediaError> {
        if dst_width == 0 || dst_height == 0 {
            return Err(MediaError::Decode(
                "thumbnail destination dimensions must be positive".to_owned(),
            ));
        }
        if !crate::util::within_frame_budget(i64::from(dst_width), i64::from(dst_height)) {
            return Err(MediaError::Decode(
                "thumbnail dimensions exceed the frame budget".to_owned(),
            ));
        }
        let software;
        let source: &AVFrame = if frame_is_hardware(frame) {
            let mut transferred = AVFrame::new();
            transferred.hwframe_transfer_data(frame).map_err(|err| {
                MediaError::Decode(format!("hardware frame transfer failed: {err}"))
            })?;
            software = transferred;
            &software
        } else {
            frame
        };
        if source.width <= 0 || source.height <= 0 {
            return Err(MediaError::Decode(
                "decoded frame has invalid dimensions".to_owned(),
            ));
        }
        if !crate::util::within_frame_budget(i64::from(source.width), i64::from(source.height)) {
            return Err(MediaError::Decode(
                "decoded frame dimensions exceed the frame budget".to_owned(),
            ));
        }
        let color = color_from_frames(
            frame,
            software_or_none(frame_is_hardware(frame), source),
            fallback_color,
        )?;
        let sws_source_format = sws_compatible_format(source.format);
        let key = RgbaScalerKey {
            src_width: source.width,
            src_height: source.height,
            src_format: sws_source_format,
            dst_width,
            dst_height,
            color,
            fast_filter: self.fast_filter,
        };
        if self.key != Some(key) {
            self.rebuild_scaler(source, key, dst_width, dst_height)?;
        }
        let context = self
            .context
            .as_mut()
            .ok_or_else(|| MediaError::Decode("thumbnail scaler context missing".to_owned()))?;
        let destination = self
            .destination
            .as_mut()
            .ok_or_else(|| MediaError::Decode("thumbnail scaler frame missing".to_owned()))?;
        context
            .scale_frame(source, 0, source.height, destination)
            .map_err(|err| {
                MediaError::Decode(format!("swscale thumbnail conversion failed: {err}"))
            })?;
        let total = checked_mul(self.row_bytes, self.height, "RGBA plane size")?;
        let (ptr, line) = plane_row_params(destination, 0, self.row_bytes, self.height)?;
        let mut out = vec![0u8; total];
        for (row_index, row) in out.chunks_exact_mut(self.row_bytes).enumerate() {
            let source_row = read_plane_row(ptr, line, row_index, self.row_bytes)?;
            row.copy_from_slice(source_row);
        }
        Ok(out)
    }
}

fn sws_colorspace(matrix: ColorMatrix, width: usize, height: usize) -> Result<i32, MediaError> {
    let colorspace = match matrix {
        ColorMatrix::Bt709 => ffi::SWS_CS_ITU709,
        ColorMatrix::Bt601 => ffi::SWS_CS_ITU601,
        ColorMatrix::Bt2020Cl => {
            return Err(MediaError::Unsupported("BT.2020 constant luminance".into()));
        }
        ColorMatrix::Bt2020Ncl => ffi::SWS_CS_BT2020,
        ColorMatrix::Unknown => {
            if width >= 1280 || height >= 720 {
                ffi::SWS_CS_ITU709
            } else {
                ffi::SWS_CS_ITU601
            }
        }
    };
    Ok(i32::try_from(colorspace).unwrap_or(5))
}

fn configure_swscale_colorspace(
    scaler: &mut SwsContext,
    source_format: ffi::AVPixelFormat,
    color: ColorMetadata,
    width: usize,
    height: usize,
) -> Result<(), MediaError> {
    // Non-YUV formats (RGB, gray, gray+alpha, palette) are already in their native RGB/gray
    // representation; applying YUV range/matrix details would stretch or corrupt them.
    if !is_yuv_source_format(source_format) {
        return Ok(());
    }
    let colorspace = sws_colorspace(color.matrix, width, height)?;
    let src_range = match color.range {
        ColorRange::Full => 1,
        ColorRange::Limited => 0,
        ColorRange::Unknown => i32::from(is_full_range_format(source_format)),
    };
    // SAFETY: `sws_getCoefficients` returns a pointer to a static coefficient table owned by
    // libswscale for the lifetime of the process; `scaler.as_mut_ptr()` is a live context.
    let coefficients = unsafe { ffi::sws_getCoefficients(colorspace) };
    if coefficients.is_null() {
        return Ok(());
    }
    // SAFETY: `scaler` is a live `SwsContext`; the coefficient table pointer is static and
    // valid. RGBA output is full range, so `dstRange = 1` and default brightness/contrast/
    // saturation.
    let result = unsafe {
        ffi::sws_setColorspaceDetails(
            scaler.as_mut_ptr(),
            coefficients,
            src_range,
            coefficients,
            1,
            0,
            1 << 16,
            1 << 16,
        )
    };
    if result < 0 {
        return Err(MediaError::Decode(format!(
            "failed to configure swscale colorspace details: {result}"
        )));
    }
    Ok(())
}

fn pooled_plane(
    frame: &AVFrame,
    index: usize,
    row_bytes: usize,
    rows: usize,
    pool: &ByteBufferPool,
) -> Result<PooledPlane, MediaError> {
    let data = frame
        .data
        .get(index)
        .copied()
        .unwrap_or(std::ptr::null_mut());
    let linesize = frame.linesize.get(index).copied().unwrap_or(0);
    copy_plane_into(data, linesize, row_bytes, rows, pool)
}

fn copy_plane_into(
    data: *const u8,
    linesize: i32,
    row_bytes: usize,
    rows: usize,
    pool: &ByteBufferPool,
) -> Result<PooledPlane, MediaError> {
    if data.is_null() || rows == 0 || row_bytes == 0 {
        return Err(MediaError::Decode(
            "frame plane is missing or empty".to_owned(),
        ));
    }
    if linesize == 0 {
        return Err(MediaError::Decode(
            "frame plane has a zero linesize".to_owned(),
        ));
    }
    let stride = usize::try_from(linesize.unsigned_abs())
        .map_err(|_| MediaError::Decode("invalid frame linesize".to_owned()))?;
    if stride < row_bytes {
        return Err(MediaError::Decode(format!(
            "frame linesize {stride} is smaller than row size {row_bytes}"
        )));
    }
    let total = row_bytes
        .checked_mul(rows)
        .ok_or_else(|| MediaError::Decode("frame plane size overflow".to_owned()))?;
    let line_isize = isize::try_from(linesize)
        .map_err(|_| MediaError::Decode("invalid frame linesize".to_owned()))?;
    let output = pool.checkout_fill(total, |dst| {
        for row in 0..rows {
            let row_isize = isize::try_from(row)
                .map_err(|_| MediaError::Decode("frame row index overflow".to_owned()))?;
            let row_offset = row_isize
                .checked_mul(line_isize)
                .ok_or_else(|| MediaError::Decode("frame row offset overflow".to_owned()))?;
            // SAFETY: `data` points at a valid FFmpeg frame plane, `linesize` is non-zero and
            // `row_offset` was computed with checked arithmetic within the plane's `rows` rows
            // (positive linesize walks forward, negative linesize walks backward from the start).
            let row_ptr = unsafe { data.offset(row_offset) };
            // SAFETY: `row_ptr` addresses `row_bytes` readable initialized bytes of the plane.
            let src_row = unsafe { std::slice::from_raw_parts(row_ptr, row_bytes) };
            dst.extend_from_slice(src_row);
        }
        Ok::<(), MediaError>(())
    })?;
    Ok(PooledPlane::new(output, row_bytes))
}

#[cfg(test)]
mod tests {
    use super::{
        color_from_frames, copy_plane_into, is_yuv_source_format, p010_word, sws_colorspace,
        sws_compatible_format, swscale_rgba_color, video_frame_from_av_frame,
    };
    use crate::contract::ByteBufferPool;
    use crate::contract::{CpuPlanes, Plane, VideoFrame};
    use kerframe_core::{
        ColorMatrix, ColorMetadata, ColorPrimaries, ColorRange, PixelFormat, TransferFunction,
    };
    use rsmpeg::avutil::AVFrame;
    use rsmpeg::ffi;

    #[test]
    fn frame_color_overrides_stream_before_constant_luminance_rejection()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut frame = AVFrame::new();
        let fallback = ColorMetadata {
            matrix: ColorMatrix::Bt2020Cl,
            chroma_location: kerframe_core::ChromaLocation::Left,
            ..Default::default()
        };
        assert!(color_from_frames(&frame, None, fallback).is_err());

        // SAFETY: this test owns the AVFrame exclusively and sets valid libavutil enum values.
        let raw = unsafe { &mut *frame.as_mut_ptr() };
        raw.colorspace = ffi::AVCOL_SPC_BT2020_NCL;
        raw.chroma_location = ffi::AVCHROMA_LOC_CENTER;
        let color = color_from_frames(&frame, None, fallback)?;

        assert_eq!(color.matrix, ColorMatrix::Bt2020Ncl);
        assert_eq!(color.chroma_location, kerframe_core::ChromaLocation::Center);
        Ok(())
    }

    #[test]
    fn p010_words_are_msb_aligned_sample_shifted_by_six() {
        let samples = [0u16, 1, 64, 512, 940, 1023];
        for sample in samples {
            let word = p010_word(sample);
            assert_eq!(word, sample << 6);
            assert_eq!(word & 0x003f, 0);
            assert_eq!(word >> 6, sample & 0x03ff);
        }
        // Values above 10 bits are masked before shifting (padding bits stay zero).
        assert_eq!(p010_word(0xffff), 0x03ff << 6);
        assert_eq!(p010_word(0x0400), 0);

        // A 3x1 P010 frame keeps raw MSB-aligned words and validates the 2-byte/4-byte layout.
        let words = samples.map(|sample| p010_word(sample).to_le_bytes());
        let luma: Vec<u8> = words.iter().take(3).flatten().copied().collect();
        let chroma: Vec<u8> = words[3..]
            .iter()
            .flat_map(|word| [word[0], word[1], word[0], word[1]])
            .take(8)
            .collect();
        let frame = VideoFrame::new(
            3,
            1,
            PixelFormat::P010,
            vec![Plane::new(luma, 6), Plane::new(chroma, 8)],
            ColorMetadata::default(),
            0,
        );
        assert!(frame.validate_layout().is_ok());
    }

    #[test]
    fn classifies_yuv_vs_rgb_gray_and_gray_alpha_formats() {
        assert!(is_yuv_source_format(ffi::AV_PIX_FMT_YUV420P));
        assert!(is_yuv_source_format(ffi::AV_PIX_FMT_YUV444P));
        assert!(is_yuv_source_format(ffi::AV_PIX_FMT_YUVJ420P));
        assert!(is_yuv_source_format(ffi::AV_PIX_FMT_YUVA420P));
        assert!(!is_yuv_source_format(ffi::AV_PIX_FMT_RGB24));
        assert!(!is_yuv_source_format(ffi::AV_PIX_FMT_RGB48BE));
        assert!(!is_yuv_source_format(ffi::AV_PIX_FMT_RGBA64BE));
        assert!(!is_yuv_source_format(ffi::AV_PIX_FMT_GRAY8));
        assert!(!is_yuv_source_format(ffi::AV_PIX_FMT_YA8));
        assert!(!is_yuv_source_format(ffi::AV_PIX_FMT_PAL8));
    }

    #[test]
    fn deprecated_full_range_formats_use_planar_swscale_equivalents() {
        assert_eq!(
            sws_compatible_format(ffi::AV_PIX_FMT_YUVJ420P),
            ffi::AV_PIX_FMT_YUV420P
        );
        assert_eq!(
            sws_compatible_format(ffi::AV_PIX_FMT_YUVJ422P),
            ffi::AV_PIX_FMT_YUV422P
        );
        assert_eq!(
            sws_compatible_format(ffi::AV_PIX_FMT_YUVJ444P),
            ffi::AV_PIX_FMT_YUV444P
        );
        assert_eq!(
            sws_compatible_format(ffi::AV_PIX_FMT_YUV420P),
            ffi::AV_PIX_FMT_YUV420P
        );
        assert_eq!(
            sws_compatible_format(ffi::AV_PIX_FMT_RGBA),
            ffi::AV_PIX_FMT_RGBA
        );
    }

    #[test]
    fn sws_unknown_matrix_uses_hd_or_sd_fallback() {
        assert_eq!(
            sws_colorspace(ColorMatrix::Unknown, 1920, 1080).unwrap_or_default(),
            i32::try_from(ffi::SWS_CS_ITU709).unwrap_or_default()
        );
        assert_eq!(
            sws_colorspace(ColorMatrix::Unknown, 640, 360).unwrap_or_default(),
            i32::try_from(ffi::SWS_CS_ITU601).unwrap_or_default()
        );
        assert_eq!(
            sws_colorspace(ColorMatrix::Bt2020Ncl, 640, 360).unwrap_or_default(),
            i32::try_from(ffi::SWS_CS_BT2020).unwrap_or_default()
        );
    }

    #[test]
    fn swscale_rgba_metadata_is_full_range_8_bit_unknown_matrix() {
        let source = ColorMetadata {
            chroma_location: Default::default(),
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            primaries: ColorPrimaries::Bt601,
            transfer: TransferFunction::Srgb,
            bit_depth: 10,
        };
        let converted = swscale_rgba_color(source);
        assert_eq!(converted.matrix, ColorMatrix::Unknown);
        assert_eq!(converted.range, ColorRange::Full);
        assert_eq!(converted.bit_depth, 8);
        assert_eq!(converted.primaries, ColorPrimaries::Bt601);
        assert_eq!(converted.transfer, TransferFunction::Srgb);
    }

    #[test]
    fn copy_plane_rejects_null_and_short_stride_and_handles_negative_linesize()
    -> Result<(), Box<dyn std::error::Error>> {
        let pool = ByteBufferPool::default();
        assert!(copy_plane_into(std::ptr::null(), 4, 4, 2, &pool).is_err());
        let source = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert!(copy_plane_into(source.as_ptr(), 3, 4, 2, &pool).is_err());
        let plane = copy_plane_into(source.as_ptr(), 4, 3, 2, &pool)?;
        assert_eq!(plane.data.as_slice(), &[1, 2, 3, 5, 6, 7]);
        // Negative linesize starts at the last row and walks backwards.
        let last_row = source.as_ptr().wrapping_add(4);
        let flipped = copy_plane_into(last_row, -4, 3, 2, &pool)?;
        assert_eq!(flipped.data.as_slice(), &[5, 6, 7, 1, 2, 3]);
        Ok(())
    }

    #[test]
    fn native_av_frame_captures_zero_copy_owned_av_frame() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut frame = AVFrame::new();
        frame.set_width(8);
        frame.set_height(4);
        frame.set_format(ffi::AV_PIX_FMT_NV12);
        frame.alloc_buffer()?;
        let original_y_ptr = frame.data[0].cast_const();
        let original_uv_ptr = frame.data[1].cast_const();

        let pool = ByteBufferPool::default();
        let converted = video_frame_from_av_frame(&frame, ColorMetadata::default(), 1234, &pool)?;
        assert!(
            converted
                .cpu_planes()
                .is_some_and(CpuPlanes::is_zero_copy_av_frame)
        );
        assert_eq!(
            converted.plane(0).map(|p| p.data.as_ptr()),
            Some(original_y_ptr)
        );
        assert_eq!(
            converted.plane(1).map(|p| p.data.as_ptr()),
            Some(original_uv_ptr)
        );
        assert_eq!(pool.stats().allocations, 0);
        drop(frame);
        // Reference-counted OwnedAvFrame keeps backing buffers alive after source AVFrame drops.
        assert!(converted.validate_layout().is_ok());
        Ok(())
    }

    #[test]
    fn yuv420p10le_repack_reuses_byte_buffer_pool() -> Result<(), Box<dyn std::error::Error>> {
        let pool = ByteBufferPool::default();
        for pass in 0..2 {
            let mut frame = AVFrame::new();
            frame.set_width(4);
            frame.set_height(4);
            frame.set_format(ffi::AV_PIX_FMT_YUV420P10LE);
            frame.alloc_buffer()?;
            let converted =
                video_frame_from_av_frame(&frame, ColorMetadata::default(), pass * 1000, &pool)?;
            assert_eq!(converted.meta.format, PixelFormat::P010);
            assert!(
                !converted
                    .cpu_planes()
                    .is_some_and(CpuPlanes::is_zero_copy_av_frame)
            );
            drop(converted);
        }
        let stats = pool.stats();
        assert_eq!(stats.allocations, 2);
        assert!(stats.reuses >= 2);
        Ok(())
    }

    #[test]
    fn corrupt_flag_frame_is_still_converted_and_oversized_frame_is_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let pool = ByteBufferPool::default();
        let mut frame = AVFrame::new();
        frame.set_width(4);
        frame.set_height(4);
        frame.set_format(ffi::AV_PIX_FMT_NV12);
        frame.alloc_buffer()?;
        // SAFETY: exclusive synthetic frame; setting a documented AVFrame flag for the test.
        unsafe {
            (*frame.as_mut_ptr()).flags |= ffi::AV_FRAME_FLAG_CORRUPT as i32;
        }
        let converted = video_frame_from_av_frame(&frame, ColorMetadata::default(), 0, &pool)?;
        assert_eq!(converted.meta.format, PixelFormat::Nv12);

        let mut oversized = AVFrame::new();
        oversized.set_width(16_385);
        oversized.set_height(1);
        oversized.set_format(ffi::AV_PIX_FMT_NV12);
        let error = video_frame_from_av_frame(&oversized, ColorMetadata::default(), 0, &pool)
            .expect_err("oversized frame must be rejected");
        assert!(error.to_string().contains("frame budget"), "{error}");
        Ok(())
    }
}
