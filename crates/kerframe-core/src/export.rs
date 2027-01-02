//! Shared serializable export DTOs: `ExportConfig`, `ExportPreset`, `ExportContainer`,
//! `ExportCommand`, `ExportStatus`, `ExportStage`, `ExportBottleneck`, `ExportPixelFormat`,
//! `RateControl`, `EncoderSelection`, `EncoderSpeed`, `AudioCodec`, `ResampleQuality`,
//! `KeyframeInterval`, `EncoderInfo` and `EncoderCapabilities`.
//!
//! These types are defined once here and reused by `kerframe-render`, `kerframe-cli`,
//! `kerframe-ui` and `kerframe-mcp`; they contain no GPU/FFmpeg/async types.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::model::ColorSpace;
use crate::time::{Rational, TimeUs};

/// Default EBU R128 integrated loudness normalization target in LUFS.
pub const DEFAULT_TARGET_LUFS: f32 = -14.0;
/// Discord free-tier upload ceiling target used by `ExportPreset::Discord10Mb`.
pub const DISCORD_10MB_BYTES: u64 = 10 * 1024 * 1024;
/// Container overhead margin deducted when sizing target-size VBR bitrates.
const TARGET_SIZE_OVERHEAD_PERCENT: u128 = 5;
/// Minimum allowed video bitrate returned by the target-size calculator.
const MIN_TARGET_VIDEO_BITRATE_KBPS: u32 = 100;
/// Upper QP bound accepted by the DTO before encoder-family validation.
const MAX_DTO_QP: u32 = 63;

/// Container (muxer) family for an export.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum ExportContainer {
    #[default]
    Mp4,
    Mkv,
    Mov,
    Webm,
}

impl ExportContainer {
    /// Default audio codec for this container (`AAC` for MP4/MOV, `Opus` for MKV/WebM).
    #[must_use]
    pub const fn default_audio_codec(self) -> AudioCodec {
        match self {
            Self::Mp4 | Self::Mov => AudioCodec::Aac,
            Self::Mkv | Self::Webm => AudioCodec::Opus,
        }
    }

    /// Whether this container supports embedded chapters.
    #[must_use]
    pub const fn supports_chapters(self) -> bool {
        !matches!(self, Self::Webm)
    }

    /// File extension associated with this container.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Mov => "mov",
            Self::Webm => "webm",
        }
    }

    /// Infers a container from an output path extension, defaulting to MP4.
    #[must_use]
    pub fn from_output_path(path: &str) -> Self {
        Self::for_path(path).unwrap_or_default()
    }

    fn for_path(path: &str) -> Option<Self> {
        let extension = std::path::Path::new(path).extension()?.to_str()?;
        match extension.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" => Some(Self::Mp4),
            "mov" => Some(Self::Mov),
            "mkv" => Some(Self::Mkv),
            "webm" => Some(Self::Webm),
            _ => None,
        }
    }

    #[must_use]
    pub fn supports_video_codec(self, codec: &str) -> bool {
        match self {
            Self::Mp4 => matches!(codec, "h264" | "hevc" | "av1"),
            Self::Mov => matches!(codec, "h264" | "hevc" | "av1" | "prores" | "dnxhr"),
            Self::Mkv => matches!(codec, "h264" | "hevc" | "av1" | "prores" | "dnxhr" | "vp9"),
            Self::Webm => matches!(codec, "av1" | "vp9"),
        }
    }

    fn supports_audio_codec(self, codec: AudioCodec) -> bool {
        matches!(
            (self, codec),
            (Self::Mp4 | Self::Mov, AudioCodec::Aac)
                | (Self::Mkv, AudioCodec::Aac | AudioCodec::Opus)
                | (Self::Webm, AudioCodec::Opus)
        )
    }

    #[must_use]
    pub fn supports_alpha_codec(self, codec: &str) -> bool {
        matches!(
            (self, codec),
            (Self::Mov | Self::Mkv, "prores") | (Self::Mkv | Self::Webm, "vp9")
        )
    }
}

/// Canonicalizes supported video codec family aliases.
fn canonical_video_codec(codec: &str) -> Option<&'static str> {
    match codec.trim().to_ascii_lowercase().as_str() {
        "h264" | "avc" | "h.264" => Some("h264"),
        "hevc" | "h265" | "h.265" => Some("hevc"),
        "av1" => Some("av1"),
        "prores" => Some("prores"),
        "dnxhr" => Some("dnxhr"),
        "vp9" => Some("vp9"),
        _ => None,
    }
}

