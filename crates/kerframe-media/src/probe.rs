//! `ffprobe` CLI probe: runs `ffprobe -v error -print_format json -show_format -show_streams`,
//! parses the JSON safely and maps it into [`ProbeResult`] (`AssetKind` + `AssetMetadata`).
//!
//! Detects codec, dimensions, rational FPS (`avg_frame_rate`, falling back to `r_frame_rate`),
//! VFR by comparing average and real frame rates, alpha pixel formats, pixel format via
//! `PixelFormat::from_str` (`yuvj420p` becomes `Yuv420p` with `ColorRange::Full`), bit depth,
//! color metadata, rotation, real `ffprobe` audio `stream_index` values and image sequences
//! (printf patterns such as `%04d` or sequence directories, with a documented fallback FPS).
//!
//! ```no_run
//! use std::path::Path;
//! use kerframe_media::probe_file;
//!
//! let probe = probe_file(Path::new("clip.mp4"))?;
//! println!("kind={:?} duration_us={}", probe.kind, probe.metadata.duration_us);
//! # Ok::<(), kerframe_media::MediaError>(())
//! ```
#![expect(
    unsafe_code,
    reason = "pixel-format descriptors are queried through FFmpeg FFI isolated in kerframe-media"
)]

use std::ffi::CString;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, AudioStreamInfo, ColorMatrix,
    ColorMetadata, ColorPrimaries, ColorRange, PixelFormat, Rational, TimeUs, TransferFunction,
    seconds_to_us,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contract::MediaError;
use crate::paths::{
    concrete_sequence_frames, is_image_path, media_file_url_string, parse_printf_pattern,
    sequence_frame_paths,
};
use crate::util::{CommandError, run_command_with_timeout, summarize_stderr};

/// Frame rate assumed for still-image sequences that do not carry timing metadata.
pub const DEFAULT_IMAGE_SEQUENCE_FPS: Rational = Rational::new(30, 1);

/// Upper bound for one `ffprobe` invocation before it is killed and reaped.
const FFPROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Result of probing one media file: asset kind plus validated metadata shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub kind: AssetKind,
    pub metadata: AssetMetadata,
}

enum KindHint {
    Image,
    Sequence { frame_count: usize },
    Auto,
}

/// Options controlling [`probe_file_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeOptions {
    /// Frame rate assumed for image sequences without timing metadata.
    pub sequence_fps: Rational,
    /// Classify a concrete numbered image file (`frame_0001.png`) as an `ImageSequence` only
    /// when at least two numbered siblings exist and their dimensions match; when `false`,
    /// concrete image files always probe as `Image`. Printf patterns and directories are always
    /// sequences regardless of this flag.
    pub auto_detect_concrete_sequence: bool,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        Self {
            sequence_fps: DEFAULT_IMAGE_SEQUENCE_FPS,
            auto_detect_concrete_sequence: true,
        }
    }
}

/// Probes a media file or image sequence with the active `ffprobe` from `PATH`.
///
/// Image sequences use [`DEFAULT_IMAGE_SEQUENCE_FPS`] (30 fps) to derive a positive duration
/// from the frame count; use [`probe_file_with_sequence_fps`] or [`probe_file_with_options`] to
/// override it.
pub fn probe_file(path: &Path) -> Result<ProbeResult, MediaError> {
    probe_file_with_options(path, ProbeOptions::default())
}

/// Probes a media file or image sequence, using `sequence_fps` for sequence timing.
pub fn probe_file_with_sequence_fps(
    path: &Path,
    sequence_fps: Rational,
) -> Result<ProbeResult, MediaError> {
    probe_file_with_options(
        path,
        ProbeOptions {
            sequence_fps,
            ..ProbeOptions::default()
        },
    )
}

