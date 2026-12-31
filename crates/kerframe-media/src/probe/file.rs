//! Native FFmpeg import metadata via rsmpeg; never launches ffprobe.
//! Carries stream indices, timing, pixel/color metadata and image-sequence hints.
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
    reason = "stream metadata and pixel-format descriptors use FFmpeg FFI in kerframe-media"
)]

use std::ffi::{CStr, CString, OsStr};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, AudioStreamInfo, ColorMatrix,
    ColorMetadata, ColorPrimaries, ColorRange, PixelFormat, Rational, TimeUs, TransferFunction,
    seconds_to_us,
};
use rsmpeg::avcodec::AVCodecParameters;
use rsmpeg::avformat::AVStreamRef;
use rsmpeg::ffi;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::contract::{DEFAULT_IMAGE_SEQUENCE_FPS, MediaError};
use crate::paths::{
    concrete_sequence_frames, is_image_path, open_media_input, parse_printf_pattern,
    sequence_frame_paths,
};
use crate::util::{
    CommandError, child_failure, parse_isolated_json, run_command_with_timeout, summarize_stderr,
};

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

/// Probes a media file or image sequence through the FFmpeg libraries.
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
        let json = read_stream_metadata(path, first_frame)?;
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
        let first_json = read_stream_metadata(path, first_frame)?;
        let first_dims = visual_dimensions(&first_json);
        let second_dims = read_stream_metadata(path, next_frame)
            .ok()
            .and_then(|json| visual_dimensions(&json));
        if first_dims.is_some() && first_dims == second_dims {
            let hint = KindHint::Sequence {
                frame_count: concrete_frames.len(),
            };
            return parse_probe_json(path, &first_json, &hint, sequence_fps);
        }
        let json = read_stream_metadata(path, path)?;
        return parse_probe_json(path, &json, &KindHint::Image, sequence_fps);
    }
    let (probe_target, hint) = if is_image_path(path) {
        (path.to_path_buf(), KindHint::Image)
    } else {
        (path.to_path_buf(), KindHint::Auto)
    };
    let json = read_stream_metadata(path, &probe_target)?;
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
    let meta = &probe.metadata;
    tracing::info!(
        codec = meta.video_codec.as_deref(),
        width = meta.width,
        height = meta.height,
        fps = meta.fps.map(|fps|format!("{}/{}",fps.num,fps.den)),
        is_vfr = meta.is_vfr,
        pix_fmt = ?meta.pixel_format,
        audio_streams = meta.audio_streams.len(),
        "asset_imported"
    );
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
                } else if !normalized.has_root() {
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

/// Isolates import in the app's own bounded worker. Use this at the app
/// boundary for user-selected media; the worker's entry point calls probe_file.
pub fn probe_file_isolated(
    executable: &Path,
    path: &Path,
    timeout: Duration,
) -> Result<ProbeResult, MediaError> {
    let absolute = std::path::absolute(path)?;
    let output = run_command_with_timeout(
        executable,
        [OsStr::new("--internal-probe-asset"), absolute.as_os_str()],
        timeout,
    );
    let output = match output {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            let failure = child_failure(out.status);
            let stderr = summarize_stderr(&String::from_utf8_lossy(&out.stderr), "");
            let message = if stderr.is_empty() {
                failure
            } else {
                format!("{failure}: {stderr}")
            };
            return Err(probe_error(path, message));
        }
        Err(CommandError::Spawn(error) | CommandError::Wait(error)) => {
            return Err(MediaError::Io(error));
        }
        Err(CommandError::Timeout { timeout, stderr }) => {
            return Err(probe_error(
                path,
                format!(
                    "import worker timed out after {} ms: {}",
                    timeout.as_millis(),
                    summarize_stderr(&String::from_utf8_lossy(&stderr), "no additional detail")
                ),
            ));
        }
        Err(CommandError::Cancelled) => {
            return Err(probe_error(path, "import worker cancelled"));
        }
    };
    parse_isolated_json(&output.stdout).map_err(|error| probe_error(path, error))
}

fn probe_error(path: &Path, message: impl Into<String>) -> MediaError {
    MediaError::Probe {
        path: path.display().to_string(),
        message: message.into(),
    }
}

