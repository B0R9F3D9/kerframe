//! Codec smoke probes that run only in the isolated app worker for hardware.

#![expect(
    unsafe_code,
    reason = "FFmpeg codec and video frame setup are isolated in kerframe-media"
)]

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;

use kerframe_core::export::ExportPixelFormat;
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters};
use rsmpeg::avutil::{AVDictionary, AVFrame, AVHWDeviceContext, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;

use crate::probe::encoder_options;

const SIZE: i32 = 256;
const SMOKE_TIME_BASE: AVRational = AVRational { num: 1, den: 30 };

/// Validated options discovered for one available encoder candidate.
pub(crate) struct ProbedEncoderOptions {
    pub supported_profiles: Vec<String>,
    pub supported_levels: Vec<String>,
}

pub(crate) fn probe_encoder(
    id: &str,
    codec_family: &str,
    supported_pixel_formats: &[ExportPixelFormat],
    vaapi_device: Option<&Path>,
) -> Result<ProbedEncoderOptions, String> {
    sample_packet(id, vaapi_device)?;
    let name = CString::new(id).map_err(|error| error.to_string())?;
    let codec = AVCodec::find_encoder_by_name(&name)
        .ok_or_else(|| format!("Unknown encoder {id} in linked FFmpeg"))?;
    let supported_profiles = encoder_options::profile_candidates(&codec, id, codec_family)
        .into_iter()
        .filter(|profile| {
            validate_profile(&codec, id, profile, supported_pixel_formats, vaapi_device).is_ok()
        })
        .collect();
    let supported_levels = encoder_options::level_candidates(&codec, codec_family);
    Ok(ProbedEncoderOptions {
        supported_profiles,
        supported_levels,
    })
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
    match id {
        "prores_ks" => return encode_sample(&codec, id, ffi::AV_PIX_FMT_YUVA444P10LE, None),
        "dnxhd" => return encode_sample(&codec, id, ffi::AV_PIX_FMT_YUV422P, None),
        "libvpx-vp9" => return encode_sample(&codec, id, ffi::AV_PIX_FMT_YUVA420P, None),
        _ => {}
    }
    if id.starts_with("lib") {
        return encode_sample(&codec, id, ffi::AV_PIX_FMT_YUV420P, None);
    }
    encode_sample(&codec, id, ffi::AV_PIX_FMT_NV12, None).or_else(|nv12| {
        encode_sample(&codec, id, ffi::AV_PIX_FMT_YUV420P, None)
            .map_err(|planar| format!("NV12: {nv12}; YUV420P: {planar}"))
    })
}

type HwProbe<'a> = (ffi::AVHWDeviceType, ffi::AVPixelFormat, Option<&'a CStr>);

fn open_codec(
    encoder: &mut AVCodecContext,
    options: Option<AVDictionary>,
) -> Result<Option<AVDictionary>, RsmpegError> {
    // avcodec_open2 may free or replace the dictionary even on failure.
    let mut options_ptr = options.map_or(ptr::null_mut(), |dict| dict.into_raw().as_ptr());
    // SAFETY: the context is exclusively owned and options is a valid in-out pointer.
    let result = unsafe { ffi::avcodec_open2(encoder.as_mut_ptr(), ptr::null(), &mut options_ptr) };
    // SAFETY: a non-null remainder is transferred to the caller once.
    let remaining =
        ptr::NonNull::new(options_ptr).map(|ptr| unsafe { AVDictionary::from_raw(ptr) });
    if result < 0 {
        return Err(RsmpegError::AVError(result));
    }
    Ok(remaining)
}

fn base_encoder_options(id: &str) -> Option<AVDictionary> {
    match id {
        "prores_ks" => Some(AVDictionary::new(c"profile", c"4444", 0)),
        "dnxhd" => Some(AVDictionary::new(c"profile", c"dnxhr_hq", 0)),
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
    }
}

fn export_pixel_format(format: ExportPixelFormat) -> ffi::AVPixelFormat {
    match format {
        ExportPixelFormat::Nv12 => ffi::AV_PIX_FMT_NV12,
        ExportPixelFormat::P010le => ffi::AV_PIX_FMT_P010LE,
        ExportPixelFormat::Yuv420p => ffi::AV_PIX_FMT_YUV420P,
        ExportPixelFormat::Yuv420p10le => ffi::AV_PIX_FMT_YUV420P10LE,
        ExportPixelFormat::Yuv422p10le => ffi::AV_PIX_FMT_YUV422P10LE,
    }
}

fn validation_pixel_format(
    id: &str,
    profile: &str,
    supported: &[ExportPixelFormat],
) -> Option<ffi::AVPixelFormat> {
    match id {
        "prores_ks" if profile == "4444" => return Some(ffi::AV_PIX_FMT_YUVA444P10LE),
        "prores_ks" => return Some(ffi::AV_PIX_FMT_YUV422P10LE),
        "dnxhd" => return Some(ffi::AV_PIX_FMT_YUV422P),
        _ => {}
    }
    if matches!(profile, "high422" | "main422-10") {
        return supported
            .contains(&ExportPixelFormat::Yuv422p10le)
            .then_some(ffi::AV_PIX_FMT_YUV422P10LE);
    }
    let requires_10bit = matches!(profile, "main10" | "high10" | "2");
    let format = supported
        .iter()
        .copied()
        .find(|format| format.is_10bit() == requires_10bit)?;
    Some(export_pixel_format(format))
}

