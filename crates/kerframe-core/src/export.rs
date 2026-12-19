//! Shared serializable export DTOs: `ExportConfig`, `ExportPreset`, `ExportCommand`,
//! `ExportStatus`, `ExportStage`, `ExportBottleneck`, `ExportPixelFormat`, `RateControl`,
//! `EncoderSpeed`, `AudioCodec`, `EncoderInfo` and `EncoderCapabilities`.
//!
//! These types are defined once here and reused by `kerframe-render`, `kerframe-cli`,
//! `kerframe-ui` and `kerframe-mcp`; they contain no GPU/FFmpeg/async types.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::model::ColorSpace;
use crate::time::TimeUs;

/// Default EBU R128 integrated loudness normalization target in LUFS.
pub const DEFAULT_TARGET_LUFS: f32 = -14.0;
/// Discord free-tier upload ceiling target used by `ExportPreset::Discord10Mb`.
pub const DISCORD_10MB_BYTES: u64 = 10 * 1024 * 1024;
/// Container overhead margin deducted when sizing target-size VBR bitrates.
const TARGET_SIZE_OVERHEAD_PERCENT: u128 = 5;
/// Minimum allowed video bitrate returned by the target-size calculator.
const MIN_TARGET_VIDEO_BITRATE_KBPS: u32 = 100;

/// Output pixel format for YUV420 exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportPixelFormat {
    Nv12,
    P010le,
    #[default]
    Yuv420p,
    Yuv420p10le,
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
        }
    }

    /// Returns whether this format encodes 10-bit luma/chroma samples.
    #[must_use]
    pub fn is_10bit(self) -> bool {
        matches!(self, Self::P010le | Self::Yuv420p10le)
    }
}

/// Hardware/archival speed-vs-quality preset for encoders (e.g. NVENC split defaults).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EncoderSpeed {
    #[default]
    Fast,
    Quality,
}

/// Audio encoder family used when muxing audio into the export container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

/// Infers the default container audio codec from `output_path` (`Opus` for MKV/WebM, else `Aac`).
#[must_use]
pub fn default_audio_codec_for_path(output_path: &str) -> AudioCodec {
    let lower = output_path.trim().to_ascii_lowercase();
    if lower.ends_with(".mkv") || lower.ends_with(".webm") {
        AudioCodec::Opus
    } else {
        AudioCodec::Aac
    }
}

/// Rate-control mode identifier paired with [`RateControl`] for capability checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateControlKind {
    Cqp,
    Vbr,
    Crf,
}

/// Rate-control mode of the video encoder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RateControl {
    Cqp {
        qp: u32,
    },
    Vbr {
        bitrate_kbps: u32,
        #[serde(default)]
        max_bitrate_kbps: Option<u32>,
    },
    Crf {
        value: f32,
    },
}

impl RateControl {
    /// Returns the rate-control family without numeric parameters.
    #[must_use]
    pub fn kind(&self) -> RateControlKind {
        match self {
            Self::Cqp { .. } => RateControlKind::Cqp,
            Self::Vbr { .. } => RateControlKind::Vbr,
            Self::Crf { .. } => RateControlKind::Crf,
        }
    }
}

impl Default for RateControl {
    fn default() -> Self {
        Self::Crf { value: 18.0 }
    }
}

fn default_target_lufs() -> Option<f32> {
    Some(DEFAULT_TARGET_LUFS)
}

/// Named export preset with target-size bitrate calculation (`CORE_SCHEMA.md` 3.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportPreset {
    YouTube1080p60,
    YouTube4k60,
    Discord10Mb,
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
            output_path,
            include_audio,
            export_preset: Some(self),
            ..ExportConfig::default()
        };
        match self {
            Self::YouTube1080p60 => {
                config.codec = "h264".to_owned();
                config.pixel_format = ExportPixelFormat::Yuv420p;
                config.rate_control = RateControl::Vbr {
                    bitrate_kbps: 15_000,
                    max_bitrate_kbps: Some(20_000),
                };
            }
            Self::YouTube4k60 => {
                config.codec = "hevc".to_owned();
                config.pixel_format = ExportPixelFormat::Yuv420p10le;
                config.rate_control = RateControl::Vbr {
                    bitrate_kbps: 45_000,
                    max_bitrate_kbps: Some(60_000),
                };
            }
            Self::Discord10Mb => {
                config.codec = "h264".to_owned();
                config.pixel_format = ExportPixelFormat::Yuv420p;
                let audio_kbps = if include_audio { 96 } else { 0 };
                let video_kbps =
                    Self::calculate_bitrate_kbps(DISCORD_10MB_BYTES, duration_us, audio_kbps)?;
                config.audio_bitrate_kbps = include_audio.then_some(audio_kbps);
                config.rate_control = RateControl::Vbr {
                    bitrate_kbps: video_kbps,
                    max_bitrate_kbps: Some(video_kbps.saturating_mul(5) / 4),
                };
            }
        }
        Ok(config)
    }
}

