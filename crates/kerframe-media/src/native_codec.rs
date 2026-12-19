//! Codec smoke probes that run only in the isolated app worker for hardware.

#![expect(
    unsafe_code,
    reason = "FFmpeg codec and video frame setup are isolated in kerframe-media"
)]

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avutil::{AVDictionary, AVFrame, AVHWDeviceContext, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;

const SIZE: i32 = 256;
const SMOKE_TIME_BASE: AVRational = AVRational { num: 1, den: 30 };

/// Static baseline H.264 Annex-B IDR frame (256×256, black YUV420P).
/// Decoding it needs no runtime encoder, so hardware decoder probes still work
/// when the linked FFmpeg has no libx264/libopenh264.
const H264_REFERENCE: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x0d, 0xda, 0x04, 0x02, 0x1b, 0x01, 0x10, 0x00, 0x00,
    0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x20, 0xf1, 0x42, 0xaa, 0x00, 0x00, 0x00, 0x01, 0x68,
    0xce, 0x0f, 0xc8, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x3a, 0x26, 0x28, 0x00, 0x09, 0x02, 0xc9,
    0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xd7, 0x5d,
    0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
    0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d,
    0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
    0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d,
    0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
    0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d,
    0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
    0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xe0,
];

pub(crate) fn probe_encoder(id: &str, vaapi_device: Option<&Path>) -> Result<(), String> {
    sample_packet(id, vaapi_device).map(|_| ())
}

fn sample_packet(id: &str, vaapi_device: Option<&Path>) -> Result<AVCodecParameters, String> {
    let name = CString::new(id).map_err(|error| error.to_string())?;
    let codec = AVCodec::find_encoder_by_name(&name)
        .ok_or_else(|| format!("Unknown encoder {id} in linked FFmpeg"))?;
    if id.ends_with("_vaapi") {
        let nodes: Vec<PathBuf> = match vaapi_device {
            Some(path) => vec![path.to_path_buf()],
            None => vaapi_nodes(),
        };
        if nodes.is_empty() {
            return Err("VAAPI render node under /dev/dri/renderD* not found".to_owned());
        }
        let mut last = String::new();
        let explicit_device = vaapi_device.is_some();
        for path in nodes {
            let device_path = path.to_str().and_then(|path| CString::new(path).ok());
            let Some(device_path) = device_path else {
                last = format!("VAAPI device path is not valid UTF-8 ({})", path.display());
                continue;
            };
            match encode_sample(
                &codec,
                id,
                ffi::AV_PIX_FMT_NV12,
                Some((
                    ffi::AV_HWDEVICE_TYPE_VAAPI,
                    ffi::AV_PIX_FMT_VAAPI,
                    Some(device_path.as_c_str()),
                )),
            ) {
                Ok(packet) => return Ok(packet),
                Err(message) if explicit_device => last = message,
                Err(message) => last = format!("{message} ({})", path.display()),
            }
        }
        if last.is_empty() {
            last = "no addressable VAAPI device".to_owned();
        }
        return Err(last);
    }
    if id.ends_with("_vulkan") {
        return encode_sample(
            &codec,
            id,
            ffi::AV_PIX_FMT_NV12,
            Some((ffi::AV_HWDEVICE_TYPE_VULKAN, ffi::AV_PIX_FMT_VULKAN, None)),
        );
    }
    if id.ends_with("_qsv") {
        return encode_sample(
            &codec,
            id,
            ffi::AV_PIX_FMT_NV12,
            Some((ffi::AV_HWDEVICE_TYPE_QSV, ffi::AV_PIX_FMT_QSV, None)),
        );
    }
    if id.starts_with("lib") {
        return encode_sample(&codec, id, ffi::AV_PIX_FMT_YUV420P, None);
    }
    encode_sample(&codec, id, ffi::AV_PIX_FMT_NV12, None).or_else(|nv12| {
        encode_sample(&codec, id, ffi::AV_PIX_FMT_YUV420P, None)
            .map_err(|planar| format!("NV12: {nv12}; YUV420P: {planar}"))
    })
}

