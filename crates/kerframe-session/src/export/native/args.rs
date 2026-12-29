//! Export planning: validates [`ExportConfig`], selects an FFmpeg encoder and builds the exact
//! `ffmpeg` argument vector for the chosen encoder family and rate-control mode.
//!
//! `EncoderSelection::AutoHw` uses functional probes from the linked FFmpeg libraries.
//! The diagnostic command describes video input and codec options for the selected encoder.
//!
//! Rawvideo pixel format piped to `ffmpeg` stdin:
//! - `ExportPixelFormat::Nv12` -> `nv12` from the GPU NV12 output pass;
//! - `ExportPixelFormat::P010le` -> `p010le` from the GPU P010LE output pass;
//! - `ExportPixelFormat::Yuv420p` -> `yuv420p` from the GPU YUV420P output pass;
//! - `ExportPixelFormat::Yuv420p10le` -> `yuv420p10le` from the GPU 10-bit planar output pass.
//!
//! Always emitted input-side rawvideo color flags BEFORE `-i` (`-color_range tv -colorspace
//! bt709 -color_primaries bt709 -color_trc bt709`) so FFmpeg treats the raw BT.709 limited
//! planar stream as already in the target colorspace instead of auto-inserting an unknown→bt709
//! scale conversion. Matching output flags are emitted after the video options:
//! `-colorspace bt709`, `-color_primaries bt709`, `-color_trc bt709`, `-color_range tv`.
//! Non-VAAPI encoders emit `-pix_fmt nv12|p010le|yuv420p|yuv420p10le`;
//! explicit VAAPI encoders upload frames with `-vf format=nv12,hwupload` (8-bit) or
//! `-vf format=p010le,hwupload` (10-bit) through the first discovered `/dev/dri/renderD*` node
//! (falling back to `/dev/dri/renderD128` only when planning without any visible node). VAAPI is
//! never auto-selected because it requires an explicit device configuration. Auto encoder
//! selection uses `kerframe_media::detect_encoders` functional one-frame probes and validates
//! explicit encoder ids against the requested codec and encoder capabilities. Diagnostic video
//! commands use `-an`, audio-only commands use `-vn`. Progressive MP4/MOV outputs request faststart.
//!
//! Rate control, preset and profile values are validated and mapped per encoder family; invalid
//! combinations return [`RenderError::ExportConfig`] instead of leaking rejected FFmpeg options.
//!
//! ```
//! use kerframe_core::{CanvasSettings, ColorSpace, Project, Rational};
//! use kerframe_core::export::{EncoderSelection, ExportConfig};
//! use kerframe_session::export::plan_export;
//!
//! let project = Project::new(CanvasSettings {
//!     width: 320,
//!     height: 180,
//!     fps: Rational::new(30, 1),
//!     sample_rate: 48_000,
//!     color_space: ColorSpace::Bt709,
//! });
//! let config = ExportConfig {
//!     output_path: "out.mp4".to_owned(),
//!     encoder_id: EncoderSelection::Specific("libx264".to_owned()),
//!     ..ExportConfig::default()
//! };
//! let plan = plan_export(&project, &config).unwrap();
//! assert_eq!(plan.encoder, "libx264");
//! assert_eq!(plan.total_frames, 1);
//! assert!(plan.ffmpeg_args.contains(&"libx264".to_owned()));
//! ```

use kerframe_core::export::{
    EncoderInfo, EncoderKind, EncoderSelection, EncoderSpeed, ExportConfig, ExportContainer,
    ExportPixelFormat, KeyframeInterval, RateControl,
};
use kerframe_core::{Project, Rational, TimeUs};
use kerframe_media::{detect_encoders, encoder_capabilities};

use kerframe_render::RenderError;

/// FFmpeg executable used for encoder discovery and export.
pub const FFMPEG_PROGRAM: &str = "ffmpeg";

/// Fallback VAAPI render node used only when no `/dev/dri/renderD*` node is visible.
const VAAPI_FALLBACK_DEVICE: &str = "/dev/dri/renderD128";
/// Filter hardware device name matching the `va` device created by the VAAPI init device.
const VAAPI_FILTER_DEVICE: &str = "va";

/// Rawvideo pixel format piped from the GPU into `ffmpeg` stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawVideoFormat {
    /// 8-bit BT.709 limited NV12 (`yuv` 4:2:0 semi-planar).
    Nv12,
    /// 10-bit BT.709 limited semi-planar P010LE (`sample << 6`).
    P010le,
    /// 8-bit BT.709 limited planar YUV 4:2:0 (`yuv420p`).
    Yuv420p,
    /// 10-bit BT.709 limited planar YUV 4:2:0, 16-bit little-endian samples.
    Yuv420p10le,
}

impl RawVideoFormat {
    /// FFmpeg `-pix_fmt` name of the raw stdin stream.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nv12 => "nv12",
            Self::P010le => "p010le",
            Self::Yuv420p => "yuv420p",
            Self::Yuv420p10le => "yuv420p10le",
        }
    }
}

/// Resolved export plan: dimensions, range, frame count, selected encoder and final FFmpeg arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportPlan {
    /// Video width in pixels, zero for audio-only output.
    pub width: u32,
    /// Video height in pixels, zero for audio-only output.
    pub height: u32,
    /// Output frame rate as an exact rational.
    pub fps: Rational,
    /// Timeline start timestamp (microseconds) from `config.range` or `0`.
    pub start_us: TimeUs,
    /// Export duration derived from `config.range` or maximum clip `timeline_end` (microseconds).
    pub duration_us: TimeUs,
    /// Number of video frames, zero for audio-only output.
    pub total_frames: u64,
    /// Selected FFmpeg encoder id (explicit `config.encoder_id` or auto-detected).
    pub encoder: String,
    /// Rawvideo pixel format piped to `ffmpeg` stdin.
    pub raw_pixel_format: RawVideoFormat,
    /// Output destination path from `config.output_path`.
    pub output_path: String,
    /// Complete argument vector passed after the `ffmpeg` executable name.
    pub ffmpeg_args: Vec<String>,
}

impl ExportPlan {
    /// Renders the full `ffmpeg ...` command line with shell-safe single-quote escaping.
    ///
    /// ```
    /// # let args = vec!["-y".to_owned(), "out file.mp4".to_owned()];
    /// let command = kerframe_session::export::format_command("ffmpeg", &args);
    /// assert_eq!(command, "ffmpeg -y 'out file.mp4'");
    /// ```
    pub fn command_line(&self) -> String {
        format_command(FFMPEG_PROGRAM, &self.ffmpeg_args)
    }
}

/// Formats an executable and arguments into a copy-pasteable shell command line.
pub fn format_command(program: &str, args: &[String]) -> String {
    let mut out = String::from(program);
    for arg in args {
        out.push(' ');
        if arg.is_empty()
            || arg
                .chars()
                .any(|ch| !(ch.is_ascii_alphanumeric() || "-_./:=+,".contains(ch)))
        {
            out.push('\'');
            for ch in arg.chars() {
                if ch == '\'' {
                    out.push_str("'\\''");
                } else {
                    out.push(ch);
                }
            }
            out.push('\'');
        } else {
            out.push_str(arg);
        }
    }
    out
}

