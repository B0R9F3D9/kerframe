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
    CanvasSettings, EditCommand, EditSource, Project, Rational, RecoveredProject,
    RecoveryCandidate, Transaction, discard_session, load_project_file, load_recovered_project,
    save_project_atomic, scan_recovery_candidates,
};

use super::{
    App, AspectPreset, DestructiveIntent, Message, ProjectSettingsDraft, ProjectSettingsField,
    RecoveryPromptState, SplitterKind, UnsavedDecision,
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

fn load_task(token: u64, path: PathBuf, startup: bool) -> Task<Message> {
    Task::perform(
        async move {
            let started = std::time::Instant::now();
            let load_path = path.clone();
            let result = tokio::task::spawn_blocking(move || load_project_file(&load_path))
                .await
                .map_err(|error| format!("open task failed: {error}"))
                .and_then(|result| result.map_err(|error| error.to_string()))
                .map(Box::new);
            if let Ok(project) = &result {
                tracing::info!(
                    assets = project.assets.len(),
                    tracks = project.timeline.tracks.len(),
                    elapsed_ms = started.elapsed().as_millis(),
                    since_start_ms = startup.then(crate::gpu_runtime::since_start_ms),
                    "project_loaded"
                );
            }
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
        tracing::info!(since_start_ms=crate::gpu_runtime::since_start_ms(),theme=%self.settings.theme,"config_loaded");
        self.schedule_settings_save();
    }

    /// Flushes pending layout and settings writes synchronously (window close / shutdown).
    pub fn flush_persistence(&self) {
        Self::flush_writers(self.layout_writer.as_ref(), self.settings_writer.as_ref());
    }

    pub(super) fn flush_writers(
        layout: Option<&LatestFileWriter<UiLayout>>,
        settings: Option<&LatestFileWriter<crate::settings::Settings>>,
    ) {
        if let Some(writer) = layout
            && let Err(error) = writer.flush_blocking()
        {
            tracing::warn!(%error, "failed to persist ui layout on close");
        }
        if let Some(writer) = settings
            && let Err(error) = writer.flush_blocking()
        {
            tracing::warn!(%error, "failed to persist settings on close");
        }
    }

    #[must_use]
    pub fn is_project_dirty(&self) -> bool {
        self.recovered || self.saved_project.as_ref() != Some(self.snapshot.project())
    }

    #[must_use]
    pub fn save_state(&self) -> super::SaveState {
        if self.recovered {
            super::SaveState::Recovered
        } else if self.saved_project.as_ref() != Some(self.snapshot.project()) {
            super::SaveState::Unsaved
        } else {
            super::SaveState::Saved
        }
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
        self.notice.as_ref().map(|t| t.message.as_str())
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

    pub(super) fn record_recent(&mut self, path: PathBuf) {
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
            DestructiveIntent::OpenRecent(path) => self.begin_open_with_recovery(&path),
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
            self.recovered = false;
            self.show_welcome = false;
            self.attach_autosave_current(None, false, None);
            self.publish_export_snapshot();
            self.notify("New project".to_owned(), None);
            return self.restart_preview_for_project("new_project");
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

    pub(super) fn begin_open_path(&mut self, path: &Path, startup: bool) -> Task<Message> {
        self.open_generation = self.open_generation.wrapping_add(1);
        let token = self.open_generation;
        load_task(token, path.to_path_buf(), startup)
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
        let revision = snapshot.revision();
        let latest = Arc::clone(&self.save_latest);
        let save_lock = Arc::clone(&self.save_lock);
        Task::perform(
            async move {
                let _guard = save_lock.lock().await;
                if latest.load(Ordering::SeqCst) != token {
                    return Message::SaveFinished {
                        token,
                        path,
                        revision,
                        project: Box::new(snapshot.project().clone()),
                        result: Ok(()),
                    };
                }
                let write_path = path.clone();
                let write_snapshot = Arc::clone(&snapshot);
                let result = tokio::task::spawn_blocking(move || {
                    let started = std::time::Instant::now();
                    save_project_atomic(write_snapshot.project(), &write_path)
                        .inspect(|()| {
                            tracing::info!(
                                assets = write_snapshot.project().assets.len(),
                                tracks = write_snapshot.project().timeline.tracks.len(),
                                elapsed_ms = started.elapsed().as_millis(),
                                "project_save"
                            )
                        })
                        .map_err(|error| error.to_string())
                })
                .await
                .map_err(|error| format!("save task failed: {error}"))
                .and_then(|result| result);
                Message::SaveFinished {
                    token,
                    path,
                    revision,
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
        revision: u64,
        project: Box<Project>,
        result: Result<(), String>,
    ) -> Task<Message> {
        if token != self.save_generation {
            return Task::none();
        }
        match result {
            Ok(()) => {
                let save_as = self.project_path.as_ref() != Some(&path);
                self.project_path = Some(path.clone());
                self.project_dir = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(Path::to_path_buf);
                self.recovered = false;
                self.notify_autosave_saved(&project, &path, revision);
                self.saved_project = Some(*project);
                self.action_error = None;
                self.project_saved(&path, save_as);
                self.record_recent(path);
                self.publish_export_snapshot();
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
            Some(path) => self.begin_open_with_recovery(&path),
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
                        self.notify("Project opened".into(), None);
                        self.notify_missing_media(None);
                        self.unsaved_prompt = None;
                        self.pending_destructive = None;
                        self.project_settings = None;
                        self.recovered = false;
                        self.invalidate_in_flight_saves();
                        self.record_recent(path.clone());
                        self.attach_autosave_current(Some(path), false, None);
                        self.publish_export_snapshot();
                        self.sync_timeline_media();
                        self.restart_preview_for_project("project_loaded")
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

    pub(super) fn restart_preview_for_project(&mut self, reason: &'static str) -> Task<Message> {
        self.preview = None;
        self.preview_controller.set_backend(None);
        self.preview_init_started = false;
        self.preview_error = None;
        self.start_preview_init_task(reason)
    }

    pub(super) fn close_window_now(&mut self) -> Task<Message> {
        tracing::info!("window_closing");
        self.unsaved_prompt = None;
        self.pending_destructive = None;
        self.flush_autosave_and_close();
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

    pub(super) fn commit_splitter(&mut self, kind: SplitterKind, size: f32) {
        if !size.is_finite() {
            return;
        }
        let scale = self.tokens.ui_scale.max(0.01);
        let width = self.viewport_size.width / scale;
        let height = self.viewport_size.height / scale;
        // A temporary viewport constraint must not overwrite the other saved sizes.
        let field: fn(&mut UiLayout) -> &mut f32 = match kind {
            SplitterKind::LeftWidth => |layout| &mut layout.left_width_px,
            SplitterKind::InspectorWidth => |layout| &mut layout.inspector_width_px,
            SplitterKind::TimelineHeight => |layout| &mut layout.timeline_height_px,
        };
        let mut layout = self.layout.clone().clamped_for_viewport(width, height);
        *field(&mut layout) = size;
        layout.clamp_for_viewport(width, height);
        *field(&mut self.layout) = *field(&mut layout);
        self.schedule_layout_save();
    }

    pub(super) fn reset_layout(&mut self) {
        self.layout = UiLayout::default();
        self.schedule_layout_save();
    }
}

impl App {
    pub(super) fn begin_diagnostics(&mut self, reveal: bool) -> Task<Message> {
        let Some(service) = self.diagnostics.clone() else {
            self.record_action_error("Diagnostics unavailable".to_owned());
            return Task::none();
        };
        let snapshot = self.snapshot();
        let gpu = self.gpu_slot.current();
        Task::perform(
            async move {
                if reveal {
                    return tokio::task::spawn_blocking(move || {
                        super::panels::reveal(&service.current_log)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                    .map(|()| None)
                    .map_err(|e| e.to_string());
                }
                let stamp = time::OffsetDateTime::now_utc()
                    .format(time::macros::format_description!(
                        "[year][month][day]-[hour][minute][second]"
                    ))
                    .map_err(|e| e.to_string())?;
                let Some(file) = rfd::AsyncFileDialog::new()
                    .set_title("Export Diagnostic Bundle")
                    .set_file_name(format!("kerframe-diagnostic-{stamp}.zip"))
                    .add_filter("ZIP", &["zip"])
                    .save_file()
                    .await
                else {
                    return Ok(None);
                };
                let path = file.path().to_path_buf();
                tokio::task::spawn_blocking(move || {
                    (service.export)(&path, snapshot.project(), gpu.as_deref())?;
                    Ok(Some(path))
                })
                .await
                .map_err(|e| e.to_string())?
            },
            Message::DiagnosticsFinished,
        )
    }

    pub(super) fn start_preview_init_task(&mut self, reason: &'static str) -> Task<Message> {
        if self.preview_init_started {
            return Task::none();
        }
        self.preview_init_started = true;
        let slot = Arc::clone(&self.preview_slot);
        let transport = Arc::clone(&self.transport);
        let project_dir = self.project_dir.clone();
        let gpu_slot = Arc::clone(&self.gpu_slot);
        let hardware = self.settings.hardware.clone();
        let shared_packet_rings = Arc::clone(&self.shared_packet_rings);
        Task::perform(
            async move {
                let result = match gpu_slot.wait().await {
                    Ok(gpu) => tokio::task::spawn_blocking(move || {
                        super::build_preview_renderer(
                            reason,
                            &gpu,
                            project_dir,
                            transport,
                            hardware,
                            shared_packet_rings,
                        )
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

impl App {
    pub(crate) fn initialize_recovery_state(&mut self) -> Task<Message> {
        let Some(root) = self.recovery_root.clone() else {
            return Task::none();
        };
        if let Some(session_id) =
            std::env::var_os("KERFRAME_RECOVERY_SESSION").filter(|value| !value.is_empty())
        {
            let session_id = session_id.to_string_lossy();
            let candidates = scan_recovery_candidates(&root, None);
            if let Some(candidate) = candidates
                .into_iter()
                .find(|candidate| candidate.meta.session_id == session_id)
            {
                return self.restore_recovered_candidate(candidate, true);
            }
            tracing::warn!(
                session = %session_id,
                "KERFRAME_RECOVERY_SESSION did not match a valid recovery candidate"
            );
            self.record_action_warning(
                "GPU device reset, but the recovery session could not be restored".to_owned(),
            );
            return Task::none();
        }
        if let Some(path) = self.project_path.clone() {
            let candidates = scan_recovery_candidates(&root, Some(&path));
            if candidates.is_empty() {
                self.attach_autosave_current(Some(path), false, None);
                return Task::none();
            }
            self.recovery_prompt = Some(RecoveryPromptState {
                candidates,
                requested_path: Some(path),
            });
            return Task::none();
        }
        let candidates = scan_recovery_candidates(&root, None);
        if !candidates.is_empty() {
            self.recovery_prompt = Some(RecoveryPromptState {
                candidates,
                requested_path: None,
            });
        }
        Task::none()
    }

    pub(super) fn begin_open_with_recovery(&mut self, path: &Path) -> Task<Message> {
        if let Some(root) = self.recovery_root.clone() {
            let candidates = scan_recovery_candidates(&root, Some(path));
            if !candidates.is_empty() {
                self.open_generation = self.open_generation.wrapping_add(1);
                self.recovery_prompt = Some(RecoveryPromptState {
                    candidates,
                    requested_path: Some(path.to_path_buf()),
                });
                return Task::none();
            }
        }
        self.begin_open_path(path, false)
    }

    pub(super) fn recovery_recover(&mut self, index: usize) -> Task<Message> {
        let Some(candidate) = self
            .recovery_prompt
            .as_ref()
            .and_then(|prompt| prompt.candidates.get(index).cloned())
        else {
            return Task::none();
        };
        self.restore_recovered_candidate(candidate, false)
    }

    fn restore_recovered_candidate(
        &mut self,
        candidate: RecoveryCandidate,
        after_device_lost: bool,
    ) -> Task<Message> {
        let recovered = match load_recovered_project(&candidate) {
            Ok(recovered) => recovered,
            Err(error) => {
                tracing::warn!(%error, session = %candidate.session_dir.display(), "recovery failed");
                self.record_action_warning(format!("Recovery failed: {error}"));
                return Task::none();
            }
        };
        self.install_recovered_project(candidate, recovered, after_device_lost)
    }

    fn install_recovered_project(
        &mut self,
        candidate: RecoveryCandidate,
        recovered: RecoveredProject,
        after_device_lost: bool,
    ) -> Task<Message> {
        let original_path = recovered
            .original_project_path
            .clone()
            .or_else(|| candidate.meta.original_project_path.clone());
        let project_dir = original_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let warnings = recovered.warnings;
        if let Err(error) = self.load_project(recovered.project) {
            self.record_action_warning(format!("Recovery rejected: {error}"));
            return Task::none();
        }
        self.recovered = true;
        self.startup_project_path = None;
        self.project_path = original_path.clone();
        self.project_dir = project_dir;
        self.show_welcome = false;
        self.action_error = None;
        self.unsaved_prompt = None;
        self.pending_destructive = None;
        self.project_settings = None;
        self.recovery_prompt = None;
        self.invalidate_in_flight_saves();
        if let Some(path) = original_path.clone() {
            self.record_recent(path);
        }
        let Some(handle) = self.autosave.clone() else {
            return self.finish_recovery_ui(&warnings, after_device_lost);
        };
        handle.attach_project(
            Arc::clone(&self.snapshot),
            original_path,
            self.snapshot.revision(),
            true,
            Some(candidate.session_dir),
        );
        self.finish_recovery_ui(&warnings, after_device_lost)
    }

    fn finish_recovery_ui(
        &mut self,
        warnings: &[String],
        after_device_lost: bool,
    ) -> Task<Message> {
        self.publish_export_snapshot();
        self.sync_timeline_media();
        if after_device_lost {
            self.record_action_warning(
                "GPU device was reset; project recovered, save with Ctrl+S".to_owned(),
            );
        } else if !warnings.is_empty() {
            self.record_action_warning(format!("Project recovered: {}", warnings.join("; ")));
        } else {
            self.notify("Project recovered".to_owned(), None);
        }
        self.restart_preview_for_project("project_recovered")
    }

    pub(super) fn recovery_discard(&mut self, index: usize) -> Task<Message> {
        let Some(prompt) = self.recovery_prompt.as_mut() else {
            return Task::none();
        };
        if index >= prompt.candidates.len() {
            return Task::none();
        }
        let candidate = prompt.candidates.remove(index);
        if let Err(error) = discard_session(&candidate.session_dir) {
            tracing::warn!(session = %candidate.session_dir.display(), %error, "failed to discard recovery session");
        }
        if !prompt.candidates.is_empty() {
            return Task::none();
        }
        let requested = prompt.requested_path.clone();
        self.recovery_prompt = None;
        let original = requested.or(candidate.meta.original_project_path);
        self.open_original_after_discard(original)
    }

    pub(super) fn recovery_discard_all(&mut self) -> Task<Message> {
        let Some(prompt) = self.recovery_prompt.take() else {
            return Task::none();
        };
        let fallback_original = prompt
            .candidates
            .iter()
            .find_map(|candidate| candidate.meta.original_project_path.clone());
        for candidate in &prompt.candidates {
            if let Err(error) = discard_session(&candidate.session_dir) {
                tracing::warn!(session = %candidate.session_dir.display(), %error, "failed to discard recovery session");
            }
        }
        let original = prompt.requested_path.or(fallback_original);
        self.open_original_after_discard(original)
    }

    fn open_original_after_discard(&mut self, original: Option<PathBuf>) -> Task<Message> {
        let mut open_warning = None;
        if let Some(path) = original {
            match load_project_file(&path) {
                Ok(project) => {
                    let saved = project.clone();
                    if let Ok(_snapshot) = self.load_project(project) {
                        self.project_path = Some(path.clone());
                        self.project_dir = path
                            .parent()
                            .filter(|parent| !parent.as_os_str().is_empty())
                            .map(Path::to_path_buf);
                        self.saved_project = Some(saved);
                        self.recovered = false;
                        self.show_welcome = false;
                        self.action_error = None;
                        self.unsaved_prompt = None;
                        self.pending_destructive = None;
                        self.project_settings = None;
                        self.invalidate_in_flight_saves();
                        self.record_recent(path.clone());
                        self.attach_autosave_current(Some(path), false, None);
                        self.publish_export_snapshot();
                        self.notify_missing_media(None);
                        self.notify("Project opened".into(), None);
                        self.sync_timeline_media();
                        return self.restart_preview_for_project("project_discarded");
                    }
                }
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "original project failed to load after discard");
                    open_warning = Some(format!("Original project could not be opened: {error}"));
                }
            }
        }
        let task = self.show_blank_welcome();
        if let Some(warning) = open_warning {
            self.record_action_warning(warning);
        }
        task
    }

    fn show_blank_welcome(&mut self) -> Task<Message> {
        let project = Project::new(self.settings.general.default_canvas.clone());
        let saved = project.clone();
        let Ok(_snapshot) = self.load_project(project) else {
            return Task::none();
        };
        self.project_path = None;
        self.project_dir = None;
        self.saved_project = Some(saved);
        self.recovered = false;
        self.show_welcome = true;
        self.action_error = None;
        self.unsaved_prompt = None;
        self.pending_destructive = None;
        self.project_settings = None;
        self.detach_autosave_clean();
        self.publish_export_snapshot();
        self.restart_preview_for_project("project_discarded")
    }
}
