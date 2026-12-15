//! Export planning: validates [`ExportConfig`], selects an FFmpeg encoder and builds the exact
//! `ffmpeg` argument vector for the chosen encoder family and rate-control mode.
//!
//! The plan is a pure function of `(Project, ExportConfig)` plus the active FFmpeg build's
//! encoder list (queried through `ffmpeg -hide_banner -encoders` only when `config.encoder` is
//! `None`). [`crate::export::plan_export`] is public so `kerframe-cli` can display or copy the
//! final command before starting an export.
//!
//! Raw video layout piped to `ffmpeg` stdin:
//! - `ExportPixelFormat::Yuv420p` -> `nv12` from the GPU NV12 output pass;
//! - `ExportPixelFormat::Yuv420p10le` -> `yuv420p10le` from the GPU 10-bit planar output pass.
//!
//! Always emitted input-side rawvideo color flags BEFORE `-i` (`-color_range tv -colorspace
//! bt709 -color_primaries bt709 -color_trc bt709`) so FFmpeg treats the raw BT.709 limited
//! planar stream as already in the target colorspace instead of auto-inserting an unknown→bt709
//! scale conversion. Matching output flags are emitted after the video options:
//! `-colorspace bt709`, `-color_primaries bt709`, `-color_trc bt709`, `-color_range tv`.
//! Software encoders (and all non-VAAPI hardware wrappers) emit `-pix_fmt yuv420p|yuv420p10le`;
//! explicit VAAPI encoders upload frames with `-vf format=nv12,hwupload` (8-bit) or
//! `-vf format=p010le,hwupload` (10-bit) through the first discovered `/dev/dri/renderD*` node
//! (falling back to `/dev/dri/renderD128` only when planning without any visible node). VAAPI is
//! never auto-selected because it requires an explicit device configuration. Auto encoder
//! selection uses `kerframe_media::detect_encoders` functional one-frame probes and validates
//! explicit encoder ids against the requested codec. `-an` is always emitted and `-movflags +faststart` is added
//! for `.mp4`/`.m4v`/`.mov` outputs. `extra_ffmpeg_args` are appended immediately before the
//! output path.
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

use std::process::Command;

use kerframe_core::{ExportConfig, ExportPixelFormat, Project, RateControl, Rational, TimeUs};
use kerframe_media::detect_encoders;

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
    /// 10-bit BT.709 limited planar YUV 4:2:0, 16-bit little-endian samples.
    Yuv420p10le,
}

impl RawVideoFormat {
    /// FFmpeg `-pix_fmt` name of the raw stdin stream.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nv12 => "nv12",
            Self::Yuv420p10le => "yuv420p10le",
        }
    }
}

/// Resolved export plan: dimensions, frame count, selected encoder and final FFmpeg arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportPlan {
    /// Output width in pixels (validated even and positive).
    pub width: u32,
    /// Output height in pixels (validated even and positive).
    pub height: u32,
    /// Project frame rate as an exact rational.
    pub fps: Rational,
    /// Project duration derived from the maximum clip `timeline_end` (microseconds).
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
            Self::Av1 => &["av1_nvenc", "av1_amf", "av1_qsv", "libsvtav1"],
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

/// Lists encoder identifiers reported by the active `ffmpeg` binary.
pub fn available_encoders() -> Result<Vec<String>, RenderError> {
    let output = Command::new(FFMPEG_PROGRAM)
        .args(["-hide_banner", "-encoders"])
        .output()
        .map_err(|error| {
            RenderError::EncoderUnavailable(format!(
                "could not run `{FFMPEG_PROGRAM} -encoders`: {error}"
            ))
        })?;
    if !output.status.success() {
        return Err(RenderError::EncoderUnavailable(format!(
            "`{FFMPEG_PROGRAM} -encoders` exited with {}",
            output.status
        )));
    }
    Ok(parse_encoder_list(&String::from_utf8_lossy(&output.stdout)))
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
    Ok(())
}

