//! Export planning: validates [`ExportConfig`], selects an FFmpeg encoder and builds the exact
//! `ffmpeg` argument vector for the chosen encoder family and rate-control mode.
//!
//! The plan is a pure function of `(Project, ExportConfig)` plus the active FFmpeg build's
//! encoder list (queried through `ffmpeg -hide_banner -encoders` only when `config.encoder` is
//! `None`). [`crate::export::plan_export`] is public so `kerframe-cli` can display or copy the
//! final command before starting an export.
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
//! explicit encoder ids against the requested codec and encoder capabilities. `-an` is always emitted
//! and `-movflags +faststart` is added for `.mp4`/`.m4v`/`.mov` outputs. `encoder_options` and
//! `extra_ffmpeg_args` are appended immediately before the output path.
//!
//! Rate control, preset and profile values are validated and mapped per encoder family; invalid
//! combinations return [`RenderError::ExportConfig`] instead of leaking rejected FFmpeg options.
//!
//! ```
//! use kerframe_core::{CanvasSettings, ColorSpace, ExportConfig, Project, Rational};
//! use kerframe_render::export::plan_export;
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
//!     encoder: Some("libx264".to_owned()),
//!     ..ExportConfig::default()
//! };
//! let plan = plan_export(&project, &config).unwrap();
//! assert_eq!(plan.encoder, "libx264");
//! assert_eq!(plan.total_frames, 1);
//! assert!(plan.ffmpeg_args.contains(&"libx264".to_owned()));
//! ```

use kerframe_core::{
    EncoderSpeed, ExportConfig, ExportPixelFormat, Project, RateControl, Rational, TimeUs,
};
use kerframe_media::{detect_encoders, encoder_capabilities};

use crate::error::RenderError;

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
    /// Output width in pixels (validated even and positive).
    pub width: u32,
    /// Output height in pixels (validated even and positive).
    pub height: u32,
    /// Project frame rate as an exact rational.
    pub fps: Rational,
    /// Timeline start timestamp (microseconds) from `config.range` or `0`.
    pub start_us: TimeUs,
    /// Export duration derived from `config.range` or maximum clip `timeline_end` (microseconds).
    pub duration_us: TimeUs,
    /// Number of frames to render: `ceil(duration * fps)`, at least 1.
    pub total_frames: u64,
    /// Selected FFmpeg encoder id (explicit `config.encoder` or auto-detected).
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
    /// let command = kerframe_render::export::format_command("ffmpeg", &args);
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
}

impl CodecFamily {
    /// Canonical lowercase codec name used by [`kerframe_core::EncoderInfo::codec`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
        }
    }

    /// Parses `ExportConfig::codec` (`h264`, `hevc`, `av1`, plus common aliases).
    pub fn parse(codec: &str) -> Result<Self, RenderError> {
        match codec.trim().to_ascii_lowercase().as_str() {
            "h264" | "avc" | "h.264" => Ok(Self::H264),
            "hevc" | "h265" | "h.265" => Ok(Self::Hevc),
            "av1" => Ok(Self::Av1),
            other => Err(RenderError::ExportConfig(format!(
                "unsupported codec '{other}'; expected h264, hevc or av1"
            ))),
        }
    }

    /// Candidate encoders in priority order for auto-selection (hardware first, then software).
    ///
    /// VAAPI encoders are deliberately excluded: they require an explicit hardware device and
    /// `hwupload` filter setup, so they are only used when `ExportConfig::encoder` explicitly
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
/// let encoders = kerframe_render::export::parse_encoder_list(listing);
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
    let canvas = &project.canvas;
    if canvas.width == 0 || canvas.height == 0 {
        return Err(RenderError::ExportConfig(format!(
            "canvas dimensions must be positive, got {}x{}",
            canvas.width, canvas.height
        )));
    }
    if !canvas.width.is_multiple_of(2) || !canvas.height.is_multiple_of(2) {
        return Err(RenderError::OddDimensions {
            width: canvas.width,
            height: canvas.height,
        });
    }
    if !canvas.fps.is_valid() {
        return Err(RenderError::ExportConfig(
            "canvas fps must be a positive rational with den > 0".to_owned(),
        ));
    }
    config
        .validate()
        .map_err(|error| RenderError::ExportConfig(error.to_string()))?;
    Ok(())
}

