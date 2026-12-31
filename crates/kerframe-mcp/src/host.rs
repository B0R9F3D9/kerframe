use crate::McpError;
use kerframe_core::export::{EncoderInfo, ExportConfig, ExportStatus};
use kerframe_core::frames::AudioPeaks;
use kerframe_core::model::render::{FrameImages, FrameRenderRequest};
use kerframe_core::{ApplyOutcome, AssetId, ProjectSnapshot, TimeUs, TrackId, Transaction};
use schemars::JsonSchema;
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc};

pub struct HostProjectSnapshot {
    pub snapshot: Arc<ProjectSnapshot>,
    pub project_dir: Option<PathBuf>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeaksRequest {
    pub asset_id: AssetId,
    #[schemars(range(min = 1))]
    pub step_ms: Option<u32>,
    pub start_us: Option<TimeUs>,
    pub end_us: Option<TimeUs>,
    /// Defaults to 1000.
    #[schemars(range(min = 1, max = 10000))]
    pub max_points: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SilenceRequest {
    /// Peak amplitude by default, or channel-averaged RMS in 5 ms intervals.
    #[serde(default)]
    pub mode: kerframe_core::frames::SilenceMode,
    pub asset_id: AssetId,
    pub stream_index: Option<u32>,
    /// Defaults to -40 dBFS.
    pub threshold_db: Option<f32>,
    /// Defaults to 300 ms.
    pub min_duration_ms: Option<u32>,
    /// Keep this much audio at each edge of a pause. Defaults to 100 ms.
    pub padding_ms: Option<u32>,
}

#[async_trait::async_trait]
pub trait McpHost: Send + Sync + 'static {
    async fn project_snapshot(&self) -> Result<HostProjectSnapshot, McpError>;

    async fn apply_transaction(
        &self,
        tx: Transaction,
        expected_revision: Option<u64>,
    ) -> Result<ApplyOutcome, McpError>;

    async fn undo(&self) -> Result<ApplyOutcome, McpError>;

    async fn import_asset(&self, path: PathBuf) -> Result<ApplyOutcome, McpError>;

    async fn import_subtitles(
        &self,
        path: PathBuf,
        track_id: Option<TrackId>,
    ) -> Result<ApplyOutcome, McpError>;

    async fn render_frames(&self, request: FrameRenderRequest) -> Result<FrameImages, McpError>;

    async fn audio_peaks(&self, request: PeaksRequest) -> Result<AudioPeaks, McpError>;

    async fn detect_silences(
        &self,
        request: SilenceRequest,
    ) -> Result<Vec<(TimeUs, TimeUs)>, McpError>;

    async fn encoders(&self) -> Result<Vec<EncoderInfo>, McpError>;

    async fn start_export(&self, config: ExportConfig) -> Result<String, McpError>;

    async fn export_status(&self, job_id: Option<String>) -> Result<ExportStatus, McpError>;

    async fn cancel_export(&self, job_id: Option<String>) -> Result<ExportStatus, McpError>;
}
