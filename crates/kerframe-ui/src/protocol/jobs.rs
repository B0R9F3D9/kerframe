use kerframe_core::export::{ExportCommand, ExportStage, ExportStatus};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

pub type JobId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Peaks,
    AudioConform,
    Thumbnails,
    Proxy,
    CodecProbes,
    CacheScan,
    StillExport,
    Export,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct BackgroundJob {
    pub id: JobId,
    pub kind: JobKind,
    pub title: String,
    pub stage: Option<String>,
    pub progress: Option<f32>,
    pub status: JobStatus,
    pub cancellable: bool,
    pub cancel_token: Option<Arc<AtomicBool>>,
    pub created_at: Instant,
}

impl BackgroundJob {
    pub fn active(&self) -> bool {
        matches!(self.status, JobStatus::Queued | JobStatus::Running)
    }
}

#[derive(Default)]
struct Registry {
    next: u64,
    rows: Vec<BackgroundJob>,
    export: Option<(String, JobId)>,
    cancel_export: Option<Arc<dyn Fn(ExportCommand) + Send + Sync>>,
}

impl Registry {
    fn trim(&mut self) {
        let mut finished = 0;
        self.rows.retain(|j| {
            j.active() || {
                finished += 1;
                finished <= 12
            }
        });
    }

    fn start(
        &mut self,
        kind: JobKind,
        title: String,
        cancel_token: Option<Arc<AtomicBool>>,
    ) -> JobId {
        self.next += 1;
        self.rows.insert(
            0,
            BackgroundJob {
                id: self.next,
                kind,
                title,
                stage: None,
                progress: None,
                status: JobStatus::Running,
                cancellable: cancel_token.is_some(),
                cancel_token,
                created_at: Instant::now(),
            },
        );
        self.next
    }
}

#[derive(Clone, Default)]
pub struct BackgroundJobsState(Arc<Mutex<Registry>>);

impl BackgroundJobsState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn rows(&self) -> Vec<BackgroundJob> {
        self.lock().snapshot()
    }

    pub fn active_count(&self) -> usize {
        self.lock().active_count()
    }

    pub fn start(&self, kind: JobKind, title: String, token: Option<Arc<AtomicBool>>) -> JobId {
        self.lock().start(kind, title, token)
    }

    pub fn finish(&self, id: JobId, error: Option<String>) {
        self.lock().finish(id, error)
    }

    pub fn cancel(&self, id: JobId) {
        let callback = self.lock().request_cancel(id);

        if let Some(send) = callback {
            send(ExportCommand::CancelExport)
        }
    }

    pub fn clear_finished(&self) {
        self.lock().clear_finished()
    }

    pub fn on_cancel_export(&self, f: impl Fn(ExportCommand) + Send + Sync + 'static) {
        self.lock().bind_export(Arc::new(f))
    }

    pub fn sync_export_status(&self, s: &ExportStatus) {
        self.lock().sync_export_status(s)
    }
}

impl Registry {
    fn snapshot(&self) -> Vec<BackgroundJob> {
        self.rows.clone()
    }

    fn active_count(&self) -> usize {
        self.rows.iter().filter(|j| j.active()).count()
    }

    fn finish(&mut self, id: JobId, error: Option<String>) {
        if let Some(index) = self.rows.iter().position(|j| j.id == id && j.active()) {
            let mut j = self.rows.remove(index);
            j.status = if j
                .cancel_token
                .take()
                .is_some_and(|t| t.load(Ordering::Acquire))
            {
                JobStatus::Cancelled
            } else {
                error.map_or(JobStatus::Completed, JobStatus::Failed)
            };
            j.cancellable = false;
            self.rows.insert(0, j);
        }

        self.trim()
    }

    fn request_cancel(&self, id: JobId) -> Option<Arc<dyn Fn(ExportCommand) + Send + Sync>> {
        let j = self
            .rows
            .iter()
            .find(|j| j.id == id && j.active() && j.cancellable)?;

        if let Some(t) = &j.cancel_token {
            t.store(true, Ordering::Release)
        } else if j.kind == JobKind::Export {
            return self.cancel_export.clone();
        }
        None
    }

    fn clear_finished(&mut self) {
        self.rows.retain(BackgroundJob::active)
    }

    fn bind_export(&mut self, f: Arc<dyn Fn(ExportCommand) + Send + Sync>) {
        for row in &mut self.rows {
            if row.kind == JobKind::Export && row.active() {
                row.cancellable = true;
            }
        }
        self.cancel_export = Some(f)
    }

    fn sync_export_status(&mut self, s: &ExportStatus) {
        if s.stage == ExportStage::Idle {
            return;
        }

        let id = match &self.export {
            Some((key, id)) if key == &s.job_id => *id,
            _ => {
                let id = self.start(
                    JobKind::Export,
                    s.output_path.clone().unwrap_or_else(|| s.job_id.clone()),
                    None,
                );
                self.export = Some((s.job_id.clone(), id));
                id
            }
        };
        let cancel = self.cancel_export.is_some();

        if let Some(j) = self.rows.iter_mut().find(|j| j.id == id) {
            j.progress = Some(s.progress.clamp(0., 1.));
            j.stage = Some(
                match s.stage {
                    ExportStage::Preparing => "Preparing",
                    ExportStage::Rendering => "Rendering",
                    ExportStage::Finalizing => "Finalizing",
                    _ => "",
                }
                .into(),
            );
            j.status = match s.stage {
                ExportStage::Completed => JobStatus::Completed,
                ExportStage::Cancelled => JobStatus::Cancelled,
                ExportStage::Failed => JobStatus::Failed(s.error.clone().unwrap_or_default()),
                _ => JobStatus::Running,
            };
            j.cancellable = cancel && j.active();
        }

        self.trim()
    }
}
