//! Project file lifecycle: Welcome, New/Open/Recent/Save/Save As, Unsaved guard, background
//! atomic I/O, recent-project history, settings persistence and Project Settings.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::persist::LatestFileWriter;
use crate::ui_layout::UiLayout;
use iced::Task;
use kerframe_core::{
    CanvasSettings, EditCommand, EditSource, Project, Rational, Transaction, load_project_file,
    save_project_atomic,
};

use super::{
    App, AspectPreset, DestructiveIntent, Message, ProjectSettingsDraft, ProjectSettingsField,
    SplitterKind, UnsavedDecision,
};

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn default_project_file_name(project: &Project) -> String {
    let raw = project.metadata.name.trim();
    let stem = if raw.is_empty() { "Untitled" } else { raw };
    let sanitized: String = stem
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    format!("{sanitized}.kerframe.json")
}

fn ensure_project_extension(mut path: PathBuf) -> PathBuf {
    let has_extension = path.extension().is_some();
    if !has_extension && let Some(name) = path.file_name().and_then(|name| name.to_str()) {
        path.set_file_name(format!("{name}.kerframe.json"));
    }
    path
}

fn load_task(token: u64, path: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            let load_path = path.clone();
            let result = tokio::task::spawn_blocking(move || load_project_file(&load_path))
                .await
                .map_err(|error| format!("open task failed: {error}"))
                .and_then(|result| result.map_err(|error| error.to_string()))
                .map(Box::new);
            Message::OpenFinished {
                token,
                path,
                result,
            }
        },
        |message| message,
    )
}

impl App {
    /// Enables production config persistence for `settings.json` and `ui_layout.json`.
    /// Tests never call this unless they pass isolated temporary paths.
    pub fn enable_persistence_paths(
        &mut self,
        settings_path: Option<PathBuf>,
        layout_path: Option<PathBuf>,
    ) {
        if let Some(path) = layout_path {
            self.layout = UiLayout::load_or_default_from(&path);
            self.layout_writer = Some(LatestFileWriter::new(path, |layout: &UiLayout, path| {
                layout.save_to(path).map_err(|error| error.to_string())
            }));
        }
        if let Some(path) = settings_path {
            self.settings_writer = Some(LatestFileWriter::new(
                path,
                |settings: &super::Settings, path| {
                    settings.save_to(path).map_err(|error| error.to_string())
                },
            ));
        }
    }

    /// Production boot helper wiring the platform config directory paths.
    pub fn enable_default_persistence(&mut self) {
        self.enable_persistence_paths(
            crate::settings::settings_path(),
            crate::ui_layout::ui_layout_path(),
        );
        self.schedule_settings_save();
    }

    pub(super) fn schedule_settings_save(&self) {
        if let Some(writer) = &self.settings_writer {
            writer.submit(self.settings.clone());
        }
    }

    pub(super) fn schedule_layout_save(&self) {
        if let Some(writer) = &self.layout_writer {
            writer.submit(self.layout.clone());
        }
    }

    /// Flushes pending layout and settings writes synchronously (window close / shutdown).
    pub fn flush_persistence(&self) {
        if let Some(writer) = &self.layout_writer
            && let Err(error) = writer.flush_blocking()
        {
            tracing::warn!(%error, "failed to persist ui layout on close");
        }
        if let Some(writer) = &self.settings_writer
            && let Err(error) = writer.flush_blocking()
        {
            tracing::warn!(%error, "failed to persist settings on close");
        }
    }

    #[must_use]
    pub fn is_project_dirty(&self) -> bool {
        self.saved_project.as_ref() != Some(self.snapshot.project())
    }

    #[must_use]
    pub fn project_path(&self) -> Option<&Path> {
        self.project_path.as_deref()
    }

    #[must_use]
    pub fn show_welcome(&self) -> bool {
        self.show_welcome
    }

    #[must_use]
    pub fn unsaved_prompt(&self) -> Option<&DestructiveIntent> {
        self.unsaved_prompt.as_ref()
    }