/// Probes a media file or image sequence with explicit [`ProbeOptions`].
pub fn probe_file_with_options(
    path: &Path,
    options: ProbeOptions,
) -> Result<ProbeResult, MediaError> {
    let sequence_fps = options.sequence_fps;
    if !sequence_fps.is_valid() {
        return Err(MediaError::InvalidData(format!(
            "invalid image sequence fps {}/{}",
            sequence_fps.num, sequence_fps.den
        )));
    }
    let is_pattern = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| parse_printf_pattern(name).is_some());
    let invalid_pattern = !is_pattern
        && !path.is_file()
        && !path.is_dir()
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains('%'));
    if invalid_pattern {
        return Err(MediaError::Probe {
            path: path.display().to_string(),
            message: "invalid image sequence pattern".to_owned(),
        });
    }
    let concrete_frames = if options.auto_detect_concrete_sequence
        && !is_pattern
        && path.is_file()
        && is_image_path(path)
    {
        concrete_sequence_frames(path)
    } else {
        Vec::new()
    };
    if path.is_dir() || is_pattern {
        let frames = sequence_frame_paths(path);
        let Some(first_frame) = frames.first() else {
            return Err(MediaError::Probe {
                path: path.display().to_string(),
                message: "image sequence has no matching frame files".to_owned(),
            });
        };
        let hint = KindHint::Sequence {
            frame_count: frames.len(),
        };
        let json = run_ffprobe(path, first_frame)?;
        return parse_probe_json(path, &json, &hint, sequence_fps);
    }
    if options.auto_detect_concrete_sequence && concrete_frames.len() > 1 {
        let Some(first_frame) = concrete_frames.first() else {
            return Err(MediaError::Probe {
                path: path.display().to_string(),
                message: "image sequence has no matching frame files".to_owned(),
            });
        };
        let Some(next_frame) = concrete_frames.get(1) else {
            return Err(MediaError::Probe {
                path: path.display().to_string(),
                message: "image sequence has no matching frame files".to_owned(),
            });
        };
        let first_json = run_ffprobe(path, first_frame)?;
        let first_dims = visual_dimensions(&first_json);
        let second_dims = run_ffprobe(path, next_frame)
            .ok()
            .and_then(|json| visual_dimensions(&json));
        if first_dims.is_some() && first_dims == second_dims {
            let hint = KindHint::Sequence {
                frame_count: concrete_frames.len(),
            };
            return parse_probe_json(path, &first_json, &hint, sequence_fps);
        }
        let json = run_ffprobe(path, path)?;
        return parse_probe_json(path, &json, &KindHint::Image, sequence_fps);
    }
    let (probe_target, hint) = if is_image_path(path) {
        (path.to_path_buf(), KindHint::Image)
    } else {
        (path.to_path_buf(), KindHint::Auto)
    };
    let json = run_ffprobe(path, &probe_target)?;
    parse_probe_json(path, &json, &hint, sequence_fps)
}

fn visual_dimensions(json: &Value) -> Option<(u32, u32)> {
    let streams = json.get("streams")?.as_array()?;
    let (stream, _) = select_visual_stream(streams);
    let stream = stream?;
    Some((
        value_to_u32(stream.get("width"))?,
        value_to_u32(stream.get("height"))?,
    ))
}

/// Builds an online [`Asset`] from a successful [`ProbeResult`].
///
/// `relative_path` is derived by stripping the absolute `project_dir` prefix from `path` when
/// possible; `fallback_absolute_path` always stores the absolute path. The runtime status is set
/// to [`AssetStatus::Online`] because probing succeeded.
pub fn asset_from_probe(
    id: AssetId,
    path: &Path,
    project_dir: &Path,
    probe: &ProbeResult,
) -> Asset {
    let abs_path = canonical_or_absolute(path);
    let abs_dir = canonical_or_absolute(project_dir);
    let relative = match abs_path.strip_prefix(&abs_dir) {
        Ok(relative) => normalize_relative_separators(&relative.to_string_lossy()),
        Err(_) => String::new(),
    };
    let mut asset = Asset::new(
        id,
        probe.kind,
        relative,
        abs_path.to_string_lossy().into_owned(),
        probe.metadata.clone(),
    );
    asset.status = AssetStatus::Online;
    asset
}

fn canonical_or_absolute(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    normalize_lexically(&absolute)
}

fn normalize_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let pop_normal = matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                );
                if pop_normal {
                    normalized.pop();
                } else if normalized.has_root() {
                    continue;
                } else {
                    normalized.push(component.as_os_str());
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
        }
    }
    normalized
}