fn validate_encoder_capabilities(
    encoder: &str,
    config: &ExportConfig,
    width: u32,
    height: u32,
) -> Result<(), RenderError> {
    if let Some(capabilities) = encoder_capabilities(encoder) {
        capabilities
            .validate_target(
                encoder,
                config.pixel_format,
                config.rate_control.kind(),
                width,
                height,
            )
            .map_err(|error| RenderError::ExportConfig(error.to_string()))?;
    }
    Ok(())
}

/// Validates canvas/config and builds the complete export plan.
pub fn plan_export(project: &Project, config: &ExportConfig) -> Result<ExportPlan, RenderError> {
    validate_project_and_config(project, config)?;

    let codec = CodecFamily::parse(&config.codec)?;
    let encoder = select_encoder(project, config, codec)?;

    let (start_us, end_us) = export_range_us(project, config);
    let duration_us = end_us - start_us;
    let canvas = &project.canvas;
    let total_frames_i64 = canvas.fps.frames_ceil(duration_us).max(1);
    let total_frames = u64::try_from(total_frames_i64).unwrap_or(1).max(1);
    let raw_pixel_format = match config.pixel_format {
        ExportPixelFormat::Nv12 => RawVideoFormat::Nv12,
        ExportPixelFormat::P010le => RawVideoFormat::P010le,
        ExportPixelFormat::Yuv420p => RawVideoFormat::Yuv420p,
        ExportPixelFormat::Yuv420p10le => RawVideoFormat::Yuv420p10le,
    };
    let ffmpeg_args = build_ffmpeg_args(project, config, &encoder, codec, raw_pixel_format)?;
    Ok(ExportPlan {
        width: canvas.width,
        height: canvas.height,
        fps: canvas.fps,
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
    if let Some(explicit) = &config.encoder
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
        "no available encoder for codec {} (checked: {}); pass ExportConfig.encoder explicitly or install an FFmpeg build with one of these encoders",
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
    detected: &[kerframe_core::EncoderInfo],
) -> Result<String, RenderError> {
    select_encoder_from_detected_for(config, codec, detected, 0, 0)
}

fn select_encoder_from_detected_for(
    config: &ExportConfig,
    codec: CodecFamily,
    detected: &[kerframe_core::EncoderInfo],
    width: u32,
    height: u32,
) -> Result<String, RenderError> {
    let available: Vec<String> = detected
        .iter()
        .filter(|info| {
            info.available
                && info.codec.eq_ignore_ascii_case(codec.as_str())
                && !info.id.ends_with("_vaapi")
                && info
                    .capabilities
                    .validate_target(
                        &info.id,
                        config.pixel_format,
                        config.rate_control.kind(),
                        width,
                        height,
                    )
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
    if let Some(explicit) = &config.encoder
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
    let encoder = validate_explicit_encoder(encoder, codec)?;
    let encoder = encoder.as_str();
    let canvas = &project.canvas;
    validate_encoder_capabilities(encoder, config, canvas.width, canvas.height)?;
    let fps = canvas.fps;
    let family = encoder_family(encoder, codec);
    let fps_f64 = fps.as_f64();
    let is_vaapi = family == EncoderFamily::Vaapi;
    let mut args: Vec<String> = Vec::new();

    push_args(
        &mut args,
        &["-y", "-hide_banner", "-loglevel", "error", "-nostats"],
    );
    if is_vaapi {
        let init_device = format!("vaapi=va:{}", resolve_vaapi_device());
        push_args(
            &mut args,
            &[
                "-init_hw_device",
                init_device.as_str(),
                "-filter_hw_device",
                VAAPI_FILTER_DEVICE,
            ],
        );
    }
    push_args(
        &mut args,
        &[
            "-f",
            "rawvideo",
            "-pix_fmt",
            raw_pixel_format.as_str(),
            "-s",
        ],
    );
    args.push(format!("{}x{}", canvas.width, canvas.height));
    push_args(&mut args, &["-r"]);
    args.push(format!("{}/{}", fps.num, fps.den));
    push_args(
        &mut args,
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
    push_args(&mut args, &["-i", "pipe:0", "-an", "-c:v", encoder]);

    append_rate_control(
        &mut args,
        &config.rate_control,
        family,
        canvas.width,
        canvas.height,
        fps_f64,
    )?;
    append_preset(&mut args, config.preset.as_deref(), family)?;
    if config.encoder_speed == EncoderSpeed::Quality && family == EncoderFamily::Nvenc {
        if config.preset.is_none() && !has_encoder_option(&config.encoder_options, "preset") {
            push_args(&mut args, &["-preset", "p6"]);
        }
        if !has_encoder_option(&config.encoder_options, "multipass") {
            let multipass = if matches!(config.rate_control, RateControl::Cqp { .. }) {
                "disabled"
            } else {
                "qres"
            };
            push_args(&mut args, &["-multipass", multipass]);
        }
        if !has_encoder_option(&config.encoder_options, "rc-lookahead") {
            push_args(&mut args, &["-rc-lookahead", "24"]);
        }
    }
    if let Some(profile) = validate_profile(
        config.profile.as_deref(),
        family,
        codec,
        config.pixel_format,
    )? {
        args.push("-profile:v".to_owned());
        args.push(profile);
    }
    if is_vaapi {
        let filter = match config.pixel_format {
            ExportPixelFormat::Nv12 | ExportPixelFormat::Yuv420p => "format=nv12,hwupload",
            ExportPixelFormat::P010le | ExportPixelFormat::Yuv420p10le => "format=p010le,hwupload",
        };
        push_args(&mut args, &["-vf", filter]);
    } else {
        push_args(&mut args, &["-pix_fmt", config.pixel_format.as_str()]);
    }
    push_args(
        &mut args,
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
    if has_mp4_family_extension(&config.output_path) {
        push_args(&mut args, &["-movflags", "+faststart"]);
    }
    for (key, value) in &config.encoder_options {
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
        args.push(flag);
        if !value.is_empty() {
            args.push(value.clone());
        }
    }
    for extra in &config.extra_ffmpeg_args {
        if extra.trim().starts_with('-') && is_flags_option(extra) {
            return Err(RenderError::ExportConfig(
                "flags is not a native codec option".to_owned(),
            ));
        }
        args.push(extra.clone());
    }
    args.push(config.output_path.clone());
    Ok(args)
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

fn has_mp4_family_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".mp4") || lower.ends_with(".m4v") || lower.ends_with(".mov")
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
    match rate_control {
        RateControl::Crf { value } => {
            if !value.is_finite() || *value < 0.0 {
                return Err(RenderError::ExportConfig(format!(
                    "CRF value must be finite and non-negative, got {value}"
                )));
            }
            let max = max_crf(family);
            if *value > max {
                return Err(RenderError::ExportConfig(format!(
                    "CRF value {value} is out of range 0..={max} for encoder family {family:?}"
                )));
            }
            let crf_text = format_rate_value(*value)?;
            let crf_qp = value.round().clamp(0.0, 51.0) as u32;
            match family {
                EncoderFamily::Libx264
                | EncoderFamily::Libx265
                | EncoderFamily::Libsvtav1
                | EncoderFamily::Generic(_) => {
                    args.push("-crf".to_owned());
                    args.push(crf_text);
                }
                EncoderFamily::Libopenh264 => {
                    args.push("-b:v".to_owned());
                    args.push(format!(
                        "{}k",
                        estimated_bitrate_kbps(width, height, fps, *value)
                    ));
                }
                EncoderFamily::VideoToolbox => {
                    let quality = (100.0 - value * 2.0).round().clamp(1.0, 100.0);
                    args.push("-q:v".to_owned());
                    args.push(format!("{quality}"));
                }
                EncoderFamily::Nvenc => {
                    args.push("-rc".to_owned());
                    args.push("vbr".to_owned());
                    args.push("-cq".to_owned());
                    args.push(crf_text);
                    args.push("-b:v".to_owned());
                    args.push("0".to_owned());
                }
                EncoderFamily::Amf => {
                    args.push("-rc".to_owned());
                    args.push("cqp".to_owned());
                    args.push("-qp_i".to_owned());
                    args.push(crf_qp.to_string());
                    args.push("-qp_p".to_owned());
                    args.push(crf_qp.to_string());
                }
                EncoderFamily::Qsv | EncoderFamily::Vaapi => {
                    args.push("-global_quality".to_owned());
                    args.push(crf_text);
                }
            }
        }
        RateControl::Vbr {
            bitrate_kbps,
            max_bitrate_kbps,
        } => {
            if *bitrate_kbps == 0 {
                return Err(RenderError::ExportConfig(
                    "VBR bitrate_kbps must be greater than zero".to_owned(),
                ));
            }
            if let Some(max) = max_bitrate_kbps
                && *max == 0
            {
                return Err(RenderError::ExportConfig(
                    "VBR max_bitrate_kbps must be greater than zero when set".to_owned(),
                ));
            }
            match family {
                EncoderFamily::Nvenc | EncoderFamily::Amf => {
                    args.push("-rc".to_owned());
                    args.push(if family == EncoderFamily::Nvenc {
                        "vbr".to_owned()
                    } else {
                        "vbr_peak".to_owned()
                    });
                }
                _ => {}
            }
            args.push("-b:v".to_owned());
            args.push(format!("{bitrate_kbps}k"));
            if let Some(max) = max_bitrate_kbps {
                args.push("-maxrate".to_owned());
                args.push(format!("{max}k"));
                args.push("-bufsize".to_owned());
                args.push(format!("{}k", max.saturating_mul(2)));
            }
        }
        RateControl::Cqp { qp } => {
            let max = max_qp(family);
            if *qp > max {
                return Err(RenderError::ExportConfig(format!(
                    "CQP qp must be within 0..={max} for encoder family {family:?}, got {qp}"
                )));
            }
            match family {
                EncoderFamily::Libx264
                | EncoderFamily::Libx265
                | EncoderFamily::Libsvtav1
                | EncoderFamily::Vaapi
                | EncoderFamily::Generic(_) => {
                    args.push("-qp".to_owned());
                    args.push(qp.to_string());
                }
                EncoderFamily::Libopenh264 => {
                    args.push("-b:v".to_owned());
                    args.push(format!(
                        "{}k",
                        estimated_bitrate_kbps(width, height, fps, *qp as f32 + 6.0)
                    ));
                }
                EncoderFamily::VideoToolbox => {
                    let quality = (100.0 - *qp as f32 * 2.0).round().clamp(1.0, 100.0);
                    args.push("-q:v".to_owned());
                    args.push(format!("{quality}"));
                }
                EncoderFamily::Nvenc => {
                    args.push("-rc".to_owned());
                    args.push("constqp".to_owned());
                    args.push("-qp".to_owned());
                    args.push(qp.to_string());
                }
                EncoderFamily::Amf => {
                    args.push("-rc".to_owned());
                    args.push("cqp".to_owned());
                    args.push("-qp_i".to_owned());
                    args.push(qp.to_string());
                    args.push("-qp_p".to_owned());
                    args.push(qp.to_string());
                }
                EncoderFamily::Qsv => {
                    // FFmpeg QSV wrappers do not accept `-rc/-qp_i/-qp_p`; global_quality is the
                    // valid quality-driven control exposed by QSV encoders.
                    args.push("-global_quality".to_owned());
                    args.push(qp.to_string());
                }
            }
        }
    }
    Ok(())
}

fn profile_allowed(family: EncoderFamily, codec: CodecFamily) -> &'static [&'static str] {
    match family {
        // The export pipeline always feeds 4:2:0 (8-bit or 10-bit), so 4:2:2/4:4:4 H.264/HEVC
        // profiles and 4:4:4 AV1 profiles are rejected as impossible for this renderer.
        EncoderFamily::Libx264 => &["baseline", "main", "high", "high10"],
        EncoderFamily::Libx265 => &["main", "main10", "mainstillpicture"],
        EncoderFamily::Libsvtav1 => &["main"],
        EncoderFamily::Libopenh264 => &[],
        EncoderFamily::VideoToolbox => match codec {
            CodecFamily::H264 => &["baseline", "main", "high"],
            CodecFamily::Hevc => &["main", "main10"],
            CodecFamily::Av1 => &["main"],
        },
        EncoderFamily::Nvenc => match codec {
            CodecFamily::H264 => &["baseline", "main", "high"],
            CodecFamily::Hevc => &["main", "main10"],
            CodecFamily::Av1 => &["main"],
        },
        EncoderFamily::Amf => match codec {
            CodecFamily::H264 => &["baseline", "main", "high", "constrained_baseline"],
            CodecFamily::Hevc => &["main", "main10"],
            CodecFamily::Av1 => &["main"],
        },
        EncoderFamily::Qsv => match codec {
            CodecFamily::H264 => &["baseline", "main", "high"],
            CodecFamily::Hevc => &["main", "main10"],
            CodecFamily::Av1 => &["main"],
        },
        EncoderFamily::Vaapi => match codec {
            CodecFamily::H264 => &["constrained_baseline", "main", "high"],
            CodecFamily::Hevc => &["main", "main10"],
            CodecFamily::Av1 => &["main"],
        },
        EncoderFamily::Generic(c) => match c {
            CodecFamily::H264 => &["baseline", "main", "high"],
            CodecFamily::Hevc => &["main", "main10"],
            CodecFamily::Av1 => &["main"],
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
    if (lower == "main10" || lower == "high10") && !pixel_format.is_10bit() {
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
pub(super) fn native_video_spec(
    plan: &ExportPlan,
    config: &ExportConfig,
) -> Result<kerframe_media::VideoEncodeSpec, RenderError> {
    let codec = CodecFamily::parse(&config.codec)?;
    let family = encoder_family(&plan.encoder, codec);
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
        if config.encoder_speed == EncoderSpeed::Quality {
            push_args(&mut defaults, &["-spatial-aq", "1", "-temporal-aq", "1"]);
        } else {
            push_args(&mut defaults, &["-spatial-aq", "1"]);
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
    let mut user_options = std::collections::BTreeMap::new();
    for (key, value) in &config.encoder_options {
        insert_codec_option(&mut user_options, key, value)?;
    }
    // Old saved projects may still use the CLI option vector. Restrict its
    // interpretation to literal codec key/value pairs; never parse a command.
    let (legacy, suffix) = config.extra_ffmpeg_args.as_chunks::<2>();
    if !suffix.is_empty() {
        return Err(RenderError::ExportConfig(
            "legacy ffmpeg arguments must be codec option/value pairs; use encoder_options"
                .to_owned(),
        ));
    }
    for [key, value] in legacy {
        if !key.starts_with('-') {
            return Err(RenderError::ExportConfig(
                "legacy ffmpeg arguments must start with a codec option name".to_owned(),
            ));
        }
        insert_codec_option(&mut user_options, key, value)?;
    }
    let internal_options = default_options
        .into_iter()
        .filter(|(key, _)| !user_options.contains_key(key))
        .collect();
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
        expected_frames: plan.total_frames,
        user_options,
        internal_options,
    })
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