/// Codec family targeted by an export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecFamily {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
    /// AV1.
    Av1,
    ProRes,
    DnxHr,
    Vp9,
}

impl CodecFamily {
    /// Canonical lowercase codec name used by [`kerframe_core::export::EncoderInfo::codec`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::ProRes => "prores",
            Self::DnxHr => "dnxhr",
            Self::Vp9 => "vp9",
            Self::Av1 => "av1",
        }
    }

    /// Parses the export codec family and common aliases.
    pub fn parse(codec: &str) -> Result<Self, RenderError> {
        match codec.trim().to_ascii_lowercase().as_str() {
            "h264" | "avc" | "h.264" => Ok(Self::H264),
            "hevc" | "h265" | "h.265" => Ok(Self::Hevc),
            "prores" => Ok(Self::ProRes),
            "dnxhr" => Ok(Self::DnxHr),
            "vp9" => Ok(Self::Vp9),
            "av1" => Ok(Self::Av1),
            other => Err(RenderError::ExportConfig(format!(
                "unsupported codec '{other}'"
            ))),
        }
    }

    /// Candidate encoders in priority order for auto-selection (hardware first, then software).
    ///
    /// VAAPI encoders are deliberately excluded: they require an explicit hardware device and
    /// `hwupload` filter setup, so they are only used when `ExportConfig::encoder_id` explicitly
    /// names one.
    pub fn candidates(self) -> &'static [&'static str] {
        match self {
            Self::H264 => &[
                "h264_nvenc",
                "h264_amf",
                "h264_qsv",
                "h264_videotoolbox",
                "libopenh264",
                "libx264",
            ],
            Self::Hevc => &[
                "hevc_nvenc",
                "hevc_amf",
                "hevc_qsv",
                "hevc_videotoolbox",
                "libx265",
            ],
            Self::ProRes => &["prores_ks"],
            Self::DnxHr => &["dnxhd"],
            Self::Vp9 => &["libvpx-vp9"],
            Self::Av1 => &[
                "av1_nvenc",
                "av1_amf",
                "av1_qsv",
                "av1_videotoolbox",
                "libsvtav1",
            ],
        }
    }
}

/// Argument-list style of the selected encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderFamily {
    /// `libx264`.
    Libx264,
    /// `libx265`.
    Libx265,
    /// `libsvtav1`.
    Libsvtav1,
    /// `libopenh264` (bitrate-only encoder).
    Libopenh264,
    /// `h264_videotoolbox` / `hevc_videotoolbox`.
    VideoToolbox,
    /// `*_nvenc`.
    Nvenc,
    /// `*_amf`.
    Amf,
    /// `*_qsv`.
    Qsv,
    /// `*_vaapi`.
    Vaapi,
    /// Any other encoder id: falls back to codec-family rules.
    Generic(CodecFamily),
}

/// Classifies an encoder id into the argument-list family used by [`build_ffmpeg_args`].
pub fn encoder_family(encoder: &str, codec: CodecFamily) -> EncoderFamily {
    match encoder {
        "libx264" => EncoderFamily::Libx264,
        "libx265" => EncoderFamily::Libx265,
        "libsvtav1" => EncoderFamily::Libsvtav1,
        "libopenh264" => EncoderFamily::Libopenh264,
        other if other.ends_with("_videotoolbox") => EncoderFamily::VideoToolbox,
        other if other.ends_with("_nvenc") => EncoderFamily::Nvenc,
        other if other.ends_with("_amf") => EncoderFamily::Amf,
        other if other.ends_with("_qsv") => EncoderFamily::Qsv,
        other if other.ends_with("_vaapi") => EncoderFamily::Vaapi,
        _ => EncoderFamily::Generic(codec),
    }
}

/// Parses encoder identifiers from `ffmpeg -hide_banner -encoders` output.
///
/// ```
/// let listing = "Encoders:\n V..... libx264   libx264 H.264\n V....D h264_videotoolbox  VideoToolbox\n";
/// let encoders = kerframe_session::export::parse_encoder_list(listing);
/// assert_eq!(encoders, vec!["libx264".to_owned(), "h264_videotoolbox".to_owned()]);
/// ```
pub fn parse_encoder_list(output: &str) -> Vec<String> {
    let mut encoders = Vec::new();
    for line in output.lines() {
        let mut tokens = line.split_whitespace();
        let Some(flags) = tokens.next() else {
            continue;
        };
        let Some(name) = tokens.next() else {
            continue;
        };
        let looks_like_flags = flags.len() >= 6
            && flags.chars().all(|ch| {
                matches!(
                    ch,
                    'V' | 'A' | 'S' | 'F' | 'X' | 'B' | 'D' | 'T' | '#' | '.'
                )
            });
        // Legend lines look like `V..... = Video`; their second token is `=`.
        let looks_like_name = name != "="
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
        if looks_like_flags && looks_like_name && !encoders.iter().any(|existing| existing == name)
        {
            encoders.push(name.to_owned());
        }
    }
    encoders
}

/// Lists functional encoders discovered from the linked native libraries.
pub fn available_encoders() -> Result<Vec<String>, RenderError> {
    Ok(detect_encoders()
        .into_iter()
        .filter(|info| info.available)
        .map(|info| info.id)
        .collect())
}

/// Computes the project duration as the maximum `clip.timeline_end()` across all tracks.
pub fn project_duration_us(project: &Project) -> TimeUs {
    let mut duration: TimeUs = 0;
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            duration = duration.max(clip.timeline_end());
        }
    }
    duration
}

/// Resolves the half-open `[start_us, end_us)` timeline range shared by audio preparation and export.
pub fn export_range_us(project: &Project, config: &ExportConfig) -> (TimeUs, TimeUs) {
    match config.range {
        Some((start_us, end_us)) => (start_us, end_us),
        None => (0, project_duration_us(project)),
    }
}

fn validate_project_and_config(
    project: &Project,
    config: &ExportConfig,
) -> Result<(), RenderError> {
    if config.output_path.trim().is_empty() {
        return Err(RenderError::ExportConfig(
            "output_path must not be empty".to_owned(),
        ));
    }
    config
        .validate()
        .map_err(|error| RenderError::ExportConfig(error.to_string()))?;
    if !config.include_video {
        return Ok(());
    }
    let canvas = &project.canvas;
    let (width, height) = config.resolved_dimensions(canvas.width, canvas.height);
    if width == 0 || height == 0 {
        return Err(RenderError::ExportConfig(format!(
            "output dimensions must be positive, got {width}x{height}"
        )));
    }
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(RenderError::OddDimensions { width, height });
    }
    if !config.resolved_fps(canvas.fps).is_valid() {
        return Err(RenderError::ExportConfig(
            "output fps must be a positive rational".to_owned(),
        ));
    }
    Ok(())
}