/// Output pixel format for YUV exports.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum ExportPixelFormat {
    Nv12,
    P010le,
    #[default]
    Yuv420p,
    Yuv420p10le,
    Yuv422p10le,
}

#[must_use]
pub fn is_422_profile(profile: &str) -> bool {
    matches!(profile, "high422" | "main422-10")
}

impl ExportPixelFormat {
    /// Canonical lowercase name matching FFmpeg pixel format identifiers.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nv12 => "nv12",
            Self::P010le => "p010le",
            Self::Yuv420p => "yuv420p",
            Self::Yuv420p10le => "yuv420p10le",
            Self::Yuv422p10le => "yuv422p10le",
        }
    }

    /// Returns whether this format encodes 10-bit luma/chroma samples.
    #[must_use]
    pub fn is_10bit(self) -> bool {
        matches!(self, Self::P010le | Self::Yuv420p10le | Self::Yuv422p10le)
    }
}

/// Hardware/archival speed-vs-quality preset for encoders (e.g. NVENC split defaults).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum EncoderSpeed {
    #[default]
    Fast,
    Quality,
}

/// Audio encoder family used when muxing audio into the export container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    Aac,
    Opus,
}

impl AudioCodec {
    /// Canonical codec identifier.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Opus => "opus",
        }
    }

    /// Default bitrate in kbps when `ExportConfig.audio_bitrate_kbps` is `None`.
    #[must_use]
    pub fn default_bitrate_kbps(self) -> u32 {
        match self {
            Self::Aac => 192,
            Self::Opus => 128,
        }
    }
}

/// Rate-control mode identifier paired with [`RateControl`] for capability checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateControlKind {
    Cbr,
    Cqp,
    Vbr,
    Crf,
}

/// Rate-control mode of the video encoder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RateControl {
    Cbr {
        bitrate_kbps: u32,
    },
    Vbr {
        target_kbps: u32,
        #[serde(default)]
        max_kbps: Option<u32>,
    },
    Cqp {
        qp: u32,
    },
    Crf {
        crf: f32,
    },
}

impl RateControl {
    /// Returns the rate-control family without numeric parameters.
    #[must_use]
    pub fn kind(&self) -> RateControlKind {
        match self {
            Self::Cbr { .. } => RateControlKind::Cbr,
            Self::Cqp { .. } => RateControlKind::Cqp,
            Self::Vbr { .. } => RateControlKind::Vbr,
            Self::Crf { .. } => RateControlKind::Crf,
        }
    }

    /// Validates self-contained rate-control ranges.
    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::Cbr { bitrate_kbps } => {
                if *bitrate_kbps == 0 {
                    return Err(CoreError::validation("cbr bitrate_kbps must be positive"));
                }
            }
            Self::Vbr {
                target_kbps,
                max_kbps,
            } => {
                if *target_kbps == 0 {
                    return Err(CoreError::validation("vbr target_kbps must be positive"));
                }
                if let Some(max_kbps) = max_kbps {
                    if *max_kbps == 0 {
                        return Err(CoreError::validation("vbr max_kbps must be positive"));
                    }
                    if *max_kbps < *target_kbps {
                        return Err(CoreError::validation(format!(
                            "vbr max_kbps {max_kbps} must be >= target_kbps {target_kbps}"
                        )));
                    }
                }
            }
            Self::Cqp { qp } => {
                if *qp > MAX_DTO_QP {
                    return Err(CoreError::validation(format!(
                        "cqp qp {qp} must be within 0..={MAX_DTO_QP}"
                    )));
                }
            }
            Self::Crf { crf } => {
                if !crf.is_finite() || *crf < 0.0 {
                    return Err(CoreError::validation(format!(
                        "crf {crf} must be finite and non-negative"
                    )));
                }
            }
        }
        Ok(())
    }
}

impl Default for RateControl {
    fn default() -> Self {
        Self::Crf { crf: 18.0 }
    }
}

/// Explicit encoder selection policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum EncoderSelection {
    #[default]
    AutoHw,
    Specific(String),
}

/// Scaling quality used by export pipelines (`render_frame` always uses `HighQuality`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum ResampleQuality {
    #[default]
    Fast,
    HighQuality,
}

/// Keyframe interval override.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum KeyframeInterval {
    #[default]
    Auto,
    Frames(u32),
}