fn normalize_relative_separators(path: &str) -> String {
    #[cfg(windows)]
    {
        path.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        path.to_owned()
    }
}

fn run_ffprobe(path: &Path, probe_target: &Path) -> Result<Value, MediaError> {
    let mut args: Vec<std::ffi::OsString> = [
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ]
    .into_iter()
    .map(std::ffi::OsString::from)
    .collect();
    args.push(std::ffi::OsString::from("-protocol_whitelist"));
    args.push(std::ffi::OsString::from("file"));
    let target_url = media_file_url_string(probe_target)?;
    args.push(std::ffi::OsString::from(target_url));
    let output =
        run_command_with_timeout(Path::new("ffprobe"), args, FFPROBE_TIMEOUT).map_err(|err| {
            match err {
                CommandError::Spawn(io_err) => {
                    if io_err.kind() == std::io::ErrorKind::NotFound {
                        MediaError::ExecutableNotFound("ffprobe".to_owned())
                    } else {
                        MediaError::Io(io_err)
                    }
                }
                CommandError::Wait(io_err) => MediaError::Io(io_err),
                CommandError::Timeout { timeout, stderr } => {
                    let stderr_text = String::from_utf8_lossy(&stderr);
                    let detail = summarize_stderr(
                        &stderr_text,
                        &format!("ffprobe timed out after {} ms", timeout.as_millis()),
                    );
                    MediaError::Probe {
                        path: path.display().to_string(),
                        message: if detail.contains("timed out") {
                            detail
                        } else {
                            format!(
                                "ffprobe timed out after {} ms: {detail}",
                                timeout.as_millis()
                            )
                        },
                    }
                }
            }
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(MediaError::Probe {
            path: path.display().to_string(),
            message: summarize_stderr(&stderr, "ffprobe exited with a non-zero status"),
        });
    }
    serde_json::from_slice::<Value>(&output.stdout).map_err(|err| MediaError::Probe {
        path: path.display().to_string(),
        message: format!("invalid ffprobe JSON output: {err}"),
    })
}

fn parse_probe_json(
    path: &Path,
    json: &Value,
    hint: &KindHint,
    sequence_fps: Rational,
) -> Result<ProbeResult, MediaError> {
    let streams = json
        .get("streams")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let format = json.get("format");
    let (visual_stream, _attached_picture) = select_visual_stream(streams);
    let audio_streams = parse_audio_streams(streams);
    let kind = match hint {
        KindHint::Image => AssetKind::Image,
        KindHint::Sequence { .. } => AssetKind::ImageSequence,
        KindHint::Auto => {
            if visual_stream.is_some() {
                AssetKind::Video
            } else if audio_streams.is_empty() {
                return Err(MediaError::Unsupported(format!(
                    "{} has no video, image or audio streams",
                    path.display()
                )));
            } else {
                AssetKind::Audio
            }
        }
    };
    let metadata = match kind {
        AssetKind::Image => {
            let stream = require_visual_stream(path, visual_stream)?;
            let fields = parse_visual(stream);
            AssetMetadata {
                duration_us: 0,
                width: fields.width,
                height: fields.height,
                fps: None,
                has_alpha: fields.pix.has_alpha,
                video_codec: fields.video_codec,
                pixel_format: fields.pix.pixel_format,
                color: fields.color,
                is_vfr: false,
                audio_streams: Vec::new(),
                rotation_deg: fields.rotation_deg,
            }
        }
        AssetKind::ImageSequence => {
            let stream = require_visual_stream(path, visual_stream)?;
            let fields = parse_visual(stream);
            let frame_count = match hint {
                KindHint::Sequence { frame_count } => *frame_count,
                _ => 1,
            };
            let frames = i64::try_from(frame_count).unwrap_or(i64::MAX);
            AssetMetadata {
                duration_us: sequence_fps.frame_to_us_round(frames).max(1),
                width: fields.width,
                height: fields.height,
                fps: Some(sequence_fps),
                has_alpha: fields.pix.has_alpha,
                video_codec: fields.video_codec,
                pixel_format: fields.pix.pixel_format,
                color: fields.color,
                is_vfr: false,
                audio_streams: Vec::new(),
                rotation_deg: 0,
            }
        }
        AssetKind::Video => {
            let stream = require_visual_stream(path, visual_stream)?;
            let fields = parse_visual(stream);
            let mut duration_us = format_duration_us(format, Some(stream));
            if duration_us <= 0 {
                duration_us = nb_frames_duration_us(stream, fields.fps).unwrap_or(0);
            }
            AssetMetadata {
                duration_us,
                width: fields.width,
                height: fields.height,
                fps: fields.fps,
                has_alpha: fields.pix.has_alpha,
                video_codec: fields.video_codec,
                pixel_format: fields.pix.pixel_format,
                color: fields.color,
                is_vfr: fields.is_vfr,
                audio_streams,
                rotation_deg: fields.rotation_deg,
            }
        }
        AssetKind::Audio => {
            let duration_us = format_duration_us(format, None)
                .max(audio_duration_us(streams))
                .max(0);
            AssetMetadata {
                duration_us,
                width: 0,
                height: 0,
                fps: None,
                has_alpha: false,
                video_codec: None,
                pixel_format: PixelFormat::Unknown,
                color: ColorMetadata::default(),
                is_vfr: false,
                audio_streams,
                rotation_deg: 0,
            }
        }
        AssetKind::Lut => {
            return Err(MediaError::Unsupported(format!(
                "{} is a LUT asset and cannot be probed as audio/video media",
                path.display()
            )));
        }
    };
    Ok(ProbeResult { kind, metadata })
}

fn require_visual_stream<'a>(
    path: &Path,
    stream: Option<&'a Value>,
) -> Result<&'a Value, MediaError> {
    stream
        .ok_or_else(|| MediaError::Unsupported(format!("{} has no visual stream", path.display())))
}

