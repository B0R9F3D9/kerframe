//! Export modal orchestration, bridge snapshot publishing and status routing.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use iced::Subscription;
use iced::Task;
use iced::futures::Stream;
use kerframe_core::{ExportCommand, ExportStage, ExportStatus};

use crate::app::{App, Message};
use crate::modals::export::{
    ExportBridge, ExportModalAction, ExportModalMessage, ExportModalState,
};

#[derive(Clone)]
struct ExportStatusSubscriptionKey(Arc<tokio::sync::Mutex<Option<StatusReceiver>>>);

impl std::hash::Hash for ExportStatusSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

type StatusReceiver = tokio::sync::mpsc::UnboundedReceiver<ExportStatus>;
type StatusStream = std::pin::Pin<Box<dyn Stream<Item = ExportStatus> + Send + 'static>>;

fn status_stream(key: &ExportStatusSubscriptionKey) -> StatusStream {
    let slot = Arc::clone(&key.0);
    Box::pin(iced::futures::stream::unfold(slot, |slot| async move {
        let mut guard = slot.lock().await;
        let receiver = guard.as_mut()?;
        let outcome = receiver.recv().await;
        drop(guard);
        match outcome {
            Some(status) => Some((status, slot)),
            None => {
                slot.lock().await.take();
                None
            }
        }
    }))
}

pub(crate) fn export_status_subscription(bridge: &ExportBridge) -> Subscription<Message> {
    Subscription::run_with(
        ExportStatusSubscriptionKey(Arc::clone(&bridge.status_rx)),
        status_stream,
    )
    .map(Message::ExportStatus)
}

impl App {
    pub(crate) fn open_export_modal(&mut self) -> Task<Message> {
        self.open_export_modal_state();
        load_templates_task()
    }

    pub(crate) fn open_export_modal_state(&mut self) {
        self.publish_export_snapshot();
        self.hud.panel = None;
        self.menus_closed_for_modal();
        let mut state = ExportModalState::open(
            self.snapshot.project(),
            self.project_dir.as_deref(),
            &self.settings.export_defaults,
            &self.encoders,
        );
        state.active_status = self.last_export_status.clone();
        self.export_modal = Some(state);
    }

    fn menus_closed_for_modal(&mut self) {
        self.menu = None;
        self.gap_menu = None;
        self.marker_menu = None;
        self.close_top_menu();
    }