fn read_stream_metadata(path: &Path, target: &Path) -> Result<Value, MediaError> {
    if !target.is_file() {
        return Err(probe_error(path, "media source is not a regular file"));
    }
    let format = open_media_input(target).map_err(|error| probe_error(path, error.to_string()))?;

    let source_streams = format.streams();
    let mut streams = source_streams
        .iter()
        .filter_map(native_stream)
        .collect::<Vec<_>>();
    if crate::index::likely_mp4(target)
        && let Some(stream) = crate::index::select_video_stream(source_streams)
        && let Ok(track) = u32::try_from(stream.id)
        && let Ok(Some(is_vfr)) = crate::index::mp4_index::vfr_preview(target, track)
        && let Some(metadata) = streams
            .iter_mut()
            .find(|metadata| value_to_i64(metadata.get("index")) == Some(i64::from(stream.index)))
    {
        metadata["pts_is_vfr"] = json!(is_vfr);
    }
    // Preserve container duration on its native microsecond lattice; unknown duration is null.
    let duration_us =
        (format.duration > 0 && format.duration != ffi::AV_NOPTS_VALUE).then_some(format.duration);
    Ok(json!({ "format": { "duration_us": duration_us }, "streams": streams }))
}

fn stream_tags(stream: &AVStreamRef<'_>) -> serde_json::Map<String, Value> {
    let mut tags = serde_json::Map::new();
    if let Some(dict) = stream.metadata() {
        for key in [c"language", c"rotate", c"alpha_mode"] {
            if let Some(value) = dict.get(key, None, 0) {
                tags.insert(
                    key.to_string_lossy().into_owned(),
                    json!(value.value().to_string_lossy()),
                );
            }
        }
    }
    tags
}

fn native_stream(stream: &AVStreamRef<'_>) -> Option<Value> {
    let params = stream.codecpar();
    let kind = match params.codec_type {
        ffi::AVMEDIA_TYPE_VIDEO => "video",
        ffi::AVMEDIA_TYPE_AUDIO => "audio",
        _ => return None,
    };
    let is_video = params.codec_type == ffi::AVMEDIA_TYPE_VIDEO;
    let tags = stream_tags(stream);
    // SAFETY: `avcodec_get_name` is a pure static-name lookup for any codec id.
    let codec = unsafe { ffi::avcodec_get_name(params.codec_id) };
    let pixel = if is_video {
        // SAFETY: `av_get_pix_fmt_name` is a pure static-name lookup for any pixel format.
        unsafe { ffi::av_get_pix_fmt_name(params.format) }
    } else {
        std::ptr::null()
    };
    let matrix = if is_video {
        // SAFETY: `av_color_space_name` is a pure static-name lookup for any enum value.
        unsafe { ffi::av_color_space_name(params.color_space) }
    } else {
        std::ptr::null()
    };
    let primaries = if is_video {
        // SAFETY: `av_color_primaries_name` is a pure static-name lookup for any enum value.
        unsafe { ffi::av_color_primaries_name(params.color_primaries) }
    } else {
        std::ptr::null()
    };
    let transfer = if is_video {
        // SAFETY: `av_color_transfer_name` is a pure static-name lookup for any enum value.
        unsafe { ffi::av_color_transfer_name(params.color_trc) }
    } else {
        std::ptr::null()
    };
    let range = if is_video {
        // SAFETY: `av_color_range_name` is a pure static-name lookup for any enum value.
        unsafe { ffi::av_color_range_name(params.color_range) }
    } else {
        std::ptr::null()
    };
    let [codec, pixel, matrix, primaries, transfer, range] =
        [codec, pixel, matrix, primaries, transfer, range].map(ffmpeg_name);
    let bits_per_sample = if is_video {
        None
    } else {
        let coded = u32::try_from(params.bits_per_coded_sample)
            .ok()
            .filter(|&bits| bits > 0 && bits <= 64);
        // SAFETY: `av_get_bits_per_sample` is a pure lookup by codec id.
        let decoded = unsafe { ffi::av_get_bits_per_sample(params.codec_id) };
        coded.or_else(|| {
            u32::try_from(decoded)
                .ok()
                .filter(|&bits| bits > 0 && bits <= 64)
        })
    };
    let attached =
        (i64::from(stream.disposition) & i64::from(ffi::AV_DISPOSITION_ATTACHED_PIC)) != 0;
    let rate = |rate: ffi::AVRational| format!("{}/{}", rate.num, rate.den);
    let valid_sar = |rate: ffi::AVRational| rate.num > 0 && rate.den > 0;
    let stream_sar = stream.sample_aspect_ratio;
    let codec_sar = params.sample_aspect_ratio;
    let sar = if valid_sar(stream_sar) {
        stream_sar
    } else if valid_sar(codec_sar) {
        codec_sar
    } else {
        ffi::AVRational { num: 1, den: 1 }
    };
    let side = native_display_rotation(&params).map(|rotation| json!([{ "rotation": rotation }]));
    let duration_ts = valid_stream_duration_ts(stream.duration);
    let nb_frames = (stream.nb_frames > 0).then_some(stream.nb_frames);
    Some(json!({
        "index": stream.index,
        "codec_type": kind,
        "codec_name": codec,
        "width": params.width,
        "height": params.height,
        "sample_rate": params.sample_rate,
        "channels": params.ch_layout.nb_channels,
        "pix_fmt": pixel,
        "chroma_location": crate::video::frame_convert::chroma_location(params.chroma_location),
        "color_space": matrix,
        "color_primaries": primaries,
        "color_transfer": transfer,
        "color_range": range,
        "bits_per_raw_sample": params.bits_per_raw_sample,
        "bits_per_sample": bits_per_sample,
        "avg_frame_rate": rate(stream.avg_frame_rate),
        "r_frame_rate": rate(stream.r_frame_rate),
        "sample_aspect_ratio": rate(sar),
        "time_base": rate(stream.time_base),
        "duration_ts": duration_ts,
        "nb_frames": nb_frames,
        "disposition": {"attached_pic": u32::from(attached)},
        "side_data_list": side,
        "tags": tags,
    }))
}