fn select_visual_stream(streams: &[Value]) -> (Option<&Value>, Option<&Value>) {
    let mut real_video = None;
    let mut attached_picture = None;
    for stream in streams {
        if field_str(stream, "codec_type") != Some("video") {
            continue;
        }
        let is_attached = stream
            .get("disposition")
            .and_then(|disposition| value_to_u32(disposition.get("attached_pic")))
            .is_some_and(|flag| flag != 0);
        if is_attached {
            if attached_picture.is_none() {
                attached_picture = Some(stream);
            }
        } else if real_video.is_none() {
            real_video = Some(stream);
        }
    }
    (real_video, attached_picture)
}

fn parse_audio_streams(streams: &[Value]) -> Vec<AudioStreamInfo> {
    streams
        .iter()
        .filter(|stream| field_str(stream, "codec_type") == Some("audio"))
        .filter_map(|stream| {
            let stream_index = value_to_u32(stream.get("index"))?;
            let sample_rate = value_to_u32(stream.get("sample_rate"))?;
            let channels = value_to_u32(stream.get("channels"))?;
            if sample_rate == 0 || channels == 0 {
                return None;
            }
            let codec = field_str(stream, "codec_name")
                .unwrap_or("unknown")
                .to_owned();
            let language = stream
                .get("tags")
                .and_then(|tags| field_str(tags, "language"))
                .map(str::to_owned);
            Some(AudioStreamInfo {
                stream_index,
                codec,
                sample_rate,
                channels,
                language,
            })
        })
        .collect()
}

fn audio_duration_us(streams: &[Value]) -> TimeUs {
    streams
        .iter()
        .filter(|stream| field_str(stream, "codec_type") == Some("audio"))
        .filter_map(stream_duration_us)
        .max()
        .unwrap_or(0)
}

struct PixFormatInfo {
    pixel_format: PixelFormat,
    has_alpha: bool,
    bit_depth: u8,
    full_range_override: bool,
}

struct VisualFields {
    width: u32,
    height: u32,
    video_codec: Option<String>,
    pix: PixFormatInfo,
    color: ColorMetadata,
    fps: Option<Rational>,
    is_vfr: bool,
    rotation_deg: i32,
}