impl KeyframeInterval {
    /// Validates that explicit keyframe intervals are positive.
    pub fn validate(self) -> Result<(), CoreError> {
        if matches!(self, Self::Frames(0)) {
            return Err(CoreError::validation(
                "keyframe_interval Frames must be positive",
            ));
        }
        Ok(())
    }
}

fn default_target_lufs() -> Option<f32> {
    Some(DEFAULT_TARGET_LUFS)
}

/// Named built-in export preset with target-size bitrate calculation (`CORE_SCHEMA.md` 3.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportPreset {
    YouTube1080p60,
    YouTube4k60,
    Discord10Mb,
    Master10Bit,
    Av1Cpu10Bit,
}

impl ExportPreset {
    /// Calculates the video VBR bitrate in kbps needed to fit inside `target_size_bytes` over
    /// `duration_us`, reserving `audio_bitrate_kbps` and container overhead.
    pub fn calculate_bitrate_kbps(
        target_size_bytes: u64,
        duration_us: TimeUs,
        audio_bitrate_kbps: u32,
    ) -> Result<u32, CoreError> {
        if target_size_bytes == 0 {
            return Err(CoreError::validation("target_size_bytes must be positive"));
        }
        if duration_us <= 0 {
            return Err(CoreError::validation(
                "duration_us must be positive to compute target bitrate",
            ));
        }
        let usable_bytes =
            u128::from(target_size_bytes) * (100 - TARGET_SIZE_OVERHEAD_PERCENT) / 100;
        let total_bits = usable_bytes.saturating_mul(8);
        let total_kbps_128 = (total_bits.saturating_mul(1_000)) / (duration_us as u128);
        let total_kbps = u32::try_from(total_kbps_128).unwrap_or(u32::MAX);
        let video_kbps = total_kbps.saturating_sub(audio_bitrate_kbps);
        if video_kbps < MIN_TARGET_VIDEO_BITRATE_KBPS {
            return Err(CoreError::validation(format!(
                "duration {duration_us} us is too long for target size {target_size_bytes} bytes with {audio_bitrate_kbps} kbps audio"
            )));
        }
        Ok(video_kbps)
    }

    /// Builds an [`ExportConfig`] pre-populated for this preset.
    pub fn build_config(
        self,
        output_path: impl Into<String>,
        duration_us: TimeUs,
        include_audio: bool,
    ) -> Result<ExportConfig, CoreError> {
        let output_path = output_path.into();
        let mut config = ExportConfig {
            container: ExportContainer::from_output_path(&output_path),
            output_path,
            include_audio,
            export_preset: Some(self),
            ..ExportConfig::default()
        };
        match self {
            Self::YouTube1080p60 => {
                config.codec = "h264".to_owned();
                config.output_width = Some(1920);
                config.output_height = Some(1080);
                config.output_fps = Some(Rational::new(60, 1));
                config.pixel_format = ExportPixelFormat::Yuv420p;
                config.rate_control = RateControl::Vbr {
                    target_kbps: 15_000,
                    max_kbps: Some(20_000),
                };
            }
            Self::YouTube4k60 => {
                config.codec = "hevc".to_owned();
                config.output_width = Some(3840);
                config.output_height = Some(2160);
                config.output_fps = Some(Rational::new(60, 1));
                config.pixel_format = ExportPixelFormat::Yuv420p;
                config.rate_control = RateControl::Vbr {
                    target_kbps: 45_000,
                    max_kbps: Some(60_000),
                };
            }
            Self::Discord10Mb => {
                config.codec = "hevc".to_owned();
                config.pixel_format = ExportPixelFormat::Yuv420p;
                let audio_kbps = if include_audio { 96 } else { 0 };
                let video_kbps =
                    Self::calculate_bitrate_kbps(DISCORD_10MB_BYTES, duration_us, audio_kbps)?;
                config.audio_bitrate_kbps = include_audio.then_some(audio_kbps);
                config.rate_control = RateControl::Vbr {
                    target_kbps: video_kbps,
                    max_kbps: Some(video_kbps.saturating_mul(5) / 4),
                };
            }
            Self::Av1Cpu10Bit => {
                config.codec = "av1".to_owned();
                config.encoder_id = EncoderSelection::Specific("libsvtav1".to_owned());
                config.pixel_format = ExportPixelFormat::Yuv420p10le;
                config.encoder_speed = EncoderSpeed::Quality;
                config.rate_control = RateControl::Crf { crf: 28.0 };
            }
            Self::Master10Bit => {
                config.codec = "hevc".to_owned();
                config.pixel_format = ExportPixelFormat::Yuv420p10le;
                config.encoder_speed = EncoderSpeed::Quality;
            }
        }
        config.validate()?;
        Ok(config)
    }
}

