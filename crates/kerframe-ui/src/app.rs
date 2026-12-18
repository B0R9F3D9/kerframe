//! Native `iced` application shell wiring themes, fonts, timeline, player and meters.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iced::widget::{button, canvas, column, container, row, shader, text};
use iced::{Alignment, Element, Fill, Length, Subscription, Task, Theme};
use kerframe_audio::DevicePlayback;
use kerframe_core::{
    ApplyOutcome, ArcSwapOption, CanvasSettings, CoreError, Project, ProjectEngine,
    ProjectSnapshot, TimeUs, Transaction,
};
use kerframe_render::{
    DEFAULT_VSYNC_INTERVAL, GpuContext, MasterClock, PreviewRenderer, PreviewRendererConfig,
    PreviewRequest, PreviewScale,
};

use crate::fonts;
use crate::macos;
use crate::player::{MetersProgram, PlayerFrameState, PlayerProgram};
use crate::settings::Settings;
use crate::style::{button_ghost, button_primary, button_secondary, panel_container};
use crate::theme::{
    DEFAULT_THEME_ID, ThemeOverrides, ThemeRegistry, ThemeTokens, fallback_shadcn_zinc, iced_theme,
};
use crate::timeline::{
    TimecodeProgram, TimelineProgram, TimelineSeekMessage, TimelineViewport, timeline_end_us,
};
use crate::transport::{Transport, TransportPlaybackEvent, transport_monotonic_ns};

const MAX_COLOR_SPACE_ATTEMPTS: u8 = 16;
const PREVIEW_SCALES: [PreviewScale; 4] = [
    PreviewScale::Full,
    PreviewScale::Half,
    PreviewScale::Quarter,
    PreviewScale::Eighth,
];

#[derive(Clone, Debug)]
pub enum Message {
    WindowOpened(iced::window::Id),
    Frame,
    ColorSpaceChecked {
        window: iced::window::Id,
        applied: bool,
    },
    TogglePlayback,
    Seek(TimeUs),
    StepFrame(i64),
    SetPreviewScale(PreviewScale),
    TransportEvent(TransportPlaybackEvent),
    PreviewInitialized,
    PlaybackInitialized,
}

impl TimelineSeekMessage for Message {
    fn seek(time_us: TimeUs) -> Self {
        Self::Seek(time_us)
    }
}

/// Inputs wired by the composition root (`kerframe-cli`) into the GUI.
pub struct EditorOptions {
    pub project: Project,
    pub project_dir: Option<PathBuf>,
    pub playback: Option<DevicePlayback>,
    pub playback_error: Option<String>,
}

/// Deferred playback creation executed after the first window is shown.
pub type PlaybackFactory = Box<dyn FnOnce() -> Result<DevicePlayback, String> + Send + 'static>;

type PreviewInitSlot = Arc<Mutex<Option<Result<Arc<PreviewRenderer>, String>>>>;
type PlaybackInitSlot = Arc<Mutex<Option<Result<DevicePlayback, String>>>>;

struct TimelineKey {
    revision: u64,
    viewport: TimelineViewport,
    tokens: ThemeTokens,
}

pub struct App {
    engine: ProjectEngine,
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    settings: Settings,
    timeline_cache: canvas::Cache,
    timeline_key: RefCell<Option<TimelineKey>>,
    window: Option<iced::window::Id>,
    srgb_configured: bool,
    color_space_attempts: u8,
    transport: Arc<Transport>,
    preview: Option<Arc<PreviewRenderer>>,
    preview_scale: PreviewScale,
    preview_error: Option<String>,
    project_generation: u64,
    project_dir: Option<PathBuf>,
    playback_factory: Option<PlaybackFactory>,
    preview_slot: PreviewInitSlot,
    playback_slot: PlaybackInitSlot,
    preview_init_started: bool,
    startup_started: Option<Instant>,
}

fn resolve_theme(registry: &ThemeRegistry, settings: &Settings) -> ThemeTokens {
    match registry.resolve(&settings.theme, &settings.theme_overrides) {
        Ok(tokens) => tokens,
        Err(error) => {
            tracing::warn!(
                theme = %settings.theme,
                %error,
                "invalid theme override; loading selected theme without overrides"
            );
            registry
                .resolve(&settings.theme, &ThemeOverrides::default())
                .unwrap_or_else(|fallback_error| {
                    tracing::warn!(
                        theme = %settings.theme,
                        %fallback_error,
                        "selected theme unavailable; falling back to default"
                    );
                    registry
                        .resolve(DEFAULT_THEME_ID, &ThemeOverrides::default())
                        .unwrap_or_else(|_| fallback_shadcn_zinc())
                })
        }
    }
}

fn blank_engine() -> ProjectEngine {
    match ProjectEngine::new(Project::new(CanvasSettings::default())) {
        Ok(engine) => engine,
        Err(error) => {
            tracing::error!(%error, "default canvas project was rejected");
            unreachable!("default canvas settings are valid")
        }
    }
}

fn scale_label(scale: PreviewScale) -> &'static str {
    match scale {
        PreviewScale::Full => "Full",
        PreviewScale::Half => "1/2",
        PreviewScale::Quarter => "1/4",
        PreviewScale::Eighth => "1/8",
    }
}