    #[must_use]
    pub fn status_notice(&self) -> Option<&str> {
        self.status_notice.as_deref()
    }

    #[must_use]
    pub fn ui_layout(&self) -> &UiLayout {
        &self.layout
    }

    #[must_use]
    pub fn is_panel_collapsed(&self, kind: super::PanelKind) -> bool {
        match kind {
            super::PanelKind::Left => self.layout.left_collapsed,
            super::PanelKind::Inspector => self.layout.inspector_collapsed,
            super::PanelKind::Timeline => self.layout.timeline_collapsed,
        }
    }

    pub(super) fn invalidate_in_flight_saves(&mut self) {
        self.save_generation = self.save_generation.wrapping_add(1);
        self.save_latest
            .store(self.save_generation, Ordering::SeqCst);
    }

    fn record_recent(&mut self, path: PathBuf) {
        self.settings.record_recent_project(path, unix_now());
        self.schedule_settings_save();
    }

    /// Entry point for destructive intents; prompts `Save / Don't Save / Cancel` when dirty.
    pub(super) fn request_destructive(&mut self, intent: DestructiveIntent) -> Task<Message> {
        self.panel_menu = None;
        self.browser.set_options_closed();
        if self.is_project_dirty() {
            self.unsaved_prompt = Some(intent);
            Task::none()
        } else {
            self.execute_destructive(intent)
        }
    }

    fn execute_destructive(&mut self, intent: DestructiveIntent) -> Task<Message> {
        match intent {
            DestructiveIntent::NewProject => self.new_project_now(),
            DestructiveIntent::Open => self.begin_open_dialog(),
            DestructiveIntent::OpenRecent(path) => self.begin_open_path(&path),
            DestructiveIntent::CloseWindow => self.close_window_now(),
        }
    }

    pub(super) fn new_project_now(&mut self) -> Task<Message> {
        self.unsaved_prompt = None;
        self.pending_destructive = None;
        self.project_settings = None;
        self.panel_menu = None;
        let canvas = self.settings.general.default_canvas.clone();
        let project = Project::new(canvas);
        let result = self.load_project(project);
        self.project_path = None;
        self.project_dir = None;
        self.invalidate_in_flight_saves();
        if let Ok(snapshot) = result {
            self.saved_project = Some(snapshot.project().clone());
            self.show_welcome = false;
            self.notify("New project".to_owned(), None);
            return self.restart_preview_for_project();
        }
        Task::none()
    }

    pub(super) fn begin_open_dialog(&mut self) -> Task<Message> {
        self.open_generation = self.open_generation.wrapping_add(1);
        let token = self.open_generation;
        let directory = self
            .project_path
            .as_ref()
            .and_then(|path| path.parent())
            .map(Path::to_path_buf);
        Task::perform(
            async move {
                let mut dialog = rfd::AsyncFileDialog::new()
                    .add_filter("Kerframe Project", &["json"])
                    .set_title("Open Project");
                if let Some(directory) = directory {
                    dialog = dialog.set_directory(directory);
                }
                let path = dialog
                    .pick_file()
                    .await
                    .map(|handle| handle.path().to_path_buf());
                Message::OpenPickFinished { token, path }
            },
            |message| message,
        )
    }

    pub(super) fn begin_open_path(&mut self, path: &Path) -> Task<Message> {
        self.open_generation = self.open_generation.wrapping_add(1);
        let token = self.open_generation;
        load_task(token, path.to_path_buf())
    }

    pub(super) fn begin_save_as_dialog(
        &mut self,
        pending: Option<DestructiveIntent>,
    ) -> Task<Message> {
        self.save_as_generation = self.save_as_generation.wrapping_add(1);
        let token = self.save_as_generation;
        self.pending_save_as_intent = pending;
        let directory = self
            .project_path
            .as_ref()
            .and_then(|path| path.parent())
            .map(Path::to_path_buf);
        let file_name = default_project_file_name(self.snapshot.project());
        Task::perform(
            async move {
                let mut dialog = rfd::AsyncFileDialog::new()
                    .add_filter("Kerframe Project", &["json"])
                    .set_file_name(file_name)
                    .set_title("Save Project As");
                if let Some(directory) = directory {
                    dialog = dialog.set_directory(directory);
                }
                let path = dialog
                    .save_file()
                    .await
                    .map(|handle| handle.path().to_path_buf());
                Message::SavePickFinished { token, path }
            },
            |message| message,
        )
    }