fn parse_visual(stream: &Value) -> VisualFields {
    let width = value_to_u32(stream.get("width")).unwrap_or(0);
    let height = value_to_u32(stream.get("height")).unwrap_or(0);
    let video_codec = field_str(stream, "codec_name").map(str::to_owned);
    let mut pix = pix_format_info(field_str(stream, "pix_fmt").unwrap_or("unknown"));
    if stream_alpha_marker(stream) {
        pix.has_alpha = true;
    }
    let mut color = parse_color(stream, &pix);
    if color.bit_depth == 0 {
        color.bit_depth = stream_bit_depth(stream).unwrap_or(0);
    }
    let avg = field_str(stream, "avg_frame_rate").and_then(Rational::parse);
    let real = field_str(stream, "r_frame_rate").and_then(Rational::parse);
    VisualFields {
        width,
        height,
        video_codec,
        fps: avg.or(real),
        is_vfr: detect_vfr(avg, real),
        color,
        rotation_deg: parse_rotation(stream),
        pix,
    }
}

fn pix_format_info(pix_fmt: &str) -> PixFormatInfo {
    let lowered = pix_fmt.trim().to_ascii_lowercase();
    let pixel_format: PixelFormat = lowered.parse().unwrap_or(PixelFormat::Unknown);
    let full_range_override = lowered.starts_with("yuvj");
    let descriptor = pixfmt_descriptor(&lowered);
    let has_alpha = descriptor.is_some_and(|(_, alpha)| alpha)
        || pixel_format.is_alpha()
        || alpha_name_fallback(&lowered);
    PixFormatInfo {
        pixel_format,
        has_alpha,
        bit_depth: descriptor.map_or(0, |(depth, _)| depth),
        full_range_override,
    }
}

fn alpha_name_fallback(pix_fmt: &str) -> bool {
    pix_fmt.starts_with("yuva")
        || pix_fmt.starts_with("gbrap")
        || pix_fmt.starts_with("ya8")
        || pix_fmt.starts_with("ya16")
        || matches!(pix_fmt, "rgba" | "bgra" | "argb" | "abgr")
}

/// Detects container-level alpha markers such as WebM/Matroska `alpha_mode=1` tags.
fn stream_alpha_marker(stream: &Value) -> bool {
    let flag_is_true = |value: &Value| match value {
        Value::Number(number) => number.as_i64().is_some_and(|number| number != 0),
        Value::Bool(flag) => *flag,
        Value::String(text) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        _ => false,
    };
    if stream.get("alpha_mode").is_some_and(flag_is_true) {
        return true;
    }
    let Some(tags) = stream.get("tags") else {
        return false;
    };
    let Some(map) = tags.as_object() else {
        return false;
    };
    map.iter().any(|(key, value)| {
        (key.eq_ignore_ascii_case("alpha_mode")
            || key.eq_ignore_ascii_case("alpha")
            || key.eq_ignore_ascii_case("has_alpha"))
            && flag_is_true(value)
    })
}

/// Queries FFmpeg's pixel-format descriptor for bit depth and the alpha flag.
fn pixfmt_descriptor(pix_fmt: &str) -> Option<(u8, bool)> {
    let c_name = CString::new(pix_fmt).ok()?;
    // SAFETY: `c_name` is a valid NUL-terminated C string for the duration of the call.
    let format = unsafe { rsmpeg::ffi::av_get_pix_fmt(c_name.as_ptr()) };
    if format == rsmpeg::ffi::AV_PIX_FMT_NONE {
        return None;
    }
    // SAFETY: `format` is a valid FFmpeg pixel format id; the descriptor getter returns either
    // null or a pointer to a static, immutable descriptor table entry.
    let descriptor = unsafe { rsmpeg::ffi::av_pix_fmt_desc_get(format) };
    if descriptor.is_null() {
        return None;
    }
    // SAFETY: `descriptor` is non-null and points to a valid FFmpeg-owned descriptor.
    let descriptor = unsafe { &*descriptor };
    let depth = descriptor
        .comp
        .first()
        .and_then(|component| u8::try_from(component.depth).ok())
        .unwrap_or(0);
    let has_alpha = descriptor.flags & u64::from(rsmpeg::ffi::AV_PIX_FMT_FLAG_ALPHA) != 0;
    Some((depth, has_alpha))
}