fn project_is_empty(project: &Project) -> bool {
    project
        .timeline
        .tracks
        .iter()
        .all(|track| track.clips.is_empty())
}

fn build_preview_renderer(
    project_dir: Option<PathBuf>,
    transport: Arc<Transport>,
) -> Result<Arc<PreviewRenderer>, String> {
    let gpu = GpuContext::new().map_err(|error| format!("Preview GPU unavailable: {error}"))?;
    let clock: Arc<dyn MasterClock> = transport;
    let config = PreviewRendererConfig {
        clock: Some(clock),
        vsync_interval: DEFAULT_VSYNC_INTERVAL,
    };
    PreviewRenderer::spawn_gpu(Arc::new(gpu), project_dir, config)
        .map(Arc::new)
        .map_err(|error| format!("Preview renderer failed: {error}"))
}

impl App {
    /// Boots state from `settings.json`, user themes and a blank project canvas.
    #[must_use]
    pub fn boot() -> Self {
        let settings = Settings::load_or_default();
        let mut registry = ThemeRegistry::builtin();
        if let Some(dir) = crate::theme::user_themes_dir() {
            registry.load_user_dir(&dir);
        }
        Self::from_settings(settings, registry)
    }

    /// Deterministic constructor from explicit settings and a prepared theme registry.
    #[must_use]
    pub fn from_settings(settings: Settings, registry: ThemeRegistry) -> Self {
        let tokens = resolve_theme(&registry, &settings);
        let engine = blank_engine();
        let snapshot = engine.snapshot();
        let transport = Arc::new(Transport::new(None, None, 0));
        Self {
            engine,
            snapshot,
            tokens,
            settings,
            timeline_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            window: None,
            srgb_configured: !cfg!(target_os = "macos"),
            color_space_attempts: 0,
            transport,
            preview: None,
            preview_scale: PreviewScale::Full,
            preview_error: None,
            project_generation: 1,
            project_dir: None,
            playback_factory: None,
            preview_slot: Arc::new(Mutex::new(None)),
            playback_slot: Arc::new(Mutex::new(None)),
            preview_init_started: false,
            startup_started: None,
        }
    }

    /// Builds the editor from CLI inputs without blocking on GPU or audio startup.
    pub fn try_from_editor_options(
        options: EditorOptions,
        settings: Settings,
        registry: ThemeRegistry,
    ) -> Result<Self, CoreError> {
        Self::try_from_editor_options_with_init(options, settings, registry, None, None)
    }

    fn try_from_editor_options_with_init(
        options: EditorOptions,
        settings: Settings,
        registry: ThemeRegistry,
        playback_factory: Option<PlaybackFactory>,
        recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    ) -> Result<Self, CoreError> {
        let EditorOptions {
            project,
            project_dir,
            playback,
            playback_error,
        } = options;
        let tokens = resolve_theme(&registry, &settings);
        let engine = match recovery_snapshot {
            Some(slot) => ProjectEngine::new_with_recovery_snapshot(project, slot)?,
            None => ProjectEngine::new(project)?,
        };
        let snapshot = engine.snapshot();
        let end_us = timeline_end_us(snapshot.project());
        let has_deferred_playback = playback_factory.is_some();
        let transport = Arc::new(Transport::new(playback, playback_error, end_us));
        if has_deferred_playback {
            transport.set_status("Audio: starting");
        }
        transport.update_project(Arc::clone(&snapshot));
        let app = Self {
            engine,
            snapshot,
            tokens,
            settings,
            timeline_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            window: None,
            srgb_configured: !cfg!(target_os = "macos"),
            color_space_attempts: 0,
            transport,
            preview: None,
            preview_scale: PreviewScale::Full,
            preview_error: None,
            project_generation: 1,
            project_dir,
            playback_factory,
            preview_slot: Arc::new(Mutex::new(None)),
            playback_slot: Arc::new(Mutex::new(None)),
            preview_init_started: false,
            startup_started: Some(Instant::now()),
        };
        Ok(app)
    }

    /// Schedules heavy GPU preview initialization and deferred audio worker startup after the
    /// first window frame is presented. Errors and readiness arrive as iced tasks; the latest
    /// project snapshot and playhead are used when initialization finishes.
    fn background_init_task(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        if !self.preview_init_started {
            self.preview_init_started = true;
            let slot = Arc::clone(&self.preview_slot);
            let transport = Arc::clone(&self.transport);
            let project_dir = self.project_dir.clone();
            let started = self.startup_started;
            tasks.push(Task::perform(
                async move {
                    let result = tokio::task::spawn_blocking(move || {
                        build_preview_renderer(project_dir, transport)
                    })
                    .await
                    .unwrap_or_else(|error| Err(format!("Preview init task failed: {error}")));
                    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
                    if let Some(started) = started {
                        tracing::info!(
                            elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0,
                            "preview initialization finished"
                        );
                    }
                },
                |()| Message::PreviewInitialized,
            ));
        }
        if let Some(factory) = self.playback_factory.take() {
            let slot = Arc::clone(&self.playback_slot);
            let started = self.startup_started;
            tasks.push(Task::perform(
                async move {
                    let result = tokio::task::spawn_blocking(factory)
                        .await
                        .unwrap_or_else(|error| Err(format!("Audio init task failed: {error}")));
                    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
                    if let Some(started) = started {
                        tracing::info!(
                            elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0,
                            "audio initialization finished"
                        );
                    }
                },
                |()| Message::PlaybackInitialized,
            ));
        }
        Task::batch(tasks)
    }

