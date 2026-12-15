//! Converts FFmpeg `AVFrame`s into the pinned [`DecodedFrame`] contract.
//!
//! Hardware frames are transferred to system memory first (`AVFrame::hwframe_transfer_data`).
//! Native layouts (`YUV420P`, `YUVJ420P`, `NV12`, `YUVA420P`, `P010LE`, `RGBA/BGRA/ARGB/ABGR`,
//! `GRAY8`, and planar 10-bit `YUV420P10LE` normalized to P010) are copied plane-by-plane
//! without CPU color conversion; every other pixel format (`PAL8`, `YUV422P`, `YUV444P`, other
//! 10-bit variants, etc.) is normalized to straight-alpha `RGBA8` through `libswscale` configured
//! with the source matrix and range. Color metadata (matrix, range, primaries, transfer, bit
//! depth) is read from the original decoded frame before hardware transfer (falling back to the
//! software frame and then the probed asset metadata).
//!
//! Native layouts preserve their real metadata (`bit_depth` from the pixel-format descriptor,
//! `YUVJ*` as full range). Conversions through `swscale -> RGBA8` return the actual output
//! metadata: `bit_depth = 8`, `range = Full`, `matrix = Unknown` (primaries/transfer are
//! preserved from the source metadata).
//!
//! P010 storage keeps 16-bit little-endian words per sample with the stride rules from
//! [`crate::contract::DecodedFrame`], but the samples are normalized to the low 10 bits
//! (`0..=1023`) instead of FFmpeg's MSB-aligned `sample << 6` representation.
#![expect(
    unsafe_code,
    reason = "AVFrame plane access, pixel-format descriptors and swscale colorspace configuration require FFmpeg FFI isolated in kerframe-media"
)]

use kerframe_core::{
    ColorMatrix, ColorMetadata, ColorPrimaries, ColorRange, PixelFormat, TimeUs, TransferFunction,
};
use rsmpeg::avutil::AVFrame;
use rsmpeg::ffi;
use rsmpeg::swscale::SwsContext;

use crate::contract::{DecodedFrame, MediaError, Plane};