    pub(super) fn start_save_to_path(
        &mut self,
        path: PathBuf,
        pending_intent: Option<DestructiveIntent>,
    ) -> Task<Message> {
        self.save_generation = self.save_generation.wrapping_add(1);
        let token = self.save_generation;
        self.save_latest.store(token, Ordering::SeqCst);
        self.pending_destructive = pending_intent;
        let snapshot = Arc::clone(&self.snapshot);
        let latest = Arc::clone(&self.save_latest);
        let save_lock = Arc::clone(&self.save_lock);
        Task::perform(
            async move {
                let _guard = save_lock.lock().await;
                if latest.load(Ordering::SeqCst) != token {
                    return Message::SaveFinished {
                        token,
                        path,
                        project: Box::new(snapshot.project().clone()),
                        result: Ok(()),
                    };
                }
                let write_path = path.clone();
                let write_snapshot = Arc::clone(&snapshot);
                let result = tokio::task::spawn_blocking(move || {
                    save_project_atomic(write_snapshot.project(), &write_path)
                        .map_err(|error| error.to_string())
                })
                .await
                .map_err(|error| format!("save task failed: {error}"))
                .and_then(|result| result);
                Message::SaveFinished {
                    token,
                    path,
                    project: Box::new(snapshot.project().clone()),
                    result,
                }
            },
            |message| message,
        )
    }

    pub(super) fn request_save(&mut self) -> Task<Message> {
        self.browser.set_options_closed();
        if let Some(path) = self.project_path.clone() {
            self.start_save_to_path(path, None)
        } else {
            self.begin_save_as_dialog(None)
        }
    }

    pub(super) fn request_save_as(&mut self) -> Task<Message> {
        self.browser.set_options_closed();
        self.begin_save_as_dialog(None)
    }

    pub(super) fn apply_unsaved_decision(&mut self, decision: UnsavedDecision) -> Task<Message> {
        let Some(intent) = self.unsaved_prompt.take() else {
            return Task::none();
        };
        match decision {
            UnsavedDecision::Cancel => Task::none(),
            UnsavedDecision::DontSave => self.execute_destructive(intent),
            UnsavedDecision::Save => {
                if let Some(path) = self.project_path.clone() {
                    self.start_save_to_path(path, Some(intent))
                } else {
                    self.begin_save_as_dialog(Some(intent))
                }
            }
        }
    }

    pub(super) fn handle_save_pick(&mut self, token: u64, path: Option<PathBuf>) -> Task<Message> {
        if token != self.save_as_generation {
            return Task::none();
        }
        let pending = self.pending_save_as_intent.take();
        match path {
            Some(path) => self.start_save_to_path(ensure_project_extension(path), pending),
            None => {
                // Dialog cancellation aborts any guarded action and keeps the current project.
                self.pending_destructive = None;
                Task::none()
            }
        }
    }

    pub(super) fn handle_save_finished(
        &mut self,
        token: u64,
        path: PathBuf,
        project: Box<Project>,
        result: Result<(), String>,
    ) -> Task<Message> {
        if token != self.save_generation {
            return Task::none();
        }
        match result {
            Ok(()) => {
                self.project_path = Some(path.clone());
                self.project_dir = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(Path::to_path_buf);
                self.saved_project = Some(*project);
                self.action_error = None;
                self.notify(format!("Saved {}", path.display()), None);
                self.record_recent(path);
                if let Some(intent) = self.pending_destructive.take() {
                    return self.execute_destructive(intent);
                }
                Task::none()
            }
            Err(error) => {
                // A failed save preserves the project, its dirty state and cancels the intent.
                self.pending_destructive = None;
                self.record_action_error(format!("Save failed: {error}"));
                Task::none()
            }
        }
    }