pub(crate) fn h264_reference() -> Result<(AVCodecParameters, AVPacket, AVRational), String> {
    let extradata = &H264_REFERENCE[0..35];
    let packet_data = H264_REFERENCE;
    let mut params = AVCodecParameters::new();
    // SAFETY: `params` is a freshly allocated, exclusively owned codec parameter set.
    unsafe {
        let raw = params.as_mut_ptr();
        (*raw).codec_type = ffi::AVMEDIA_TYPE_VIDEO;
        (*raw).codec_id = ffi::AV_CODEC_ID_H264;
        (*raw).width = SIZE;
        (*raw).height = SIZE;
        (*raw).format = ffi::AV_PIX_FMT_YUV420P;
        (*raw).profile = ffi::AV_PROFILE_H264_CONSTRAINED_BASELINE as i32;
        (*raw).level = 13;
        (*raw).field_order = ffi::AV_FIELD_PROGRESSIVE;
        (*raw).chroma_location = ffi::AVCHROMA_LOC_LEFT;
        (*raw).sample_aspect_ratio = AVRational { num: 1, den: 1 };
        (*raw).framerate = AVRational { num: 30, den: 1 };
        let padded = extradata.len() + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
        let buffer = ffi::av_mallocz(padded);
        if buffer.is_null() {
            return Err("H.264 reference extradata allocation failed".to_owned());
        }
        std::ptr::copy_nonoverlapping(extradata.as_ptr(), buffer.cast::<u8>(), extradata.len());
        (*raw).extradata = buffer.cast::<u8>();
        (*raw).extradata_size = extradata.len() as i32;
    }
    let mut packet = AVPacket::new();
    // SAFETY: `packet` is exclusively owned; `av_new_packet` allocates a writable
    // buffer of exactly `packet_data.len()` bytes before the copy.
    unsafe {
        let raw = packet.as_mut_ptr();
        let result = ffi::av_new_packet(raw, packet_data.len() as i32);
        if result < 0 {
            return Err(format!(
                "H.264 reference packet allocation failed: {result}"
            ));
        }
        std::ptr::copy_nonoverlapping(packet_data.as_ptr(), (*raw).data, packet_data.len());
        (*raw).pts = 0;
        (*raw).dts = 0;
        (*raw).duration = 1;
        (*raw).flags |= ffi::AV_PKT_FLAG_KEY as i32;
    }
    Ok((params, packet, SMOKE_TIME_BASE))
}

type HwProbe<'a> = (ffi::AVHWDeviceType, ffi::AVPixelFormat, Option<&'a CStr>);

