//! Channel and snapshot contract between the editor UI and `ExportService`.

use std::path::PathBuf;
use std::sync::Arc;

use kerframe_core::export::{EncoderInfo, ExportCommand, ExportConfig, ExportStatus};
use kerframe_core::settings::HardwareSettings;
use kerframe_core::{ArcSwapOption, ProjectSnapshot};
use tokio::sync::{Notify, mpsc, oneshot};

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
    pub(super) command_tx: mpsc::Sender<ExportRequest>,
    pub(super) status_rx: Arc<tokio::sync::Mutex<Option<ExportStatusReceiver>>>,
    snapshot: Arc<ArcSwapOption<ExportProjectSnapshot>>,
    probes_ready: Arc<Notify>,
}

impl std::hash::Hash for ExportBridge {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.status_rx).hash(state);
    }
}

impl ExportBridge {
    pub async fn next_status(&self) -> Option<ExportStatus> {
        let mut slot = self.status_rx.lock().await;
        let status = slot.as_mut()?.recv().await;
        if status.is_none() {
            slot.take();
        }

        status
    }

    #[must_use]
    pub fn new(
        command_tx: mpsc::Sender<ExportRequest>,
        status_rx: ExportStatusReceiver,
        snapshot: Arc<ArcSwapOption<ExportProjectSnapshot>>,
    ) -> Self {
        Self {
            command_tx,
            status_rx: Arc::new(tokio::sync::Mutex::new(Some(status_rx))),
            snapshot,
            probes_ready: Arc::default(),
        }
    }

    pub fn try_submit(&self, command: ExportCommand) -> Result<(), ExportRequestError> {
        self.command_tx
            .try_send(command.into())
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    ExportRequestError::Rejected("Export queue full".into())
                }
                mpsc::error::TrySendError::Closed(_) => ExportRequestError::Unavailable,
            })
    }

    pub fn current_snapshot(&self) -> Result<Arc<ExportProjectSnapshot>, ExportRequestError> {
        self.snapshot
            .load_full()
            .ok_or(ExportRequestError::Unavailable)
    }

    pub fn publish(&self, snapshot: ExportProjectSnapshot) {
        let ready = !snapshot.encoders.is_empty();
        self.snapshot.store(Some(Arc::new(snapshot)));
        if ready {
            self.probes_ready.notify_waiters();
        }
    }

    pub async fn encoders(&self) -> Result<Arc<[EncoderInfo]>, ExportRequestError> {
        loop {
            let ready = self.probes_ready.notified();
            let snapshot = self.current_snapshot()?;
            if !snapshot.encoders.is_empty() {
                return Ok(Arc::clone(&snapshot.encoders));
            }
            drop(snapshot);

            ready.await;
        }
    }

    pub fn clear_snapshot(&self) {
        self.snapshot.store(None);
        self.probes_ready.notify_waiters();
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ExportRequestError {
    #[error("Unknown export job: {0}")]
    UnknownJob(String),
    #[error("No export job")]
    NoJob,
    #[error("{0}")]
    Rejected(String),
    #[error("Export service unavailable")]
    Unavailable,
}

pub(super) type ExportReply = oneshot::Sender<Result<ExportStatus, ExportRequestError>>;

#[derive(Debug)]
pub enum ExportRequest {
    Command {
        command: Box<ExportCommand>,
        job_id: Option<String>,
        reply: Option<ExportReply>,
    },
    Status {
        job_id: Option<String>,
        reply: ExportReply,
    },
}

impl From<ExportCommand> for ExportRequest {
    fn from(command: ExportCommand) -> Self {
        Self::Command {
            command: Box::new(command),
            job_id: None,
            reply: None,
        }
    }
}

impl ExportBridge {
    async fn request(
        &self,
        make: impl FnOnce(ExportReply) -> ExportRequest,
    ) -> Result<ExportStatus, ExportRequestError> {
        let (reply, rx) = oneshot::channel();
        self.command_tx
            .send(make(reply))
            .await
            .map_err(|_| ExportRequestError::Unavailable)?;

        rx.await.map_err(|_| ExportRequestError::Unavailable)?
    }

    pub async fn start_export(&self, config: ExportConfig) -> Result<String, ExportRequestError> {
        let status = self
            .request(|reply| ExportRequest::Command {
                command: Box::new(ExportCommand::StartExport(config)),
                job_id: None,
                reply: Some(reply),
            })
            .await?;

        Ok(status.job_id)
    }

    pub async fn status(&self, job_id: Option<String>) -> Result<ExportStatus, ExportRequestError> {
        self.request(|reply| ExportRequest::Status { job_id, reply })
            .await
    }

    pub async fn cancel_export(
        &self,
        job_id: Option<String>,
    ) -> Result<ExportStatus, ExportRequestError> {
        self.request(|reply| ExportRequest::Command {
            command: Box::new(ExportCommand::CancelExport),
            job_id,
            reply: Some(reply),
        })
        .await
    }
}
