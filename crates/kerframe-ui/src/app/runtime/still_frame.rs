//! Background full-resolution still-frame export on the shared GPU context.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use iced::Task;
use kerframe_core::TimeUs;
use kerframe_media::MediaEngine;
use kerframe_render::StillFrameResult;

use crate::app::{App, Message};

impl App {
    pub(in crate::app) fn export_still_frame(&mut self) -> Task<Message> {
        self.still_generation = self.still_generation.wrapping_add(1);
        let token = self.still_generation;
        self.pending_still_time_us = self.transport.playhead_us();
        let project_name = {
            let raw = self.snapshot.project().metadata.name.trim();
            if raw.is_empty() {
                "Untitled".to_owned()
            } else {
                raw.to_owned()
            }
        }
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                ch
            }
        })
        .collect::<String>();
        let timecode = crate::timeline::format_timecode_us(self.pending_still_time_us)
            .replace([':', '.'], "-");
        let file_name = format!("{project_name}-{timecode}.png");
        let directory = self.project_dir.clone();
        Task::perform(
            async move {
                let mut dialog = rfd::AsyncFileDialog::new()
                    .add_filter("PNG Image", &["png"])
                    .add_filter("JPEG Image", &["jpg", "jpeg"])
                    .set_file_name(file_name)
                    .set_title("Export Still Frame");
                if let Some(directory) = directory {
                    dialog = dialog.set_directory(directory);
                }
                let path = dialog
                    .save_file()
                    .await
                    .map(|handle| handle.path().to_path_buf());
                Message::StillPickFinished { token, path }
            },
            |message| message,
        )
    }

    pub(in crate::app) fn handle_still_pick(
        &mut self,
        token: u64,
        path: Option<PathBuf>,
    ) -> Task<Message> {
        if token != self.still_generation {
            return Task::none();
        }
        match path {
            Some(path) => self.export_still_frame_to_path(path, self.pending_still_time_us),
            None => Task::none(),
        }
    }

    /// Renders the current project frame at `time_us` in full canvas resolution to `path`
    /// (`.png`/`.jpg`/`.jpeg`) off the UI thread through the shared `GpuContext`.
    pub fn export_still_frame_to_path(&mut self, path: PathBuf, time_us: TimeUs) -> Task<Message> {
        let snapshot = Arc::clone(&self.snapshot);
        let project_dir = self.project_dir.clone();
        let jobs = self.hud.jobs.clone();
        let id = jobs.start(
            crate::jobs::JobKind::StillExport,
            path.display().to_string(),
            None,
        );
        let gpu_slot = Arc::clone(&self.gpu_slot);
        Task::perform(
            async move {
                let result = async {
                    let gpu = gpu_slot.wait().await?;
                    let worker_path = path.clone();
                    tokio::task::spawn_blocking(move || {
                        let mut engine = MediaEngine::new();
                        if let Some(directory) = project_dir {
                            engine = engine.with_project_dir(directory);
                        }
                        gpu.export_still_frame(
                            snapshot.project(),
                            time_us,
                            &mut engine,
                            &worker_path,
                            None,
                        )
                        .map_err(|error| error.to_string())
                    })
                    .await
                    .map_err(|error| format!("still frame task failed: {error}"))?
                }
                .await;
                jobs.finish(id, result.as_ref().err().cloned());
                Message::StillExportFinished { path, result }
            },
            |message| message,
        )
    }

    pub(in crate::app) fn handle_still_finished(
        &mut self,
        path: &Path,
        result: Result<StillFrameResult, String>,
    ) -> Task<Message> {
        match result {
            Ok(result) => {
                tracing::info!("export_still_frame_completed");
                self.action_error = None;
                let file_name = result.path.file_name().map_or_else(
                    || result.path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                self.notify(format!("Still saved: {file_name}"), Some(result.path));
            }
            Err(error) => {
                tracing::error!(%error,"export_still_frame_failed");
                self.record_action_error(format!(
                    "Export Still Frame failed ({}): {error}",
                    path.display()
                ));
            }
        }
        Task::none()
    }
}