fn validate_encoder_capabilities(
    encoder: &str,
    config: &ExportConfig,
    width: u32,
    height: u32,
) -> Result<(), RenderError> {
    if let Some(capabilities) = encoder_capabilities(encoder) {
        config
            .validate_capabilities(encoder, &capabilities, width, height)
            .map_err(|error| RenderError::ExportConfig(error.to_string()))?;
    }
    Ok(())
}

fn encoder_matches_family(info: &EncoderInfo, codec: CodecFamily) -> bool {
    info.codec.eq_ignore_ascii_case(codec.as_str())
}

fn choose_encoder_from_infos(
    config: &ExportConfig,
    codec: CodecFamily,
    infos: &[EncoderInfo],
    width: u32,
    height: u32,
) -> Result<String, RenderError> {
    if let EncoderSelection::Specific(explicit) = &config.encoder_id {
        let trimmed = explicit.trim();
        if trimmed.is_empty() {
            return Err(RenderError::ExportConfig(
                "encoder id must not be empty".to_owned(),
            ));
        }
        let info = infos
            .iter()
            .find(|info| info.id.eq_ignore_ascii_case(trimmed))
            .ok_or_else(|| {
                RenderError::ExportConfig(format!("encoder '{trimmed}' is not available"))
            })?;
        config
            .validate_against_encoder(info, width, height)
            .map_err(|error| RenderError::ExportConfig(error.to_string()))?;
        return Ok(info.id.clone());
    }
    let valid = |info: &&EncoderInfo| {
        info.available
            && encoder_matches_family(info, codec)
            && !info.id.ends_with("_vaapi")
            && config.validate_against_encoder(info, width, height).is_ok()
    };
    if let Some(info) = infos
        .iter()
        .filter(|info| info.kind == EncoderKind::Hardware)
        .find(valid)
    {
        return Ok(info.id.clone());
    }
    if let Some(info) = infos
        .iter()
        .filter(|info| info.kind == EncoderKind::Software)
        .find(valid)
    {
        return Ok(info.id.clone());
    }
    Err(RenderError::EncoderUnavailable(format!(
        "no available encoder for codec '{}' among detected encoders ({} checked)",
        config.codec,
        infos.len()
    )))
}

/// Validates `config` against an already-detected encoder snapshot and resolves `AutoHw`
/// selection to an explicit encoder id before export starts.
pub fn resolve_export_config(
    project: &Project,
    config: &ExportConfig,
    infos: &[EncoderInfo],
) -> Result<ExportConfig, RenderError> {
    if config.output_path.trim().is_empty() {
        return Err(RenderError::ExportConfig(
            "output_path must not be empty".to_owned(),
        ));
    }
    validate_project_and_config(project, config)?;
    let mut resolved = config.clone();
    if !config.include_video {
        return Ok(resolved);
    }
    let codec = CodecFamily::parse(&config.codec)?;
    let canvas = &project.canvas;
    let chosen = choose_encoder_from_infos(config, codec, infos, canvas.width, canvas.height)?;
    resolved.encoder_id = EncoderSelection::Specific(chosen);
    Ok(resolved)
}

/// Validates canvas/config and builds the complete export plan.
pub fn plan_export(project: &Project, config: &ExportConfig) -> Result<ExportPlan, RenderError> {
    validate_project_and_config(project, config)?;

    let (start_us, end_us) = export_range_us(project, config);
    let duration_us = end_us - start_us;
    let canvas = &project.canvas;
    let fps = config.resolved_fps(canvas.fps);
    let raw_pixel_format = match config.pixel_format {
        ExportPixelFormat::Nv12 => RawVideoFormat::Nv12,
        ExportPixelFormat::P010le => RawVideoFormat::P010le,
        ExportPixelFormat::Yuv420p => RawVideoFormat::Yuv420p,
        ExportPixelFormat::Yuv420p10le => RawVideoFormat::Yuv420p10le,
    };
    let (width, height, total_frames, encoder, ffmpeg_args) = if config.include_video {
        let (width, height) = config.resolved_dimensions(canvas.width, canvas.height);
        let total_frames = u64::try_from(fps.frames_ceil(duration_us).max(1)).unwrap_or(1);
        let codec = CodecFamily::parse(&config.codec)?;
        let encoder = select_encoder(project, config, codec)?;
        let args = build_ffmpeg_args(project, config, &encoder, codec, raw_pixel_format)?;
        (width, height, total_frames, encoder, args)
    } else {
        let (encoder, args) = audio_only_args(config);
        (0, 0, 0, encoder, args)
    };
    Ok(ExportPlan {
        width,
        height,
        fps,
        start_us,
        duration_us,
        total_frames,
        encoder,
        raw_pixel_format,
        output_path: config.output_path.clone(),
        ffmpeg_args,
    })
}

fn encoder_matches_codec(encoder: &str, codec: CodecFamily) -> bool {
    let lower = encoder.trim().to_ascii_lowercase();
    if lower == "libx264" || lower == "libopenh264" {
        return codec == CodecFamily::H264;
    }
    if lower == "libx265" {
        return codec == CodecFamily::Hevc;
    }
    if lower == "prores_ks" {
        return codec == CodecFamily::ProRes;
    }
    if lower == "dnxhd" {
        return codec == CodecFamily::DnxHr;
    }
    if lower == "libvpx-vp9" {
        return codec == CodecFamily::Vp9;
    }
    if lower == "libsvtav1" {
        return codec == CodecFamily::Av1;
    }
    if lower.starts_with("h264_") {
        return codec == CodecFamily::H264;
    }
    if lower.starts_with("hevc_") {
        return codec == CodecFamily::Hevc;
    }
    if lower.starts_with("av1_") {
        return codec == CodecFamily::Av1;
    }
    true
}

fn validate_explicit_encoder(encoder: &str, codec: CodecFamily) -> Result<String, RenderError> {
    let trimmed = encoder.trim();
    if trimmed.is_empty() {
        return Err(RenderError::ExportConfig(
            "encoder id must not be empty".to_owned(),
        ));
    }
    if !encoder_matches_codec(trimmed, codec) {
        return Err(RenderError::ExportConfig(format!(
            "encoder '{trimmed}' does not match codec '{}'",
            codec.as_str()
        )));
    }
    Ok(trimmed.to_owned())
}

fn select_encoder_from_available(
    config: &ExportConfig,
    codec: CodecFamily,
    available: &[String],
) -> Result<String, RenderError> {
    if let EncoderSelection::Specific(explicit) = &config.encoder_id
        && !explicit.trim().is_empty()
    {
        return validate_explicit_encoder(explicit, codec);
    }
    for candidate in codec.candidates() {
        if available.iter().any(|encoder| encoder == candidate) {
            return Ok((*candidate).to_owned());
        }
    }
    Err(RenderError::EncoderUnavailable(format!(
        "no available encoder for codec {} (checked: {}); pass ExportConfig.encoder_id explicitly or install an FFmpeg build with one of these encoders",
        config.codec,
        codec.candidates().join(", ")
    )))
}

