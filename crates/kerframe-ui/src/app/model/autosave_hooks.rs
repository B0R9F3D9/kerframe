//! Low-level autosave lifecycle hooks shared by project I/O and editor actions.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kerframe_core::{
    JournalOp, Project, ProjectSnapshot, default_autosaves_root, default_recovery_root,
};

use crate::autosave::{AutosaveConfig, AutosaveEvent, AutosaveService};

use super::super::App;

impl App {
    /// Starts the background autosave worker for explicit recovery/autosave directories.
    /// The window runner owns the service until the event loop returns.
    pub fn enable_autosave_paths(
        &mut self,
        recovery_root: PathBuf,
        autosaves_root: PathBuf,
    ) -> Option<AutosaveService> {
        let config = AutosaveConfig::new(
            recovery_root.clone(),
            autosaves_root,
            self.settings.general.autosave_interval_s,
            self.settings.general.autosave_depth,
        );
        match AutosaveService::start(config, Arc::clone(&self.autosave_target)) {
            Ok(service) => {
                self.autosave = Some(service.handle());
                self.recovery_root = Some(recovery_root);
                tracing::info!("autosave_service_started");
                Some(service)
            }
            Err(error) => {
                tracing::error!(%error, "failed to start autosave service");
                None
            }
        }
    }

    pub(crate) fn start_default_autosave(&mut self) -> Option<AutosaveService> {
        self.enable_autosave_paths(default_recovery_root(), default_autosaves_root())
    }

    pub(in crate::app) fn attach_autosave_current(
        &mut self,
        original_path: Option<PathBuf>,
        mark_dirty: bool,
        replace_session: Option<PathBuf>,
    ) {
        let Some(handle) = self.autosave.clone() else {
            return;
        };
        handle.attach_project(
            Arc::clone(&self.snapshot),
            original_path,
            self.snapshot.revision(),
            mark_dirty,
            replace_session,
        );
    }

    pub(in crate::app) fn record_autosave_op(
        &mut self,
        op: JournalOp,
        snapshot: &Arc<ProjectSnapshot>,
    ) {
        let Some(handle) = self.autosave.clone() else {
            return;
        };
        handle.record_change(Arc::clone(snapshot), snapshot.revision(), op);
    }

    pub(in crate::app) fn notify_autosave_saved(
        &mut self,
        project: &Project,
        path: &Path,
        revision: u64,
    ) {
        let Some(handle) = self.autosave.clone() else {
            return;
        };
        let snapshot = Arc::new(ProjectSnapshot::new(revision, project.clone()));
        handle.notify_saved(snapshot, path.to_path_buf(), revision);
    }

    pub(in crate::app) fn update_autosave_config(&mut self) {
        let Some(handle) = self.autosave.clone() else {
            return;
        };
        handle.update_config(
            self.settings.general.autosave_interval_s,
            self.settings.general.autosave_depth,
        );
    }

    pub(in crate::app) fn flush_autosave_and_close(&mut self) {
        let Some(handle) = self.autosave.take() else {
            return;
        };
        if !handle.mark_clean_and_close(Duration::from_secs(2)) {
            tracing::warn!("autosave worker did not acknowledge clean close");
        }
    }

    pub(crate) fn handle_autosave_event(&mut self, event: AutosaveEvent) {
        match event {
            AutosaveEvent::Error(message) => {
                self.record_action_warning(format!("Autosave failed: {message}"));
            }
        }
    }
}