fn encode_sample(
    codec: &AVCodec,
    id: &str,
    sw_format: ffi::AVPixelFormat,
    hardware: Option<HwProbe<'_>>,
) -> Result<AVCodecParameters, String> {
    let mut encoder = AVCodecContext::new(codec);
    encoder.set_width(SIZE);
    encoder.set_height(SIZE);
    encoder.set_framerate(AVRational { num: 30, den: 1 });
    encoder.set_time_base(SMOKE_TIME_BASE);
    encoder.set_bit_rate(if id == "libsvtav1" { 0 } else { 800_000 });
    encoder.set_gop_size(30);
    encoder.set_max_b_frames(0);
    encoder.set_pix_fmt(hardware.map_or(sw_format, |(_, format, _)| format));
    // SAFETY: this is a fresh, exclusive context before avcodec_open2.
    unsafe {
        (*encoder.as_mut_ptr()).thread_count = 1;
    }
    let mut frame =
        black_frame(sw_format).map_err(|error| format!("frame preparation failed: {error}"))?;
    if let Some((device, hw_format, name)) = hardware {
        let device = AVHWDeviceContext::create(device, name, None, 0)
            .map_err(|error| format!("device creation failed: {error}"))?;
        let mut frames = device.hwframe_ctx_alloc();
        {
            let config = frames.data();
            config.format = hw_format;
            config.sw_format = sw_format;
            config.width = SIZE;
            config.height = SIZE;
            config.initial_pool_size = 8;
        }
        frames
            .init()
            .map_err(|error| format!("hardware frame pool failed: {error}"))?;
        let mut surface = AVFrame::new();
        frames
            .get_buffer(&mut surface)
            .map_err(|error| format!("hardware frame allocation failed: {error}"))?;
        surface
            .hwframe_transfer_data(&frame)
            .map_err(|error| format!("hardware frame upload failed: {error}"))?;
        surface.set_pts(0);
        encoder.set_hw_frames_ctx(frames);
        encoder.set_hw_device_ctx(device);
        frame = surface;
    }
    let options = match id {
        "libx264" => Some(AVDictionary::new(c"preset", c"ultrafast", 0)),
        "libx265" => Some(AVDictionary::new(c"preset", c"ultrafast", 0).set(
            c"x265-params",
            c"pools=none:frame-threads=1:log-level=error",
            0,
        )),
        "libsvtav1" => Some(
            AVDictionary::new(c"preset", c"8", 0)
                .set(c"crf", c"35", 0)
                .set(c"svtav1-params", c"lp=1", 0),
        ),
        _ if id.ends_with("_videotoolbox") => Some(AVDictionary::new(c"allow_sw", c"0", 0)),
        _ => None,
    };
    encoder
        .open(options)
        .map_err(|error| format!("encoder open failed: {error}"))?;
    encoder
        .send_frame(Some(&frame))
        .map_err(|error| format!("frame submission failed: {error}"))?;
    let packet = match encoder.receive_packet() {
        Ok(packet) => Ok(packet),
        Err(RsmpegError::EncoderDrainError) => {
            encoder
                .send_frame(None)
                .map_err(|error| format!("encoder flush failed: {error}"))?;
            encoder.receive_packet()
        }
        Err(error) => Err(error),
    }
    .map_err(|error| format!("no encoded probe packet: {error}"))?;
    if packet.size <= 0 {
        return Err("encoder produced an empty probe packet".to_owned());
    }
    let mut params = AVCodecParameters::new();
    params.from_context(&encoder);
    // Vulkan encoder packets reference codec-owned Vulkan session state; releasing the packet
    // after dropping the AVCodecContext triggers a use-after-free in av_packet_unref.
    drop(packet);
    Ok(params)
}

fn black_frame(format: ffi::AVPixelFormat) -> Result<AVFrame, RsmpegError> {
    let mut frame = AVFrame::new();
    frame.set_width(SIZE);
    frame.set_height(SIZE);
    frame.set_format(format);
    frame.set_pts(0);
    frame.alloc_buffer()?;
    let raw = frame.as_mut_ptr();
    // SAFETY: `frame` is freshly allocated and exclusively owned here.
    let lines = unsafe { (*raw).linesize.map(|line| line as isize) };
    // SAFETY: av_frame_get_buffer allocated the planes for this exact size and
    // pixel format; both of the arrays passed in have all 8 FFmpeg entries.
    let result = unsafe {
        ffi::av_image_fill_black(
            (*raw).data.as_ptr(),
            lines.as_ptr(),
            format,
            ffi::AVCOL_RANGE_MPEG,
            SIZE,
            SIZE,
        )
    };
    if result < 0 {
        return Err(RsmpegError::AVError(result));
    }
    Ok(frame)
}