fn valid_stream_duration_ts(duration: i64) -> Option<i64> {
    (duration > 0 && duration != ffi::AV_NOPTS_VALUE).then_some(duration)
}

// Called only with FFmpeg's static enum-name pointers above.
fn ffmpeg_name(raw: *const std::ffi::c_char) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: a non-null name from one of the documented FFmpeg lookups
    // points to a static NUL-terminated string.
    Some(
        unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn native_display_rotation(params: &AVCodecParameters) -> Option<i64> {
    if params.coded_side_data.is_null() || params.nb_coded_side_data <= 0 {
        return None;
    }
    // SAFETY: params remains borrowed and owns nb_coded_side_data entries.
    let side_ptr = unsafe {
        ffi::av_packet_side_data_get(
            params.coded_side_data,
            params.nb_coded_side_data,
            ffi::AV_PKT_DATA_DISPLAYMATRIX,
        )
    };
    // SAFETY: `av_packet_side_data_get` returns either null or a live entry owned by `params`.
    let side = unsafe { side_ptr.as_ref() }?;
    if side.data.is_null() || side.size < size_of::<[i32; 9]>() {
        return None;
    }
    // SAFETY: the display-matrix entry contains at least 36 initialized bytes.
    // Read without assuming alignment of the byte storage and give FFmpeg an aligned copy.
    let matrix = unsafe { side.data.cast::<[i32; 9]>().read_unaligned() };
    display_rotation_deg(&matrix)
}

fn display_rotation_deg(matrix: &[i32; 9]) -> Option<i64> {
    // SAFETY: av_display_rotation_get reads exactly nine i32 values.
    let angle = unsafe { ffi::av_display_rotation_get(matrix.as_ptr()) };
    angle.is_finite().then(|| angle.round() as i64)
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
    if let Some(video) = visual_stream {
        let width = value_to_i64(video.get("width")).unwrap_or(0);
        let height = value_to_i64(video.get("height")).unwrap_or(0);
        if width > 0 && height > 0 && !crate::util::within_frame_budget(width, height) {
            return Err(probe_error(
                path,
                "visual stream exceeds the 16384 × 16384 frame budget",
            ));
        }
    }
    let metadata = match kind {
        AssetKind::Image => image_metadata(path, visual_stream)?,
        AssetKind::ImageSequence => sequence_metadata(path, visual_stream, hint, sequence_fps)?,
        AssetKind::Video => video_metadata(path, visual_stream, format, audio_streams)?,
        AssetKind::Audio => audio_metadata(format, streams, audio_streams),
        AssetKind::Lut => {
            return Err(MediaError::Unsupported(format!(
                "{} is a LUT asset and cannot be probed as audio/video media",
                path.display()
            )));
        }
    };
    if metadata.is_vfr {
        tracing::info!(path = %path.display(), "variable frame cadence; exact source timestamps will be used");
    }
    Ok(ProbeResult { kind, metadata })
}

fn image_metadata(path: &Path, visual_stream: Option<&Value>) -> Result<AssetMetadata, MediaError> {
    let stream = require_visual_stream(path, visual_stream)?;
    let fields = parse_visual(stream);
    Ok(AssetMetadata {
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
        sar: fields.sar,
    })
}

fn sequence_metadata(
    path: &Path,
    visual_stream: Option<&Value>,
    hint: &KindHint,
    sequence_fps: Rational,
) -> Result<AssetMetadata, MediaError> {
    let stream = require_visual_stream(path, visual_stream)?;
    let fields = parse_visual(stream);
    let frame_count = match hint {
        KindHint::Sequence { frame_count } => *frame_count,
        _ => 1,
    };
    let frames = i64::try_from(frame_count).unwrap_or(i64::MAX);
    Ok(AssetMetadata {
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
        sar: fields.sar,
    })
}

fn video_metadata(
    path: &Path,
    visual_stream: Option<&Value>,
    format: Option<&Value>,
    audio_streams: Vec<AudioStreamInfo>,
) -> Result<AssetMetadata, MediaError> {
    let stream = require_visual_stream(path, visual_stream)?;
    let fields = parse_visual(stream);
    let mut duration_us = format_duration_us(format, Some(stream));
    if duration_us <= 0 {
        duration_us = nb_frames_duration_us(stream, fields.fps).unwrap_or(0);
    }
    Ok(AssetMetadata {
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
        sar: fields.sar,
    })
}

fn audio_metadata(
    format: Option<&Value>,
    streams: &[Value],
    audio_streams: Vec<AudioStreamInfo>,
) -> AssetMetadata {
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
        sar: Rational::new(1, 1),
    }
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
    sar: Rational,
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
        is_vfr: detect_vfr(avg, real)
            || stream
                .get("pts_is_vfr")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        color,
        rotation_deg: parse_rotation(stream),
        sar: field_str(stream, "sample_aspect_ratio")
            .and_then(Rational::parse)
            .filter(|sar| sar.num > 0 && sar.den > 0)
            .unwrap_or_else(|| Rational::new(1, 1)),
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
    let format = unsafe { ffi::av_get_pix_fmt(c_name.as_ptr()) };
    if format == ffi::AV_PIX_FMT_NONE {
        return None;
    }
    // SAFETY: `format` is a valid FFmpeg pixel format id; the descriptor getter returns either
    // null or a pointer to a static, immutable descriptor table entry.
    let descriptor = unsafe { ffi::av_pix_fmt_desc_get(format) };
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
    let has_alpha = descriptor.flags & u64::from(ffi::AV_PIX_FMT_FLAG_ALPHA) != 0;
    Some((depth, has_alpha))
}