/// Full export configuration shared by UI, CLI, render and MCP (`CORE_SCHEMA.md` 3.7.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ExportConfig {
    pub output_path: String,
    pub container: ExportContainer,
    /// Target codec family: `h264`, `hevc`, `av1`, `prores`, `dnxhr` or `vp9`.
    pub codec: String,
    pub encoder_id: EncoderSelection,
    pub rate_control: RateControl,
    pub encoder_speed: EncoderSpeed,
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_preset: Option<ExportPreset>,
    pub profile: Option<String>,
    pub level: Option<String>,
    pub output_width: Option<u32>,
    pub output_height: Option<u32>,
    pub output_fps: Option<Rational>,
    pub pixel_format: ExportPixelFormat,
    pub color_space: ColorSpace,
    pub include_video: bool,
    pub include_audio: bool,
    pub export_alpha: bool,
    pub range: Option<(TimeUs, TimeUs)>,
    pub audio_codec: Option<AudioCodec>,
    pub audio_bitrate_kbps: Option<u32>,
    #[serde(default = "default_target_lufs")]
    pub target_lufs: Option<f32>,
    pub resample_quality: ResampleQuality,
    pub keyframe_interval: KeyframeInterval,
    pub b_frames: Option<u8>,
    pub lookahead_frames: Option<u16>,
    pub aq_strength: Option<u8>,
    pub progressive_download: bool,
    pub chapters_from_markers: bool,
    /// Enables lossless GOP copy for unchanged segments with automatic GPU-encode fallback.
    pub smart_cut: bool,
    #[serde(default)]
    pub use_render_cache: bool,
    #[serde(default)]
    pub encoder_options: BTreeMap<String, String>,
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            output_path: String::new(),
            container: ExportContainer::Mp4,
            codec: "h264".to_owned(),
            encoder_id: EncoderSelection::AutoHw,
            rate_control: RateControl::default(),
            encoder_speed: EncoderSpeed::Fast,
            preset: Some("medium".to_owned()),
            export_preset: None,
            profile: None,
            level: None,
            output_width: None,
            output_height: None,
            output_fps: None,
            pixel_format: ExportPixelFormat::Yuv420p,
            color_space: ColorSpace::Bt709,
            include_video: true,
            include_audio: false,
            export_alpha: false,
            range: None,
            audio_codec: None,
            audio_bitrate_kbps: None,
            target_lufs: Some(DEFAULT_TARGET_LUFS),
            resample_quality: ResampleQuality::Fast,
            keyframe_interval: KeyframeInterval::Auto,
            b_frames: None,
            lookahead_frames: None,
            aq_strength: None,
            progressive_download: true,
            chapters_from_markers: false,
            smart_cut: true,
            use_render_cache: false,
            encoder_options: BTreeMap::new(),
        }
    }
}

impl ExportConfig {
    /// Returns the audio codec to use, defaulting to the container mapping.
    #[must_use]
    pub fn resolved_audio_codec(&self) -> AudioCodec {
        self.audio_codec
            .unwrap_or_else(|| self.container.default_audio_codec())
    }

    /// Returns the configured audio bitrate or the default bitrate for [`Self::resolved_audio_codec`].
    #[must_use]
    pub fn resolved_audio_bitrate_kbps(&self) -> u32 {
        self.audio_bitrate_kbps
            .unwrap_or_else(|| self.resolved_audio_codec().default_bitrate_kbps())
    }

    /// Returns the effective output width and height for a canvas.
    #[must_use]
    pub fn resolved_dimensions(&self, canvas_width: u32, canvas_height: u32) -> (u32, u32) {
        (
            self.output_width.unwrap_or(canvas_width),
            self.output_height.unwrap_or(canvas_height),
        )
    }

    /// Returns the effective output frame rate for a canvas.
    #[must_use]
    pub fn resolved_fps(&self, canvas_fps: Rational) -> Rational {
        self.output_fps.unwrap_or(canvas_fps)
    }