    pub(super) fn handle_open_pick(&mut self, token: u64, path: Option<PathBuf>) -> Task<Message> {
        if token != self.open_generation {
            return Task::none();
        }
        match path {
            Some(path) => load_task(token, path),
            None => {
                // Cancelling the Open dialog never discards the current project.
                self.pending_destructive = None;
                Task::none()
            }
        }
    }

    pub(super) fn handle_open_finished(
        &mut self,
        token: u64,
        path: PathBuf,
        result: Result<Box<Project>, String>,
    ) -> Task<Message> {
        if token != self.open_generation {
            return Task::none();
        }
        match result {
            Ok(project) => {
                let project = *project;
                let saved = project.clone();
                match self.load_project(project) {
                    Ok(_snapshot) => {
                        self.project_path = Some(path.clone());
                        self.project_dir = path
                            .parent()
                            .filter(|parent| !parent.as_os_str().is_empty())
                            .map(Path::to_path_buf);
                        self.saved_project = Some(saved);
                        self.show_welcome = false;
                        self.action_error = None;
                        self.notify(format!("Opened {}", path.display()), None);
                        self.unsaved_prompt = None;
                        self.pending_destructive = None;
                        self.project_settings = None;
                        self.invalidate_in_flight_saves();
                        self.record_recent(path);
                        self.sync_timeline_media();
                        self.restart_preview_for_project()
                    }
                    Err(error) => {
                        self.record_action_error(format!("Open failed: {error}"));
                        Task::none()
                    }
                }
            }
            Err(error) => {
                self.pending_destructive = None;
                self.record_action_error(format!("Open failed: {error}"));
                Task::none()
            }
        }
    }

    fn restart_preview_for_project(&mut self) -> Task<Message> {
        self.preview = None;
        self.preview_controller.set_backend(None);
        self.preview_init_started = false;
        self.preview_error = None;
        self.start_preview_init_task()
    }

    pub(super) fn close_window_now(&mut self) -> Task<Message> {
        self.unsaved_prompt = None;
        self.pending_destructive = None;
        self.flush_persistence();
        iced::exit()
    }

    // ----- Project Settings dialog -----

    pub(super) fn open_project_settings(&mut self) {
        self.browser.set_options_closed();
        self.action_error = None;
        let canvas = &self.snapshot.project().canvas;
        self.project_settings = Some(ProjectSettingsDraft {
            width: canvas.width.to_string(),
            height: canvas.height.to_string(),
            custom: false,
            fps_num: canvas.fps.num.to_string(),
            fps_den: canvas.fps.den.to_string(),
            sample_rate: canvas.sample_rate.to_string(),
        });
        self.panel_menu = None;
    }

    pub(super) fn project_settings_input(&mut self, field: ProjectSettingsField, value: String) {
        let Some(draft) = self.project_settings.as_mut() else {
            return;
        };
        match field {
            ProjectSettingsField::Width => draft.width = value,
            ProjectSettingsField::Height => draft.height = value,
            ProjectSettingsField::FpsNum => draft.fps_num = value,
            ProjectSettingsField::FpsDen => draft.fps_den = value,
            ProjectSettingsField::SampleRate => draft.sample_rate = value,
        }
    }

    pub(super) fn project_settings_aspect(&mut self, preset: AspectPreset) {
        let Some(draft) = self.project_settings.as_mut() else {
            return;
        };
        let (width, height) = match preset {
            AspectPreset::Widescreen16x9 => (1920, 1080),
            AspectPreset::Vertical9x16 => (1080, 1920),
            AspectPreset::Square1x1 => (1080, 1080),
        };
        draft.width = width.to_string();
        draft.height = height.to_string();
    }