/// Full export configuration shared by UI, CLI, render and MCP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportConfig {
    pub output_path: String,
    /// Target codec family: `h264`, `hevc` or `av1`.
    pub codec: String,
    /// Explicit FFmpeg encoder id (for example `libopenh264`); `None` selects an available one.
    pub encoder: Option<String>,
    pub rate_control: RateControl,
    pub encoder_speed: EncoderSpeed,
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_preset: Option<ExportPreset>,
    pub profile: Option<String>,
    pub pixel_format: ExportPixelFormat,
    pub color_space: ColorSpace,
    pub range: Option<(TimeUs, TimeUs)>,
    pub audio_codec: Option<AudioCodec>,
    pub audio_bitrate_kbps: Option<u32>,
    pub include_audio: bool,
    #[serde(default = "default_target_lufs")]
    pub target_lufs: Option<f32>,
    #[serde(default)]
    pub use_render_cache: bool,
    /// Enables lossless GOP copy for unchanged segments with automatic GPU-encode fallback.
    #[serde(default = "default_smart_cut")]
    pub smart_cut: bool,
    #[serde(default)]
    pub encoder_options: BTreeMap<String, String>,
    pub extra_ffmpeg_args: Vec<String>,
}

fn default_smart_cut() -> bool {
    true
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            output_path: String::new(),
            codec: "h264".to_owned(),
            encoder: None,
            rate_control: RateControl::default(),
            encoder_speed: EncoderSpeed::default(),
            preset: Some("medium".to_owned()),
            export_preset: None,
            profile: None,
            pixel_format: ExportPixelFormat::Yuv420p,
            color_space: ColorSpace::Bt709,
            range: None,
            audio_codec: None,
            audio_bitrate_kbps: None,
            include_audio: false,
            target_lufs: Some(DEFAULT_TARGET_LUFS),
            use_render_cache: false,
            smart_cut: default_smart_cut(),
            encoder_options: BTreeMap::new(),
            extra_ffmpeg_args: Vec::new(),
        }
    }
}

impl ExportConfig {
    /// Returns the audio codec to use, defaulting to `Opus` for MKV/WebM and `Aac` otherwise.
    #[must_use]
    pub fn resolved_audio_codec(&self) -> AudioCodec {
        self.audio_codec
            .unwrap_or_else(|| default_audio_codec_for_path(&self.output_path))
    }

    /// Returns the configured audio bitrate or the default bitrate for [`Self::resolved_audio_codec`].
    #[must_use]
    pub fn resolved_audio_bitrate_kbps(&self) -> u32 {
        self.audio_bitrate_kbps
            .unwrap_or_else(|| self.resolved_audio_codec().default_bitrate_kbps())
    }

    /// Validates self-consistent configuration values prior to encoder matching.
    pub fn validate(&self) -> Result<(), CoreError> {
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
        if let RateControl::Crf { value } = self.rate_control
            && (!value.is_finite() || value < 0.0)
        {
            return Err(CoreError::validation(format!(
                "crf value {value} must be finite and non-negative"
            )));
        }
        if let RateControl::Vbr {
            bitrate_kbps,
            max_bitrate_kbps,
        } = self.rate_control
        {
            if bitrate_kbps == 0 {
                return Err(CoreError::validation("vbr bitrate_kbps must be positive"));
            }
            if let Some(max_kbps) = max_bitrate_kbps
                && max_kbps < bitrate_kbps
            {
                return Err(CoreError::validation(format!(
                    "vbr max_bitrate_kbps {max_kbps} must be >= bitrate_kbps {bitrate_kbps}"
                )));
            }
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

    /// Validates `self` and output dimensions against `encoder.capabilities` before starting.
    pub fn validate_against_encoder(
        &self,
        encoder: &EncoderInfo,
        width: u32,
        height: u32,
    ) -> Result<(), CoreError> {
        self.validate()?;
        if !encoder.available {
            return Err(CoreError::validation(format!(
                "encoder {} is unavailable: {}",
                encoder.id,
                encoder.reason.as_deref().unwrap_or("unknown reason")
            )));
        }
        if !encoder.codec.eq_ignore_ascii_case(self.codec.trim()) {
            return Err(CoreError::validation(format!(
                "encoder {} outputs codec {}, expected {}",
                encoder.id, encoder.codec, self.codec
            )));
        }
        encoder.capabilities.validate_target(
            &encoder.id,
            self.pixel_format,
            self.rate_control.kind(),
            width,
            height,
        )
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
    #[serde(default)]
    pub fallback_reason: Option<String>,
}

/// Whether an encoder is hardware-accelerated or software.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderKind {
    Hardware,
    Software,
}

/// Supported pixel formats, rate-control modes and dimensions declared for an encoder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EncoderCapabilities {
    pub supported_pixel_formats: Vec<ExportPixelFormat>,
    pub supported_rate_controls: Vec<RateControlKind>,
    pub max_width: u32,
    pub max_height: u32,
}

impl EncoderCapabilities {
    /// Checks whether `pixel_format`, `rate_control` and frame dimensions fit these capabilities.
    pub fn validate_target(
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