    /// A raw video elementary stream has no container header or audio track.
    #[must_use]
    pub fn is_raw_yuv_output(&self) -> bool {
        self.include_video
            && !self.include_audio
            && !self.chapters_from_markers
            && matches!(&self.encoder_id, EncoderSelection::Specific(id) if id == "rawvideo")
            && std::path::Path::new(&self.output_path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("yuv"))
    }

    /// Validates self-consistent configuration values prior to encoder matching.
    pub fn validate(&self) -> Result<(), CoreError> {
        self.validate_output_fields()?;
        self.validate_codec_compatibility()?;
        self.validate_parameters()
    }

    fn validate_output_fields(&self) -> Result<(), CoreError> {
        if !self.include_video && !self.include_audio {
            return Err(CoreError::validation(
                "at least one of include_video or include_audio must be true",
            ));
        }
        // Templates can omit the destination until the export starts.
        if !self.output_path.is_empty()
            && !self.is_raw_yuv_output()
            && ExportContainer::for_path(&self.output_path) != Some(self.container)
        {
            return Err(CoreError::validation(format!(
                "output_path extension must match the {:?} container",
                self.container
            )));
        }
        if self.output_width.is_some() != self.output_height.is_some() {
            return Err(CoreError::validation(
                "output_width and output_height must be specified together",
            ));
        }
        if let Some(width) = self.output_width
            && (width == 0 || !width.is_multiple_of(2))
        {
            return Err(CoreError::validation(format!(
                "output_width {width} must be positive and even"
            )));
        }
        if let Some(height) = self.output_height
            && (height == 0 || !height.is_multiple_of(2))
        {
            return Err(CoreError::validation(format!(
                "output_height {height} must be positive and even"
            )));
        }
        if let Some(fps) = self.output_fps
            && !fps.is_valid()
        {
            return Err(CoreError::validation(format!(
                "output_fps {}/{} must be a positive rational",
                fps.num, fps.den
            )));
        }
        if let EncoderSelection::Specific(id) = &self.encoder_id
            && id.trim().is_empty()
        {
            return Err(CoreError::validation(
                "encoder_id Specific must contain a non-empty encoder id",
            ));
        }
        if self.preset.as_deref().is_some_and(|p| p.trim().is_empty()) {
            return Err(CoreError::validation("preset must not be empty"));
        }
        if self.profile.as_deref().is_some_and(|p| p.trim().is_empty()) {
            return Err(CoreError::validation("profile must not be empty"));
        }
        if self.level.as_deref().is_some_and(|l| l.trim().is_empty()) {
            return Err(CoreError::validation("level must not be empty"));
        }
        if self.export_alpha && !self.include_video {
            return Err(CoreError::validation("export_alpha requires include_video"));
        }
        Ok(())
    }

    fn validate_codec_compatibility(&self) -> Result<(), CoreError> {
        if self.include_video {
            let codec = canonical_video_codec(&self.codec).ok_or_else(|| {
                CoreError::validation(format!("unsupported video codec '{}'", self.codec))
            })?;
            if !self.container.supports_video_codec(codec) {
                return Err(CoreError::validation(format!(
                    "container {:?} does not support video codec '{codec}'",
                    self.container
                )));
            }
            if self.export_alpha && !self.container.supports_alpha_codec(codec) {
                return Err(CoreError::validation(format!(
                    "container {:?} does not support export_alpha with codec '{codec}'",
                    self.container
                )));
            }
        }
        if self.include_audio {
            let audio_codec = self.resolved_audio_codec();
            if !self.container.supports_audio_codec(audio_codec) {
                return Err(CoreError::validation(format!(
                    "container {:?} does not support audio codec {}",
                    self.container,
                    audio_codec.as_str()
                )));
            }
        }
        if self.chapters_from_markers && !self.container.supports_chapters() {
            return Err(CoreError::validation(format!(
                "container {:?} does not support chapters_from_markers",
                self.container
            )));
        }
        Ok(())
    }