fn parse_color(stream: &Value, pix: &PixFormatInfo) -> ColorMetadata {
    let matrix = match field_str(stream, "color_space") {
        Some("bt709") => ColorMatrix::Bt709,
        Some("smpte170m" | "bt470bg" | "bt601") => ColorMatrix::Bt601,
        Some("bt2020nc" | "bt2020c" | "bt2020") => ColorMatrix::Bt2020,
        _ => ColorMatrix::Unknown,
    };
    let range = if pix.full_range_override {
        ColorRange::Full
    } else {
        match field_str(stream, "color_range") {
            Some("tv" | "mpeg" | "limited") => ColorRange::Limited,
            Some("pc" | "jpeg" | "full") => ColorRange::Full,
            _ => ColorRange::Unknown,
        }
    };
    let primaries = match field_str(stream, "color_primaries") {
        Some("bt709") => ColorPrimaries::Bt709,
        Some("bt470bg" | "smpte170m" | "bt601") => ColorPrimaries::Bt601,
        Some("bt2020") => ColorPrimaries::Bt2020,
        Some("smpte432" | "display-p3" | "p3") => ColorPrimaries::DisplayP3,
        _ => ColorPrimaries::Unknown,
    };
    let transfer = match field_str(stream, "color_transfer") {
        Some("bt709" | "smpte170m" | "bt470bg") => TransferFunction::Bt709,
        Some("iec61966-2-1" | "srgb") => TransferFunction::Srgb,
        Some("smpte2084") => TransferFunction::Smpte2084,
        Some("arib-std-b67") => TransferFunction::Hlg,
        _ => TransferFunction::Unknown,
    };
    ColorMetadata {
        matrix,
        range,
        primaries,
        transfer,
        bit_depth: pix.bit_depth,
    }
}

fn stream_bit_depth(stream: &Value) -> Option<u8> {
    let raw = value_to_u32(stream.get("bits_per_raw_sample"))
        .or_else(|| value_to_u32(stream.get("bits_per_sample")))?;
    u8::try_from(raw)
        .ok()
        .filter(|depth| (1..=16).contains(depth))
}

fn detect_vfr(avg: Option<Rational>, real: Option<Rational>) -> bool {
    let (Some(avg), Some(real)) = (avg, real) else {
        return false;
    };
    let avg_fps = avg.as_f64();
    let real_fps = real.as_f64();
    if avg_fps <= 0.0 || real_fps <= 0.0 {
        return false;
    }
    let difference = (avg_fps - real_fps).abs();
    difference > 0.05 && difference / real_fps > 0.01
}

fn normalize_rotation_deg(value: f64, negate: bool) -> i32 {
    let signed = if negate { -value } else { value };
    let rounded = signed.round().rem_euclid(360.0) as i32;
    rounded.rem_euclid(360)
}

fn parse_rotation(stream: &Value) -> i32 {
    if let Some(side_data) = stream.get("side_data_list").and_then(Value::as_array) {
        for entry in side_data {
            if let Some(rotation) = value_to_f64(entry.get("rotation")) {
                return normalize_rotation_deg(rotation, false);
            }
        }
    }
    let rotation = stream.get("tags").and_then(|tags| {
        tags.as_object()?
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("rotate"))
            .map(|(_, value)| value)
    });
    value_to_f64(rotation).map_or(0, |rotation| normalize_rotation_deg(rotation, true))
}

fn format_duration_us(format: Option<&Value>, stream: Option<&Value>) -> TimeUs {
    if let Some(us) = format
        .and_then(|format| value_to_f64(format.get("duration")))
        .and_then(seconds_to_us)
        && us > 0
    {
        return us;
    }
    stream.and_then(stream_duration_us).unwrap_or(0)
}