    pub(super) fn apply_project_settings(&mut self) {
        let Some(draft) = self.project_settings.clone() else {
            return;
        };
        let parsed = (|| -> Result<CanvasSettings, String> {
            let width = draft
                .width
                .trim()
                .parse::<u32>()
                .map_err(|_| "width must be a positive even integer".to_owned())?;
            let height = draft
                .height
                .trim()
                .parse::<u32>()
                .map_err(|_| "height must be a positive even integer".to_owned())?;
            let fps_num = draft
                .fps_num
                .trim()
                .parse::<u32>()
                .map_err(|_| "fps numerator must be a positive integer".to_owned())?;
            let fps_den = draft
                .fps_den
                .trim()
                .parse::<u32>()
                .map_err(|_| "fps denominator must be a positive integer".to_owned())?;
            let sample_rate = draft
                .sample_rate
                .trim()
                .parse::<u32>()
                .map_err(|_| "sample rate must be a positive integer".to_owned())?;
            let canvas = CanvasSettings {
                width,
                height,
                fps: Rational::new(i64::from(fps_num), i64::from(fps_den)),
                sample_rate,
                color_space: self.snapshot.project().canvas.color_space,
            };
            canvas.validate().map_err(|error| error.to_string())?;
            Ok(canvas)
        })();
        let canvas = match parsed {
            Ok(canvas) => canvas,
            Err(error) => {
                self.record_action_error(format!("Project settings rejected: {error}"));
                return;
            }
        };
        if self
            .apply_transaction(Transaction::new(
                "Project settings",
                EditSource::Human,
                vec![EditCommand::SetCanvasSettings { canvas }],
            ))
            .is_ok()
        {
            self.project_settings = None;
            self.action_error = None;
        }
    }

    // ----- Layout helpers -----

    pub(super) fn clamp_layout_to_viewport(&mut self) {
        let scale = self.tokens.ui_scale.max(0.01);
        let width = self.viewport_size.width / scale;
        let height = self.viewport_size.height / scale;
        self.layout.clamp_for_viewport(width, height);
    }

    pub(super) fn commit_splitter(&mut self, kind: SplitterKind, size: f32) {
        if !size.is_finite() {
            return;
        }
        let scale = self.tokens.ui_scale.max(0.01);
        let width = self.viewport_size.width / scale;
        let height = self.viewport_size.height / scale;
        // Clamp the existing layout first so the proposed size is clamped against the exact
        // same other-panel dimensions used to bound the splitter drag guide.
        self.layout.clamp_for_viewport(width, height);
        match kind {
            SplitterKind::LeftWidth => self.layout.left_width_px = size,
            SplitterKind::InspectorWidth => self.layout.inspector_width_px = size,
            SplitterKind::TimelineHeight => self.layout.timeline_height_px = size,
        }
        self.layout.clamp_for_viewport(width, height);
        self.schedule_layout_save();
    }

    pub(super) fn reset_layout(&mut self) {
        self.layout = UiLayout::default();
        let scale = self.tokens.ui_scale.max(0.01);
        let width = self.viewport_size.width / scale;
        let height = self.viewport_size.height / scale;
        self.layout.clamp_for_viewport(width, height);
        self.schedule_layout_save();
    }
}

impl App {
    pub(super) fn start_preview_init_task(&mut self) -> Task<Message> {
        if self.preview_init_started {
            return Task::none();
        }
        self.preview_init_started = true;
        let slot = Arc::clone(&self.preview_slot);
        let transport = Arc::clone(&self.transport);
        let project_dir = self.project_dir.clone();
        let gpu_slot = Arc::clone(&self.gpu_slot);
        Task::perform(
            async move {
                let result = match gpu_slot.wait().await {
                    Ok(gpu) => tokio::task::spawn_blocking(move || {
                        super::build_preview_renderer(gpu, project_dir, transport)
                    })
                    .await
                    .unwrap_or_else(|error| Err(format!("Preview init task failed: {error}"))),
                    Err(error) => Err(format!("Preview GPU unavailable: {error}")),
                };
                *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
            },
            |()| Message::PreviewInitialized,
        )
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.flush_persistence();
    }
}