/// Converts a decoded FFmpeg frame into a contract frame, preserving color metadata.
pub(crate) fn decoded_from_frame(
    frame: &AVFrame,
    fallback_color: ColorMetadata,
    pts_us: TimeUs,
) -> Result<DecodedFrame, MediaError> {
    let software;
    let source: &AVFrame = if frame_is_hardware(frame) {
        let mut transferred = AVFrame::new();
        transferred
            .hwframe_transfer_data(frame)
            .map_err(|err| MediaError::Decode(format!("hardware frame transfer failed: {err}")))?;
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
    );
    let (format, planes, color) = convert_planes(source, color)?;
    let decoded = DecodedFrame::new(width, height, format, planes, color, pts_us);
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

fn matrix_from_frame(frame: &AVFrame) -> Option<ColorMatrix> {
    match frame.colorspace {
        ffi::AVCOL_SPC_BT709 => Some(ColorMatrix::Bt709),
        ffi::AVCOL_SPC_BT470BG | ffi::AVCOL_SPC_SMPTE170M => Some(ColorMatrix::Bt601),
        ffi::AVCOL_SPC_BT2020_NCL | ffi::AVCOL_SPC_BT2020_CL => Some(ColorMatrix::Bt2020),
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
) -> ColorMetadata {
    let matrix = matrix_from_frame(primary)
        .or_else(|| secondary.and_then(matrix_from_frame))
        .unwrap_or(fallback.matrix);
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
    ColorMetadata {
        matrix,
        range,
        primaries,
        transfer,
        bit_depth,
    }
}

fn is_full_range_format(format: ffi::AVPixelFormat) -> bool {
    matches!(
        format,
        ffi::AV_PIX_FMT_YUVJ420P | ffi::AV_PIX_FMT_YUVJ422P | ffi::AV_PIX_FMT_YUVJ444P
    )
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

fn convert_planes(
    frame: &AVFrame,
    color: ColorMetadata,
) -> Result<(PixelFormat, Vec<Plane>, ColorMetadata), MediaError> {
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
            vec![
                plane(frame, 0, width, height)?,
                plane(frame, 1, chroma_width, chroma_height)?,
                plane(frame, 2, chroma_width, chroma_height)?,
            ],
            native_color(color, format),
        )),
        ffi::AV_PIX_FMT_NV12 => {
            let uv_row = checked_mul(chroma_width, 2, "NV12 chroma row size")?;
            Ok((
                PixelFormat::Nv12,
                vec![
                    plane(frame, 0, width, height)?,
                    plane(frame, 1, uv_row, chroma_height)?,
                ],
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_YUVA420P => Ok((
            PixelFormat::Yuva420p,
            vec![
                plane(frame, 0, width, height)?,
                plane(frame, 1, chroma_width, chroma_height)?,
                plane(frame, 2, chroma_width, chroma_height)?,
                plane(frame, 3, width, height)?,
            ],
            native_color(color, format),
        )),
        ffi::AV_PIX_FMT_P010LE => {
            let luma_row = checked_mul(width, 2, "P010 luma row size")?;
            let chroma_row = checked_mul(chroma_width, 4, "P010 chroma row size")?;
            let mut luma = plane(frame, 0, luma_row, height)?;
            let mut chroma = plane(frame, 1, chroma_row, chroma_height)?;
            normalize_p010_words(&mut luma.data)?;
            normalize_p010_words(&mut chroma.data)?;
            Ok((
                PixelFormat::P010,
                vec![luma, chroma],
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_YUV420P10LE => {
            let (out_format, planes) =
                yuv420p10le_to_p010(frame, width, height, chroma_width, chroma_height)?;
            Ok((
                out_format,
                planes,
                native_color(color, ffi::AV_PIX_FMT_YUV420P10LE),
            ))
        }
        ffi::AV_PIX_FMT_RGBA => {
            let row = checked_mul(width, 4, "RGBA row size")?;
            Ok((
                PixelFormat::Rgba,
                vec![plane(frame, 0, row, height)?],
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_BGRA => {
            let row = checked_mul(width, 4, "BGRA row size")?;
            Ok((
                PixelFormat::Bgra,
                vec![plane(frame, 0, row, height)?],
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_ARGB => {
            let row = checked_mul(width, 4, "ARGB row size")?;
            Ok((
                PixelFormat::Argb,
                vec![plane(frame, 0, row, height)?],
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_ABGR => {
            let row = checked_mul(width, 4, "ABGR row size")?;
            Ok((
                PixelFormat::Abgr,
                vec![plane(frame, 0, row, height)?],
                native_color(color, format),
            ))
        }
        ffi::AV_PIX_FMT_GRAY8 => Ok((
            PixelFormat::Gray,
            vec![plane(frame, 0, width, height)?],
            native_color(color, format),
        )),
        other => convert_to_rgba(frame, other, color),
    }
}

/// Normalizes MSB-aligned P010 little-endian 16-bit words (`sample << 6`) to low-10-bit values.
pub(crate) fn normalize_p010_words(data: &mut [u8]) -> Result<(), MediaError> {
    if !data.len().is_multiple_of(2) {
        return Err(MediaError::Decode(
            "P010 plane has an odd byte length".to_owned(),
        ));
    }
    for pair in data.as_chunks_mut::<2>().0 {
        let word = u16::from_le_bytes(*pair);
        let normalized = (word >> 6) & 0x03ff;
        pair.copy_from_slice(&normalized.to_le_bytes());
    }
    Ok(())
}

fn yuv420p10le_to_p010(
    frame: &AVFrame,
    width: usize,
    height: usize,
    chroma_width: usize,
    chroma_height: usize,
) -> Result<(PixelFormat, Vec<Plane>), MediaError> {
    let luma_row = checked_mul(width, 2, "P010 luma row size")?;
    let chroma_row_input = checked_mul(chroma_width, 2, "P010 chroma input row size")?;
    let mut luma = plane(frame, 0, luma_row, height)?;
    for pair in luma.data.as_chunks_mut::<2>().0 {
        let word = u16::from_le_bytes(*pair) & 0x03ff;
        pair.copy_from_slice(&word.to_le_bytes());
    }
    let u_plane = plane(frame, 1, chroma_row_input, chroma_height)?;
    let v_plane = plane(frame, 2, chroma_row_input, chroma_height)?;
    let row_bytes = checked_mul(chroma_width, 4, "P010 chroma row size")?;
    let total = checked_mul(row_bytes, chroma_height, "P010 chroma plane size")?;
    let mut chroma = vec![0u8; total];
    for row in 0..chroma_height {
        let u_start = checked_mul(row, u_plane.stride, "P010 U row offset")?;
        let v_start = checked_mul(row, v_plane.stride, "P010 V row offset")?;
        let u_end = u_start
            .checked_add(chroma_row_input)
            .ok_or_else(|| MediaError::Decode("P010 U row bounds overflow".to_owned()))?;
        let v_end = v_start
            .checked_add(chroma_row_input)
            .ok_or_else(|| MediaError::Decode("P010 V row bounds overflow".to_owned()))?;
        let out_start = checked_mul(row, row_bytes, "P010 output row offset")?;
        let out_end = out_start
            .checked_add(row_bytes)
            .ok_or_else(|| MediaError::Decode("P010 output row bounds overflow".to_owned()))?;
        let u_row = u_plane
            .data
            .get(u_start..u_end)
            .ok_or_else(|| MediaError::Decode("P010 U plane row is out of bounds".to_owned()))?;
        let v_row = v_plane
            .data
            .get(v_start..v_end)
            .ok_or_else(|| MediaError::Decode("P010 V plane row is out of bounds".to_owned()))?;
        let out_row = chroma.get_mut(out_start..out_end).ok_or_else(|| {
            MediaError::Decode("P010 chroma output row is out of bounds".to_owned())
        })?;
        for sample in 0..chroma_width {
            let u_index = sample
                .checked_mul(2)
                .ok_or_else(|| MediaError::Decode("P010 sample offset overflow".to_owned()))?;
            let u_word = u16::from_le_bytes([u_row[u_index], u_row[u_index + 1]]) & 0x03ff;
            let v_word = u16::from_le_bytes([v_row[u_index], v_row[u_index + 1]]) & 0x03ff;
            let out_index = sample
                .checked_mul(4)
                .ok_or_else(|| MediaError::Decode("P010 output offset overflow".to_owned()))?;
            out_row[out_index..out_index + 2].copy_from_slice(&u_word.to_le_bytes());
            out_row[out_index + 2..out_index + 4].copy_from_slice(&v_word.to_le_bytes());
        }
    }
    Ok((PixelFormat::P010, vec![luma, Plane::new(chroma, row_bytes)]))
}

fn convert_to_rgba(
    frame: &AVFrame,
    source_format: ffi::AVPixelFormat,
    color: ColorMetadata,
) -> Result<(PixelFormat, Vec<Plane>, ColorMetadata), MediaError> {
    let width = frame.width;
    let height = frame.height;
    let mut scaler = SwsContext::get_context(
        width,
        height,
        source_format,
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
    Ok((
        PixelFormat::Rgba,
        vec![plane(&destination, 0, row_bytes, height_usize)?],
        swscale_rgba_color(color),
    ))
}

fn sws_colorspace(matrix: ColorMatrix, width: usize, height: usize) -> i32 {
    let colorspace = match matrix {
        ColorMatrix::Bt709 => ffi::SWS_CS_ITU709,
        ColorMatrix::Bt601 => ffi::SWS_CS_ITU601,
        ColorMatrix::Bt2020 => ffi::SWS_CS_BT2020,
        ColorMatrix::Unknown => {
            if width >= 1280 || height >= 720 {
                ffi::SWS_CS_ITU709
            } else {
                ffi::SWS_CS_ITU601
            }
        }
    };
    i32::try_from(colorspace).unwrap_or(5)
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
    let colorspace = sws_colorspace(color.matrix, width, height);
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

fn plane(
    frame: &AVFrame,
    index: usize,
    row_bytes: usize,
    rows: usize,
) -> Result<Plane, MediaError> {
    let data = frame
        .data
        .get(index)
        .copied()
        .unwrap_or(std::ptr::null_mut());
    let linesize = frame.linesize.get(index).copied().unwrap_or(0);
    copy_plane(data, linesize, row_bytes, rows)
}

fn copy_plane(
    data: *const u8,
    linesize: i32,
    row_bytes: usize,
    rows: usize,
) -> Result<Plane, MediaError> {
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
    let mut output = vec![0u8; total];
    let line_isize = isize::try_from(linesize)
        .map_err(|_| MediaError::Decode("invalid frame linesize".to_owned()))?;
    for row in 0..rows {
        let row_isize = isize::try_from(row)
            .map_err(|_| MediaError::Decode("frame row index overflow".to_owned()))?;
        let row_offset = row_isize
            .checked_mul(line_isize)
            .ok_or_else(|| MediaError::Decode("frame row offset overflow".to_owned()))?;
        // SAFETY: `data` points at a valid FFmpeg frame plane, `linesize` is non-zero and
        // `row_offset` was computed with checked arithmetic within the plane's `rows` rows
        // (positive linesize walks forward, negative linesize walks backward from the start).
        let source = unsafe { data.offset(row_offset) };
        let dest_offset = row
            .checked_mul(row_bytes)
            .ok_or_else(|| MediaError::Decode("frame destination offset overflow".to_owned()))?;
        let dest_end = dest_offset
            .checked_add(row_bytes)
            .ok_or_else(|| MediaError::Decode("frame destination range overflow".to_owned()))?;
        let destination = output.get_mut(dest_offset..dest_end).ok_or_else(|| {
            MediaError::Decode("frame destination row is out of bounds".to_owned())
        })?;
        // SAFETY: source and destination are non-overlapping; destination has exactly
        // `row_bytes` bytes and source has at least `row_bytes` readable bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(source, destination.as_mut_ptr(), row_bytes);
        }
    }
    Ok(Plane::new(output, row_bytes))
}

#[cfg(test)]
mod tests {
    use super::{
        copy_plane, is_yuv_source_format, normalize_p010_words, sws_colorspace, swscale_rgba_color,
    };
    use crate::contract::{DecodedFrame, Plane};
    use kerframe_core::{
        ColorMatrix, ColorMetadata, ColorPrimaries, ColorRange, PixelFormat, TransferFunction,
    };
    use rsmpeg::ffi;

    #[test]
    fn normalizes_msb_aligned_p010_words_to_low_ten_bits() -> Result<(), Box<dyn std::error::Error>>
    {
        let samples = [0u16, 1, 64, 512, 940, 1023];
        let mut bytes = Vec::new();
        for sample in samples {
            bytes.extend_from_slice(&(sample << 6).to_le_bytes());
        }
        normalize_p010_words(&mut bytes)?;
        let words: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        assert_eq!(words, samples);
        assert!(words.iter().all(|word| *word <= 1023));
        let frame = DecodedFrame::new(
            3,
            1,
            PixelFormat::P010,
            vec![Plane::new(bytes, 6), Plane::new(vec![0; 8], 8)],
            ColorMetadata::default(),
            0,
        );
        assert!(frame.validate_layout().is_ok());
        Ok(())
    }

    #[test]
    fn rejects_odd_p010_plane_lengths() {
        let mut odd = vec![0u8; 3];
        assert!(normalize_p010_words(&mut odd).is_err());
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
    fn sws_unknown_matrix_uses_hd_or_sd_fallback() {
        assert_eq!(
            sws_colorspace(ColorMatrix::Unknown, 1920, 1080),
            i32::try_from(ffi::SWS_CS_ITU709).unwrap_or_default()
        );
        assert_eq!(
            sws_colorspace(ColorMatrix::Unknown, 640, 360),
            i32::try_from(ffi::SWS_CS_ITU601).unwrap_or_default()
        );
        assert_eq!(
            sws_colorspace(ColorMatrix::Bt2020, 640, 360),
            i32::try_from(ffi::SWS_CS_BT2020).unwrap_or_default()
        );
    }

    #[test]
    fn swscale_rgba_metadata_is_full_range_8_bit_unknown_matrix() {
        let source = ColorMetadata {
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
        assert!(copy_plane(std::ptr::null(), 4, 4, 2).is_err());
        let source = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert!(copy_plane(source.as_ptr(), 3, 4, 2).is_err());
        let plane = copy_plane(source.as_ptr(), 4, 3, 2)?;
        assert_eq!(plane.data, vec![1, 2, 3, 5, 6, 7]);
        // Negative linesize starts at the last row and walks backwards.
        let last_row = source.as_ptr().wrapping_add(4);
        let flipped = copy_plane(last_row, -4, 3, 2)?;
        assert_eq!(flipped.data, vec![5, 6, 7, 1, 2, 3]);
        Ok(())
    }
}