    fn validate_parameters(&self) -> Result<(), CoreError> {
        self.rate_control.validate()?;
        self.keyframe_interval.validate()?;
        if let Some((start_us, end_us)) = self.range
            && (start_us < 0 || end_us <= start_us)
        {
            return Err(CoreError::validation(format!(
                "export range [{start_us}; {end_us}) must satisfy 0 <= start < end"
            )));
        }
        if let Some(bitrate) = self.audio_bitrate_kbps
            && bitrate == 0
        {
            return Err(CoreError::validation(
                "audio_bitrate_kbps must be positive when set",
            ));
        }
        if let Some(lufs) = self.target_lufs
            && (!lufs.is_finite() || !(-70.0..=0.0).contains(&lufs))
        {
            return Err(CoreError::validation(format!(
                "target_lufs {lufs} must be finite and within [-70.0; 0.0]"
            )));
        }
        for key in self.encoder_options.keys() {
            if key.trim().is_empty() {
                return Err(CoreError::validation(
                    "encoder_options keys must not be empty",
                ));
            }
        }
        Ok(())
    }

    /// Validates the effective output against the selected encoder using the canvas dimensions
    /// as defaults. Audio-only exports ignore the video encoder.
    pub fn validate_against_encoder(
        &self,
        encoder: &EncoderInfo,
        width: u32,
        height: u32,
    ) -> Result<(), CoreError> {
        self.validate()?;
        if !self.include_video {
            return Ok(());
        }
        if !encoder.available {
            return Err(CoreError::validation(format!(
                "encoder {} is unavailable: {}",
                encoder.id,
                encoder.reason.as_deref().unwrap_or("unknown reason")
            )));
        }
        if let EncoderSelection::Specific(id) = &self.encoder_id
            && !id.trim().eq_ignore_ascii_case(encoder.id.trim())
        {
            return Err(CoreError::validation(format!(
                "selected encoder_id {id} does not match encoder {}",
                encoder.id
            )));
        }
        let expected = canonical_video_codec(&self.codec).unwrap_or(self.codec.trim());
        let actual = canonical_video_codec(&encoder.codec).unwrap_or(encoder.codec.trim());
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(CoreError::validation(format!(
                "encoder {} outputs codec {}, expected {}",
                encoder.id, encoder.codec, self.codec
            )));
        }
        encoder
            .capabilities
            .validate_config(&encoder.id, self, width, height)
    }

    /// Validates encoder capabilities against this configuration using explicit encoder id.
    pub fn validate_capabilities(
        &self,
        encoder_id: &str,
        capabilities: &EncoderCapabilities,
        width: u32,
        height: u32,
    ) -> Result<(), CoreError> {
        capabilities.validate_config(encoder_id, self, width, height)
    }
}

/// Commands sent from the UI/host to `ExportService`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "payload", rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "ExportCommand keeps the CORE_SCHEMA StartExport(ExportConfig) payload unboxed and is constructed once per export"
)]
pub enum ExportCommand {
    StartExport(ExportConfig),
    CancelExport,
}

/// Lifecycle stage of an export job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportStage {
    #[default]
    Idle,
    Preparing,
    Rendering,
    Finalizing,
    Completed,
    Failed,
    Cancelled,
}

impl ExportStage {
    #[must_use]
    pub fn is_running(self) -> bool {
        matches!(self, Self::Preparing | Self::Rendering | Self::Finalizing)
    }
}

/// Pipeline stage currently limiting export throughput.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportBottleneck {
    Decode,
    Gpu,
    Encode,
    AudioMix,
}

/// Current status of an export job, consumed by UI and MCP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportStatus {
    pub job_id: String,
    pub stage: ExportStage,
    /// Progress in `[0.0; 1.0]`.
    pub progress: f32,
    pub current_fps: f32,
    /// Encoding speed relative to realtime (`1.0` = 1x).
    pub speed: f32,
    pub eta_us: Option<TimeUs>,
    pub bottleneck: Option<ExportBottleneck>,
    #[serde(default)]
    pub audio_pass: Option<u8>,
    #[serde(default)]
    pub render_cache_hit_rate: Option<f32>,
    #[serde(default)]
    pub smart_cut: Option<SmartCutStats>,
    pub error: Option<String>,
    pub frames_rendered: u64,
    pub total_frames: u64,
    pub output_path: Option<String>,
}

impl Default for ExportStatus {
    fn default() -> Self {
        Self {
            job_id: String::new(),
            stage: ExportStage::Idle,
            progress: 0.0,
            current_fps: 0.0,
            speed: 0.0,
            eta_us: None,
            bottleneck: None,
            audio_pass: None,
            render_cache_hit_rate: None,
            smart_cut: None,
            error: None,
            frames_rendered: 0,
            total_frames: 0,
            output_path: None,
        }
    }
}