fn parse_color(stream: &Value, pix: &PixFormatInfo) -> ColorMetadata {
    let matrix = match field_str(stream, "color_space") {
        Some("bt709") => ColorMatrix::Bt709,
        Some("smpte170m" | "bt470bg" | "bt601") => ColorMatrix::Bt601,
        Some("bt2020nc" | "bt2020") => ColorMatrix::Bt2020Ncl,
        Some("bt2020c") => ColorMatrix::Bt2020Cl,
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
        chroma_location: stream
            .get("chroma_location")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        matrix,
        range,
        primaries,
        transfer,
        bit_depth: pix.bit_depth,
    }
}

fn stream_bit_depth(stream: &Value) -> Option<u8> {
    let valid = |field| {
        value_to_u32(stream.get(field))
            .filter(|depth| (1..=16).contains(depth))
            .and_then(|depth| u8::try_from(depth).ok())
    };
    valid("bits_per_raw_sample").or_else(|| valid("bits_per_sample"))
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
    if let Some(us) = format.and_then(|format| value_to_i64(format.get("duration_us")))
        && us > 0
    {
        return us;
    }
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

const SUMMARY_CACHE_VERSION: u32 = 2;
const SUMMARY_CACHE_MAX_FILES: usize = 2048;
const SUMMARY_CACHE_MAX_BYTES: u64 = 32 * 1024 * 1024;
const SUMMARY_CACHE_PRUNE_INTERVAL: u64 = 64;

#[derive(Serialize, Deserialize)]
struct SummaryCacheEntry {
    version: u32,
    result: Result<ProbeResult, String>,
}

struct InFlightSummary {
    outcome: std::sync::Mutex<InFlightOutcome>,
    ready: std::sync::Condvar,
}

#[derive(Default)]
struct InFlightOutcome {
    result: Option<Result<ProbeResult, String>>,
    abandoned: bool,
}

struct InFlightGuard {
    path: PathBuf,
    shared: std::sync::Arc<InFlightSummary>,
    disarmed: bool,
}

impl InFlightGuard {
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        {
            let mut outcome = self
                .shared
                .outcome
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if outcome.result.is_none() && !outcome.abandoned {
                outcome.result = Some(Err("probe worker interrupted".to_owned()));
            }
        }
        remove_in_flight(&self.path, &self.shared);
        self.shared.ready.notify_all();
    }
}