    pub(crate) fn export_modal_message(&mut self, message: ExportModalMessage) -> Task<Message> {
        if self.export_modal.is_none() {
            return Task::none();
        }
        let project = self.snapshot.project();
        let encoders = &self.encoders;
        let Some(state) = self.export_modal.as_mut() else {
            return Task::none();
        };
        let action = crate::modals::export::update(state, message, project, encoders);
        match action {
            ExportModalAction::None => Task::none(),
            ExportModalAction::Close => {
                self.export_modal = None;
                Task::none()
            }
            ExportModalAction::StartExport(config) => {
                if let Some(bridge) = &self.export_bridge {
                    if bridge
                        .command_tx
                        .try_send(ExportCommand::StartExport(config))
                        .is_err()
                    {
                        if let Some(state) = self.export_modal.as_mut() {
                            state.start_pending = false;
                        }
                        self.record_action_error(
                            "Export service is busy or unavailable".to_owned(),
                        );
                    }
                    Task::none()
                } else {
                    if let Some(state) = self.export_modal.as_mut() {
                        state.start_pending = false;
                    }
                    self.record_action_error("Export service is unavailable".to_owned());
                    Task::none()
                }
            }
            ExportModalAction::CancelExport => {
                if let Some(bridge) = &self.export_bridge {
                    let _ = bridge.command_tx.try_send(ExportCommand::CancelExport);
                }
                Task::none()
            }
            ExportModalAction::CopyConfigJson(json) => {
                self.notify_for("Export config copied".to_owned(), Duration::from_secs(3));
                iced::clipboard::write(json)
            }
            ExportModalAction::BrowseOutputPath { directory } => Task::perform(
                async move {
                    let mut dialog = rfd::AsyncFileDialog::new().set_title("Export location");
                    if !directory.as_os_str().is_empty() && directory.exists() {
                        dialog = dialog.set_directory(&directory);
                    }
                    dialog
                        .pick_folder()
                        .await
                        .map(|handle| handle.path().to_path_buf())
                },
                |path| {
                    Message::ExportModal(path.map_or(
                        ExportModalMessage::Noop,
                        ExportModalMessage::LocationChanged,
                    ))
                },
            ),
            ExportModalAction::LoadTemplates => load_templates_task(),
            ExportModalAction::SaveTemplate { name, config } => Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        crate::modals::export::presets::save_export_template(&name, &config)
                    })
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|result| result)
                },
                |result| Message::ExportModal(ExportModalMessage::TemplateSaved(result)),
            ),
            ExportModalAction::DeleteTemplate { path } => {
                let delete_path = path.clone();
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            crate::modals::export::presets::delete_export_template(&delete_path)
                        })
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|result| result)
                    },
                    move |result| {
                        Message::ExportModal(ExportModalMessage::TemplateDeleted { path, result })
                    },
                )
            }
        }
    }

    pub(crate) fn export_status_event(&mut self, status: ExportStatus) -> Task<Message> {
        if status.stage == ExportStage::Failed
            && let Some(active) = &self.last_export_status
            && active.job_id != status.job_id
            && matches!(
                active.stage,
                ExportStage::Preparing | ExportStage::Rendering | ExportStage::Finalizing
            )
        {
            self.record_action_error(status.error.unwrap_or_else(|| "Export failed".to_owned()));
            return Task::none();
        }

        self.hud.jobs.sync_export_status(&status);
        self.last_export_status = Some(status.clone());
        if let Some(state) = self.export_modal.as_mut() {
            state.apply_status(status.clone());
        }
        match status.stage {
            ExportStage::Completed => {
                let path = status.output_path.map(PathBuf::from);
                self.notify("Export complete".to_owned(), path);
            }
            ExportStage::Failed => {
                let error = status.error.unwrap_or_else(|| "Export failed".to_owned());
                self.record_action_error(format!("Export failed: {error}"));
            }
            ExportStage::Cancelled => {
                self.notify_for("Export cancelled".to_owned(), Duration::from_secs(4));
            }
            _ => {}
        }
        Task::none()
    }

    #[cfg(test)]
    pub(crate) fn attach_export_bridge_for_test(&mut self, bridge: ExportBridge) {
        self.export_bridge = Some(bridge);
        self.configure_export_bridge();
    }
}

fn load_templates_task() -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(crate::modals::export::presets::load_export_templates)
                .await
                .unwrap_or_default()
        },
        |templates| Message::ExportModal(ExportModalMessage::TemplatesLoaded(templates)),
    )
}

#[cfg(test)]
mod tests {
    use kerframe_core::{CanvasSettings, ExportStage, ExportStatus, Project};

    #[test]
    fn rejected_second_start_keeps_active_export() -> Result<(), Box<dyn std::error::Error>> {
        let project = Project::new(CanvasSettings::default());
        let mut app = crate::app::tests::test_app_with_project(project)?;
        app.open_export_modal_state();

        let active = ExportStatus {
            job_id: "export-1".into(),
            stage: ExportStage::Rendering,
            ..ExportStatus::default()
        };
        let _ = app.export_status_event(active.clone());
        let _ = app.export_status_event(ExportStatus {
            job_id: "export-2".into(),
            stage: ExportStage::Failed,
            error: Some("An export job is already running".into()),
            ..ExportStatus::default()
        });

        let state = app.export_modal.as_ref().ok_or("missing export modal")?;
        assert!(state.is_running());
        assert_eq!(state.active_status.as_ref(), Some(&active));
        assert_eq!(app.last_export_status.as_ref(), Some(&active));
        Ok(())
    }

    #[test]
    fn escape_closes_open_export_dropdown_before_modal() -> Result<(), Box<dyn std::error::Error>> {
        use crate::app::{Action, Message};
        use crate::modals::export::ExportModalMessage;

        let project = Project::new(CanvasSettings::default());
        let mut app = crate::app::tests::test_app_with_project(project)?;
        app.open_export_modal_state();
        let _ = app.update(Message::ExportModal(ExportModalMessage::Dropdown(true)));
        assert!(
            app.export_modal
                .as_ref()
                .is_some_and(|state| state.dropdown_open)
        );
        let _ = app.update(Message::Action(Action::Close));
        let state = app.export_modal.as_ref().ok_or("modal must stay open")?;
        assert!(!state.dropdown_open);
        assert_eq!(state.menu_epoch, 1);
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.export_modal.is_none());
        Ok(())
    }
}