/// Selects an encoder from functional one-frame probe results, never trusting compile-time
/// listings of encoders whose hardware/driver is unavailable.
#[cfg(test)]
fn select_encoder_from_detected(
    config: &ExportConfig,
    codec: CodecFamily,
    detected: &[EncoderInfo],
) -> Result<String, RenderError> {
    select_encoder_from_detected_for(config, codec, detected, 0, 0)
}

fn select_encoder_from_detected_for(
    config: &ExportConfig,
    codec: CodecFamily,
    detected: &[EncoderInfo],
    width: u32,
    height: u32,
) -> Result<String, RenderError> {
    let available: Vec<String> = detected
        .iter()
        .filter(|info| {
            info.available
                && info.codec.eq_ignore_ascii_case(codec.as_str())
                && !info.id.ends_with("_vaapi")
                && config
                    .validate_capabilities(&info.id, &info.capabilities, width, height)
                    .is_ok()
        })
        .map(|info| info.id.clone())
        .collect();
    select_encoder_from_available(config, codec, &available)
}

fn select_encoder(
    project: &Project,
    config: &ExportConfig,
    codec: CodecFamily,
) -> Result<String, RenderError> {
    if let EncoderSelection::Specific(explicit) = &config.encoder_id
        && !explicit.trim().is_empty()
    {
        return validate_explicit_encoder(explicit, codec);
    }
    let detected = detect_encoders();
    select_encoder_from_detected_for(
        config,
        codec,
        &detected,
        project.canvas.width,
        project.canvas.height,
    )
}

fn resolve_vaapi_device() -> String {
    if let Ok(override_path) = std::env::var("KERFRAME_VAAPI_DEVICE") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let mut nodes: Vec<(u32, String)> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?.to_owned();
            let number = name.strip_prefix("renderD")?.parse::<u32>().ok()?;
            Some((number, entry.path().to_string_lossy().into_owned()))
        })
        .collect();
    nodes.sort_by_key(|(number, _)| *number);
    nodes
        .into_iter()
        .map(|(_, path)| path)
        .next()
        .unwrap_or_else(|| VAAPI_FALLBACK_DEVICE.to_owned())
}

/// Builds the complete `ffmpeg` argument vector (excluding the executable name).
///
/// Public callers are validated exactly like [`plan_export`]: non-empty output path, positive
/// even canvas dimensions, valid fps, encoder id, rate control, preset and profile. Rawvideo
/// input color flags are emitted before `-i` and matching container color tags after the video
/// options.
pub fn build_ffmpeg_args(
    project: &Project,
    config: &ExportConfig,
    encoder: &str,
    codec: CodecFamily,
    raw_pixel_format: RawVideoFormat,
) -> Result<Vec<String>, RenderError> {
    validate_project_and_config(project, config)?;
    if !config.include_video {
        return Ok(audio_only_args(config).1);
    }
    let encoder = validate_explicit_encoder(encoder, codec)?;
    let canvas = &project.canvas;
    let (width, height) = config.resolved_dimensions(canvas.width, canvas.height);
    let fps = config.resolved_fps(canvas.fps);
    validate_encoder_capabilities(encoder.as_str(), config, canvas.width, canvas.height)?;
    let family = encoder_family(encoder.as_str(), codec);
    let context = FfmpegArgsContext {
        config,
        encoder: encoder.as_str(),
        codec,
        family,
        raw_pixel_format,
        width,
        height,
        fps,
        is_vaapi: family == EncoderFamily::Vaapi,
    };
    let mut args: Vec<String> = Vec::new();
    context.append_input(&mut args);
    let rate_options = context.append_codec_options(&mut args)?;
    context.append_video_format(&mut args);
    context.append_encoder_options(&mut args, rate_options)?;
    args.push(config.output_path.clone());
    Ok(args)
}

struct FfmpegArgsContext<'a> {
    config: &'a ExportConfig,
    encoder: &'a str,
    codec: CodecFamily,
    family: EncoderFamily,
    raw_pixel_format: RawVideoFormat,
    width: u32,
    height: u32,
    fps: Rational,
    is_vaapi: bool,
}

impl FfmpegArgsContext<'_> {
    fn append_input(&self, args: &mut Vec<String>) {
        push_args(
            args,
            &["-y", "-hide_banner", "-loglevel", "error", "-nostats"],
        );
        if self.is_vaapi {
            let init_device = format!("vaapi=va:{}", resolve_vaapi_device());
            push_args(
                args,
                &[
                    "-init_hw_device",
                    init_device.as_str(),
                    "-filter_hw_device",
                    VAAPI_FILTER_DEVICE,
                ],
            );
        }
        push_args(
            args,
            &[
                "-f",
                "rawvideo",
                "-pix_fmt",
                self.raw_pixel_format.as_str(),
                "-s",
            ],
        );
        args.push(format!("{}x{}", self.width, self.height));
        push_args(args, &["-r"]);
        args.push(format!("{}/{}", self.fps.num, self.fps.den));
        push_args(
            args,
            &[
                "-color_range",
                "tv",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
            ],
        );
        push_args(args, &["-i", "pipe:0", "-an", "-c:v", self.encoder]);
    }

    fn append_codec_options(
        &self,
        args: &mut Vec<String>,
    ) -> Result<std::ops::Range<usize>, RenderError> {
        let rate_start = args.len();
        append_rate_control(
            args,
            &self.config.rate_control,
            self.family,
            self.width,
            self.height,
            self.fps.as_f64(),
        )?;
        let rate_options = rate_start..args.len();
        append_preset(args, self.config.preset.as_deref(), self.family)?;
        if self.config.encoder_speed == EncoderSpeed::Quality && self.family == EncoderFamily::Nvenc
        {
            if self.config.preset.is_none()
                && !has_encoder_option(&self.config.encoder_options, "preset")
            {
                push_args(args, &["-preset", "p6"]);
            }
            if !has_encoder_option(&self.config.encoder_options, "multipass") {
                let multipass = if matches!(self.config.rate_control, RateControl::Cqp { .. }) {
                    "disabled"
                } else {
                    "qres"
                };
                push_args(args, &["-multipass", multipass]);
            }
            if !has_encoder_option(&self.config.encoder_options, "rc-lookahead") {
                push_args(args, &["-rc-lookahead", "24"]);
            }
        }
        if let Some(profile) = validate_profile(
            self.config.profile.as_deref(),
            self.family,
            self.codec,
            self.config.pixel_format,
        )? {
            args.push("-profile:v".to_owned());
            args.push(profile);
        }
        if let Some(level) = self
            .config
            .level
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            args.push("-level:v".to_owned());
            args.push(level.to_owned());
        }
        if let KeyframeInterval::Frames(frames) = self.config.keyframe_interval {
            args.push("-g".to_owned());
            args.push(frames.to_string());
        }
        if let Some(b_frames) = self.config.b_frames {
            args.push("-bf".to_owned());
            args.push(b_frames.to_string());
        }
        if let Some(lookahead) = self.config.lookahead_frames {
            args.push("-rc-lookahead".to_owned());
            args.push(lookahead.to_string());
        }
        if let Some(aq) = self.config.aq_strength {
            args.push("-aq-strength".to_owned());
            args.push(aq.to_string());
        }
        Ok(rate_options)
    }

    fn append_video_format(&self, args: &mut Vec<String>) {
        if self.is_vaapi {
            let filter = match self.config.pixel_format {
                ExportPixelFormat::Nv12 | ExportPixelFormat::Yuv420p => "format=nv12,hwupload",
                ExportPixelFormat::P010le | ExportPixelFormat::Yuv420p10le => {
                    "format=p010le,hwupload"
                }
            };
            push_args(args, &["-vf", filter]);
        } else {
            push_args(args, &["-pix_fmt", self.config.pixel_format.as_str()]);
        }
        push_args(
            args,
            &[
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-color_range",
                "tv",
            ],
        );
        append_mux_options(args, self.config);
    }

    fn append_encoder_options(
        &self,
        args: &mut Vec<String>,
        rate_options: std::ops::Range<usize>,
    ) -> Result<(), RenderError> {
        for (key, value) in &self.config.encoder_options {
            let trimmed = key.trim();
            if is_flags_option(trimmed) {
                return Err(RenderError::ExportConfig(
                    "flags is not a native codec option".to_owned(),
                ));
            }
            let flag = if trimmed.starts_with('-') {
                trimmed.to_owned()
            } else {
                format!("-{trimmed}")
            };
            let params = flag.trim_end_matches(":v");
            if params.ends_with("-params")
                && let Some(pair) = args[rate_options.clone()]
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .find(|pair| pair[0] == params)
            {
                append_user_params(&mut pair[1], value);
                continue;
            }
            args.push(flag);
            if !value.is_empty() {
                args.push(value.clone());
            }
        }
        Ok(())
    }
}