fn remove_in_flight(path: &Path, shared: &std::sync::Arc<InFlightSummary>) {
    let mut map = in_flight_summaries()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map
        .get(path)
        .is_some_and(|current| std::sync::Arc::ptr_eq(current, shared))
    {
        map.remove(path);
    }
}

fn summary_cache_root() -> Option<&'static Path> {
    static ROOT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        use kerframe_core::{APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER};
        directories::ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_APPLICATION)
            .map(|dirs| dirs.cache_dir().join("explorer_meta"))
    })
    .as_deref()
}

fn in_flight_summaries()
-> &'static std::sync::Mutex<std::collections::BTreeMap<PathBuf, std::sync::Arc<InFlightSummary>>> {
    static IN_FLIGHT: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<PathBuf, std::sync::Arc<InFlightSummary>>>,
    > = std::sync::OnceLock::new();
    IN_FLIGHT.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

fn summary_cancelled() -> MediaError {
    MediaError::Other("probe cancelled".to_owned())
}

/// Reads a single file's preview metadata without scanning for numbered siblings.
pub fn probe_summary_by_path(path: &Path) -> Result<ProbeResult, MediaError> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    probe_summary_by_path_cancellable(path, &cancel)
}

/// Cancellable variant used by background Explorer workers. Cache reads/writes are atomic,
/// sharded, schema-versioned, bounded by an LRU quota, and concurrent requests for the same
/// path share one in-flight probe.
fn wait_for_in_flight_summary(
    shared: &std::sync::Arc<InFlightSummary>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<Result<ProbeResult, MediaError>> {
    let mut guard = shared
        .outcome
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        if let Some(outcome) = guard.result.as_ref() {
            return Some(outcome.clone().map_err(MediaError::Other));
        }
        if guard.abandoned {
            return None;
        }
        if cancel.load(Ordering::Relaxed) {
            return Some(Err(summary_cancelled()));
        }
        let (next, _) = shared
            .ready
            .wait_timeout(guard, Duration::from_millis(25))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next;
    }
}

