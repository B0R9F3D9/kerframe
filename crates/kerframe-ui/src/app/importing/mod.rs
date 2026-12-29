//! UI adapter for OS drag-and-drop import: probes in the background, applies the session plan
//! as one atomic transaction and updates modal/banner state.

#[path = "../layout/mod.rs"]
pub mod layout;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use iced::Task;
use kerframe_core::{
    AssetId, AssetKind, CanvasSettings, CoreError, EditSource, MatchFirstClipPolicy,
    MediaLayoutRequest, Transaction,
};
use kerframe_session::importing::{
    Destination, ImportContext, ImportPlan, PreparedImport, plan_import, prepare_import,
};

use crate::app::{App, Message};

impl App {
    pub(crate) fn handle_file_dropped(&mut self, path: PathBuf) -> Task<Message> {
        let destination = if self.cursor_over_media_pool() {
            Destination::Pool
        } else {
            Destination::Timeline(self.transport.playhead_us(), None)
        };
        self.drop_at(path, destination)
    }

    pub(crate) fn drop_existing_asset(
        &mut self,
        asset_id: AssetId,
        at: Destination,
    ) -> Task<Message> {
        let destination = match at {
            Destination::Pool => {
                self.asset_selection = Some(asset_id);
                return Task::none();
            }
            Destination::Timeline(at, target) => (at, target),
        };
        let Some(asset) = self.snapshot.project().find_asset(&asset_id).cloned() else {
            self.record_action_error("Dropped asset is no longer in the media pool".to_owned());
            return Task::none();
        };
        let (playhead, target) = destination;
        let kind = asset.kind;
        let metadata = asset.metadata.clone();
        let duration = match kind {
            AssetKind::Image => kerframe_session::importing::STILL_IMPORT_DURATION_US,
            _ => metadata.duration_us,
        }
        .max(1);
        let start = playhead.max(0);
        let plan = self.engine.plan_media_layout(MediaLayoutRequest {
            asset_id: &asset.id,
            kind,
            metadata: &metadata,
            start_us: start,
            duration_us: duration,
            target_track: target.as_ref(),
            asset_base: "asset",
            link_base: &format!("drop_{}", asset.id),
            audio_default_micro_fade_us: self.settings.hardware.audio_default_micro_fade_us,
        });
        if plan.clip_count == 0 {
            self.record_action_error("Dropped asset has no compatible stream".to_owned());
            return Task::none();
        }
        match self.apply_transaction(Transaction::new(
            "Add media to timeline",
            EditSource::Human,
            plan.commands,
        )) {
            Ok(_) => {
                self.action_error = None;
                self.notify(format!("Added {}", asset.id), None);
            }
            Err(error) => self.record_action_error(format!("Drop rejected: {error}")),
        }
        Task::none()
    }

    pub(crate) fn drop_at(&mut self, path: PathBuf, at: Destination) -> Task<Message> {
        let generation = self.project_generation;
        let project_dir = self.project_dir.clone();
        Task::perform(
            async move {
                let drop_path = path.clone();
                let result = tokio::task::spawn_blocking(move || {
                    prepare_import(&drop_path, project_dir.as_deref())
                })
                .await
                .map_err(|error| format!("import task failed: {error}"))
                .and_then(|result| result);
                Message::ImportCompleted {
                    generation,
                    path,
                    destination: at,
                    result: Box::new(result),
                }
            },
            |message| message,
        )
    }

    pub(crate) fn handle_import_finished(
        &mut self,
        generation: u64,
        path: &Path,
        result: Result<PreparedImport, String>,
        at: &Destination,
    ) -> Task<Message> {
        if generation != self.project_generation {
            return Task::none();
        }
        let prepared = match result {
            Ok(prepared) => prepared,
            Err(error) => {
                self.record_action_warning(format!("Import failed ({}): {error}", path.display()));
                return Task::none();
            }
        };
        match self.apply_prepared_import(path, prepared, at) {
            Ok(outcome) => {
                self.action_error = None;
                self.notify(outcome.message, None);
                self.show_welcome = false;
                if outcome.match_canvas.is_some() {
                    self.match_banner = outcome.match_canvas;
                }
            }
            Err(error) => {
                self.record_action_error(format!("Import rejected ({}): {error}", path.display()));
            }
        }
        Task::none()
    }

    fn apply_prepared_import(
        &mut self,
        path: &Path,
        prepared: PreparedImport,
        destination: &Destination,
    ) -> Result<ImportPlan, CoreError> {
        let context = ImportContext {
            project: self.snapshot.project(),
            engine: &self.engine,
            destination,
            match_first_clip: self.settings.general.match_first_clip,
            audio_default_micro_fade_us: self.settings.hardware.audio_default_micro_fade_us,
        };
        let mut plan = plan_import(path, prepared, context)?;
        if let Some(transaction) = plan.transaction.take() {
            self.apply_transaction(transaction)?;
        }
        if let Some(asset_id) = plan.selected_asset.take() {
            self.asset_selection = Some(asset_id);
        }
        Ok(plan)
    }

    pub(crate) fn accept_match_first_clip(&mut self) -> Task<Message> {
        let Some(canvas) = self.match_banner.take() else {
            return Task::none();
        };
        let _ = self.apply_transaction(Transaction::new(
            "Match first clip",
            EditSource::Human,
            vec![kerframe_core::EditCommand::SetCanvasSettings { canvas }],
        ));
        Task::none()
    }

    pub(crate) fn dismiss_match_first_clip(&mut self) -> Task<Message> {
        self.match_banner = None;
        Task::none()
    }

    pub(crate) fn set_match_first_clip_policy(
        &mut self,
        policy: MatchFirstClipPolicy,
    ) -> Task<Message> {
        if self.settings.general.match_first_clip != policy {
            self.settings.general.match_first_clip = policy;
            self.schedule_settings_save();
        }
        if policy != MatchFirstClipPolicy::Ask {
            self.match_banner = None;
        }
        Task::none()
    }
}

/// Formats a canvas settings summary for the Match First Clip banner.
#[must_use]
pub(crate) fn canvas_summary(canvas: &CanvasSettings) -> String {
    format!(
        "{}×{} {} fps",
        canvas.width,
        canvas.height,
        crate::format::fps(canvas.fps)
    )
}