fn audio_only_args(config: &ExportConfig) -> (String, Vec<String>) {
    let encoder = match config.resolved_audio_codec() {
        kerframe_core::export::AudioCodec::Aac => "aac",
        kerframe_core::export::AudioCodec::Opus => "libopus",
    };
    let mut args = Vec::new();
    push_args(
        &mut args,
        &["-y", "-i", "pipe:0", "-vn", "-c:a", encoder, "-b:a"],
    );
    args.push(format!("{}k", config.resolved_audio_bitrate_kbps()));
    append_mux_options(&mut args, config);
    args.push(config.output_path.clone());
    (encoder.to_owned(), args)
}

fn append_mux_options(args: &mut Vec<String>, config: &ExportConfig) {
    if config.is_raw_yuv_output() {
        return;
    }
    if config.progressive_download
        && matches!(
            config.container,
            ExportContainer::Mp4 | ExportContainer::Mov
        )
    {
        push_args(args, &["-movflags", "+faststart"]);
    }
    if config.container == ExportContainer::Mp4
        && config.output_path.to_ascii_lowercase().ends_with(".m4v")
    {
        push_args(args, &["-f", "mp4"]);
    }
}

// FFmpeg parses escaped dictionary values and keeps the last value for each subkey.
fn append_user_params(defaults: &mut String, user: &str) {
    if !user.is_empty() {
        defaults.push(':');
        defaults.push_str(user);
    }
}

fn has_encoder_option(options: &std::collections::BTreeMap<String, String>, name: &str) -> bool {
    options
        .keys()
        .any(|key| key.trim().trim_start_matches('-') == name)
}

fn push_args(args: &mut Vec<String>, values: &[&str]) {
    for value in values {
        args.push((*value).to_owned());
    }
}

fn format_rate_value(value: f32) -> Result<String, RenderError> {
    if !value.is_finite() || value < 0.0 {
        return Err(RenderError::ExportConfig(format!(
            "rate control value must be finite and non-negative, got {value}"
        )));
    }
    Ok(format!("{value}"))
}

/// Heuristic bitrate (kbps) for encoders that only accept `-b:v` (for example `libopenh264`).
///
/// Uses `0.08` bits per pixel per frame scaled by `18 / crf`; deterministic for a given
/// resolution, frame rate and quality target.
fn estimated_bitrate_kbps(width: u32, height: u32, fps: f64, crf: f32) -> u32 {
    let pixels = f64::from(width) * f64::from(height);
    let quality = f64::from(crf.clamp(1.0, 51.0));
    let bits_per_pixel = 0.08 * 18.0 / quality;
    let kbps = pixels * fps * bits_per_pixel / 1000.0;
    if !kbps.is_finite() || kbps <= 0.0 {
        return 1000;
    }
    kbps.round().clamp(300.0, 1_000_000.0) as u32
}

fn max_crf(family: EncoderFamily) -> f32 {
    match family {
        EncoderFamily::Libsvtav1 | EncoderFamily::Generic(CodecFamily::Av1) => 63.0,
        _ => 51.0,
    }
}

fn max_qp(family: EncoderFamily) -> u32 {
    match family {
        EncoderFamily::Libsvtav1 | EncoderFamily::Generic(CodecFamily::Av1) => 63,
        EncoderFamily::Vaapi => 52,
        _ => 51,
    }
}

fn append_rate_control(
    args: &mut Vec<String>,
    rate_control: &RateControl,
    family: EncoderFamily,
    width: u32,
    height: u32,
    fps: f64,
) -> Result<(), RenderError> {
    let mut writer = RateControlArgs {
        args,
        family,
        width,
        height,
        fps,
    };
    match rate_control {
        RateControl::Crf { crf } => writer.append_crf(*crf),
        RateControl::Cbr { bitrate_kbps } => writer.append_cbr(*bitrate_kbps),
        RateControl::Vbr {
            target_kbps,
            max_kbps,
        } => writer.append_vbr(*target_kbps, *max_kbps),
        RateControl::Cqp { qp } => writer.append_cqp(*qp),
    }
}

struct RateControlArgs<'a> {
    args: &'a mut Vec<String>,
    family: EncoderFamily,
    width: u32,
    height: u32,
    fps: f64,
}

