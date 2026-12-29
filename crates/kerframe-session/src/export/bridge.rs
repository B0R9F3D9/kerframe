//! Channel and snapshot contract between the editor UI and `ExportService`.

use std::path::PathBuf;
use std::sync::Arc;

use kerframe_core::export::{EncoderInfo, ExportCommand, ExportStatus};
use kerframe_core::settings::HardwareSettings;
use kerframe_core::{ArcSwapOption, ProjectSnapshot};
use tokio::sync::mpsc;

/// Immutable project/settings snapshot consumed when an export job starts.
#[derive(Clone)]
pub struct ExportProjectSnapshot {
    pub project: Arc<ProjectSnapshot>,
    pub project_dir: Option<PathBuf>,
    pub hardware: HardwareSettings,
    pub encoders: Arc<[EncoderInfo]>,
}

type ExportStatusReceiver = mpsc::UnboundedReceiver<ExportStatus>;

/// Lightweight UI-side handle to the background export service.
#[derive(Clone)]
pub struct ExportBridge {
    pub command_tx: mpsc::Sender<ExportCommand>,
    pub status_rx: Arc<tokio::sync::Mutex<Option<ExportStatusReceiver>>>,
    pub snapshot: Arc<ArcSwapOption<ExportProjectSnapshot>>,
}

impl ExportBridge {
    #[must_use]
    pub fn new(
        command_tx: mpsc::Sender<ExportCommand>,
        status_rx: ExportStatusReceiver,
        snapshot: Arc<ArcSwapOption<ExportProjectSnapshot>>,
    ) -> Self {
        Self {
            command_tx,
            status_rx: Arc::new(tokio::sync::Mutex::new(Some(status_rx))),
            snapshot,
        }
    }

    pub fn publish(&self, snapshot: ExportProjectSnapshot) {
        self.snapshot.store(Some(Arc::new(snapshot)));
    }

    pub fn clear_snapshot(&self) {
        self.snapshot.store(None);
    }
}