    /// Returns the resolved theme tokens (exposed for HUD and tests).
    #[must_use]
    pub fn tokens(&self) -> &ThemeTokens {
        &self.tokens
    }

    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    #[must_use]
    pub fn snapshot(&self) -> Arc<ProjectSnapshot> {
        Arc::clone(&self.snapshot)
    }

    #[must_use]
    pub fn preview_scale(&self) -> PreviewScale {
        self.preview_scale
    }

    #[must_use]
    pub fn preview_error(&self) -> Option<&str> {
        self.preview_error.as_deref()
    }

    #[must_use]
    pub fn transport(&self) -> Arc<Transport> {
        Arc::clone(&self.transport)
    }

    /// Replaces the whole project, clearing preview textures and CPU frames and seeking to 0.
    pub fn load_project(&mut self, project: Project) -> Result<Arc<ProjectSnapshot>, CoreError> {
        let snapshot = self.engine.load_project(project)?;
        self.project_generation = self.project_generation.wrapping_add(1).max(1);
        if let Some(preview) = &self.preview {
            preview.clear();
        }
        self.transport.seek(0);
        self.sync_after_engine_change(&snapshot);
        Ok(snapshot)
    }

    /// Applies project edits only through the engine, then refreshes playback and preview.
    pub fn apply_transaction(
        &mut self,
        transaction: Transaction,
    ) -> Result<ApplyOutcome, CoreError> {
        let outcome = self.engine.apply(transaction)?;
        self.sync_after_engine_change(&outcome.snapshot);
        Ok(outcome)
    }

    pub fn undo(&mut self) -> Result<ApplyOutcome, CoreError> {
        let outcome = self.engine.undo()?;
        self.sync_after_engine_change(&outcome.snapshot);
        Ok(outcome)
    }

    pub fn redo(&mut self) -> Result<ApplyOutcome, CoreError> {
        let outcome = self.engine.redo()?;
        self.sync_after_engine_change(&outcome.snapshot);
        Ok(outcome)
    }

    fn sync_after_engine_change(&mut self, snapshot: &Arc<ProjectSnapshot>) {
        self.snapshot = Arc::clone(snapshot);
        self.transport
            .update_end_us(timeline_end_us(snapshot.project()));
        self.transport.update_project(Arc::clone(&self.snapshot));
        self.submit_preview_request();
    }

    fn submit_preview_request(&self) {
        let Some(preview) = &self.preview else {
            return;
        };
        let project = self.snapshot.project();
        if project_is_empty(project) {
            preview.clear();
            return;
        }
        preview.request(PreviewRequest {
            snapshot: Arc::clone(&self.snapshot),
            playhead_us: self.transport.playhead_us(),
            preview_scale: self.preview_scale,
            viewport_width: project.canvas.width,
            viewport_height: project.canvas.height,
        });
    }

    fn status_text(&self) -> String {
        let mut status = self.transport.status_text();
        if let Some(error) = &self.preview_error {
            status.push_str(" · ");
            status.push_str(error);
        } else if let Some(error) = self
            .preview
            .as_ref()
            .and_then(|preview| preview.current_error())
        {
            status.push_str(" · Preview: ");
            status.push_str(&error);
        }
        status
    }

    fn install_preview_result(&mut self) {
        let result = self
            .preview_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match result {
            Some(Ok(preview)) => {
                self.preview = Some(preview);
                self.preview_error = None;
                self.submit_preview_request();
            }
            Some(Err(error)) => {
                self.preview_error = Some(error);
            }
            None => {}
        }
    }