impl RateControlArgs<'_> {
    fn append_crf(&mut self, crf: f32) -> Result<(), RenderError> {
        if !crf.is_finite() || crf < 0.0 {
            return Err(RenderError::ExportConfig(format!(
                "CRF value must be finite and non-negative, got {crf}"
            )));
        }
        let max = max_crf(self.family);
        if crf > max {
            return Err(RenderError::ExportConfig(format!(
                "CRF value {crf} is out of range 0..={max} for encoder family {:?}",
                self.family
            )));
        }
        let crf_text = format_rate_value(crf)?;
        let crf_qp = crf.round().clamp(0.0, 51.0) as u32;
        match self.family {
            EncoderFamily::Libx264
            | EncoderFamily::Libx265
            | EncoderFamily::Libsvtav1
            | EncoderFamily::Generic(_) => {
                self.args.push("-crf".to_owned());
                self.args.push(crf_text);
            }
            EncoderFamily::Libopenh264 => {
                self.args.push("-b:v".to_owned());
                self.args.push(format!(
                    "{}k",
                    estimated_bitrate_kbps(self.width, self.height, self.fps, crf)
                ));
            }
            EncoderFamily::VideoToolbox => {
                let quality = (100.0 - crf * 2.0).round().clamp(1.0, 100.0);
                self.args.push("-q:v".to_owned());
                self.args.push(format!("{quality}"));
            }
            EncoderFamily::Nvenc => {
                self.args.push("-rc".to_owned());
                self.args.push("vbr".to_owned());
                self.args.push("-cq".to_owned());
                self.args.push(crf_text);
                self.args.push("-b:v".to_owned());
                self.args.push("0".to_owned());
            }
            EncoderFamily::Amf => {
                self.args.push("-rc".to_owned());
                self.args.push("cqp".to_owned());
                self.args.push("-qp_i".to_owned());
                self.args.push(crf_qp.to_string());
                self.args.push("-qp_p".to_owned());
                self.args.push(crf_qp.to_string());
            }
            EncoderFamily::Qsv | EncoderFamily::Vaapi => {
                self.args.push("-global_quality".to_owned());
                self.args.push(crf_text);
            }
        }
        Ok(())
    }

    fn append_cbr(&mut self, bitrate_kbps: u32) -> Result<(), RenderError> {
        if bitrate_kbps == 0 {
            return Err(RenderError::ExportConfig(
                "CBR bitrate_kbps must be greater than zero".to_owned(),
            ));
        }
        // The wrappers select different rate-control modes even with identical VBV limits.
        match self.family {
            EncoderFamily::Nvenc | EncoderFamily::Amf => push_args(self.args, &["-rc", "cbr"]),
            EncoderFamily::Vaapi => push_args(self.args, &["-rc_mode", "CBR"]),
            EncoderFamily::VideoToolbox => push_args(self.args, &["-constant_bit_rate", "1"]),
            EncoderFamily::Libopenh264 => push_args(self.args, &["-rc_mode", "bitrate"]),
            EncoderFamily::Libx264 => {
                push_args(self.args, &["-x264-params", "nal-hrd=cbr:filler=1"])
            }
            EncoderFamily::Libx265 => push_args(self.args, &["-x265-params", "strict-cbr=1"]),
            EncoderFamily::Libsvtav1 => {
                push_args(self.args, &["-svtav1-params", "rc=2:pred-struct=1"])
            }
            EncoderFamily::Qsv | EncoderFamily::Generic(_) => {}
        }
        let rate = format!("{bitrate_kbps}k");
        push_args(self.args, &["-b:v", &rate]);

        // SVT maps maxrate to mbr, which is only valid in CRF mode.
        if self.family != EncoderFamily::Libsvtav1 {
            let buffer = format!("{}k", u64::from(bitrate_kbps) * 2);
            push_args(
                self.args,
                &["-minrate", &rate, "-maxrate", &rate, "-bufsize", &buffer],
            );
        }
        Ok(())
    }

    fn append_vbr(&mut self, target_kbps: u32, max_kbps: Option<u32>) -> Result<(), RenderError> {
        if target_kbps == 0 {
            return Err(RenderError::ExportConfig(
                "VBR target_kbps must be greater than zero".to_owned(),
            ));
        }
        if let Some(max) = max_kbps
            && max == 0
        {
            return Err(RenderError::ExportConfig(
                "VBR max_kbps must be greater than zero when set".to_owned(),
            ));
        }
        if let Some(max) = max_kbps
            && max < target_kbps
        {
            return Err(RenderError::ExportConfig(
                "VBR max_kbps must be >= target_kbps".to_owned(),
            ));
        }
        match self.family {
            EncoderFamily::Nvenc | EncoderFamily::Amf => {
                self.args.push("-rc".to_owned());
                self.args.push(if self.family == EncoderFamily::Nvenc {
                    "vbr".to_owned()
                } else {
                    "vbr_peak".to_owned()
                });
            }
            _ => {}
        }
        self.args.push("-b:v".to_owned());
        self.args.push(format!("{target_kbps}k"));
        if self.family != EncoderFamily::Libsvtav1
            && let Some(max) = max_kbps
        {
            self.args.push("-maxrate".to_owned());
            self.args.push(format!("{max}k"));
            self.args.push("-bufsize".to_owned());
            self.args.push(format!("{}k", max.saturating_mul(2)));
        }
        Ok(())
    }

    fn append_cqp(&mut self, qp: u32) -> Result<(), RenderError> {
        let max = max_qp(self.family);
        if qp > max {
            return Err(RenderError::ExportConfig(format!(
                "CQP qp must be within 0..={max} for encoder family {:?}, got {qp}",
                self.family
            )));
        }
        match self.family {
            EncoderFamily::Libx264
            | EncoderFamily::Libx265
            | EncoderFamily::Libsvtav1
            | EncoderFamily::Vaapi
            | EncoderFamily::Generic(_) => {
                self.args.push("-qp".to_owned());
                self.args.push(qp.to_string());
            }
            EncoderFamily::Libopenh264 => {
                self.args.push("-b:v".to_owned());
                self.args.push(format!(
                    "{}k",
                    estimated_bitrate_kbps(self.width, self.height, self.fps, qp as f32 + 6.0)
                ));
            }
            EncoderFamily::VideoToolbox => {
                let quality = (100.0 - qp as f32 * 2.0).round().clamp(1.0, 100.0);
                self.args.push("-q:v".to_owned());
                self.args.push(format!("{quality}"));
            }
            EncoderFamily::Nvenc => {
                self.args.push("-rc".to_owned());
                self.args.push("constqp".to_owned());
                self.args.push("-qp".to_owned());
                self.args.push(qp.to_string());
            }
            EncoderFamily::Amf => {
                self.args.push("-rc".to_owned());
                self.args.push("cqp".to_owned());
                self.args.push("-qp_i".to_owned());
                self.args.push(qp.to_string());
                self.args.push("-qp_p".to_owned());
                self.args.push(qp.to_string());
            }
            EncoderFamily::Qsv => {
                // FFmpeg QSV wrappers do not accept `-rc/-qp_i/-qp_p`; global_quality is the
                // valid quality-driven control exposed by QSV encoders.
                self.args.push("-global_quality".to_owned());
                self.args.push(qp.to_string());
            }
        }
        Ok(())
    }
}
fn profile_allowed(family: EncoderFamily, codec: CodecFamily) -> &'static [&'static str] {
    match family {
        // The export pipeline always feeds 4:2:0 (8-bit or 10-bit), so 4:2:2/4:4:4 H.264/HEVC
        // profiles and 4:4:4 AV1 profiles are rejected as impossible for this renderer.
        EncoderFamily::Libx264 => &["baseline", "main", "high", "high10"],
        EncoderFamily::Libx265 => &["main", "main10", "mainstillpicture"],
        EncoderFamily::Libsvtav1 => &["main"],
        EncoderFamily::Libopenh264 => &["constrained_baseline", "main", "high"],
        EncoderFamily::Generic(CodecFamily::ProRes) => {
            &["proxy", "lt", "standard", "hq", "4444", "4444xq"]
        }
        EncoderFamily::Generic(CodecFamily::DnxHr) => &["dnxhr_lb", "dnxhr_sq", "dnxhr_hq"],
        EncoderFamily::Generic(CodecFamily::Vp9) => &["0", "2"],
        _ => match codec {
            CodecFamily::H264 if family == EncoderFamily::Amf => {
                &["baseline", "main", "high", "constrained_baseline"]
            }
            CodecFamily::H264 if family == EncoderFamily::Vaapi => {
                &["constrained_baseline", "main", "high"]
            }
            CodecFamily::H264 => &["baseline", "constrained_baseline", "main", "high"],
            CodecFamily::Hevc => &["main", "main10", "mainstillpicture"],
            CodecFamily::Av1 => &["main"],
            CodecFamily::Vp9 => &["0", "2"],
            _ => &[],
        },
    }
}