fn stream_duration_us(stream: &Value) -> Option<TimeUs> {
    if let Some(us) = value_to_f64(stream.get("duration")).and_then(seconds_to_us)
        && us > 0
    {
        return Some(us);
    }
    let duration_ts = value_to_i64(stream.get("duration_ts"))?;
    let time_base = field_str(stream, "time_base").and_then(Rational::parse)?;
    if duration_ts <= 0 || time_base.den <= 0 {
        return None;
    }
    // time_base = num/den seconds per tick, so microseconds = ticks * 1e6 * num / den.
    let ticks = i128::from(duration_ts)
        .checked_mul(i128::from(time_base.num))?
        .checked_mul(1_000_000)?;
    let us = i64::try_from(ticks / i128::from(time_base.den)).ok()?;
    (us > 0).then_some(us)
}

fn nb_frames_duration_us(stream: &Value, fps: Option<Rational>) -> Option<TimeUs> {
    let fps = fps?;
    let frames = value_to_i64(stream.get("nb_frames"))?;
    (frames > 0).then(|| fps.frame_to_us_round(frames))
}

fn field_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty() && *text != "N/A")
}

fn value_to_f64(value: Option<&Value>) -> Option<f64> {
    let parsed = match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }?;
    parsed.is_finite().then_some(parsed)
}

