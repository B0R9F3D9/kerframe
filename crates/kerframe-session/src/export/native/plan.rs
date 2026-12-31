//! Export planning: validates [`ExportConfig`], selects an encoder from functional probe
//! results and produces the native [`VideoEncodeSpec`] consumed by `MediaEncoder`.

use std::collections::BTreeMap;

use kerframe_core::export::{
    EncoderInfo, EncoderKind, EncoderSelection, EncoderSpeed, ExportConfig, ExportPixelFormat,
    KeyframeInterval, RateControl,
};
use kerframe_core::{Project, Rational, TimeUs};
use kerframe_media::{VideoEncodeSpec, detect_encoders, encoder_capabilities};

use kerframe_render::RenderError;

/// Resolved export plan: dimensions, range, frame count, selected encoder and native spec.
#[derive(Debug, Clone)]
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
    /// Selected encoder id (video encoder or audio encoder name for audio-only output).
    pub encoder: String,
    /// Output destination path from `config.output_path`.
    pub output_path: String,
    /// Native video encoder spec, `None` for audio-only output.
    pub video: Option<VideoEncodeSpec>,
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
    /// VAAPI encoders are excluded: they require an explicit hardware device and are only used
    /// when `ExportConfig::encoder_id` names one.
    pub fn candidates(self) -> &'static [&'static str] {
        match self {
            Self::H264 => &[
                "h264_nvenc",
                "h264_amf",
                "h264_qsv",
                "h264_videotoolbox",
                "libx264",
                "libopenh264",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncoderFamily {
    Libx264,
    Libx265,
    Libsvtav1,
    Libopenh264,
    VideoToolbox,
    Nvenc,
    Amf,
    Qsv,
    Vaapi,
    Generic(CodecFamily),
}

fn encoder_family(encoder: &str, codec: CodecFamily) -> EncoderFamily {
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
            && info.codec.eq_ignore_ascii_case(codec.as_str())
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
        .filter(valid)
        .min_by_key(|info| info.id == "libopenh264")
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
    if !config.include_video {
        let encoder = match config.resolved_audio_codec() {
            kerframe_core::export::AudioCodec::Aac => "aac",
            kerframe_core::export::AudioCodec::Opus => "libopus",
        };
        return Ok(ExportPlan {
            width: 0,
            height: 0,
            fps,
            start_us,
            duration_us,
            total_frames: 0,
            encoder: encoder.to_owned(),
            output_path: config.output_path.clone(),
            video: None,
        });
    }
    let (width, height) = config.resolved_dimensions(canvas.width, canvas.height);
    let total_frames = u64::try_from(fps.frames_ceil(duration_us).max(1)).unwrap_or(1);
    let codec = CodecFamily::parse(&config.codec)?;
    let encoder = select_encoder(project, config, codec)?;
    validate_encoder_capabilities(&encoder, config, canvas.width, canvas.height)?;
    let video = build_video_spec(config, &encoder, codec, width, height, fps, total_frames)?;
    Ok(ExportPlan {
        width,
        height,
        fps,
        start_us,
        duration_us,
        total_frames,
        encoder,
        output_path: config.output_path.clone(),
        video: Some(video),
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

fn build_video_spec(
    config: &ExportConfig,
    encoder: &str,
    codec: CodecFamily,
    width: u32,
    height: u32,
    fps: Rational,
    total_frames: u64,
) -> Result<VideoEncodeSpec, RenderError> {
    let family = encoder_family(encoder, codec);
    let defaults = build_native_defaults(config, family, codec, width, height, fps)?;
    let (internal_options, user_options) = merge_native_options(defaults, config)?;
    let hardware_planes = matches!(
        family,
        EncoderFamily::Vaapi
            | EncoderFamily::Qsv
            | EncoderFamily::Amf
            | EncoderFamily::Nvenc
            | EncoderFamily::VideoToolbox
    ) || encoder.ends_with("_vulkan");
    let pixel_format = if hardware_planes {
        match config.pixel_format {
            ExportPixelFormat::Yuv422p10le => {
                return Err(RenderError::ExportConfig(
                    "hardware export requires 4:2:0".to_owned(),
                ));
            }
            ExportPixelFormat::Yuv420p | ExportPixelFormat::Nv12 => ExportPixelFormat::Nv12,
            ExportPixelFormat::Yuv420p10le | ExportPixelFormat::P010le => ExportPixelFormat::P010le,
        }
    } else {
        config.pixel_format
    };
    Ok(VideoEncodeSpec {
        encoder: encoder.to_owned(),
        width,
        height,
        fps,
        pixel_format,
        export_alpha: config.export_alpha,
        expected_frames: total_frames,
        user_options,
        internal_options,
    })
}

fn build_native_defaults(
    config: &ExportConfig,
    family: EncoderFamily,
    codec: CodecFamily,
    width: u32,
    height: u32,
    fps: Rational,
) -> Result<BTreeMap<String, String>, RenderError> {
    let mut defaults = BTreeMap::new();
    append_rate_control(
        &mut defaults,
        &config.rate_control,
        family,
        width,
        height,
        fps.as_f64(),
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
        insert_native_option(&mut defaults, "preset", preset);
        insert_native_option(&mut defaults, "multipass", multipass);
        insert_native_option(&mut defaults, "rc-lookahead", lookahead);
        if config.b_frames.is_none() {
            insert_native_option(&mut defaults, "bf", bf);
        }
        match config.encoder_speed {
            EncoderSpeed::Fast => insert_native_option(&mut defaults, "spatial-aq", "1"),
            EncoderSpeed::Quality => {
                insert_native_option(&mut defaults, "spatial-aq", "1");
                insert_native_option(&mut defaults, "temporal-aq", "1");
            }
        }
        append_preset(&mut defaults, custom, family)?;
    } else {
        let mut preset = config.preset.as_deref();
        if matches!(
            family,
            EncoderFamily::Libx264 | EncoderFamily::Libx265 | EncoderFamily::Libsvtav1
        ) && matches!(preset, None | Some("medium"))
        {
            preset = Some(match config.encoder_speed {
                EncoderSpeed::Fast => "veryfast",
                EncoderSpeed::Quality => "slow",
            });
        }
        append_preset(&mut defaults, preset, family)?;
    }
    if let Some(profile) = validate_profile(
        config.profile.as_deref(),
        family,
        codec,
        config.pixel_format,
    )? {
        insert_native_option(&mut defaults, "profile", &profile);
    }
    append_video_controls(&mut defaults, config, family);
    if family == EncoderFamily::VideoToolbox {
        insert_native_option(&mut defaults, "realtime", "0");
    }
    Ok(defaults)
}

fn append_video_controls(
    defaults: &mut BTreeMap<String, String>,
    config: &ExportConfig,
    family: EncoderFamily,
) {
    if let Some(level) = config.level.as_deref().map(str::trim)
        && !level.is_empty()
    {
        if family == EncoderFamily::Libx265 {
            append_param(defaults, "x265-params", "level-idc", level);
        } else {
            insert_native_option(defaults, "level", level);
        }
    }
    if let KeyframeInterval::Frames(frames) = config.keyframe_interval {
        insert_native_option(defaults, "g", &frames.to_string());
    }
    if let Some(b_frames) = config.b_frames {
        insert_native_option(defaults, "bf", &b_frames.to_string());
    }
    if let Some(lookahead) = config.lookahead_frames {
        match family {
            EncoderFamily::Libx265 => append_param(
                defaults,
                "x265-params",
                "rc-lookahead",
                &lookahead.to_string(),
            ),
            EncoderFamily::Libsvtav1 => append_param(
                defaults,
                "svtav1-params",
                "lookahead",
                &lookahead.to_string(),
            ),
            _ => insert_native_option(defaults, "rc-lookahead", &lookahead.to_string()),
        }
    }
    if let Some(aq) = config.aq_strength {
        let mode = if aq == 0 { "0" } else { "1" };
        if family == EncoderFamily::Libx265 {
            append_param(defaults, "x265-params", "aq-mode", mode);
            append_param(defaults, "x265-params", "aq-strength", &aq.to_string());
        } else {
            if family == EncoderFamily::Libx264 {
                insert_native_option(defaults, "aq-mode", mode);
            }
            insert_native_option(defaults, "aq-strength", &aq.to_string());
        }
    }
}

fn append_param(options: &mut BTreeMap<String, String>, dictionary: &str, key: &str, value: &str) {
    let params = options.entry(dictionary.to_owned()).or_default();
    if !params.is_empty() {
        params.push(':');
    }
    params.push_str(key);
    params.push('=');
    params.push_str(value);
}

fn insert_native_option(options: &mut BTreeMap<String, String>, key: &str, value: &str) {
    options.insert(key.to_owned(), value.to_owned());
}

fn merge_native_options(
    mut default_options: BTreeMap<String, String>,
    config: &ExportConfig,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>), RenderError> {
    let mut user_options = BTreeMap::new();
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

fn insert_quality_option(options: &mut BTreeMap<String, String>, quality: f32) {
    let integer = quality.round() as i32;
    insert_native_option(
        options,
        "global_quality",
        &integer.saturating_mul(118).to_string(),
    );
    insert_native_option(options, "flags", "+qscale");
}

fn insert_codec_option(
    options: &mut BTreeMap<String, String>,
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
        let quality = value.parse::<f32>().map_err(|_| {
            RenderError::ExportConfig("encoder quality expects a number".to_owned())
        })?;
        if !quality.is_finite() {
            return Err(RenderError::ExportConfig(
                "encoder quality must be finite".to_owned(),
            ));
        }
        let integer = quality.round() as i32;
        options.insert(
            "global_quality".to_owned(),
            integer.saturating_mul(118).to_string(),
        );
        options.insert("flags".to_owned(), "+qscale".to_owned());
    } else {
        options.insert(key.to_owned(), value.to_owned());
    }
    Ok(())
}

fn append_user_params(defaults: &mut String, user: &str) {
    if !user.is_empty() {
        defaults.push(':');
        defaults.push_str(user);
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
    options: &mut BTreeMap<String, String>,
    rate_control: &RateControl,
    family: EncoderFamily,
    width: u32,
    height: u32,
    fps: f64,
) -> Result<(), RenderError> {
    let mut writer = RateControlOptions {
        options,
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

struct RateControlOptions<'a> {
    options: &'a mut BTreeMap<String, String>,
    family: EncoderFamily,
    width: u32,
    height: u32,
    fps: f64,
}

impl RateControlOptions<'_> {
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
                insert_native_option(self.options, "crf", &crf_text);
            }
            EncoderFamily::Libopenh264 => {
                let bitrate = estimated_bitrate_kbps(self.width, self.height, self.fps, crf);
                insert_native_option(self.options, "b", &format!("{bitrate}k"));
            }
            EncoderFamily::VideoToolbox => {
                let quality = (100.0 - crf * 2.0).round().clamp(1.0, 100.0);
                insert_quality_option(self.options, quality);
            }
            EncoderFamily::Nvenc => {
                insert_native_option(self.options, "rc", "vbr");
                insert_native_option(self.options, "cq", &crf_text);
                insert_native_option(self.options, "b", "0");
            }
            EncoderFamily::Amf => {
                insert_native_option(self.options, "rc", "cqp");
                insert_native_option(self.options, "qp_i", &crf_qp.to_string());
                insert_native_option(self.options, "qp_p", &crf_qp.to_string());
            }
            EncoderFamily::Qsv | EncoderFamily::Vaapi => {
                insert_native_option(self.options, "global_quality", &crf_text);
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
        match self.family {
            EncoderFamily::Nvenc | EncoderFamily::Amf => {
                insert_native_option(self.options, "rc", "cbr")
            }
            EncoderFamily::Vaapi => insert_native_option(self.options, "rc_mode", "CBR"),
            EncoderFamily::VideoToolbox => {
                insert_native_option(self.options, "constant_bit_rate", "1")
            }
            EncoderFamily::Libopenh264 => insert_native_option(self.options, "rc_mode", "bitrate"),
            EncoderFamily::Libx264 => {
                insert_native_option(self.options, "x264-params", "nal-hrd=cbr:filler=1")
            }
            EncoderFamily::Libx265 => {
                insert_native_option(self.options, "x265-params", "strict-cbr=1")
            }
            EncoderFamily::Libsvtav1 => {
                insert_native_option(self.options, "svtav1-params", "rc=2:pred-struct=1")
            }
            EncoderFamily::Qsv | EncoderFamily::Generic(_) => {}
        }
        let rate = format!("{bitrate_kbps}k");
        insert_native_option(self.options, "b", &rate);
        if self.family != EncoderFamily::Libsvtav1 {
            let buffer = format!("{}k", u64::from(bitrate_kbps) * 2);
            insert_native_option(self.options, "minrate", &rate);
            insert_native_option(self.options, "maxrate", &rate);
            insert_native_option(self.options, "bufsize", &buffer);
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
        if matches!(self.family, EncoderFamily::Nvenc | EncoderFamily::Amf) {
            let mode = if self.family == EncoderFamily::Nvenc {
                "vbr"
            } else {
                "vbr_peak"
            };
            insert_native_option(self.options, "rc", mode);
        }
        insert_native_option(self.options, "b", &format!("{target_kbps}k"));
        if self.family != EncoderFamily::Libsvtav1
            && let Some(max) = max_kbps
        {
            insert_native_option(self.options, "maxrate", &format!("{max}k"));
            insert_native_option(
                self.options,
                "bufsize",
                &format!("{}k", max.saturating_mul(2)),
            );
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
                insert_native_option(self.options, "qp", &qp.to_string());
            }
            EncoderFamily::Libopenh264 => {
                let bitrate =
                    estimated_bitrate_kbps(self.width, self.height, self.fps, qp as f32 + 6.0);
                insert_native_option(self.options, "b", &format!("{bitrate}k"));
            }
            EncoderFamily::VideoToolbox => {
                let quality = (100.0 - qp as f32 * 2.0).round().clamp(1.0, 100.0);
                insert_quality_option(self.options, quality);
            }
            EncoderFamily::Nvenc => {
                insert_native_option(self.options, "rc", "constqp");
                insert_native_option(self.options, "qp", &qp.to_string());
            }
            EncoderFamily::Amf => {
                insert_native_option(self.options, "rc", "cqp");
                insert_native_option(self.options, "qp_i", &qp.to_string());
                insert_native_option(self.options, "qp_p", &qp.to_string());
            }
            EncoderFamily::Qsv => {
                insert_native_option(self.options, "global_quality", &qp.to_string());
            }
        }
        Ok(())
    }
}

fn profile_allowed(family: EncoderFamily, codec: CodecFamily) -> &'static [&'static str] {
    match family {
        EncoderFamily::Libx264 => &["baseline", "main", "high", "high10", "high422"],
        EncoderFamily::Libx265 => &["main", "main10", "main422-10", "mainstillpicture"],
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
    if matches!(family, EncoderFamily::Libx264 | EncoderFamily::Libx265) {
        let compatible = match lower.as_str() {
            "high422" | "main422-10" => pixel_format == ExportPixelFormat::Yuv422p10le,
            "high10" | "main10" => pixel_format == ExportPixelFormat::Yuv420p10le,
            _ => !pixel_format.is_10bit(),
        };
        if !compatible {
            return Err(RenderError::ExportConfig(format!(
                "profile '{raw}' is incompatible with {}",
                pixel_format.as_str()
            )));
        }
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
    options: &mut BTreeMap<String, String>,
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
            insert_native_option(options, "preset", &lower);
        }
        EncoderFamily::Qsv => {
            let Some(mapped) = map_qsv_preset(&lower) else {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported QSV preset '{raw}'; supported: {} (or x264-style preset names)",
                    qsv_presets().join(", ")
                )));
            };
            insert_native_option(options, "preset", mapped);
        }
        EncoderFamily::Libsvtav1 => {
            let Some(mapped) = map_svtav1_preset(&lower) else {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported SVT-AV1 preset '{raw}'; supported: 0..=13 or x264-style preset names"
                )));
            };
            insert_native_option(options, "preset", mapped);
        }
        EncoderFamily::Nvenc => {
            let Some(mapped) = map_nvenc_preset(&lower) else {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported NVENC preset '{raw}'; supported: p1..=p7 or x264-style preset names"
                )));
            };
            insert_native_option(options, "preset", mapped);
        }
        EncoderFamily::Amf => {
            let Some(mapped) = map_amf_quality(&lower) else {
                return Err(RenderError::ExportConfig(format!(
                    "unsupported AMF quality preset '{raw}'; supported: speed, balanced, quality or x264-style preset names"
                )));
            };
            insert_native_option(options, "quality", mapped);
        }
        EncoderFamily::Libopenh264
        | EncoderFamily::VideoToolbox
        | EncoderFamily::Vaapi
        | EncoderFamily::Generic(_) => {}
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
#[path = "plan_tests.rs"]
mod tests;