fn validate_profile(
    profile: Option<&str>,
    family: EncoderFamily,
    codec: CodecFamily,
    pixel_format: ExportPixelFormat,
) -> Result<Option<String>, RenderError> {
    let Some(raw) = profile.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let lower = raw.to_ascii_lowercase();
    let allowed = profile_allowed(family, codec);
    if allowed.is_empty() {
        return Err(RenderError::ExportConfig(format!(
            "encoder {family:?} does not accept a profile option, got '{raw}'"
        )));
    }
    if !allowed.contains(&lower.as_str()) {
        return Err(RenderError::ExportConfig(format!(
            "unsupported profile '{raw}' for {family:?} / codec {codec:?}; supported: {}",
            allowed.join(", ")
        )));
    }
    if ((lower == "main10" || lower == "high10") || (codec == CodecFamily::Vp9 && lower == "2"))
        && !pixel_format.is_10bit()
    {
        return Err(RenderError::ExportConfig(format!(
            "profile '{raw}' requires pixel_format yuv420p10le (the export pipeline cannot silently downgrade 10-bit profiles)"
        )));
    }
    Ok(Some(lower))
}

fn x264_presets() -> &'static [&'static str] {
    &[
        "ultrafast",
        "superfast",
        "veryfast",
        "faster",
        "fast",
        "medium",
        "slow",
        "slower",
        "veryslow",
        "placebo",
    ]
}

fn qsv_presets() -> &'static [&'static str] {
    &[
        "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow",
    ]
}

fn append_preset(
    args: &mut Vec<String>,
    preset: Option<&str>,
    family: EncoderFamily,
) -> Result<(), RenderError> {
    let Some(raw) = preset.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let lower = raw.to_ascii_lowercase();
    match family {
        EncoderFamily::Libx264 | EncoderFamily::Libx265 => {
            if !x264_presets().contains(&lower.as_str()) {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported preset '{raw}' for {family:?}; supported: {}",
                    x264_presets().join(", ")
                )));
            }
            args.push("-preset".to_owned());
            args.push(lower);
        }
        EncoderFamily::Qsv => {
            let Some(mapped) = map_qsv_preset(&lower) else {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported QSV preset '{raw}'; supported: {} (or x264-style preset names)",
                    qsv_presets().join(", ")
                )));
            };
            args.push("-preset".to_owned());
            args.push(mapped.to_owned());
        }
        EncoderFamily::Libsvtav1 => {
            let Some(mapped) = map_svtav1_preset(&lower) else {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported SVT-AV1 preset '{raw}'; supported: 0..=13 or x264-style preset names"
                )));
            };
            args.push("-preset".to_owned());
            args.push(mapped.to_owned());
        }
        EncoderFamily::Nvenc => {
            let Some(mapped) = map_nvenc_preset(&lower) else {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported NVENC preset '{raw}'; supported: p1..=p7 or x264-style preset names"
                )));
            };
            args.push("-preset".to_owned());
            args.push(mapped.to_owned());
        }
        EncoderFamily::Amf => {
            let Some(mapped) = map_amf_quality(&lower) else {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported AMF quality preset '{raw}'; supported: speed, balanced, quality or x264-style preset names"
                )));
            };
            args.push("-quality".to_owned());
            args.push(mapped.to_owned());
        }
        EncoderFamily::Libopenh264
        | EncoderFamily::VideoToolbox
        | EncoderFamily::Vaapi
        | EncoderFamily::Generic(_) => {
            // These families expose no preset option; ignore the preset for compatibility with
            // the default ExportConfig (`preset = Some("medium")`).
        }
    }
    Ok(())
}

fn map_qsv_preset(preset: &str) -> Option<&'static str> {
    match preset {
        "ultrafast" | "superfast" | "veryfast" => Some("veryfast"),
        "faster" => Some("faster"),
        "fast" => Some("fast"),
        "medium" => Some("medium"),
        "slow" => Some("slow"),
        "slower" => Some("slower"),
        "veryslow" | "placebo" => Some("veryslow"),
        _ => None,
    }
}

fn map_svtav1_preset(preset: &str) -> Option<&'static str> {
    match preset {
        "ultrafast" => Some("12"),
        "superfast" => Some("11"),
        "veryfast" => Some("10"),
        "faster" => Some("9"),
        "fast" => Some("8"),
        "medium" => Some("6"),
        "slow" => Some("4"),
        "slower" => Some("3"),
        "veryslow" => Some("2"),
        "placebo" => Some("1"),
        "0" => Some("0"),
        "1" => Some("1"),
        "2" => Some("2"),
        "3" => Some("3"),
        "4" => Some("4"),
        "5" => Some("5"),
        "6" => Some("6"),
        "7" => Some("7"),
        "8" => Some("8"),
        "9" => Some("9"),
        "10" => Some("10"),
        "11" => Some("11"),
        "12" => Some("12"),
        "13" => Some("13"),
        _ => None,
    }
}

fn map_nvenc_preset(preset: &str) -> Option<&'static str> {
    match preset {
        "p1" => Some("p1"),
        "p2" => Some("p2"),
        "p3" => Some("p3"),
        "p4" => Some("p4"),
        "p5" => Some("p5"),
        "p6" => Some("p6"),
        "p7" => Some("p7"),
        "ultrafast" => Some("p1"),
        "superfast" => Some("p2"),
        "veryfast" => Some("p3"),
        "faster" | "fast" => Some("p4"),
        "medium" => Some("p5"),
        "slow" => Some("p6"),
        "slower" | "veryslow" => Some("p7"),
        _ => None,
    }
}

fn map_amf_quality(preset: &str) -> Option<&'static str> {
    match preset {
        "ultrafast" | "superfast" | "veryfast" | "faster" | "fast" | "speed" => Some("speed"),
        "medium" | "balanced" => Some("balanced"),
        "slow" | "slower" | "veryslow" | "quality" => Some("quality"),
        _ => None,
    }
}

