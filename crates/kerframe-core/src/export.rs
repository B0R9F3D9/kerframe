//! Shared serializable export DTOs: `ExportConfig`, `ExportCommand`, `ExportStatus`,
//! `ExportStage`, `ExportBottleneck`, `ExportPixelFormat`, `RateControl` and `EncoderInfo`.
//!
//! These types are defined once here and reused by `kerframe-render`, `kerframe-cli`,
//! `kerframe-ui` and `kerframe-mcp`; they contain no GPU/FFmpeg/async types.
use serde::{Deserialize, Serialize};

use crate::model::ColorSpace;
use crate::time::TimeUs;

/// Output pixel format for YUV420 exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportPixelFormat {
    #[default]
    Yuv420p,
    Yuv420p10le,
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

impl Default for RateControl {
    fn default() -> Self {
        Self::Crf { value: 18.0 }
    }
}

/// Full export configuration shared by UI, CLI, render and MCP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportConfig {
    pub output_path: String,
    /// Target codec family: `h264`, `hevc` or `av1`.
    pub codec: String,
    /// Explicit FFmpeg encoder id (for example `libx264`); `None` selects an available one.
    pub encoder: Option<String>,
    pub rate_control: RateControl,
    pub preset: Option<String>,
    pub profile: Option<String>,
    pub pixel_format: ExportPixelFormat,
    pub color_space: ColorSpace,
    pub extra_ffmpeg_args: Vec<String>,
    pub include_audio: bool,
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            output_path: String::new(),
            codec: "h264".to_owned(),
            encoder: None,
            rate_control: RateControl::default(),
            preset: Some("medium".to_owned()),
            profile: None,
            pixel_format: ExportPixelFormat::Yuv420p,
            color_space: ColorSpace::Bt709,
            extra_ffmpeg_args: Vec::new(),
            include_audio: false,
        }
    }
}

/// Commands sent from the UI/host to `ExportService`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "payload", rename_all = "snake_case")]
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
            error: None,
            frames_rendered: 0,
            total_frames: 0,
            output_path: None,
        }
    }
}

/// Whether an encoder is hardware-accelerated or software.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderKind {
    Hardware,
    Software,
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
}