    fn install_playback_result(&mut self) {
        let result = self
            .playback_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match result {
            Some(Ok(playback)) => {
                playback.update_project(Arc::clone(&self.snapshot));
                self.transport
                    .update_end_us(timeline_end_us(self.snapshot.project()));
                self.transport.attach_playback(playback);
            }
            Some(Err(error)) => {
                self.transport
                    .set_status(format!("Audio unavailable: {error}"));
            }
            None => {}
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowOpened(window) => {
                self.window = Some(window);
                self.color_space_attempts = 0;
                if !cfg!(target_os = "macos") {
                    self.srgb_configured = true;
                    return Task::none();
                }
                self.srgb_configured = false;
                self.color_space_attempts = 1;
                macos::configure_window_task(window)
                    .map(move |applied| Message::ColorSpaceChecked { window, applied })
            }
            Message::Frame => {
                if !cfg!(target_os = "macos") || self.srgb_configured {
                    return Task::none();
                }
                if self.color_space_attempts >= MAX_COLOR_SPACE_ATTEMPTS {
                    return Task::none();
                }
                self.color_space_attempts = self.color_space_attempts.saturating_add(1);
                match self.window {
                    Some(window) => macos::configure_window_task(window)
                        .map(move |applied| Message::ColorSpaceChecked { window, applied }),
                    None => Task::none(),
                }
            }
            Message::ColorSpaceChecked { window, applied } => {
                if self.window == Some(window) && applied {
                    self.srgb_configured = true;
                } else if self.window == Some(window)
                    && self.color_space_attempts >= MAX_COLOR_SPACE_ATTEMPTS
                {
                    tracing::warn!(
                        "could not configure CAMetalLayer sRGB before first-present budget"
                    );
                }
                Task::none()
            }
            Message::TogglePlayback => {
                self.transport.toggle_play();
                self.submit_preview_request();
                Task::none()
            }
            Message::Seek(time_us) => {
                self.transport.seek(time_us);
                self.submit_preview_request();
                Task::none()
            }
            Message::StepFrame(delta) => {
                self.transport.pause();
                let current_us = self.transport.playhead_us();
                let fps = self.snapshot.project().canvas.fps;
                let current_frame = fps.us_to_rounded_frame_floor(current_us);
                let target_frame = current_frame.saturating_add(delta).max(0);
                let target_us = fps.frame_to_us_round(target_frame);
                self.transport.seek(target_us);
                self.submit_preview_request();
                Task::none()
            }
            Message::SetPreviewScale(scale) => {
                if self.preview_scale != scale {
                    self.preview_scale = scale;
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::TransportEvent(event) => {
                let refresh = self.transport.apply_transport_event(event);
                if refresh {
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::PreviewInitialized => {
                self.install_preview_result();
                Task::none()
            }
            Message::PlaybackInitialized => {
                self.install_playback_result();
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self) -> Element<'a, Message> {
        let span_us = timeline_end_us(self.snapshot.project()).max(10_000_000);
        let viewport = TimelineViewport::new(0, span_us, 1.0).unwrap_or(TimelineViewport {
            start_us: 0,
            end_us: 10_000_000,
            width: 1.0,
            track_height: 56.0,
        });
        let cache_changed = {
            let mut key = self.timeline_key.borrow_mut();
            let changed = key.as_ref().is_none_or(|previous| {
                previous.revision != self.snapshot.revision()
                    || previous.viewport != viewport
                    || previous.tokens != self.tokens
            });
            if changed {
                *key = Some(TimelineKey {
                    revision: self.snapshot.revision(),
                    viewport,
                    tokens: self.tokens.clone(),
                });
            }
            changed
        };
        if cache_changed {
            self.timeline_cache.clear();
        }

        let transport_playhead = Arc::clone(&self.transport);
        let playhead: Arc<dyn Fn() -> TimeUs + Send + Sync> =
            Arc::new(move || transport_playhead.playhead_us());
        let transport_playing = Arc::clone(&self.transport);
        let is_playing: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || transport_playing.is_playing());

        let timeline = TimelineProgram::new(
            Arc::clone(&self.snapshot),
            self.tokens.clone(),
            viewport,
            Arc::clone(&playhead),
            Arc::clone(&is_playing),
            &self.timeline_cache,
        );
        let player_background = self
            .tokens
            .viewport_background(self.settings.lock_viewport_neutral)
            .to_iced();
        let preview_for_frame = self.preview.clone();
        let empty_project = project_is_empty(self.snapshot.project());
        let frame_state = Arc::new(move |playhead_us: TimeUs| -> PlayerFrameState {
            if empty_project {
                return PlayerFrameState::Clear;
            }
            let Some(preview) = &preview_for_frame else {
                return PlayerFrameState::Clear;
            };
            match preview.frame_for_current(playhead_us) {
                Some(frame) => PlayerFrameState::Frame(frame),
                None => PlayerFrameState::Waiting,
            }
        });
        let preview_for_wait = self.preview.clone();
        let transport_for_wait = Arc::clone(&self.transport);
        let needs_redraw = Arc::new(move || {
            !transport_for_wait.is_playing()
                && preview_for_wait
                    .as_ref()
                    .is_some_and(|preview| !preview.is_current_complete())
        });
        let player = PlayerProgram::live_state(
            frame_state,
            Arc::clone(&playhead),
            Arc::clone(&is_playing),
            needs_redraw,
            self.project_generation,
            player_background,
        );
        let transport_for_meters = Arc::clone(&self.transport);
        let meters = MetersProgram::new(
            self.tokens.clone(),
            Arc::new(move || transport_for_meters.try_meters()),
            Arc::clone(&is_playing),
        );
        let timecode = TimecodeProgram::new(
            self.tokens.clone(),
            Arc::clone(&playhead),
            Arc::clone(&is_playing),
        );

        let toolbar = self.toolbar();
        let timeline_widget = canvas(timeline).width(Fill).height(Length::FillPortion(3));
        let player_widget = shader(player).width(Fill).height(Length::FillPortion(5));
        let scale = self.tokens.metrics.ui_scale;
        let meters_widget = canvas(meters)
            .width(Length::Fixed(220.0 * scale))
            .height(Length::Fixed(48.0 * scale));
        let transport_row = row![
            button(
                text(if self.transport.is_playing() {
                    "Pause"
                } else {
                    "Play"
                })
                .size(12.0 * scale)
            )
            .on_press(Message::TogglePlayback)
            .style({
                let tokens = self.tokens.clone();
                let playing = self.transport.is_playing();
                move |_theme, status| {
                    if playing {
                        button_primary(&tokens, status)
                    } else {
                        button_secondary(&tokens, status)
                    }
                }
            }),
            button(text("−1f").size(11.0 * scale).font(fonts::GEIST_MONO))
                .on_press(Message::StepFrame(-1))
                .style({
                    let tokens = self.tokens.clone();
                    move |_theme, status| button_ghost(&tokens, status)
                }),
            button(text("+1f").size(11.0 * scale).font(fonts::GEIST_MONO))
                .on_press(Message::StepFrame(1))
                .style({
                    let tokens = self.tokens.clone();
                    move |_theme, status| button_ghost(&tokens, status)
                }),
            canvas(timecode)
                .width(Length::Fixed(132.0 * scale))
                .height(Length::Fixed(26.0 * scale)),
            text(self.status_text())
                .size(11.0 * scale)
                .font(fonts::GEIST_MONO)
                .width(Fill)
                .wrapping(text::Wrapping::Word)
                .color(self.tokens.ui.text_secondary.to_iced()),
        ]
        .spacing(6.0 * scale)
        .align_y(Alignment::Center)
        .width(Fill);
        let transport_panel = container(transport_row)
            .width(Fill)
            .padding(4.0 * scale)
            .style({
                let tokens = self.tokens.clone();
                move |_theme| panel_container(&tokens)
            });
        let meters_panel = container(meters_widget)
            .width(Fill)
            .padding([4.0 * scale, 6.0 * scale])
            .style({
                let tokens = self.tokens.clone();
                move |_theme| panel_container(&tokens)
            });
        column![
            toolbar,
            player_widget,
            transport_panel,
            meters_panel,
            timeline_widget,
        ]
        .spacing(self.tokens.metrics.panel_gap)
        .padding(self.tokens.metrics.panel_gap)
        .into()
    }

    fn toolbar(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let scale = tokens.metrics.ui_scale;
        let mut controls = row![
            text(self.snapshot.project().metadata.name.clone())
                .size(13.0 * scale)
                .width(Fill)
                .wrapping(text::Wrapping::Word)
                .color(tokens.ui.text_primary.to_iced())
        ]
        .spacing(6.0 * scale)
        .align_y(Alignment::Center)
        .width(Fill);
        for scale_option in PREVIEW_SCALES {
            let active = scale_option == self.preview_scale;
            let button_tokens = tokens.clone();
            controls = controls.push(
                button(
                    text(scale_label(scale_option))
                        .size(11.0 * scale)
                        .font(fonts::GEIST_MONO),
                )
                .padding([4.0 * scale, 8.0 * scale])
                .on_press(Message::SetPreviewScale(scale_option))
                .style(move |_theme, status| {
                    if active {
                        button_primary(&button_tokens, status)
                    } else {
                        button_ghost(&button_tokens, status)
                    }
                }),
            );
        }
        let toolbar_tokens = tokens.clone();
        container(controls)
            .width(Fill)
            .padding(6.0 * scale)
            .style(move |_theme| panel_container(&toolbar_tokens))
            .into()
    }

    fn theme(&self) -> Theme {
        iced_theme(&self.tokens)
    }

    fn subscription(&self) -> Subscription<Message> {
        let window_open = iced::window::open_events().map(Message::WindowOpened);
        let color_space = if cfg!(target_os = "macos")
            && !self.srgb_configured
            && self.color_space_attempts < MAX_COLOR_SPACE_ATTEMPTS
        {
            iced::window::frames().map(|_| Message::Frame)
        } else {
            Subscription::none()
        };
        let transport_events = transport_event_subscription(Arc::clone(&self.transport));
        Subscription::batch([window_open, color_space, transport_events])
    }
}

#[derive(Clone)]
struct TransportSubscriptionKey(Arc<Transport>);

impl std::hash::Hash for TransportSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

type TransportEventStream =
    std::pin::Pin<Box<dyn iced::futures::Stream<Item = TransportPlaybackEvent> + Send + 'static>>;

fn transport_event_stream(key: &TransportSubscriptionKey) -> TransportEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(weak, |weak| async move {
        loop {
            let transport = weak.upgrade()?;
            if let Some(envelope) = transport.try_tagged_playback_event() {
                let item = TransportPlaybackEvent::from_envelope(envelope);
                drop(transport);
                return Some((item, weak));
            }
            if let Some(item) = transport.take_silent_end_event() {
                drop(transport);
                return Some((item, weak));
            }
            if let Some(item) = transport.take_worker_stopped_event() {
                drop(transport);
                return Some((item, weak));
            }
            let deadline = transport.silent_end_deadline_ns();
            let now = transport_monotonic_ns();
            if let Some(deadline) = deadline
                && deadline <= now
            {
                let _ = transport.finish_silent_end_if_due();
                drop(transport);
                continue;
            }
            let notify = transport.subscribe_notify();
            let notified = notify.notified();
            drop(transport);
            tokio::pin!(notified);
            if let Some(deadline) = deadline {
                let wait = Duration::from_nanos(deadline.saturating_sub(now));
                tokio::select! {
                    _ = &mut notified => {}
                    _ = tokio::time::sleep(wait) => {}
                }
            } else {
                notified.await;
            }
        }
    }))
}

fn transport_event_subscription(transport: Arc<Transport>) -> Subscription<Message> {
    Subscription::run_with(TransportSubscriptionKey(transport), transport_event_stream)
        .map(Message::TransportEvent)
}

fn run_application(boot: impl Fn() -> App + 'static) -> iced::Result {
    let mut application = iced::application(
        move || {
            let mut app = boot();
            let task = app.background_init_task();
            (app, task)
        },
        |state: &mut App, message: Message| state.update(message),
        App::view,
    )
    .theme(|state: &App| state.theme())
    .subscription(|state: &App| state.subscription())
    .title("Kerframe");
    for bytes in fonts::EMBEDDED_FONTS {
        application = application.font(bytes);
    }
    application.run()
}

fn load_boot_assets() -> (Settings, ThemeRegistry) {
    let settings = Settings::load_or_default();
    let mut registry = ThemeRegistry::builtin();
    if let Some(dir) = crate::theme::user_themes_dir() {
        registry.load_user_dir(&dir);
    }
    (settings, registry)
}

/// Runs the native Kerframe editor window on the `iced_wgpu` backend.
pub fn run() -> iced::Result {
    run_application(App::boot)
}

/// Runs the editor with a loaded project and CLI-wired audio transport.
pub fn run_editor(options: EditorOptions) -> iced::Result {
    run_editor_with_init(options, None, None)
}

/// Runs the editor, deferring audio worker creation and wiring the panic-hook recovery slot to
/// the live `ProjectEngine`.
pub fn run_editor_with_init(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
) -> iced::Result {
    let slot = Arc::new(Mutex::new(Some((
        options,
        playback_factory,
        recovery_snapshot,
    ))));
    run_application(move || {
        let init = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some((options, playback_factory, recovery_snapshot)) = init else {
            return App::boot();
        };
        let (settings, registry) = load_boot_assets();
        match App::try_from_editor_options_with_init(
            options,
            settings,
            registry,
            playback_factory,
            recovery_snapshot,
        ) {
            Ok(app) => app,
            Err(error) => {
                tracing::error!(%error, "failed to initialize editor project; starting blank");
                App::boot()
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use iced::widget::canvas;
    use kerframe_core::{
        CanvasSettings, Clip, ClipId, EditCommand, EditSource, Project, Rational, TextClipData,
        Track, TrackId, TrackKind, Transaction,
    };

    use super::{
        App, EditorOptions, Message, TransportSubscriptionKey, scale_label, transport_event_stream,
    };
    use crate::settings::Settings;
    use crate::theme::{HexColor, ThemeOverrides, ThemeRegistry};
    use crate::timeline::{TimelineProgram, TimelineViewport};
    use crate::transport::Transport;
    use kerframe_render::PreviewScale;

    fn test_app_with_project(project: Project) -> Result<App, Box<dyn std::error::Error>> {
        App::try_from_editor_options(
            EditorOptions {
                project,
                project_dir: None,
                playback: None,
                playback_error: Some("test audio disabled".to_owned()),
            },
            Settings::default(),
            ThemeRegistry::builtin(),
        )
        .map_err(Into::into)
    }

    #[test]
    fn app_from_default_settings_is_deterministic() {
        let app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
        assert_eq!(app.settings().schema_version, 1);
        assert_eq!(app.tokens().id, "shadcn-zinc");
        assert_eq!(app.snapshot().project().canvas, CanvasSettings::default());
    }

    #[test]
    fn app_loads_theme_from_settings_file_in_tempdir() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        let settings = Settings {
            theme: "catppuccin-latte".to_owned(),
            lock_viewport_neutral: false,
            ..Settings::default()
        };
        settings.save_to(&path)?;
        let loaded = Settings::load_from(&path)?;
        let app = App::from_settings(loaded, ThemeRegistry::builtin());
        assert_eq!(app.tokens().id, "catppuccin-latte");
        assert!(!app.settings().lock_viewport_neutral);
        Ok(())
    }

    #[test]
    fn app_resolves_settings_overrides_and_falls_back_on_broken_override()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let mut settings = Settings {
            theme: "shadcn-zinc".to_owned(),
            ..Settings::default()
        };
        settings
            .theme_overrides
            .values
            .insert("nle.playhead".to_owned(), "#00ff00".to_owned());
        let tokens = super::resolve_theme(&registry, &settings);
        assert_eq!(tokens.nle.playhead, HexColor::new(0, 255, 0));

        let broken = Settings {
            theme: "catppuccin-latte".to_owned(),
            theme_overrides: ThemeOverrides {
                values: [("nle.unknown".to_owned(), "#ff0000".to_owned())].into(),
            },
            ..Settings::default()
        };
        let fallback = super::resolve_theme(&registry, &broken);
        assert_eq!(fallback.id, "catppuccin-latte");
        assert_ne!(fallback.nle.playhead, HexColor::new(255, 0, 0));
        Ok(())
    }

    #[test]
    fn timeline_program_borrows_shared_cache_and_updates_view()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let tokens = registry.resolve("shadcn-zinc", &ThemeOverrides::default())?;
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(
            1,
            Project::new(CanvasSettings::default()),
        ));
        let cache = canvas::Cache::new();
        let mut program = TimelineProgram::new(
            snapshot,
            tokens,
            viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        program.set_selection(Some(ClipId::from("missing")));
        Ok(())
    }

    #[test]
    fn editor_options_connect_engine_transport_scales_and_reset_on_seek()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings::default());
        let mut overlay = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
        overlay.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            TextClipData::plain("title"),
            0,
            2_000_000,
        )));
        project.push_track(overlay);
        let mut app = test_app_with_project(project)?;
        assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
        assert!(!app.transport().has_playback());
        assert!(
            app.transport()
                .status_text()
                .contains("test audio disabled")
        );
        let outcome = app.apply_transaction(Transaction::new(
            "add audio lane",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio 1"),
            }],
        ))?;
        assert_eq!(outcome.revision, 1);
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.transport().end_us(), 2_000_000);
        let rejected = app.apply_transaction(Transaction::new(
            "empty transaction",
            EditSource::Human,
            Vec::new(),
        ));
        assert!(rejected.is_err());
        assert_eq!(app.snapshot().revision(), 1);

        let _ = app.update(Message::SetPreviewScale(PreviewScale::Half));
        assert_eq!(app.preview_scale(), PreviewScale::Half);
        assert_eq!(scale_label(app.preview_scale()), "1/2");
        let _ = app.update(Message::SetPreviewScale(PreviewScale::Quarter));
        assert_eq!(app.preview_scale(), PreviewScale::Quarter);
        let _ = app.update(Message::Seek(750_000));
        assert_eq!(app.transport().playhead_us(), 750_000);
        let _ = app.update(Message::StepFrame(1));
        assert_eq!(app.transport().playhead_us(), 766_667);
        assert!(!app.transport().is_playing());
        Ok(())
    }

    #[test]
    fn step_frame_walks_rounded_boundaries_in_both_directions()
    -> Result<(), Box<dyn std::error::Error>> {
        for fps in [
            Rational::new(30, 1),
            Rational::new(60, 1),
            Rational::new(30_000, 1_001),
        ] {
            let mut project = Project::new(CanvasSettings {
                fps,
                ..CanvasSettings::default()
            });
            let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
            track.clips.push(Arc::new(Clip::new_text(
                ClipId::from("title"),
                TextClipData::plain("title"),
                0,
                5_000_000,
            )));
            project.push_track(track);
            let mut app = test_app_with_project(project)?;
            let _ = app.update(Message::Seek(fps.frame_to_us_round(5)));
            assert_eq!(app.transport().playhead_us(), fps.frame_to_us_round(5));
            for frame in 6..=60 {
                let _ = app.update(Message::StepFrame(1));
                assert_eq!(
                    app.transport().playhead_us(),
                    fps.frame_to_us_round(frame),
                    "fps={fps:?} forward frame={frame}"
                );
            }
            for frame in (5..60).rev() {
                let _ = app.update(Message::StepFrame(-1));
                assert_eq!(
                    app.transport().playhead_us(),
                    fps.frame_to_us_round(frame),
                    "fps={fps:?} backward frame={frame}"
                );
            }
            let _ = app.update(Message::Seek(0));
            for frame in 1..=60 {
                let _ = app.update(Message::StepFrame(1));
                assert_eq!(
                    app.transport().playhead_us(),
                    fps.frame_to_us_round(frame),
                    "fps={fps:?} from zero frame={frame}"
                );
            }
            for _ in 0..3 {
                let _ = app.update(Message::StepFrame(-1));
            }
            assert_eq!(app.transport().playhead_us(), fps.frame_to_us_round(57));
            let _ = app.update(Message::Seek(0));
            let _ = app.update(Message::StepFrame(-1));
            assert_eq!(app.transport().playhead_us(), 0);
        }
        Ok(())
    }

    #[test]
    fn recovery_snapshot_slot_tracks_apply_undo_redo_and_project_load_revisions()
    -> Result<(), Box<dyn std::error::Error>> {
        let slot: Arc<kerframe_core::ArcSwapOption<kerframe_core::ProjectSnapshot>> =
            Arc::new(kerframe_core::ArcSwapOption::empty());
        let mut app = App::try_from_editor_options_with_init(
            EditorOptions {
                project: Project::new(CanvasSettings::default()),
                project_dir: None,
                playback: None,
                playback_error: Some("test audio disabled".to_owned()),
            },
            Settings::default(),
            ThemeRegistry::builtin(),
            None,
            Some(Arc::clone(&slot)),
        )?;
        let initial = slot.load_full().ok_or("initial recovery snapshot")?;
        assert_eq!(initial.revision(), 0);
        let outcome = app.apply_transaction(Transaction::new(
            "add recovery track",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("recovery"), TrackKind::Video, "Recovery"),
            }],
        ))?;
        let after_apply = slot.load_full().ok_or("apply recovery snapshot")?;
        assert_eq!(after_apply.revision(), outcome.revision);
        assert_eq!(after_apply.revision(), 1);
        assert_eq!(after_apply.project().timeline.tracks.len(), 1);
        let undone = app.undo()?;
        let after_undo = slot.load_full().ok_or("undo recovery snapshot")?;
        assert_eq!(after_undo.revision(), undone.revision);
        assert_eq!(after_undo.revision(), 2);
        assert!(after_undo.project().timeline.tracks.is_empty());
        let redone = app.redo()?;
        let after_redo = slot.load_full().ok_or("redo recovery snapshot")?;
        assert_eq!(after_redo.revision(), redone.revision);
        assert_eq!(after_redo.revision(), 3);
        assert_eq!(after_redo.project().timeline.tracks.len(), 1);
        let mut replacement = Project::new(CanvasSettings::default());
        replacement.metadata.name = "replacement".to_owned();
        let loaded = app.load_project(replacement)?;
        let after_load = slot.load_full().ok_or("load recovery snapshot")?;
        assert_eq!(after_load.revision(), loaded.revision());
        assert_eq!(after_load.project().metadata.name, "replacement");
        Ok(())
    }

    #[test]
    fn deferred_preview_ready_uses_current_snapshot_and_playhead_without_gpu_workers()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings::default());
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            TextClipData::plain("title"),
            0,
            2_000_000,
        )));
        project.push_track(track);
        let mut app = test_app_with_project(project)?;
        // Arithmetic tests construct App without starting background GPU/audio workers.
        assert!(app.preview.is_none());
        assert!(!app.transport().has_playback());
        // Edit and seek while initialization is still pending.
        app.apply_transaction(Transaction::new(
            "add lane",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio"),
            }],
        ))?;
        let _ = app.update(Message::Seek(500_000));
        let current_snapshot = app.snapshot();
        let current_revision = current_snapshot.revision();
        let renderer = Arc::new(kerframe_render::PreviewRenderer::spawn(
            |request: &kerframe_render::PreviewRequest| {
                let (width, height) = request.render_dimensions();
                Ok(kerframe_render::RgbaFrame {
                    width,
                    height,
                    data: vec![0; (width * height * 4) as usize],
                })
            },
        )?);
        *app.preview_slot
            .lock()
            .map_err(|_| "preview slot poisoned")? = Some(Ok(renderer));
        let _ = app.update(Message::PreviewInitialized);
        let preview = app.preview.as_ref().ok_or("preview installed")?;
        let expected = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&current_snapshot),
            playhead_us: 500_000,
            preview_scale: app.preview_scale(),
            viewport_width: app.snapshot().project().canvas.width,
            viewport_height: app.snapshot().project().canvas.height,
        };
        let frame = preview
            .wait_for_request(&expected, Duration::from_secs(2))
            .ok_or("deferred preview request with current snapshot/playhead")?;
        assert_eq!(frame.pts_us, 500_000);
        assert_eq!(current_snapshot.revision(), current_revision);
        Ok(())
    }

    #[test]
    fn deferred_playback_error_keeps_current_snapshot_and_silent_position()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        app.transport().update_end_us(1_000_000);
        let _ = app.update(Message::Seek(400_000));
        let _ = app.update(Message::TogglePlayback);
        assert!(app.transport().is_playing());
        std::thread::sleep(Duration::from_millis(15));
        let before = app.transport().playhead_us();
        let snapshot_before = app.snapshot();
        *app.playback_slot
            .lock()
            .map_err(|_| "playback slot poisoned")? =
            Some(Err("deferred device unavailable".to_owned()));
        let _ = app.update(Message::PlaybackInitialized);
        assert!(app.transport().is_playing());
        assert!(app.transport().playhead_us() >= before);
        assert_eq!(app.snapshot().revision(), snapshot_before.revision());
        assert_eq!(app.snapshot().identity(), snapshot_before.identity());
        assert!(
            app.transport()
                .status_text()
                .contains("Audio unavailable: deferred device unavailable")
        );
        Ok(())
    }

    #[tokio::test]
    async fn event_stream_wakes_for_silent_end_without_polling_and_ends_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::futures::StreamExt;
        let transport = Arc::new(Transport::new(None, None, 10_000));
        let key = TransportSubscriptionKey(Arc::clone(&transport));
        let mut stream = transport_event_stream(&key);
        transport.play();
        let item = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .map_err(|_| "silent end event stream timed out")?
            .ok_or("silent end stream ended unexpectedly")?;
        assert!(item.silent);
        assert_eq!(item.event, kerframe_audio::PlaybackEvent::EndOfInput);
        assert_eq!(transport.status_text(), "End of input");
        assert!(!transport.status_text().contains("Audio"));
        assert!(!transport.is_playing());
        // Dropping the transport makes the weak stream complete cleanly with no task leak.
        let transport = Arc::new(Transport::new(None, None, 1_000_000));
        let key = TransportSubscriptionKey(Arc::clone(&transport));
        let mut stream = transport_event_stream(&key);
        assert!(iced::futures::poll!(stream.next()).is_pending());
        drop(transport);
        drop(key);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .map_err(|_| "stream did not complete after transport drop")?
                .is_none()
        );
        Ok(())
    }
}