/// Suppresses FFmpeg logs and Windows crash dialogs in the isolated worker.
///
/// # Safety
/// Must be called once at process startup, before any thread uses FFmpeg or
/// spawns worker threads; `av_log_set_level` mutates a process-global non-atomic
/// libavutil variable and `SetErrorMode` mutates process-global Windows state.
pub unsafe fn configure_internal_worker_process() {
    // SAFETY: callers invoke this before spawning threads and before FFmpeg use.
    unsafe {
        ffi::av_log_set_level(ffi::AV_LOG_QUIET);
    }
    #[cfg(windows)]
    {
        // SAFETY: process-global error-mode change requested before worker probes.
        unsafe {
            disable_windows_error_dialogs();
        }
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetErrorMode(mode: u32) -> u32;
}

#[cfg(windows)]
unsafe fn disable_windows_error_dialogs() {
    const SEM_FAILCRITICALERRORS: u32 = 0x0001;
    const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;
    const SEM_NOOPENFILEERRORBOX: u32 = 0x8000;
    // SAFETY: parameters are documented bitmasks of process error-mode flags.
    unsafe {
        let previous = SetErrorMode(0);
        SetErrorMode(
            previous | SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX,
        );
    }
}

pub(crate) fn vaapi_nodes() -> Vec<PathBuf> {
    let Ok(items) = std::fs::read_dir("/dev/dri") else {
        return Vec::new();
    };
    let mut devices: Vec<(u32, PathBuf)> = items
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let number = name.to_str()?.strip_prefix("renderD")?.parse().ok()?;
            Some((number, entry.path()))
        })
        .collect();
    devices.sort_unstable_by_key(|(index, _)| *index);
    devices.into_iter().map(|(_, path)| path).collect()
}

#[cfg(test)]
mod tests {
    use super::{h264_reference, vaapi_nodes};
    use crate::hwaccel::{HwDeviceCache, open_video_decoder};
    use rsmpeg::avcodec::AVCodec;
    use rsmpeg::ffi;

    #[test]
    fn static_h264_reference_decodes_as_software_frame() -> Result<(), Box<dyn std::error::Error>> {
        let (params, packet, time_base) = h264_reference().map_err(std::io::Error::other)?;
        assert_eq!(params.width, 256);
        assert_eq!(params.height, 256);
        // SAFETY: parameters own extradata allocated with AV_INPUT_BUFFER_PADDING_SIZE zeros.
        unsafe {
            let raw = params.as_ptr();
            let size = (*raw).extradata_size as usize;
            assert_eq!(size, 35);
            let extradata = (*raw).extradata;
            assert!(!extradata.is_null());
            for offset in size..size + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize {
                assert_eq!(*extradata.add(offset), 0, "padding byte {offset}");
            }
        }
        let codec = AVCodec::find_decoder(ffi::AV_CODEC_ID_H264)
            .ok_or_else(|| std::io::Error::other("no H.264 decoder"))?;
        let mut devices = HwDeviceCache::new();
        let mut opened = open_video_decoder(&codec, &params, time_base, false, &mut devices, &[])
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        opened
            .context
            .send_packet(Some(&packet))
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        let frame = opened
            .context
            .receive_frame()
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        assert_eq!((frame.width, frame.height), (256, 256));
        Ok(())
    }

    #[test]
    fn encoder_probes_return_typed_results() {
        for id in ["libopenh264", "libsvtav1", "h264_vulkan", "hevc_vulkan"] {
            match super::probe_encoder(id, None) {
                Ok(()) => {}
                Err(reason) => assert!(!reason.is_empty(), "{id}: empty failure reason"),
            }
        }
    }

    #[test]
    fn vaapi_discovery_is_deterministic_and_sorted_by_number() {
        let devices = vaapi_nodes();
        let mut numbers: Vec<u64> = devices
            .iter()
            .filter_map(|path| {
                path.file_name()?
                    .to_str()?
                    .strip_prefix("renderD")?
                    .parse::<u64>()
                    .ok()
            })
            .collect();
        let sorted = numbers.clone();
        numbers.sort_unstable();
        assert_eq!(numbers, sorted);
    }
}