pub fn probe_summary_by_path_cancellable(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<ProbeResult, MediaError> {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(summary_cancelled());
        }
        let cache = summary_cache_path(path);
        if let Some(file) = &cache
            && let Ok(bytes) = std::fs::read(file)
            && let Ok(entry) = serde_json::from_slice::<SummaryCacheEntry>(&bytes)
            && entry.version == SUMMARY_CACHE_VERSION
        {
            return entry.result.map_err(MediaError::Other);
        }
        let shared = {
            let mut map = in_flight_summaries()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = map.get(path) {
                Err(std::sync::Arc::clone(existing))
            } else {
                let entry = std::sync::Arc::new(InFlightSummary {
                    outcome: std::sync::Mutex::new(InFlightOutcome::default()),
                    ready: std::sync::Condvar::new(),
                });
                map.insert(path.to_path_buf(), std::sync::Arc::clone(&entry));
                Ok(entry)
            }
        };
        let shared = match shared {
            Ok(shared) => shared,
            Err(shared) => {
                if let Some(result) = wait_for_in_flight_summary(&shared, cancel) {
                    return result;
                }
                continue;
            }
        };
        let mut flight = InFlightGuard {
            path: path.to_path_buf(),
            shared: std::sync::Arc::clone(&shared),
            disarmed: false,
        };
        if cancel.load(Ordering::Relaxed) {
            {
                let mut outcome = flight
                    .shared
                    .outcome
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                outcome.abandoned = true;
            }
            remove_in_flight(path, &flight.shared);
            flight.disarm();
            flight.shared.ready.notify_all();
            return Err(summary_cancelled());
        }
        let outcome = probe_file_with_options(
            path,
            ProbeOptions {
                auto_detect_concrete_sequence: false,
                ..ProbeOptions::default()
            },
        )
        .map_err(|error| error.to_string());
        if outcome.is_ok()
            && let Some(file) = &cache
            && let Ok(bytes) = serde_json::to_vec(&SummaryCacheEntry {
                version: SUMMARY_CACHE_VERSION,
                result: outcome.clone(),
            })
        {
            write_summary_cache_atomic(file, &bytes);
        }
        {
            let mut shared_outcome = shared
                .outcome
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared_outcome.result = Some(outcome.clone());
        }
        remove_in_flight(path, &shared);
        flight.disarm();
        shared.ready.notify_all();
        if cancel.load(Ordering::Relaxed) {
            return Err(summary_cancelled());
        }
        return outcome.map_err(MediaError::Other);
    }
}

fn write_summary_cache_atomic(file: &Path, bytes: &[u8]) {
    static WRITES: AtomicU64 = AtomicU64::new(0);

    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);
    let Some(parent) = file.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let temp = parent.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let write_ok = std::fs::File::create(&temp)
        .and_then(|mut handle| handle.write_all(bytes))
        .is_ok();
    if !write_ok {
        let _ = std::fs::remove_file(&temp);
        return;
    }
    if std::fs::rename(&temp, file).is_err() {
        // Windows cannot rename over an existing destination; retry after removing the old file.
        let _ = std::fs::remove_file(file);
        if std::fs::rename(&temp, file).is_err() {
            let _ = std::fs::remove_file(&temp);
            return;
        }
    }
    if WRITES
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(SUMMARY_CACHE_PRUNE_INTERVAL)
    {
        spawn_prune_summary_cache();
    }
}

