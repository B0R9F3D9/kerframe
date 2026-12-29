//! Message families for project lifecycle, recovery, browser model and media flows.

use crate::app::App;
use crate::app::DestructiveIntent;
use crate::app::Message;
use crate::app::layout;
use iced::Task;
use kerframe_session::autosave::AutosaveEvent;

impl App {
    pub(crate) fn handle_project(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NewProject => self.request_destructive(DestructiveIntent::NewProject),
            Message::OpenProject => self.request_destructive(DestructiveIntent::Open),
            Message::OpenRecent(path) => {
                self.request_destructive(DestructiveIntent::OpenRecent(path))
            }
            Message::RequestSave => self.request_save(),
            Message::RequestSaveAs => self.request_save_as(),
            Message::OpenLogs | Message::ExportDiagnostics => {
                self.begin_diagnostics(matches!(message, Message::OpenLogs))
            }
            Message::DiagnosticsFinished(result) => {
                let status = match &result {
                    Ok(Some(path)) => format!("Diagnostic bundle saved: {}", path.display()),
                    Ok(None) => "Diagnostics action finished.".to_owned(),
                    Err(error) => format!("Diagnostics failed: {error}"),
                };
                match result {
                    Ok(Some(path)) => self.notify("Diagnostic bundle saved".to_owned(), Some(path)),
                    Ok(None) => {}
                    Err(error) => self.record_action_error(error),
                }
                if let Some(state) = self.settings_modal.as_mut() {
                    state.status = Some(status);
                }
                Task::none()
            }
            Message::OpenProjectSettings => {
                self.open_project_settings();
                Task::none()
            }
            Message::ProjectSettingsInput(field, value) => {
                self.project_settings_input(field, value);
                Task::none()
            }
            Message::DismissWelcome => {
                self.show_welcome = false;
                Task::none()
            }
            Message::Fps(label) => {
                if let Some(draft) = self.project_settings.as_mut() {
                    draft.custom = label == "Custom";
                    if let Some((_, numerator, denominator)) =
                        layout::FPS.iter().find(|value| value.0 == label)
                    {
                        draft.fps_num = numerator.to_string();
                        draft.fps_den = denominator.to_string();
                    }
                }
                Task::none()
            }
            Message::ProjectSettingsAspect(preset) => {
                self.project_settings_aspect(preset);
                Task::none()
            }
            Message::ApplyProjectSettings => {
                self.apply_project_settings();
                Task::none()
            }
            Message::CancelProjectSettings => {
                self.project_settings = None;
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_recovery(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::UnsavedDecision(decision) => self.apply_unsaved_decision(decision),
            Message::RecoveryFound {
                token,
                path,
                candidates,
            } => {
                self.recovery_found(token, path, candidates);
                Task::none()
            }
            Message::RecoveryLoaded {
                token,
                index,
                result,
            } => self.recovery_loaded(token, index, result),
            Message::RecoveryDiscarded { token, result } => self.recovery_discarded(token, result),
            Message::RecoveryRecover(index) => self.recovery_recover(index),
            Message::RecoveryDiscard(index) => self.recovery_discard(Some(index)),
            Message::RecoveryDiscardAll => self.recovery_discard(None),
            Message::AutosaveEvent(event) => {
                self.handle_autosave_event(event);
                Task::none()
            }
            Message::SavePickFinished { token, path } => self.handle_save_pick(token, path),
            Message::OpenPickFinished { token, path } => self.handle_open_pick(token, path),
            Message::SaveFinished {
                token,
                path,
                revision,
                project,
                result,
            } => self.handle_save_finished(token, path, revision, project, result),
            Message::OpenFinished {
                token,
                path,
                result,
            } => self.handle_open_finished(token, path, result),
            Message::CloseRequested => {
                if self.recovery_prompt.take().is_some() {
                    self.open_generation = self.open_generation.wrapping_add(1);
                }
                self.request_destructive(DestructiveIntent::CloseWindow)
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_browser(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::FileDropped(path) => self.handle_file_dropped(path),
            Message::ImportCompleted {
                generation,
                path,
                destination,
                result,
            } => self.handle_import_finished(generation, &path, *result, &destination),
            #[cfg(test)]
            Message::ImportFinished {
                generation,
                path,
                result,
            } => self.handle_import_finished(
                generation,
                &path,
                result,
                &kerframe_session::importing::Destination::Timeline(
                    self.transport.playhead_us(),
                    None,
                ),
            ),
            Message::MatchFirstClip => self.accept_match_first_clip(),
            Message::DismissMatchBanner => self.dismiss_match_first_clip(),
            Message::SetMatchFirstClipPolicy(policy) => self.set_match_first_clip_policy(policy),
            Message::CreateBin => self.create_bin_action(None),
            Message::CreateChildBin(parent) => self.create_bin_action(Some(parent)),
            Message::BeginRenameBin(bin_id) => {
                self.bin_rename = self
                    .snapshot
                    .project()
                    .bins
                    .iter()
                    .find(|bin| bin.id == bin_id)
                    .map(|bin| (bin_id, bin.name.clone()));
                self.media_menu = None;
                Task::none()
            }
            Message::BinRenameInput(value) => {
                if let Some((_, current)) = self.bin_rename.as_mut() {
                    *current = value;
                }
                Task::none()
            }
            Message::CommitBinRename => {
                self.commit_bin_rename();
                Task::none()
            }
            Message::CancelBinRename => {
                self.bin_rename = None;
                Task::none()
            }
            Message::RemoveBin(bin_id) => {
                self.remove_bin_action(bin_id);
                Task::none()
            }
            Message::MoveAssetToBin(asset_id, bin_id) => {
                self.move_asset_to_bin_action(asset_id, bin_id);
                Task::none()
            }
            Message::OpenAssetSource(asset_id) => {
                if let Some(asset) = self.snapshot.project().find_asset(&asset_id) {
                    self.open_source(asset.clone());
                }
                self.asset_selection = Some(asset_id);
                Task::none()
            }
            Message::SelectAsset(asset_id) => {
                self.asset_selection = Some(asset_id);
                Task::none()
            }
            Message::SelectBin(bin_id) => {
                self.browser.toggle_selected_bin(bin_id);
                Task::none()
            }
            Message::MediaMenu(point, target) => {
                self.menu = None;
                self.gap_menu = None;
                self.panel_menu = None;
                self.close_top_menu();
                self.media_menu = Some((point, target));
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_media(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::RelinkMissingMedia => self.begin_relink_dialog(),
            Message::RelinkPickFinished { generation, path } => {
                self.handle_relink_pick(generation, path)
            }
            Message::RelinkPicked(path) => self.begin_relink_path(path),
            Message::RelinkFinished { generation, result } => {
                self.handle_relink_finished(generation, result)
            }
            Message::StillPickFinished { token, path } => self.handle_still_pick(token, path),
            Message::StillExportFinished { path, result } => {
                self.handle_still_finished(&path, result)
            }
            _ => Task::none(),
        }
    }
}

impl App {
    pub(crate) fn handle_autosave_event(&mut self, event: AutosaveEvent) {
        match event {
            AutosaveEvent::Error(message) => {
                self.record_action_warning(format!("Autosave failed: {message}"));
            }
        }
    }
}
