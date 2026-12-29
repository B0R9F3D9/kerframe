use crate::app::App;
use crate::panes::browser::media_panel::plan_relink;
use crate::protocol::{Message, RelinkTarget};
use iced::Task;
use kerframe_core::{AssetId, EditCommand, EditSource, MediaBinId, Transaction};
use std::path::PathBuf;

impl App {
    pub(crate) fn create_bin_action(&mut self, parent: Option<MediaBinId>) -> Task<Message> {
        let id = self.engine.fresh_media_bin_id("bin");
        let next_number = self.snapshot.project().bins.len() + 1;
        let label = format!("New Folder {next_number}");
        let _ = self.apply_transaction(Transaction::new(
            "Create bin",
            EditSource::Human,
            vec![EditCommand::CreateBin {
                bin_id: id,
                name: label,
                parent_id: parent,
            }],
        ));
        self.media_menu = None;
        Task::none()
    }

    pub(crate) fn commit_bin_rename(&mut self) {
        let Some((bin_id, name)) = self.bin_rename.take() else {
            return;
        };
        let _ = self.apply_transaction(Transaction::new(
            "Rename bin",
            EditSource::Human,
            vec![EditCommand::RenameBin { bin_id, name }],
        ));
        self.media_menu = None;
    }

    pub(crate) fn remove_bin_action(&mut self, bin_id: MediaBinId) {
        let _ = self.apply_transaction(Transaction::new(
            "Remove bin",
            EditSource::Human,
            vec![EditCommand::RemoveBin { bin_id }],
        ));
        self.media_menu = None;
    }

    pub(crate) fn move_asset_to_bin_action(
        &mut self,
        asset_id: AssetId,
        bin_id: Option<MediaBinId>,
    ) {
        let _ = self.apply_transaction(Transaction::new(
            "Move asset to bin",
            EditSource::Human,
            vec![EditCommand::MoveAssetToBin { asset_id, bin_id }],
        ));
        self.media_menu = None;
    }

    pub(crate) fn handle_relink_pick(
        &mut self,
        generation: u64,
        path: Option<PathBuf>,
    ) -> Task<Message> {
        if generation != self.project_generation {
            return Task::none();
        }
        match path {
            Some(path) => self.begin_relink_path(path),
            None => Task::none(),
        }
    }

    pub(crate) fn begin_relink_path(&mut self, path: PathBuf) -> Task<Message> {
        let generation = self.project_generation;
        let snapshot = std::sync::Arc::clone(&self.snapshot);
        let project_dir = self.project_dir.clone();
        self.media_menu = None;
        Task::perform(
            async move {
                let result = tokio::task::spawn_blocking(move || {
                    plan_relink(snapshot.project(), &path, project_dir.as_deref())
                })
                .await
                .map_err(|error| format!("relink task failed: {error}"))
                .and_then(|result| result);
                Message::RelinkFinished { generation, result }
            },
            |message| message,
        )
    }

    pub(crate) fn handle_relink_finished(
        &mut self,
        generation: u64,
        result: Result<Vec<RelinkTarget>, String>,
    ) -> Task<Message> {
        if generation != self.project_generation {
            return Task::none();
        }
        match result {
            Ok(targets) if !targets.is_empty() => {
                let commands: Vec<EditCommand> = targets
                    .into_iter()
                    .map(|target| EditCommand::RelinkAsset {
                        asset_id: target.asset_id,
                        relative_path: target.relative_path,
                        fallback_absolute_path: target.fallback_absolute_path,
                        metadata: target.metadata,
                    })
                    .collect();
                let count = commands.len();
                match self.apply_transaction(Transaction::new(
                    "Relink Missing Media",
                    EditSource::Human,
                    commands,
                )) {
                    Ok(_) => {
                        self.action_error = None;
                        if matches!(
                            self.notice.as_ref().and_then(|t| t.action.as_ref()),
                            Some(crate::app::toast_queue::ToastAction::RelinkMedia)
                        ) {
                            self.dismiss_toast(self.notice_id);
                        }
                        self.notify_missing_media(Some(count));
                    }
                    Err(error) => {
                        self.record_action_error(format!("Relink failed: {error}"));
                    }
                }
            }
            Ok(_) => {
                self.record_action_error("Relink failed: no matching media files found".to_owned());
            }
            Err(error) => {
                self.record_action_error(format!("Relink failed: {error}"));
            }
        }
        Task::none()
    }
}