fn spawn_prune_summary_cache() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("kerframe-probe-prune".to_owned())
        .spawn(|| {
            prune_summary_cache();
            RUNNING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

fn prune_summary_cache() {
    use std::time::{Duration, SystemTime};
    let Some(root) = summary_cache_root() else {
        return;
    };
    let tmp_cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total_bytes = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".tmp-"))
            {
                if modified < tmp_cutoff {
                    let _ = std::fs::remove_file(&path);
                }
                continue;
            }
            total_bytes = total_bytes.saturating_add(meta.len());
            files.push((modified, meta.len(), path));
        }
    }
    if files.len() <= SUMMARY_CACHE_MAX_FILES && total_bytes <= SUMMARY_CACHE_MAX_BYTES {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let target_files = SUMMARY_CACHE_MAX_FILES.saturating_mul(4) / 5;
    let target_bytes = SUMMARY_CACHE_MAX_BYTES.saturating_mul(4) / 5;
    let mut remaining = files.len();
    for (_, len, path) in files {
        if remaining <= target_files && total_bytes <= target_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            remaining = remaining.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

fn summary_cache_path(path: &Path) -> Option<PathBuf> {
    let root = summary_cache_root()?;
    let metadata = path.metadata().ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let mut hash = blake3::Hasher::new();
    hash.update(&SUMMARY_CACHE_VERSION.to_le_bytes());
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(&metadata.len().to_le_bytes());
    hash.update(&modified.as_nanos().to_le_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(&metadata.dev().to_le_bytes());
        hash.update(&metadata.ino().to_le_bytes());
    }
    let hex = hash.finalize().to_hex();
    let text = hex.as_str();
    if text.len() < 4 {
        return Some(root.join(text));
    }
    Some(root.join(&text[..2]).join(&text[2..4]).join(text))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::probe_file_isolated;
    use super::{
        KindHint, detect_vfr, display_rotation_deg, parse_probe_json, parse_rotation, parse_visual,
        pix_format_info, read_stream_metadata, stream_bit_depth, stream_duration_us,
        valid_stream_duration_ts,
    };
    use crate::contract::MediaError;
    use kerframe_core::{
        ColorMatrix, ColorPrimaries, ColorRange, PixelFormat, Rational, TransferFunction,
    };
    use rsmpeg::ffi;
    use serde_json::json;

    fn write_pcm16_wav(path: &std::path::Path) -> Result<(), std::io::Error> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&68u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&8_000u32.to_le_bytes());
        bytes.extend_from_slice(&16_000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&32u32.to_le_bytes());
        bytes.extend_from_slice(&[0; 32]);
        std::fs::write(path, bytes)
    }

    #[test]
    fn native_audio_stream_does_not_query_pixel_formats_or_sample_format_as_pixfmt()
    -> Result<(), Box<dyn std::error::Error>> {
        let work = tempfile::tempdir()?;
        let wav = work.path().join("pcm.wav");
        write_pcm16_wav(&wav)?;
        let json = read_stream_metadata(&wav, &wav).map_err(|error| error.to_string())?;
        let stream = &json["streams"][0];
        assert_eq!(stream["codec_type"], "audio");
        assert!(
            stream
                .get("pix_fmt")
                .is_some_and(serde_json::Value::is_null)
        );
        assert!(
            stream
                .get("color_space")
                .is_some_and(serde_json::Value::is_null)
        );
        assert!(
            stream
                .get("bits_per_sample")
                .and_then(serde_json::Value::as_u64)
                .is_some_and(|bits| bits > 0 && bits <= 64)
        );
        Ok(())
    }

    #[test]
    fn bit_depth_ignores_container_bits_per_sample_for_video() {
        assert_eq!(
            stream_bit_depth(&json!({"bits_per_raw_sample": "0", "bits_per_sample": 24})),
            None
        );
        assert_eq!(
            stream_bit_depth(&json!({"bits_per_raw_sample": 10, "bits_per_sample": 24})),
            Some(10)
        );
        assert_eq!(
            stream_bit_depth(&json!({"bits_per_raw_sample": 0, "bits_per_sample": 8})),
            Some(8)
        );
    }

    #[test]
    fn unknown_duration_and_frame_count_do_not_overflow() {
        let stream = json!({
            "index": 0,
            "codec_type": "video",
            "codec_name": "h264",
            "width": 16,
            "height": 16,
            "pix_fmt": "yuv420p",
            "avg_frame_rate": "30/1",
            "r_frame_rate": "30/1",
            "time_base": "1/90000",
            "duration_ts": i64::MIN,
            "nb_frames": 0
        });
        assert_eq!(stream_duration_us(&stream), None);
        assert_eq!(valid_stream_duration_ts(i64::MIN), None);
        assert_eq!(valid_stream_duration_ts(ffi::AV_NOPTS_VALUE), None);
        assert_eq!(valid_stream_duration_ts(-5), None);
        assert_eq!(valid_stream_duration_ts(42), Some(42));
        let json = json!({"format": {"duration_us": null}, "streams": [stream]});
        let probe = parse_probe_json(
            std::path::Path::new("clip.mp4"),
            &json,
            &KindHint::Auto,
            Rational::new(30, 1),
        )
        .expect("unknown duration must fall back to zero");
        assert_eq!(probe.metadata.duration_us, 0);
    }

    #[test]
    fn probe_rejects_oversized_visual_dimensions_before_decoding() {
        let json = json!({
            "format": {},
            "streams": [{
                "index": 0,
                "codec_type": "video",
                "width": 20_000,
                "height": 1_000,
                "pix_fmt": "yuv420p"
            }]
        });
        let result = parse_probe_json(
            std::path::Path::new("wide.mp4"),
            &json,
            &KindHint::Auto,
            Rational::new(30, 1),
        );
        assert!(matches!(result, Err(MediaError::Probe { .. })));
    }

    #[test]
    fn display_matrix_rotation_rounds_to_integer_degrees() {
        let mut matrix = [0i32; 9];
        // SAFETY: `av_display_rotation_set` writes nine initialized i32 values.
        unsafe {
            ffi::av_display_rotation_set(matrix.as_mut_ptr(), 90.0);
        }
        let rotation = display_rotation_deg(&matrix).expect("finite rotation");
        assert_eq!(rotation, -90);
    }

    #[cfg(unix)]
    #[test]
    fn isolated_probe_reports_worker_crash_and_timeout() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let work = tempfile::tempdir()?;
        let crash = work.path().join("crash-worker");
        std::fs::write(&crash, "#!/bin/sh\nkill -SEGV $$\n")?;
        std::fs::set_permissions(&crash, std::fs::Permissions::from_mode(0o700))?;
        let error = probe_file_isolated(
            &crash,
            std::path::Path::new("clip.mp4"),
            std::time::Duration::from_secs(2),
        )
        .expect_err("crashing worker must fail");
        assert!(error.to_string().contains("signal"), "{error}");

        let slow = work.path().join("slow-worker");
        std::fs::write(&slow, "#!/bin/sh\nexec sleep 5\n")?;
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o700))?;
        let error = probe_file_isolated(
            &slow,
            std::path::Path::new("clip.mp4"),
            std::time::Duration::from_millis(100),
        )
        .expect_err("slow worker must time out");
        assert!(error.to_string().contains("timed out"), "{error}");
        Ok(())
    }

    #[test]
    fn summary_cache_atomic_writes_survive_concurrent_writers()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{SUMMARY_CACHE_VERSION, SummaryCacheEntry, write_summary_cache_atomic};
        let work = tempfile::tempdir()?;
        let file = work.path().join("ab").join("cd").join("entry");
        let payloads: Vec<Vec<u8>> = (0..8)
            .map(|index| {
                serde_json::to_vec(&SummaryCacheEntry {
                    version: SUMMARY_CACHE_VERSION,
                    result: Err(format!("error-{index}")),
                })
                .map_err(|error| error.to_string())
            })
            .collect::<Result<_, _>>()?;
        let mut handles = Vec::new();
        for payload in payloads {
            let file = file.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..16 {
                    write_summary_cache_atomic(&file, &payload);
                }
            }));
        }
        for handle in handles {
            handle.join().map_err(|_| "writer panicked")?;
        }
        let bytes = std::fs::read(&file)?;
        let entry: SummaryCacheEntry = serde_json::from_slice(&bytes)?;
        assert_eq!(entry.version, SUMMARY_CACHE_VERSION);
        assert!(entry.result.is_err());
        let leftovers = std::fs::read_dir(file.parent().ok_or("no parent")?)
            .map_err(|error| error.to_string())?
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(".tmp-"))
            });
        assert!(!leftovers);
        Ok(())
    }

    #[test]
    fn in_flight_guard_releases_waiters_on_panic() -> Result<(), Box<dyn std::error::Error>> {
        use super::{InFlightGuard, InFlightOutcome, InFlightSummary, in_flight_summaries};
        use std::sync::{Arc, Mutex};
        let path =
            std::env::temp_dir().join(format!("kerframe-probe-panic-{}", std::process::id()));
        let shared = Arc::new(InFlightSummary {
            outcome: Mutex::new(InFlightOutcome::default()),
            ready: std::sync::Condvar::new(),
        });
        in_flight_summaries()
            .lock()
            .map_err(|_| "in-flight mutex poisoned")?
            .insert(path.clone(), Arc::clone(&shared));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = InFlightGuard {
                path: path.clone(),
                shared: Arc::clone(&shared),
                disarmed: false,
            };
            panic!("simulated probe worker panic");
        }));
        assert!(result.is_err());
        assert!(
            !in_flight_summaries()
                .lock()
                .map_err(|_| "in-flight mutex poisoned")?
                .contains_key(&path)
        );
        let outcome = shared
            .outcome
            .lock()
            .map_err(|_| "outcome mutex poisoned")?;
        assert!(matches!(outcome.result.as_ref(), Some(Err(_))));
        Ok(())
    }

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
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!(
            "kerframe-media-probe-asset-{}-{sequence}",
            std::process::id()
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
    fn probe_preserves_matrix_and_chroma_location() {
        for (name, expected) in [
            ("bt2020nc", ColorMatrix::Bt2020Ncl),
            ("bt2020c", ColorMatrix::Bt2020Cl),
        ] {
            let stream = json!({"codec_type":"video","pix_fmt":"p010le","color_space":name,"chroma_location":"top_left"});

            let fields = parse_visual(&stream);

            assert_eq!(fields.color.matrix, expected);
            assert_eq!(
                fields.color.chroma_location,
                kerframe_core::ChromaLocation::TopLeft
            );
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