/// Smart Cut statistics attached to an export status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SmartCutStats {
    pub copied_gops: u64,
    pub reencoded_gops: u64,
    pub copied_frames: u64,
    pub total_frames: u64,
    pub fallback_reason: Option<String>,
}

/// Whether an encoder is hardware-accelerated or software.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderKind {
    Hardware,
    Software,
}

/// Empty lists and zero size limits leave those constraints unspecified.
/// Alpha and advanced controls require explicit support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EncoderCapabilities {
    pub supported_pixel_formats: Vec<ExportPixelFormat>,
    pub supported_rate_controls: Vec<RateControlKind>,
    pub max_width: u32,
    pub max_height: u32,
    pub supports_alpha: bool,
    pub supported_profiles: Vec<String>,
    pub supported_levels: Vec<String>,
    pub supports_b_frames: bool,
    pub supports_lookahead: bool,
    pub supports_aq: bool,
}

impl EncoderCapabilities {
    /// Checks whether `pixel_format`, `rate_control` and frame dimensions fit these capabilities.
    fn validate_target(
        &self,
        encoder_id: &str,
        pixel_format: ExportPixelFormat,
        rate_control: RateControlKind,
        width: u32,
        height: u32,
    ) -> Result<(), CoreError> {
        if !self.supported_pixel_formats.is_empty()
            && !self.supported_pixel_formats.contains(&pixel_format)
        {
            return Err(CoreError::validation(format!(
                "encoder {encoder_id} does not support pixel format {}",
                pixel_format.as_str()
            )));
        }
        if !self.supported_rate_controls.is_empty()
            && !self.supported_rate_controls.contains(&rate_control)
        {
            return Err(CoreError::validation(format!(
                "encoder {encoder_id} does not support rate control {rate_control:?}"
            )));
        }
        if self.max_width > 0 && width > self.max_width {
            return Err(CoreError::validation(format!(
                "width {width} exceeds encoder {encoder_id} max_width {}",
                self.max_width
            )));
        }
        if self.max_height > 0 && height > self.max_height {
            return Err(CoreError::validation(format!(
                "height {height} exceeds encoder {encoder_id} max_height {}",
                self.max_height
            )));
        }
        Ok(())
    }

    /// Checks full config compatibility including alpha, profile/level and advanced controls.
    fn validate_config(
        &self,
        encoder_id: &str,
        config: &ExportConfig,
        width: u32,
        height: u32,
    ) -> Result<(), CoreError> {
        if !config.include_video {
            return Ok(());
        }
        let (width, height) = config.resolved_dimensions(width, height);
        self.validate_target(
            encoder_id,
            config.pixel_format,
            config.rate_control.kind(),
            width,
            height,
        )?;
        if config.export_alpha && !self.supports_alpha {
            return Err(CoreError::validation(format!(
                "encoder {encoder_id} does not support export_alpha"
            )));
        }
        if let Some(profile) = config.profile.as_deref().map(str::trim)
            && !self.supported_profiles.is_empty()
            && !self
                .supported_profiles
                .iter()
                .any(|supported| supported.eq_ignore_ascii_case(profile))
        {
            return Err(CoreError::validation(format!(
                "encoder {encoder_id} does not support profile '{profile}'"
            )));
        }
        if let Some(level) = config.level.as_deref().map(str::trim)
            && !self.supported_levels.is_empty()
            && !self
                .supported_levels
                .iter()
                .any(|supported| supported.eq_ignore_ascii_case(level))
        {
            return Err(CoreError::validation(format!(
                "encoder {encoder_id} does not support level '{level}'"
            )));
        }
        if config.b_frames.is_some() && !self.supports_b_frames {
            return Err(CoreError::validation(format!(
                "encoder {encoder_id} does not support b_frames override"
            )));
        }
        if config.lookahead_frames.is_some() && !self.supports_lookahead {
            return Err(CoreError::validation(format!(
                "encoder {encoder_id} does not support lookahead_frames override"
            )));
        }
        if config.aq_strength.is_some() && !self.supports_aq {
            return Err(CoreError::validation(format!(
                "encoder {encoder_id} does not support aq_strength override"
            )));
        }
        Ok(())
    }
}

/// Result of the one-frame encoder autodetect probe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncoderInfo {
    pub id: String,
    pub codec: String,
    pub kind: EncoderKind,
    pub available: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub measured_ms: Option<f32>,
    #[serde(default)]
    pub capabilities: EncoderCapabilities,
}