fn value_to_u32(value: Option<&Value>) -> Option<u32> {
    match value? {
        Value::Number(number) => number.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(text) => text.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn value_to_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{detect_vfr, parse_rotation, parse_visual, pix_format_info, stream_duration_us};
    use kerframe_core::{
        ColorMatrix, ColorPrimaries, ColorRange, PixelFormat, Rational, TransferFunction,
    };
    use serde_json::json;

    #[test]
    fn maps_yuvj420p_to_yuv420p_with_full_range() {
        let info = pix_format_info("yuvj420p");
        assert_eq!(info.pixel_format, PixelFormat::Yuv420p);
        assert!(info.full_range_override);
        assert_eq!(info.bit_depth, 8);
        assert!(!info.has_alpha);

        let rgba = pix_format_info("rgba");
        assert_eq!(rgba.pixel_format, PixelFormat::Rgba);
        assert!(rgba.has_alpha);
        assert_eq!(rgba.bit_depth, 8);

        let p010 = pix_format_info("p010le");
        assert_eq!(p010.pixel_format, PixelFormat::P010);
        assert_eq!(p010.bit_depth, 10);
    }

    #[test]
    fn detects_vfr_from_average_and_real_rates() {
        let thirty = Rational::new(30, 1);
        let twenty_five = Rational::new(25, 1);
        assert!(detect_vfr(Some(twenty_five), Some(thirty)));
        assert!(!detect_vfr(Some(thirty), Some(thirty)));
        let ntsc = Rational::new(30_000, 1001);
        assert!(!detect_vfr(Some(ntsc), Some(thirty)));
        assert!(!detect_vfr(None, Some(thirty)));
    }

    #[test]
    fn parses_and_normalizes_rotation_from_side_data_and_tags() {
        let side_data = json!({ "side_data_list": [{ "rotation": -90 }] });
        assert_eq!(parse_rotation(&side_data), 270);
        let side_data_ccw = json!({ "side_data_list": [{ "rotation": 90 }] });
        assert_eq!(parse_rotation(&side_data_ccw), 90);
        let side_data_270 = json!({ "side_data_list": [{ "rotation": -270 }] });
        assert_eq!(parse_rotation(&side_data_270), 90);
        let clockwise = json!({ "tags": { "rotate": "90" } });
        assert_eq!(parse_rotation(&clockwise), 270);
        let tags = json!({ "tags": { "rotate": "270" } });
        assert_eq!(parse_rotation(&tags), 90);
        assert_eq!(parse_rotation(&json!({})), 0);
    }

    #[test]
    fn asset_from_probe_keeps_relative_inside_project_and_absolute_outside()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{ProbeResult, asset_from_probe};
        use kerframe_core::{AssetId, AssetKind, AssetMetadata, AssetStatus};
        let base = std::env::temp_dir().join(format!(
            "kerframe-media-probe-asset-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        let project = base.join("project");
        let sub = project.join("media");
        std::fs::create_dir_all(&sub)?;
        let inside = sub.join("clip.mp4");
        let outside_dir = base.join("outside");
        std::fs::create_dir_all(&outside_dir)?;
        let outside = outside_dir.join("clip.mp4");
        std::fs::write(&inside, b"x")?;
        std::fs::write(&outside, b"x")?;
        let probe = ProbeResult {
            kind: AssetKind::Video,
            metadata: AssetMetadata::default(),
        };
        let inside_asset = asset_from_probe(AssetId::from("inside"), &inside, &project, &probe);
        assert_eq!(inside_asset.relative_path, "media/clip.mp4");
        assert_eq!(inside_asset.status, AssetStatus::Online);
        assert!(std::path::Path::new(&inside_asset.fallback_absolute_path).is_absolute());
        let outside_asset = asset_from_probe(AssetId::from("outside"), &outside, &project, &probe);
        assert_eq!(outside_asset.relative_path, "");
        assert!(std::path::Path::new(&outside_asset.fallback_absolute_path).is_absolute());
        assert!(
            std::path::Path::new(&outside_asset.fallback_absolute_path)
                .ends_with(std::path::Path::new("outside").join("clip.mp4"))
        );
        let _ = std::fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn maps_smpte170m_and_bt470bg_transfer_to_bt709() {
        for transfer in ["smpte170m", "bt470bg"] {
            let stream = json!({
                "width": 160,
                "height": 90,
                "pix_fmt": "yuv420p",
                "color_transfer": transfer,
            });
            let fields = parse_visual(&stream);
            assert_eq!(fields.color.transfer, TransferFunction::Bt709, "{transfer}");
        }
    }

    #[test]
    fn parses_yuvj_full_range_and_color_metadata() {
        let stream = json!({
            "codec_type": "video",
            "codec_name": "mjpeg",
            "width": 160,
            "height": 90,
            "pix_fmt": "yuvj420p",
            "color_range": "tv",
            "color_space": "smpte170m",
            "color_primaries": "bt470bg",
            "color_transfer": "iec61966-2-1",
            "bits_per_raw_sample": "8",
            "avg_frame_rate": "30000/1001",
            "r_frame_rate": "30000/1001"
        });
        let fields = parse_visual(&stream);
        assert_eq!((fields.width, fields.height), (160, 90));
        assert_eq!(fields.video_codec.as_deref(), Some("mjpeg"));
        assert_eq!(fields.pix.pixel_format, PixelFormat::Yuv420p);
        assert_eq!(fields.color.range, ColorRange::Full);
        assert_eq!(fields.color.matrix, ColorMatrix::Bt601);
        assert_eq!(fields.color.primaries, ColorPrimaries::Bt601);
        assert_eq!(fields.color.transfer, TransferFunction::Srgb);
        assert_eq!(fields.color.bit_depth, 8);
        assert_eq!(fields.fps, Some(Rational::new(30_000, 1001)));
        assert!(!fields.is_vfr);
    }
    #[test]
    fn stream_duration_falls_back_to_duration_ts_with_time_base() {
        let stream = serde_json::json!({
            "codec_type": "video",
            "duration_ts": 90000,
            "time_base": "1/90000"
        });
        assert_eq!(stream_duration_us(&stream), Some(1_000_000));
        let ntsc = serde_json::json!({
            "duration_ts": 30000,
            "time_base": "1001/30000"
        });
        assert_eq!(stream_duration_us(&ntsc), Some(1_001_000_000));
        let invalid = serde_json::json!({
            "duration_ts": -5,
            "time_base": "1/90000"
        });
        assert_eq!(stream_duration_us(&invalid), None);
    }

    #[test]
    fn rotation_tag_lookup_is_case_insensitive_for_matroska() {
        let mkv = serde_json::json!({
            "width": 160,
            "height": 90,
            "pix_fmt": "yuv420p",
            "tags": {"ROTATE": "90"}
        });
        assert_eq!(parse_rotation(&mkv), 270);
        let direct = serde_json::json!({
            "side_data_list": [{"rotation": -270.0}]
        });
        assert_eq!(parse_rotation(&direct), 90);
    }
}