/// Validates canvas/config and builds the complete export plan.
pub fn plan_export(project: &Project, config: &ExportConfig) -> Result<ExportPlan, RenderError> {
    validate_project_and_config(project, config)?;

    let codec = CodecFamily::parse(&config.codec)?;
    let encoder = select_encoder(config, codec)?;

    let duration_us = project_duration_us(project);
    let canvas = &project.canvas;
    let total_frames_i64 = canvas.fps.frames_ceil(duration_us).max(1);
    let total_frames = u64::try_from(total_frames_i64).unwrap_or(1).max(1);
    let raw_pixel_format = match config.pixel_format {
        ExportPixelFormat::Yuv420p => RawVideoFormat::Nv12,
        ExportPixelFormat::Yuv420p10le => RawVideoFormat::Yuv420p10le,
    };
    let ffmpeg_args = build_ffmpeg_args(project, config, &encoder, codec, raw_pixel_format)?;
    Ok(ExportPlan {
        width: canvas.width,
        height: canvas.height,
        fps: canvas.fps,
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
fn select_encoder_from_detected(
    config: &ExportConfig,
    codec: CodecFamily,
    detected: &[kerframe_core::EncoderInfo],
) -> Result<String, RenderError> {
    let available: Vec<String> = detected
        .iter()
        .filter(|info| {
            info.available
                && info.codec.eq_ignore_ascii_case(codec.as_str())
                && !info.id.ends_with("_vaapi")
        })
        .map(|info| info.id.clone())
        .collect();
    select_encoder_from_available(config, codec, &available)
}

fn select_encoder(config: &ExportConfig, codec: CodecFamily) -> Result<String, RenderError> {
    if let Some(explicit) = &config.encoder
        && !explicit.trim().is_empty()
    {
        return validate_explicit_encoder(explicit, codec);
    }
    let detected = detect_encoders();
    select_encoder_from_detected(config, codec, &detected)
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
            ExportPixelFormat::Yuv420p => "format=nv12,hwupload",
            ExportPixelFormat::Yuv420p10le => "format=p010le,hwupload",
        };
        push_args(&mut args, &["-vf", filter]);
    } else {
        let output_pix_fmt = match config.pixel_format {
            ExportPixelFormat::Yuv420p => "yuv420p",
            ExportPixelFormat::Yuv420p10le => "yuv420p10le",
        };
        push_args(&mut args, &["-pix_fmt", output_pix_fmt]);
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
    for extra in &config.extra_ffmpeg_args {
        args.push(extra.clone());
    }
    args.push(config.output_path.clone());
    Ok(args)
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
    if (lower == "main10" || lower == "high10") && pixel_format != ExportPixelFormat::Yuv420p10le {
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
            if !qsv_presets().contains(&lower.as_str()) {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported QSV preset '{raw}'; supported: {}",
                    qsv_presets().join(", ")
                )));
            }
            args.push("-preset".to_owned());
            args.push(lower);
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
mod tests {
    use super::*;
    use kerframe_core::{CanvasSettings, ColorSpace, ExportConfig, Project, Rational};

    const SAMPLE_ENCODERS: &str = "Encoders:\n ------\n V..... = Video\n ------\n V....D libx264              libx264 H.264\n V....D h264_videotoolbox    VideoToolbox H.264\n V..... libsvtav1            SVT-AV1\n A..... aac                  AAC\n ------";

    fn sample_project(width: u32, height: u32, fps: Rational, duration_us: TimeUs) -> Project {
        let mut project = Project::new(CanvasSettings {
            width,
            height,
            fps,
            sample_rate: 48_000,
            color_space: ColorSpace::Bt709,
        });
        project.timeline.tracks.push(kerframe_core::Track {
            id: kerframe_core::TrackId::from("t1"),
            kind: kerframe_core::TrackKind::Video,
            name: "V1".to_owned(),
            clips: vec![kerframe_core::Clip::new_media(
                kerframe_core::ClipId::from("c1"),
                kerframe_core::AssetId::from("a1"),
                0,
                0,
                duration_us,
            )],
            mute: false,
            solo: false,
        });
        project
    }

    fn config_for(codec: &str, encoder: &str) -> ExportConfig {
        ExportConfig {
            output_path: "out.mp4".to_owned(),
            codec: codec.to_owned(),
            encoder: Some(encoder.to_owned()),
            ..ExportConfig::default()
        }
    }

    #[test]
    fn parses_encoder_listing_and_skips_audio_and_headers() {
        let encoders = parse_encoder_list(SAMPLE_ENCODERS);
        assert!(encoders.contains(&"libx264".to_owned()));
        assert!(encoders.contains(&"h264_videotoolbox".to_owned()));
        assert!(encoders.contains(&"libsvtav1".to_owned()));
        assert!(!encoders.contains(&"Video".to_owned()));
        assert!(!encoders.contains(&"Encoders:".to_owned()));
    }

    #[test]
    fn duration_and_frame_count_use_ceil_and_minimum_one() {
        let empty = Project::new(CanvasSettings {
            width: 320,
            height: 180,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: ColorSpace::Bt709,
        });
        let plan = plan_export(&empty, &config_for("h264", "libx264")).unwrap();
        assert_eq!(plan.total_frames, 1);
        assert_eq!(
            plan.duration_us,
            project_duration_us(&empty).max(0),
            "empty timeline duration is 0"
        );

        let project = sample_project(320, 180, Rational::new(30, 1), 333_333);
        let plan = plan_export(&project, &config_for("h264", "libx264")).unwrap();
        assert_eq!(plan.duration_us, 333_333);
        assert_eq!(plan.total_frames, 10);

        let ntsc = sample_project(320, 180, Rational::new(30000, 1001), 1_000_000);
        let plan = plan_export(&ntsc, &config_for("h264", "libx264")).unwrap();
        assert_eq!(plan.total_frames, 30);
    }

    #[test]
    fn libx264_args_include_color_flags_rate_control_and_extra_args() {
        let project = sample_project(320, 180, Rational::new(30, 1), 333_333);
        let mut config = config_for("h264", "libx264");
        config.rate_control = RateControl::Crf { value: 18.0 };
        config.preset = Some("fast".to_owned());
        config.profile = Some("high".to_owned());
        config.extra_ffmpeg_args = vec!["-tune".to_owned(), "film".to_owned()];
        let plan = plan_export(&project, &config).unwrap();
        let args = &plan.ffmpeg_args;
        let joined = args.join(" ");
        assert!(
            joined.contains(
                "-f rawvideo -pix_fmt nv12 -s 320x180 -r 30/1 -color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709 -i pipe:0 -an -c:v libx264"
            ),
            "{joined}"
        );
        assert!(joined.contains("-crf 18"));
        assert!(joined.contains("-preset fast"));
        assert!(joined.contains("-profile:v high"));
        assert!(joined.contains("-pix_fmt yuv420p"));
        assert!(
            joined.contains(
                "-colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv"
            )
        );
        assert!(joined.contains("-movflags +faststart"));
        assert!(joined.contains("-tune film out.mp4"));
        assert_eq!(args.last().map(String::as_str), Some("out.mp4"));

        config.pixel_format = ExportPixelFormat::Yuv420p10le;
        let plan = plan_export(&project, &config).unwrap();
        let joined = plan.ffmpeg_args.join(" ");
        assert!(joined.contains("-f rawvideo -pix_fmt yuv420p10le"));
        assert!(joined.contains("-pix_fmt yuv420p10le"));
    }

    #[test]
    fn encoder_family_rate_control_and_preset_mapping() {
        let project = sample_project(1920, 1080, Rational::new(30, 1), 1_000_000);
        let matrix = [
            ("hevc", "libx265", RateControl::Cqp { qp: 20 }),
            (
                "hevc",
                "hevc_videotoolbox",
                RateControl::Crf { value: 20.0 },
            ),
            ("hevc", "hevc_nvenc", RateControl::Crf { value: 21.0 }),
            (
                "h264",
                "h264_amf",
                RateControl::Vbr {
                    bitrate_kbps: 6000,
                    max_bitrate_kbps: Some(8000),
                },
            ),
            ("h264", "h264_qsv", RateControl::Crf { value: 23.0 }),
            ("h264", "h264_vaapi", RateControl::Cqp { qp: 24 }),
            ("av1", "libsvtav1", RateControl::Crf { value: 30.0 }),
            ("h264", "libopenh264", RateControl::Crf { value: 18.0 }),
        ];
        for (codec, encoder, rate) in matrix {
            let mut config = config_for(codec, encoder);
            config.rate_control = rate;
            config.preset = Some("slow".to_owned());
            let plan = plan_export(&project, &config).unwrap();
            let joined = plan.ffmpeg_args.join(" ");
            assert!(joined.contains("-c:v"), "{encoder}: missing encoder flag");
            assert!(joined.contains("-colorspace bt709"), "{encoder}");
            assert!(joined.contains("-color_range tv"), "{encoder}");
            match encoder {
                "hevc_nvenc" => {
                    assert!(joined.contains("-rc vbr -cq 21 -b:v 0"), "{joined}");
                    assert!(joined.contains("-preset p6"), "{joined}");
                }
                "hevc_videotoolbox" => assert!(joined.contains("-q:v 60"), "{joined}"),
                "h264_amf" => {
                    assert!(
                        joined.contains("-rc vbr_peak -b:v 6000k -maxrate 8000k -bufsize 16000k"),
                        "{joined}"
                    );
                    assert!(joined.contains("-quality quality"), "{joined}");
                }
                "h264_qsv" => assert!(
                    joined.contains("-global_quality 23 -preset slow"),
                    "{joined}"
                ),
                "h264_vaapi" => assert!(joined.contains("-qp 24"), "{joined}"),
                "libsvtav1" => assert!(joined.contains("-crf 30 -preset 4"), "{joined}"),
                "libopenh264" => assert!(
                    joined.contains("-b:v") && !joined.contains("-crf"),
                    "{joined}"
                ),
                "libx265" => assert!(joined.contains("-qp 20 -preset slow"), "{joined}"),
                other => panic!("unexpected encoder {other}"),
            }
        }
    }

    #[test]
    fn rejects_odd_canvas_empty_path_and_bad_rate_control() {
        let mut project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
        let config = config_for("h264", "libx264");

        let mut empty_path = config.clone();
        empty_path.output_path = "  ".to_owned();
        assert!(matches!(
            plan_export(&project, &empty_path),
            Err(RenderError::ExportConfig(_))
        ));

        let mut bad_codec = config.clone();
        bad_codec.codec = "vp9".to_owned();
        assert!(matches!(
            plan_export(&project, &bad_codec),
            Err(RenderError::ExportConfig(_))
        ));

        let mut bad_rate = config.clone();
        bad_rate.rate_control = RateControl::Vbr {
            bitrate_kbps: 0,
            max_bitrate_kbps: None,
        };
        assert!(matches!(
            plan_export(&project, &bad_rate),
            Err(RenderError::ExportConfig(_))
        ));

        let mut bad_qp = config.clone();
        bad_qp.rate_control = RateControl::Cqp { qp: 99 };
        assert!(matches!(
            plan_export(&project, &bad_qp),
            Err(RenderError::ExportConfig(_))
        ));

        project.canvas.width = 321;
        assert!(matches!(
            plan_export(&project, &config),
            Err(RenderError::OddDimensions {
                width: 321,
                height: 180
            })
        ));
    }

    #[test]
    fn mkv_output_omits_faststart() {
        let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
        let mut config = config_for("h264", "libx264");
        config.output_path = "out.mkv".to_owned();
        let plan = plan_export(&project, &config).unwrap();
        assert!(!plan.ffmpeg_args.iter().any(|arg| arg == "+faststart"));
    }

    #[test]
    fn input_color_flags_precede_input_and_output_flags_are_retained() {
        let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
        for (codec, encoder) in [("h264", "libx264"), ("hevc", "libx265")] {
            for pixel_format in [ExportPixelFormat::Yuv420p, ExportPixelFormat::Yuv420p10le] {
                let mut config = config_for(codec, encoder);
                config.pixel_format = pixel_format;
                let plan = plan_export(&project, &config).unwrap();
                let args = &plan.ffmpeg_args;
                let input_index = args.iter().position(|arg| arg == "-i").unwrap();
                for flag in [
                    "-color_range",
                    "-colorspace",
                    "-color_primaries",
                    "-color_trc",
                ] {
                    let input_pos = args[..input_index]
                        .iter()
                        .position(|arg| arg == flag)
                        .unwrap_or_else(|| panic!("{flag} missing before -i in {args:?}"));
                    assert!(input_pos + 1 < input_index);
                    let expected_value = if flag == "-color_range" {
                        "tv"
                    } else {
                        "bt709"
                    };
                    assert_eq!(args[input_pos + 1], expected_value);
                    let output_pos = args[input_index..]
                        .iter()
                        .position(|arg| arg == flag)
                        .map(|pos| pos + input_index)
                        .unwrap_or_else(|| panic!("{flag} missing after -i in {args:?}"));
                    assert!(output_pos > input_index);
                }
            }
        }
    }

    #[test]
    fn build_ffmpeg_args_validates_dimensions_and_output_path() {
        let config = config_for("h264", "libx264");
        let mut project = sample_project(321, 180, Rational::new(30, 1), 1_000_000);
        assert!(matches!(
            build_ffmpeg_args(
                &project,
                &config,
                "libx264",
                CodecFamily::H264,
                RawVideoFormat::Nv12
            ),
            Err(RenderError::OddDimensions {
                width: 321,
                height: 180
            })
        ));
        project.canvas.width = 0;
        assert!(matches!(
            build_ffmpeg_args(
                &project,
                &config,
                "libx264",
                CodecFamily::H264,
                RawVideoFormat::Nv12
            ),
            Err(RenderError::ExportConfig(_))
        ));
        let mut zero_height = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
        zero_height.canvas.height = 0;
        assert!(matches!(
            build_ffmpeg_args(
                &zero_height,
                &config,
                "libx264",
                CodecFamily::H264,
                RawVideoFormat::Nv12
            ),
            Err(RenderError::ExportConfig(_))
        ));
        let mut bad_path = config;
        bad_path.output_path = "   ".to_owned();
        let valid = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
        assert!(matches!(
            build_ffmpeg_args(
                &valid,
                &bad_path,
                "libx264",
                CodecFamily::H264,
                RawVideoFormat::Nv12
            ),
            Err(RenderError::ExportConfig(_))
        ));
    }

    #[test]
    fn qsv_rate_control_never_emits_amf_options() {
        let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
        let cases = [
            (RateControl::Crf { value: 23.0 }, "-global_quality 23"),
            (RateControl::Cqp { qp: 24 }, "-global_quality 24"),
            (
                RateControl::Vbr {
                    bitrate_kbps: 4000,
                    max_bitrate_kbps: Some(6000),
                },
                "-b:v 4000k -maxrate 6000k -bufsize 12000k",
            ),
        ];
        for (rate, expected) in cases {
            let mut config = config_for("h264", "h264_qsv");
            config.rate_control = rate;
            config.preset = Some("slow".to_owned());
            let plan = plan_export(&project, &config).unwrap();
            let joined = plan.ffmpeg_args.join(" ");
            assert!(joined.contains(expected), "{joined}");
            assert!(
                !joined.contains("-rc "),
                "QSV must not receive -rc: {joined}"
            );
            assert!(
                !joined.contains("-qp_i"),
                "QSV must not receive -qp_i: {joined}"
            );
            assert!(
                !joined.contains("-qp_p"),
                "QSV must not receive -qp_p: {joined}"
            );
        }
    }

    #[test]
    fn vaapi_is_never_auto_selected_and_explicit_args_upload_hardware_frames() {
        for codec in [CodecFamily::H264, CodecFamily::Hevc, CodecFamily::Av1] {
            for candidate in codec.candidates() {
                assert!(
                    !candidate.contains("vaapi"),
                    "{codec:?} auto candidates must exclude VAAPI, found {candidate}"
                );
            }
        }
        let available = vec![
            "h264_vaapi".to_owned(),
            "hevc_vaapi".to_owned(),
            "libx264".to_owned(),
        ];
        let auto_config = ExportConfig {
            output_path: "out.mp4".to_owned(),
            codec: "h264".to_owned(),
            encoder: None,
            ..ExportConfig::default()
        };
        assert_eq!(
            select_encoder_from_available(&auto_config, CodecFamily::H264, &available).unwrap(),
            "libx264"
        );
        let explicit_vaapi = ExportConfig {
            encoder: Some("h264_vaapi".to_owned()),
            ..config_for("h264", "h264_vaapi")
        };
        assert_eq!(
            select_encoder_from_available(&explicit_vaapi, CodecFamily::H264, &available).unwrap(),
            "h264_vaapi"
        );

        let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
        let mut config = config_for("h264", "h264_vaapi");
        config.rate_control = RateControl::Cqp { qp: 24 };
        let plan = plan_export(&project, &config).unwrap();
        let joined = plan.ffmpeg_args.join(" ");
        assert!(joined.contains("-init_hw_device vaapi=va:"), "{joined}");
        assert!(joined.contains("-filter_hw_device va"), "{joined}");
        assert!(joined.contains("-vf format=nv12,hwupload"), "{joined}");
        assert!(joined.contains("-qp 24"), "{joined}");
        assert!(!joined.contains("-pix_fmt yuv420p"), "{joined}");

        let mut config10 = config_for("hevc", "hevc_vaapi");
        config10.pixel_format = ExportPixelFormat::Yuv420p10le;
        config10.rate_control = RateControl::Crf { value: 24.0 };
        let plan10 = plan_export(&project, &config10).unwrap();
        let joined10 = plan10.ffmpeg_args.join(" ");
        assert!(joined10.contains("-pix_fmt yuv420p10le"), "{joined10}");
        assert!(
            joined10.contains("-vf format=p010le,hwupload"),
            "{joined10}"
        );
        assert!(joined10.contains("-global_quality 24"), "{joined10}");
    }

    #[test]
    fn profile_preset_and_rate_control_validation_table() {
        let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

        // HEVC encoders must reject H.264's `high` profile.
        for encoder in [
            "libx265",
            "hevc_nvenc",
            "hevc_qsv",
            "hevc_vaapi",
            "hevc_amf",
        ] {
            let mut config = config_for("hevc", encoder);
            config.profile = Some("high".to_owned());
            config.preset = Some("slow".to_owned());
            assert!(
                matches!(
                    plan_export(&project, &config),
                    Err(RenderError::ExportConfig(_))
                ),
                "{encoder} must reject profile high"
            );
            config.profile = Some("main".to_owned());
            assert!(plan_export(&project, &config).is_ok(), "{encoder} main");
        }

        // libx264 valid profiles are accepted and emitted canonically.
        for profile in ["baseline", "main", "high"] {
            let mut config = config_for("h264", "libx264");
            config.profile = Some(profile.to_owned());
            let plan = plan_export(&project, &config).unwrap();
            assert!(
                plan.ffmpeg_args
                    .windows(2)
                    .any(|pair| pair == ["-profile:v", profile]),
                "missing -profile:v {profile} in {:?}",
                plan.ffmpeg_args
            );
        }
        // 10-bit profiles require 10-bit pixel format; 4:2:2/4:4:4 and AV1 high/professional
        // profiles are impossible with the fixed 4:2:0 pipeline.
        for (codec, encoder, profile, pixel_format) in [
            ("h264", "libx264", "high10", ExportPixelFormat::Yuv420p),
            ("h264", "libx264", "high422", ExportPixelFormat::Yuv420p10le),
            ("h264", "libx264", "high444", ExportPixelFormat::Yuv420p10le),
            ("hevc", "libx265", "main10", ExportPixelFormat::Yuv420p),
            ("av1", "libsvtav1", "high", ExportPixelFormat::Yuv420p),
            (
                "av1",
                "libsvtav1",
                "professional",
                ExportPixelFormat::Yuv420p10le,
            ),
            (
                "hevc",
                "hevc_videotoolbox",
                "main10",
                ExportPixelFormat::Yuv420p,
            ),
        ] {
            let mut config = config_for(codec, encoder);
            config.profile = Some(profile.to_owned());
            config.pixel_format = pixel_format;
            assert!(
                matches!(
                    plan_export(&project, &config),
                    Err(RenderError::ExportConfig(_))
                ),
                "{encoder} must reject profile {profile} with {pixel_format:?}"
            );
        }
        let mut ten_bit = config_for("hevc", "libx265");
        ten_bit.profile = Some("main10".to_owned());
        ten_bit.pixel_format = ExportPixelFormat::Yuv420p10le;
        assert!(plan_export(&project, &ten_bit).is_ok());
        let mut ten_bit_x264 = config_for("h264", "libx264");
        ten_bit_x264.profile = Some("high10".to_owned());
        ten_bit_x264.pixel_format = ExportPixelFormat::Yuv420p10le;
        assert!(plan_export(&project, &ten_bit_x264).is_ok());

        // Invalid presets are rejected per family.
        for (codec, encoder, preset) in [
            ("h264", "libx264", "bogus"),
            ("hevc", "libx265", "bogus"),
            ("h264", "h264_qsv", "ultrafast"),
            ("h264", "h264_qsv", "superfast"),
            ("h264", "h264_nvenc", "bogus"),
            ("h264", "h264_amf", "bogus"),
            ("av1", "libsvtav1", "bogus"),
        ] {
            let mut config = config_for(codec, encoder);
            config.preset = Some(preset.to_owned());
            assert!(
                matches!(
                    plan_export(&project, &config),
                    Err(RenderError::ExportConfig(_))
                ),
                "{encoder} must reject preset {preset}"
            );
        }

        // QP upper bounds are per encoder family.
        for (codec, encoder, ok_qp, bad_qp) in [
            ("h264", "libx264", 51, 52),
            ("hevc", "libx265", 51, 52),
            ("av1", "libsvtav1", 63, 64),
            ("h264", "h264_amf", 51, 52),
            ("h264", "h264_vaapi", 52, 53),
            ("h264", "h264_qsv", 51, 52),
        ] {
            let mut ok = config_for(codec, encoder);
            ok.rate_control = RateControl::Cqp { qp: ok_qp };
            assert!(plan_export(&project, &ok).is_ok(), "{encoder} qp {ok_qp}");
            let mut bad = config_for(codec, encoder);
            bad.rate_control = RateControl::Cqp { qp: bad_qp };
            assert!(
                matches!(
                    plan_export(&project, &bad),
                    Err(RenderError::ExportConfig(_))
                ),
                "{encoder} must reject qp {bad_qp}"
            );
        }

        // CRF ranges: x264/x265 0..=51, SVT-AV1 0..=63, finite/non-negative.
        for (codec, encoder, ok_crf, bad_crf) in [
            ("h264", "libx264", 51.0, 51.5),
            ("hevc", "libx265", 51.0, 52.0),
            ("av1", "libsvtav1", 63.0, 64.0),
            ("h264", "h264_qsv", 51.0, 52.0),
            ("h264", "h264_amf", 51.0, 52.0),
            ("h264", "h264_vaapi", 51.0, 52.0),
        ] {
            let mut ok = config_for(codec, encoder);
            ok.rate_control = RateControl::Crf { value: ok_crf };
            assert!(plan_export(&project, &ok).is_ok(), "{encoder} crf {ok_crf}");
            let mut bad = config_for(codec, encoder);
            bad.rate_control = RateControl::Crf { value: bad_crf };
            assert!(
                matches!(
                    plan_export(&project, &bad),
                    Err(RenderError::ExportConfig(_))
                ),
                "{encoder} must reject crf {bad_crf}"
            );
        }
        let mut negative = config_for("h264", "libx264");
        negative.rate_control = RateControl::Crf { value: -1.0 };
        assert!(matches!(
            plan_export(&project, &negative),
            Err(RenderError::ExportConfig(_))
        ));
        let mut nan = config_for("h264", "libx264");
        nan.rate_control = RateControl::Crf { value: f32::NAN };
        assert!(matches!(
            plan_export(&project, &nan),
            Err(RenderError::ExportConfig(_))
        ));
    }
    #[test]
    fn auto_selection_uses_functional_probe_and_explicit_encoder_must_match_codec() {
        use kerframe_core::{EncoderInfo, EncoderKind};

        let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
        let auto_config = ExportConfig {
            output_path: "out.mp4".to_owned(),
            codec: "h264".to_owned(),
            encoder: None,
            ..ExportConfig::default()
        };
        let detected = vec![
            EncoderInfo {
                id: "h264_nvenc".to_owned(),
                codec: "h264".to_owned(),
                kind: EncoderKind::Hardware,
                available: false,
                reason: Some("No capable devices found".to_owned()),
                measured_ms: Some(5.0),
            },
            EncoderInfo {
                id: "h264_vaapi".to_owned(),
                codec: "h264".to_owned(),
                kind: EncoderKind::Hardware,
                available: true,
                reason: None,
                measured_ms: Some(5.0),
            },
            EncoderInfo {
                id: "libx264".to_owned(),
                codec: "h264".to_owned(),
                kind: EncoderKind::Software,
                available: true,
                reason: None,
                measured_ms: Some(12.0),
            },
            EncoderInfo {
                id: "libx265".to_owned(),
                codec: "hevc".to_owned(),
                kind: EncoderKind::Software,
                available: true,
                reason: None,
                measured_ms: Some(20.0),
            },
        ];
        assert_eq!(
            select_encoder_from_detected(&auto_config, CodecFamily::H264, &detected).unwrap(),
            "libx264"
        );
        let only_hevc: Vec<EncoderInfo> = detected
            .iter()
            .filter(|info| info.id == "libx265")
            .cloned()
            .collect();
        assert!(matches!(
            select_encoder_from_detected(&auto_config, CodecFamily::H264, &only_hevc),
            Err(RenderError::EncoderUnavailable(_))
        ));

        let mismatched = config_for("hevc", "libx264");
        assert!(matches!(
            plan_export(&project, &mismatched),
            Err(RenderError::ExportConfig(_))
        ));
        let mismatched_hw = config_for("h264", "hevc_videotoolbox");
        assert!(matches!(
            plan_export(&project, &mismatched_hw),
            Err(RenderError::ExportConfig(_))
        ));
        // Known-good pairs still plan.
        for (codec, encoder) in [
            ("h264", "libx264"),
            ("h264", "h264_videotoolbox"),
            ("hevc", "hevc_videotoolbox"),
            ("av1", "libsvtav1"),
        ] {
            assert!(plan_export(&project, &config_for(codec, encoder)).is_ok());
        }
    }
}