fn validate_profile(
    codec: &AVCodec,
    id: &str,
    profile: &str,
    supported_pixel_formats: &[ExportPixelFormat],
    vaapi_device: Option<&Path>,
) -> Result<(), String> {
    let format = validation_pixel_format(id, profile, supported_pixel_formats)
        .ok_or_else(|| "no compatible pixel format for profile".to_owned())?;
    if id.ends_with("_vaapi") {
        let nodes: Vec<PathBuf> = match vaapi_device {
            Some(path) => vec![path.to_path_buf()],
            None => vaapi_nodes(),
        };
        let mut last = "no addressable VAAPI device".to_owned();
        for path in nodes {
            let Some(device_path) = path.to_str().and_then(|path| CString::new(path).ok()) else {
                last = format!("VAAPI device path is not valid UTF-8 ({})", path.display());
                continue;
            };
            match open_profile_context(
                codec,
                id,
                profile,
                format,
                Some((
                    ffi::AV_HWDEVICE_TYPE_VAAPI,
                    ffi::AV_PIX_FMT_VAAPI,
                    Some(device_path.as_c_str()),
                )),
            ) {
                Ok(()) => return Ok(()),
                Err(error) => last = error,
            }
        }
        return Err(last);
    }
    let hardware = if id.ends_with("_vulkan") {
        Some((ffi::AV_HWDEVICE_TYPE_VULKAN, ffi::AV_PIX_FMT_VULKAN, None))
    } else if id.ends_with("_qsv") {
        Some((ffi::AV_HWDEVICE_TYPE_QSV, ffi::AV_PIX_FMT_QSV, None))
    } else {
        None
    };
    open_profile_context(codec, id, profile, format, hardware)
}

fn open_profile_context(
    codec: &AVCodec,
    id: &str,
    profile: &str,
    sw_format: ffi::AVPixelFormat,
    hardware: Option<HwProbe<'_>>,
) -> Result<(), String> {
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
        encoder.set_hw_frames_ctx(frames);
        encoder.set_hw_device_ctx(device);
    }
    let profile = CString::new(profile).map_err(|error| error.to_string())?;
    let mut options = base_encoder_options(id);
    options = Some(match options {
        Some(dict) => dict.set(c"profile", profile.as_c_str(), 0),
        None => AVDictionary::new(c"profile", profile.as_c_str(), 0),
    });
    let remaining = open_codec(&mut encoder, options)
        .map_err(|error| format!("profile open failed: {error}"))?;
    if remaining.is_some() {
        return Err("profile option was not recognized".to_owned());
    }
    Ok(())
}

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
    let options = base_encoder_options(id);
    open_codec(&mut encoder, options).map_err(|error| format!("encoder open failed: {error}"))?;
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
    // SAFETY: `raw` is the live frame just allocated above.
    let data_ptr = unsafe { (*raw).data.as_ptr() };
    // SAFETY: av_frame_get_buffer allocated the planes for this exact size and
    // pixel format; all arrays passed in have the required 8 FFmpeg entries.
    let result = unsafe {
        ffi::av_image_fill_black(
            data_ptr,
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
    // SAFETY: SetErrorMode(0) only reads the current process error-mode bitmask.
    let previous = unsafe { SetErrorMode(0) };
    // SAFETY: the argument is a documented bitmask of process error-mode flags.
    unsafe {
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
    use super::probe_encoder;
    use super::vaapi_nodes;
    use crate::probe::encoders::encoder_capabilities;
    use crate::video::hwaccel::{HwDeviceCache, h264_reference, open_video_decoder};
    use rsmpeg::avcodec::AVCodec;
    use rsmpeg::ffi;

    #[test]
    fn static_h264_reference_decodes_as_software_frame() -> Result<(), Box<dyn std::error::Error>> {
        let (params, packet, time_base) = h264_reference().map_err(std::io::Error::other)?;
        assert_eq!(params.width, 256);
        assert_eq!(params.height, 256);
        // SAFETY: parameters own extradata allocated with AV_INPUT_BUFFER_PADDING_SIZE zeros.
        let raw = unsafe { &*params.as_ptr() };
        let size = raw.extradata_size as usize;
        assert_eq!(size, 35);
        let extradata = raw.extradata;
        assert!(!extradata.is_null());
        for offset in size..size + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize {
            // SAFETY: `offset` lies inside the allocated extradata plus padding region.
            let byte_ptr = unsafe { extradata.add(offset) };
            // SAFETY: `byte_ptr` points at the checked offset in the owned extradata buffer.
            let byte = unsafe { *byte_ptr };
            assert_eq!(byte, 0, "padding byte {offset}");
        }
        let codec = AVCodec::find_decoder(ffi::AV_CODEC_ID_H264)
            .ok_or_else(|| std::io::Error::other("no H.264 decoder"))?;
        let mut devices = HwDeviceCache::new();
        let mut opened = open_video_decoder(
            &codec,
            &params,
            time_base,
            false,
            None,
            1,
            &mut devices,
            &[],
        )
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
        for (id, codec) in [
            ("libopenh264", "h264"),
            ("libsvtav1", "av1"),
            ("h264_vulkan", "h264"),
            ("hevc_vulkan", "hevc"),
        ] {
            let Some(caps) = encoder_capabilities(id) else {
                panic!("{id}: missing catalog capabilities");
            };
            match probe_encoder(id, codec, &caps.supported_pixel_formats, None) {
                Ok(probed) => {
                    assert!(!probed.supported_profiles.is_empty(), "{id}: profiles");
                }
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