#[cfg(test)]
#[path = "args_tests.rs"]
mod tests;

/// Builds native codec options using the same typed rate control/profile logic
/// as the legacy diagnostic command representation. No CLI is executed.
pub fn native_video_spec(
    plan: &ExportPlan,
    config: &ExportConfig,
) -> Result<kerframe_media::VideoEncodeSpec, RenderError> {
    let codec = CodecFamily::parse(&config.codec)?;
    let family = encoder_family(&plan.encoder, codec);
    let defaults = build_native_defaults(plan, config, family, codec)?;
    let (internal_options, user_options) = native_codec_options(&defaults, config)?;
    let hardware_planes = matches!(
        family,
        EncoderFamily::Vaapi
            | EncoderFamily::Qsv
            | EncoderFamily::Amf
            | EncoderFamily::Nvenc
            | EncoderFamily::VideoToolbox
    ) || plan.encoder.ends_with("_vulkan");
    let pixel_format = if hardware_planes {
        match config.pixel_format {
            ExportPixelFormat::Yuv420p | ExportPixelFormat::Nv12 => ExportPixelFormat::Nv12,
            ExportPixelFormat::Yuv420p10le | ExportPixelFormat::P010le => ExportPixelFormat::P010le,
        }
    } else {
        config.pixel_format
    };
    Ok(kerframe_media::VideoEncodeSpec {
        encoder: plan.encoder.clone(),
        width: plan.width,
        height: plan.height,
        fps: plan.fps,
        pixel_format,
        export_alpha: config.export_alpha,
        expected_frames: plan.total_frames,
        user_options,
        internal_options,
    })
}

fn build_native_defaults(
    plan: &ExportPlan,
    config: &ExportConfig,
    family: EncoderFamily,
    codec: CodecFamily,
) -> Result<Vec<String>, RenderError> {
    let mut defaults = Vec::new();
    append_rate_control(
        &mut defaults,
        &config.rate_control,
        family,
        plan.width,
        plan.height,
        plan.fps.as_f64(),
    )?;
    if family == EncoderFamily::Nvenc {
        let custom = config
            .preset
            .as_deref()
            .filter(|preset| *preset != "medium");
        let multipass = if matches!(config.rate_control, RateControl::Cqp { .. }) {
            "disabled"
        } else {
            match config.encoder_speed {
                EncoderSpeed::Fast => "disabled",
                EncoderSpeed::Quality => "qres",
            }
        };
        let (preset, lookahead, bf) = match config.encoder_speed {
            EncoderSpeed::Fast => ("p4", "8", "2"),
            EncoderSpeed::Quality => ("p6", "24", "3"),
        };
        push_args(
            &mut defaults,
            &[
                "-preset",
                preset,
                "-multipass",
                multipass,
                "-rc-lookahead",
                lookahead,
                "-bf",
                bf,
            ],
        );
        match config.encoder_speed {
            EncoderSpeed::Fast => push_args(&mut defaults, &["-spatial-aq", "1"]),
            EncoderSpeed::Quality => {
                push_args(&mut defaults, &["-spatial-aq", "1", "-temporal-aq", "1"]);
            }
        }
        append_preset(&mut defaults, custom, family)?;
    } else {
        append_preset(&mut defaults, config.preset.as_deref(), family)?;
    }
    if let Some(profile) = validate_profile(
        config.profile.as_deref(),
        family,
        codec,
        config.pixel_format,
    )? {
        defaults.extend(["-profile".to_owned(), profile]);
    }
    if let Some(level) = config.level.as_deref().map(str::trim)
        && !level.is_empty()
    {
        defaults.extend(["-level".to_owned(), level.to_owned()]);
    }
    if let KeyframeInterval::Frames(frames) = config.keyframe_interval {
        defaults.extend(["-gop_size".to_owned(), frames.to_string()]);
    }
    if let Some(b_frames) = config.b_frames {
        defaults.extend(["-max_b_frames".to_owned(), b_frames.to_string()]);
    }
    if let Some(lookahead) = config.lookahead_frames {
        defaults.extend(["-rc-lookahead".to_owned(), lookahead.to_string()]);
    }
    if let Some(aq) = config.aq_strength {
        defaults.extend(["-aq-strength".to_owned(), aq.to_string()]);
    }
    if family == EncoderFamily::VideoToolbox {
        push_args(&mut defaults, &["-realtime", "0"]);
    }
    Ok(defaults)
}

fn native_codec_options(
    defaults: &[String],
    config: &ExportConfig,
) -> Result<
    (
        std::collections::BTreeMap<String, String>,
        std::collections::BTreeMap<String, String>,
    ),
    RenderError,
> {
    let (default_pairs, default_tail) = defaults.as_chunks::<2>();
    if !default_tail.is_empty() {
        return Err(RenderError::ExportConfig(
            "internal encoder defaults must be option/value pairs".to_owned(),
        ));
    }
    let mut default_options = std::collections::BTreeMap::new();
    for [key, value] in default_pairs {
        insert_codec_option(&mut default_options, key, value)?;
    }
    if config.b_frames.is_some() {
        default_options.remove("bf");
    }
    let mut user_options = std::collections::BTreeMap::new();
    for (key, value) in &config.encoder_options {
        insert_codec_option(&mut user_options, key, value)?;
    }
    for (key, value) in &mut user_options {
        if let Some(mut defaults) = default_options.remove(key)
            && key.ends_with("-params")
        {
            append_user_params(&mut defaults, value);
            *value = defaults;
        }
    }
    Ok((default_options, user_options))
}
fn is_flags_option(key: &str) -> bool {
    let key = key.trim().trim_start_matches('-').trim_end_matches(":v");
    key.eq_ignore_ascii_case("flags")
}

fn insert_codec_option(
    options: &mut std::collections::BTreeMap<String, String>,
    key: &str,
    value: &str,
) -> Result<(), RenderError> {
    let key = key.trim().trim_start_matches('-').trim_end_matches(":v");
    if key.is_empty()
        || !key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err(RenderError::ExportConfig(format!(
            "invalid native codec option name {key:?}"
        )));
    }
    if is_flags_option(key)
        || matches!(
            key,
            "i" | "f"
                | "vf"
                | "filter_hw_device"
                | "init_hw_device"
                | "pix_fmt"
                | "s"
                | "r"
                | "movflags"
        )
    {
        return Err(RenderError::ExportConfig(format!(
            "{key} is not a native codec option"
        )));
    }
    if key == "q" {
        let quality = value.parse::<i32>().map_err(|_| {
            RenderError::ExportConfig("encoder quality expects an integer".to_owned())
        })?;
        options.insert(
            "global_quality".to_owned(),
            (quality.saturating_mul(118)).to_string(),
        );
        options.insert("flags".to_owned(), "+qscale".to_owned());
    } else {
        options.insert(key.to_owned(), value.to_owned());
    }
    Ok(())
}
