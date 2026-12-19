//! Native `iced` application shell wiring themes, fonts, timeline, player and meters.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iced::widget::{button, canvas, column, container, row, shader, space, text};
use iced::{Alignment, Element, Fill, Length, Subscription, Task, Theme};
use kerframe_audio::DevicePlayback;
use kerframe_core::{
    ApplyOutcome, ArcSwapOption, CanvasSettings, ClipId, CoreError, EditCommand, EditSource,
    GpuAdapterPolicy, Project, ProjectEngine, ProjectSnapshot, TimeUs, TrackId, Transaction,
};
use kerframe_render::{
    DEFAULT_VSYNC_INTERVAL, GpuContext, MasterClock, PreviewBackend, PreviewOverride,
    PreviewRenderer, PreviewRendererConfig, PreviewRequest, PreviewScale,
};

use crate::fonts;
use crate::gpu_runtime::{
    DeviceLostHandler, DeviceLostInfo, DeviceLostMonitor, GpuContextSlot, install_gpu_hooks,
};
use crate::macos;
use crate::player::{MetersProgram, PlayerFrameState, PlayerProgram};
use crate::settings::Settings;
use crate::style::{button_ghost, button_primary, button_secondary, error_banner, panel_container};
use crate::theme::{
    DEFAULT_THEME_ID, ThemeOverrides, ThemeRegistry, ThemeTokens, fallback_shadcn_zinc, iced_theme,
};
use crate::timeline::{
    TimecodeProgram, TimelineProgram, TimelineSeekMessage, TimelineTool, TimelineView,
    TimelineViewport, TimelineWidget, ZOOM_BUTTON_FACTOR, timeline_bound_us, timeline_end_us,
};
use crate::timeline_media::TimelineMediaService;
use crate::transport::{Transport, TransportPlaybackEvent, transport_monotonic_ns};

const MAX_COLOR_SPACE_ATTEMPTS: u8 = 16;
const PREVIEW_SCALES: [PreviewScale; 4] = [
    PreviewScale::Full,
    PreviewScale::Half,
    PreviewScale::Quarter,
    PreviewScale::Eighth,
];

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    WindowOpened(iced::window::Id),
    DeviceLost(DeviceLostInfo),
    Frame,
    ColorSpaceChecked {
        window: iced::window::Id,
        applied: bool,
    },
    TogglePlayback,
    Seek(TimeUs),
    ScrubDebounce(u64),
    StepFrame(i64),
    SetPreviewScale(PreviewScale),
    TransportEvent(TransportPlaybackEvent),
    PreviewInitialized,
    PlaybackInitialized,
    Undo,
    Redo,
    SetTimelineTool(TimelineTool),
    DismissActionError,
    TimelineZoomIn,
    TimelineZoomOut,
    TimelineFit,
    TimelineWheel {
        delta: iced::mouse::ScrollDelta,
        x: f32,
        width: f32,
    },
    SplitClip {
        clip_id: ClipId,
        at_us: TimeUs,
    },
    ClipMovePreview(u64, Option<PreviewOverride>),
    MoveClip {
        snapshot_id: u64,
        clip_id: ClipId,
        target_track_id: TrackId,
        timeline_start: TimeUs,
    },
    TimelineBounds {
        width: f32,
        height: f32,
    },
    TimelineMediaReady,
    SetTheme(String),
    SystemFontsScan,
    SystemFontsLoaded,
}

impl TimelineSeekMessage for Message {
    fn seek(time_us: TimeUs) -> Self {
        Self::Seek(time_us)
    }

    fn timeline_wheel(delta: iced::mouse::ScrollDelta, x: f32, width: f32) -> Option<Self> {
        Some(Self::TimelineWheel { delta, x, width })
    }

    fn split_clip(clip_id: ClipId, at_us: TimeUs) -> Option<Self> {
        Some(Self::SplitClip { clip_id, at_us })
    }

    fn preview_clip_move(snapshot_id: u64, preview: Option<PreviewOverride>) -> Option<Self> {
        Some(Self::ClipMovePreview(snapshot_id, preview))
    }

    fn move_clip(
        snapshot_id: u64,
        clip_id: ClipId,
        target_track_id: TrackId,
        timeline_start: TimeUs,
    ) -> Option<Self> {
        Some(Self::MoveClip {
            snapshot_id,
            clip_id,
            target_track_id,
            timeline_start,
        })
    }

    fn timeline_bounds_changed(width: f32, height: f32) -> Option<Self> {
        Some(Self::TimelineBounds { width, height })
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

type PreviewInitSlot = Arc<Mutex<Option<Result<Arc<dyn PreviewBackend>, String>>>>;
type PlaybackInitSlot = Arc<Mutex<Option<Result<DevicePlayback, String>>>>;

const SCRUB_DEBOUNCE: Duration = Duration::from_millis(60);

struct ScrubDebounceInner {
    generation: u64,
    deadline: Option<(u64, tokio::time::Instant)>,
}

/// Single latest-wins debounce timer state for interactive scrubbing. One subscription stream
/// waits on the deadline and reschedules via `notify_waiters`; no per-seek sleep tasks or
/// periodic `Tick` messages are created, and the stream is dropped when scrubbing ends.
struct ScrubDebounceState {
    inner: Mutex<ScrubDebounceInner>,
    notify: Arc<tokio::sync::Notify>,
}

impl ScrubDebounceState {
    fn new() -> Self {
        Self {
            inner: Mutex::new(ScrubDebounceInner {
                generation: 0,
                deadline: None,
            }),
            notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    fn schedule(&self, generation: u64) {
        let deadline = tokio::time::Instant::now() + SCRUB_DEBOUNCE;
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.generation = generation;
        inner.deadline = Some((generation, deadline));
        drop(inner);
        self.notify.notify_waiters();
    }

    fn cancel(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.deadline = None;
        drop(inner);
        self.notify.notify_waiters();
    }

    #[cfg(test)]
    fn has_pending(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .deadline
            .is_some()
    }
}

#[derive(Clone, Copy)]
struct TimelineKey {
    identity: u64,
    revision: u64,
    view: TimelineView,
    theme_generation: u64,
}

pub struct App {
    engine: ProjectEngine,
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    settings: Settings,
    theme_registry: ThemeRegistry,
    theme_generation: u64,
    timeline_cache: canvas::Cache,
    timeline_label_cache: canvas::Cache,
    timeline_key: RefCell<Option<TimelineKey>>,
    timeline_view: TimelineView,
    timeline_tool: TimelineTool,
    locked_tracks: BTreeSet<TrackId>,
    timeline_media: Arc<TimelineMediaService>,
    timeline_bounds: (f32, f32),
    system_fonts: Arc<fonts::SystemFontLoader>,
    system_fonts_scan_started: bool,
    system_fonts_reloaded: bool,
    action_error: Option<String>,
    window: Option<iced::window::Id>,
    srgb_configured: bool,
    color_space_attempts: u8,
    transport: Arc<Transport>,
    preview: Option<Arc<dyn PreviewBackend>>,
    preview_scale: PreviewScale,
    preview_override: Option<PreviewOverride>,
    preview_error: Option<String>,
    project_generation: u64,
    project_dir: Option<PathBuf>,
    playback_factory: Option<PlaybackFactory>,
    preview_slot: PreviewInitSlot,
    playback_slot: PlaybackInitSlot,
    preview_init_started: bool,
    startup_started: Option<Instant>,
    interactive_scrub: bool,
    scrub_generation: u64,
    scrub_last_seek_at: Option<Instant>,
    scrub_debounce: Arc<ScrubDebounceState>,
    gpu_slot: Arc<GpuContextSlot>,
    device_lost_monitor: Arc<DeviceLostMonitor>,
    device_lost_handler: Option<DeviceLostHandler>,
    device_lost_handled: bool,
}

fn resolve_theme_for(
    registry: &ThemeRegistry,
    id: &str,
    overrides: &ThemeOverrides,
) -> Option<ThemeTokens> {
    let base = registry.get(id)?;
    let mut tokens = base.clone();
    if let Err(error) = overrides.apply(&mut tokens) {
        tracing::warn!(theme=id,%error,"invalid theme override; loading selected theme without overrides");
        return Some(base.clone());
    }
    Some(tokens)
}

fn resolve_theme(registry: &ThemeRegistry, settings: &Settings) -> ThemeTokens {
    resolve_theme_for(registry, &settings.theme, &settings.theme_overrides)
        .or_else(|| {
            tracing::warn!(theme = %settings.theme, "unknown theme id; loading default theme");
            resolve_theme_for(registry, DEFAULT_THEME_ID, &settings.theme_overrides)
        })
        .unwrap_or_else(fallback_shadcn_zinc)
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
    gpu: Arc<GpuContext>,
    project_dir: Option<PathBuf>,
    transport: Arc<Transport>,
) -> Result<Arc<dyn PreviewBackend>, String> {
    let clock: Arc<dyn MasterClock> = transport;
    let config = PreviewRendererConfig {
        clock: Some(clock),
        vsync_interval: DEFAULT_VSYNC_INTERVAL,
    };
    let renderer = PreviewRenderer::spawn_gpu(gpu, project_dir, config)
        .map_err(|error| format!("Preview renderer failed: {error}"))?;
    Ok(Arc::new(renderer))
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
        Self::from_settings_with_runtime(
            settings,
            registry,
            Arc::new(GpuContextSlot::new()),
            Arc::new(DeviceLostMonitor::new()),
            None,
        )
    }

    fn from_settings_with_runtime(
        settings: Settings,
        registry: ThemeRegistry,
        gpu_slot: Arc<GpuContextSlot>,
        device_lost_monitor: Arc<DeviceLostMonitor>,
        device_lost_handler: Option<DeviceLostHandler>,
    ) -> Self {
        Self::from_settings_with_runtime_and_recovery(
            settings,
            registry,
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            None,
        )
    }

    fn from_settings_with_runtime_and_recovery(
        settings: Settings,
        registry: ThemeRegistry,
        gpu_slot: Arc<GpuContextSlot>,
        device_lost_monitor: Arc<DeviceLostMonitor>,
        device_lost_handler: Option<DeviceLostHandler>,
        recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    ) -> Self {
        let tokens = resolve_theme(&registry, &settings);
        let theme_registry = registry;
        let engine = match recovery_snapshot {
            Some(slot) => {
                match ProjectEngine::new_with_recovery_snapshot(
                    Project::new(CanvasSettings::default()),
                    slot,
                ) {
                    Ok(engine) => engine,
                    Err(error) => {
                        tracing::error!(%error, "default recovery project was rejected");
                        blank_engine()
                    }
                }
            }
            None => blank_engine(),
        };
        let snapshot = engine.snapshot();
        let timeline_view = TimelineView::fit(timeline_bound_us(snapshot.project()));
        let transport = Arc::new(Transport::new(None, None, 0));
        Self {
            engine,
            snapshot,
            tokens,
            settings,
            theme_registry,
            theme_generation: 0,
            timeline_cache: canvas::Cache::new(),
            timeline_label_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            timeline_view,
            timeline_tool: TimelineTool::Scrub,
            locked_tracks: BTreeSet::new(),
            timeline_media: Arc::new(TimelineMediaService::with_session(1)),
            timeline_bounds: (0.0, 0.0),
            system_fonts: Arc::new(fonts::SystemFontLoader::new()),
            system_fonts_scan_started: false,
            system_fonts_reloaded: false,
            action_error: None,
            window: None,
            srgb_configured: !cfg!(target_os = "macos"),
            color_space_attempts: 0,
            transport,
            preview: None,
            preview_scale: PreviewScale::Full,
            preview_override: None,
            preview_error: None,
            project_generation: 1,
            project_dir: None,
            playback_factory: None,
            preview_slot: Arc::new(Mutex::new(None)),
            playback_slot: Arc::new(Mutex::new(None)),
            preview_init_started: false,
            startup_started: None,
            interactive_scrub: false,
            scrub_generation: 0,
            scrub_last_seek_at: None,
            scrub_debounce: Arc::new(ScrubDebounceState::new()),
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            device_lost_handled: false,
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
        Self::try_from_editor_options_with_runtime(
            options,
            settings,
            registry,
            playback_factory,
            recovery_snapshot,
            Arc::new(GpuContextSlot::new()),
            Arc::new(DeviceLostMonitor::new()),
            None,
        )
    }

    fn try_from_editor_options_with_runtime(
        options: EditorOptions,
        settings: Settings,
        registry: ThemeRegistry,
        playback_factory: Option<PlaybackFactory>,
        recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
        gpu_slot: Arc<GpuContextSlot>,
        device_lost_monitor: Arc<DeviceLostMonitor>,
        device_lost_handler: Option<DeviceLostHandler>,
    ) -> Result<Self, CoreError> {
        let EditorOptions {
            project,
            project_dir,
            playback,
            playback_error,
        } = options;
        let tokens = resolve_theme(&registry, &settings);
        let theme_registry = registry;
        let engine = match recovery_snapshot {
            Some(slot) => ProjectEngine::new_with_recovery_snapshot(project, slot)?,
            None => ProjectEngine::new(project)?,
        };
        let snapshot = engine.snapshot();
        let timeline_view = TimelineView::fit(timeline_bound_us(snapshot.project()));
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
            theme_registry,
            theme_generation: 0,
            timeline_cache: canvas::Cache::new(),
            timeline_label_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            timeline_view,
            timeline_tool: TimelineTool::Scrub,
            locked_tracks: BTreeSet::new(),
            timeline_media: Arc::new(TimelineMediaService::with_session(1)),
            timeline_bounds: (0.0, 0.0),
            system_fonts: Arc::new(fonts::SystemFontLoader::new()),
            system_fonts_scan_started: false,
            system_fonts_reloaded: false,
            action_error: None,
            window: None,
            srgb_configured: !cfg!(target_os = "macos"),
            color_space_attempts: 0,
            transport,
            preview: None,
            preview_scale: PreviewScale::Full,
            preview_override: None,
            preview_error: None,
            project_generation: 1,
            project_dir,
            playback_factory,
            preview_slot: Arc::new(Mutex::new(None)),
            playback_slot: Arc::new(Mutex::new(None)),
            preview_init_started: false,
            startup_started: Some(Instant::now()),
            interactive_scrub: false,
            scrub_generation: 0,
            scrub_last_seek_at: None,
            scrub_debounce: Arc::new(ScrubDebounceState::new()),
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            device_lost_handled: false,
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
            let gpu_slot = Arc::clone(&self.gpu_slot);
            tasks.push(Task::perform(
                async move {
                    let result = match gpu_slot.wait().await {
                        Ok(gpu) => tokio::task::spawn_blocking(move || {
                            build_preview_renderer(gpu, project_dir, transport)
                        })
                        .await
                        .unwrap_or_else(|error| Err(format!("Preview init task failed: {error}"))),
                        Err(error) => Err(format!("Preview GPU unavailable: {error}")),
                    };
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

    /// Switches the active runtime theme, invalidating cached Canvas geometry/labels while
    /// leaving the GPU preview frame cache untouched. Unknown theme IDs keep the current theme.
    pub fn set_theme(&mut self, theme_id: &str) -> bool {
        let Some(tokens) = resolve_theme_for(
            &self.theme_registry,
            theme_id,
            &self.settings.theme_overrides,
        ) else {
            tracing::warn!(theme = theme_id, "unknown theme id; keeping active theme");
            return false;
        };
        if tokens == self.tokens && self.settings.theme == theme_id {
            return false;
        }
        self.tokens = tokens;
        self.theme_generation = self.theme_generation.wrapping_add(1);
        self.settings.theme = theme_id.to_owned();
        self.timeline_cache.clear();
        self.timeline_label_cache.clear();
        *self.timeline_key.borrow_mut() = None;
        self.sync_timeline_media();
        true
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
    pub fn preview_override(&self) -> Option<&PreviewOverride> {
        self.preview_override.as_ref()
    }

    #[must_use]
    pub fn preview_error(&self) -> Option<&str> {
        self.preview_error.as_deref()
    }

    #[must_use]
    pub fn transport(&self) -> Arc<Transport> {
        Arc::clone(&self.transport)
    }

    #[must_use]
    pub fn timeline_view(&self) -> TimelineView {
        self.timeline_view
    }

    #[must_use]
    pub fn timeline_viewport(&self, width: f32) -> TimelineViewport {
        self.timeline_view.viewport(width)
    }

    #[must_use]
    pub fn timeline_tool(&self) -> TimelineTool {
        self.timeline_tool
    }

    #[must_use]
    pub fn action_error(&self) -> Option<&str> {
        self.action_error.as_deref()
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.engine.can_undo()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.engine.can_redo()
    }

    pub fn set_timeline_tool(&mut self, tool: TimelineTool) {
        self.timeline_tool = tool;
        self.reset_scrub();
        self.set_preview_override(None);
    }

    /// Session-only lock for timeline editing.
    pub fn set_track_locked(&mut self, track_id: TrackId, locked: bool) {
        if locked {
            self.locked_tracks.insert(track_id);
        } else {
            self.locked_tracks.remove(&track_id);
        }
    }

    #[must_use]
    pub fn is_track_locked(&self, track_id: &TrackId) -> bool {
        self.locked_tracks.contains(track_id)
    }

    /// Normalizes and stores a session viewport without touching playhead, preview or undo.
    pub fn set_timeline_view(&mut self, view: TimelineView) -> bool {
        let next = view.normalize(timeline_bound_us(self.snapshot.project()));
        if next == self.timeline_view {
            return false;
        }
        self.timeline_view = next;
        self.timeline_cache.clear();
        self.timeline_label_cache.clear();
        self.sync_timeline_media();
        true
    }

    /// Fits the whole visible timeline into the viewport.
    pub fn fit_timeline(&mut self) {
        let view = TimelineView::fit(timeline_bound_us(self.snapshot.project()));
        let _ = self.set_timeline_view(view);
    }

    /// Zooms around the viewport center; returns true when the view changed.
    pub fn zoom_timeline(&mut self, factor: f64) -> bool {
        let bound = timeline_bound_us(self.snapshot.project());
        let next = self.timeline_view.zoom_center(factor, bound);
        self.set_timeline_view(next)
    }

    fn record_action_error(&mut self, message: String) {
        tracing::warn!(%message, "editor action rejected");
        self.action_error = Some(message);
    }

    fn normalize_timeline_view(&mut self) {
        let next = self
            .timeline_view
            .normalize(timeline_bound_us(self.snapshot.project()));
        if next != self.timeline_view {
            self.timeline_view = next;
            self.timeline_cache.clear();
            self.timeline_label_cache.clear();
        }
    }

    fn reset_scrub(&mut self) {
        self.interactive_scrub = false;
        self.scrub_last_seek_at = None;
        self.scrub_generation = self.scrub_generation.wrapping_add(1);
        self.scrub_debounce.cancel();
    }

    /// Replaces the whole project, clearing preview textures and CPU frames and seeking to 0.
    pub fn load_project(&mut self, project: Project) -> Result<Arc<ProjectSnapshot>, CoreError> {
        let snapshot = match self.engine.load_project(project) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.record_action_error(format!("Open rejected: {error}"));
                return Err(error);
            }
        };
        self.project_generation = self.project_generation.wrapping_add(1).max(1);
        self.timeline_media.reset_project(self.project_generation);
        if let Some(preview) = &self.preview {
            preview.clear();
        }
        self.reset_scrub();
        self.preview_override = None;
        self.transport.seek(0);
        self.action_error = None;
        self.locked_tracks.clear();
        self.timeline_tool = TimelineTool::Scrub;
        self.timeline_view = TimelineView::fit(timeline_bound_us(snapshot.project()));
        self.timeline_cache.clear();
        self.timeline_label_cache.clear();
        *self.timeline_key.borrow_mut() = None;
        self.sync_after_engine_change(&snapshot);
        Ok(snapshot)
    }

    /// Applies project edits only through the engine, then refreshes playback and preview.
    pub fn apply_transaction(
        &mut self,
        transaction: Transaction,
    ) -> Result<ApplyOutcome, CoreError> {
        let outcome = match self.engine.apply(transaction) {
            Ok(outcome) => outcome,
            Err(error) => {
                self.record_action_error(format!("Edit rejected: {error}"));
                return Err(error);
            }
        };
        self.action_error = None;
        self.sync_after_engine_change(&outcome.snapshot);
        Ok(outcome)
    }

    fn commit_clip_move(
        &mut self,
        clip_id: ClipId,
        target_track_id: TrackId,
        timeline_start: TimeUs,
    ) {
        let project = self.snapshot.project();
        let Some((source_track, _, source_clip)) = project.find_clip(&clip_id) else {
            self.set_preview_override(None);
            return;
        };
        let source_locked = self.locked_tracks.contains(&source_track.id);
        let target_locked = self.locked_tracks.contains(&target_track_id);
        let target_exists = project.find_track(&target_track_id).is_some();
        let unchanged =
            source_track.id == target_track_id && source_clip.timeline_start == timeline_start;
        if source_locked || target_locked || !target_exists || unchanged {
            self.set_preview_override(None);
            return;
        }
        let transaction = Transaction::new(
            "Move clip",
            EditSource::Human,
            vec![EditCommand::MoveClip {
                clip_id,
                target_track_id,
                timeline_start,
            }],
        );
        if self.apply_transaction(transaction).is_err() {
            self.set_preview_override(None);
        }
    }

    pub fn undo(&mut self) -> Result<ApplyOutcome, CoreError> {
        self.reset_scrub();
        let outcome = match self.engine.undo() {
            Ok(outcome) => outcome,
            Err(error) => {
                self.record_action_error(format!("Undo failed: {error}"));
                return Err(error);
            }
        };
        self.action_error = None;
        self.sync_after_engine_change(&outcome.snapshot);
        Ok(outcome)
    }

    pub fn redo(&mut self) -> Result<ApplyOutcome, CoreError> {
        self.reset_scrub();
        let outcome = match self.engine.redo() {
            Ok(outcome) => outcome,
            Err(error) => {
                self.record_action_error(format!("Redo failed: {error}"));
                return Err(error);
            }
        };
        self.action_error = None;
        self.sync_after_engine_change(&outcome.snapshot);
        Ok(outcome)
    }

    fn set_preview_override(&mut self, placement: Option<PreviewOverride>) {
        if self.preview_override == placement {
            return;
        }
        self.preview_override = placement;
        if let Some(renderer) = &self.preview {
            let request = self.preview_request();
            // The pointer can move many times without changing the displayed frame.
            // Returning from a visible move to the base view must still wake the worker.
            if renderer.current_view_key() != Some(request.view_key()) {
                renderer.request(request);
            }
        }
    }

    fn sync_after_engine_change(&mut self, snapshot: &Arc<ProjectSnapshot>) {
        self.snapshot = Arc::clone(snapshot);
        self.reset_scrub();
        self.preview_override = None;
        self.transport
            .update_end_us(timeline_end_us(snapshot.project()));
        self.transport.update_project(Arc::clone(&self.snapshot));
        self.normalize_timeline_view();
        self.submit_preview_request();
        self.sync_timeline_media();
    }

    fn sync_timeline_media(&self) {
        let (width, height) = self.timeline_bounds;
        if !width.is_finite() || !height.is_finite() || width < 1.0 || height < 1.0 {
            return;
        }
        let viewport = self.timeline_view.viewport(width);
        self.timeline_media.sync_visible(
            self.project_generation,
            self.snapshot.project(),
            self.project_dir.as_deref(),
            viewport,
            width,
            height,
            self.tokens.metrics.ui_scale,
            self.tokens.metrics.border_width,
        );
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
        preview.request(self.preview_request());
    }

    fn preview_request(&self) -> PreviewRequest {
        let project = self.snapshot.project();
        let mut request = PreviewRequest {
            snapshot: Arc::clone(&self.snapshot),
            playhead_us: self.transport.playhead_us(),
            preview_scale: self.preview_scale,
            viewport_width: project.canvas.width,
            viewport_height: project.canvas.height,
            preview_override: None,
            interactive_scrub: self.interactive_scrub,
        };
        if let Some(placement) = &self.preview_override {
            let paused_frame = (!self.transport.is_playing()).then(|| request.render_playhead_us());
            if placement.affects_preview(project, paused_frame) {
                request.preview_override = Some(placement.clone());
            }
        }
        request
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
                self.reset_scrub();
                self.transport.toggle_play();
                self.submit_preview_request();
                Task::none()
            }
            Message::DeviceLost(info) => {
                if self.device_lost_handled {
                    return Task::none();
                }
                self.device_lost_handled = true;
                self.device_lost_monitor.acknowledge(&info);
                tracing::error!(
                    reason = %info.reason,
                    message = %info.message,
                    "UI GPU device lost; requesting recovery dump and controlled restart"
                );
                self.preview = None;
                self.preview_error = Some(format!("GPU device lost: {}", info.message));
                if let Some(handler) = self.device_lost_handler.take() {
                    handler(&info);
                }
                iced::exit()
            }
            Message::Seek(time_us) => {
                self.transport.seek(time_us);
                let now = Instant::now();
                let in_series = self.interactive_scrub
                    || self
                        .scrub_last_seek_at
                        .is_some_and(|last| now.duration_since(last) < SCRUB_DEBOUNCE);
                self.scrub_last_seek_at = Some(now);
                if in_series {
                    self.interactive_scrub = true;
                    self.scrub_generation = self.scrub_generation.wrapping_add(1);
                    let generation = self.scrub_generation;
                    self.scrub_debounce.schedule(generation);
                    self.submit_preview_request();
                } else {
                    // A single click/seek renders the exact selected scale immediately; only a
                    // drag/series within the debounce window enters interactive downscale mode.
                    self.interactive_scrub = false;
                    self.scrub_generation = self.scrub_generation.wrapping_add(1);
                    self.scrub_debounce.cancel();
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::ScrubDebounce(generation) => {
                if generation == self.scrub_generation && self.interactive_scrub {
                    self.interactive_scrub = false;
                    self.scrub_last_seek_at = None;
                    self.scrub_debounce.cancel();
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::StepFrame(delta) => {
                self.reset_scrub();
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
                if self.preview_scale != scale || self.interactive_scrub {
                    self.reset_scrub();
                    self.preview_scale = scale;
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::TransportEvent(event) => {
                let refresh = self.transport.apply_transport_event(event);
                if refresh {
                    self.reset_scrub();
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
            Message::Undo => {
                let _ = self.undo();
                Task::none()
            }
            Message::Redo => {
                let _ = self.redo();
                Task::none()
            }
            Message::SetTimelineTool(tool) => {
                self.set_timeline_tool(tool);
                Task::none()
            }
            Message::DismissActionError => {
                self.action_error = None;
                Task::none()
            }
            Message::TimelineZoomIn => {
                let _ = self.zoom_timeline(ZOOM_BUTTON_FACTOR);
                Task::none()
            }
            Message::TimelineZoomOut => {
                let _ = self.zoom_timeline(1.0 / ZOOM_BUTTON_FACTOR);
                Task::none()
            }
            Message::TimelineFit => {
                self.fit_timeline();
                Task::none()
            }
            Message::TimelineWheel { delta, x, width } => {
                let (dx, factor) = crate::timeline::wheel_parameters(delta);
                let bound = timeline_bound_us(self.snapshot.project());
                self.set_timeline_view(self.timeline_view.wheel(dx, factor, x, width, bound));
                Task::none()
            }
            Message::SplitClip { clip_id, at_us } => {
                if !self.locked_tracks.is_empty()
                    && let Some((track, _, _)) = self.snapshot.project().find_clip(&clip_id)
                    && self.is_track_locked(&track.id)
                {
                    return Task::none();
                }
                let transaction = Transaction::new(
                    "Razor split",
                    EditSource::Human,
                    vec![EditCommand::SplitClip { clip_id, at_us }],
                );
                let _ = self.apply_transaction(transaction);
                Task::none()
            }
            Message::ClipMovePreview(snapshot_id, preview) => {
                if snapshot_id == self.snapshot.identity()
                    && (preview.is_none() || self.timeline_tool == TimelineTool::Move)
                {
                    self.set_preview_override(preview);
                }
                Task::none()
            }
            Message::MoveClip {
                snapshot_id,
                clip_id,
                target_track_id,
                timeline_start,
            } => {
                if snapshot_id == self.snapshot.identity()
                    && self.timeline_tool == TimelineTool::Move
                {
                    self.reset_scrub();
                    self.commit_clip_move(clip_id, target_track_id, timeline_start);
                }
                Task::none()
            }
            Message::TimelineBounds { width, height } => {
                self.timeline_bounds = (width, height);
                self.sync_timeline_media();
                Task::none()
            }
            Message::TimelineMediaReady => {
                let _ = self.timeline_media.process_ready_events();
                self.sync_timeline_media();
                Task::none()
            }
            Message::SetTheme(theme_id) => {
                let _ = self.set_theme(&theme_id);
                Task::none()
            }
            Message::SystemFontsScan => {
                if !self.system_fonts_scan_started {
                    self.system_fonts_scan_started = true;
                    self.system_fonts.start();
                }
                Task::none()
            }
            Message::SystemFontsLoaded => {
                if !self.system_fonts_reloaded {
                    self.system_fonts_reloaded = true;
                    self.timeline_cache.clear();
                    self.timeline_label_cache.clear();
                    *self.timeline_key.borrow_mut() = None;
                }
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self) -> Element<'a, Message> {
        let viewport = self.timeline_view.viewport(1.0);
        let cache_changed = {
            let mut key = self.timeline_key.borrow_mut();
            let changed = key.as_ref().is_none_or(|previous| {
                previous.identity != self.snapshot.identity()
                    || previous.revision != self.snapshot.revision()
                    || previous.view != self.timeline_view
                    || previous.theme_generation != self.theme_generation
            });
            if changed {
                *key = Some(TimelineKey {
                    identity: self.snapshot.identity(),
                    revision: self.snapshot.revision(),
                    view: self.timeline_view,
                    theme_generation: self.theme_generation,
                });
            }
            changed
        };
        if cache_changed {
            self.timeline_cache.clear();
            self.timeline_label_cache.clear();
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
        )
        .with_tool(self.timeline_tool)
        .with_locked_tracks(&self.locked_tracks)
        .with_label_cache(&self.timeline_label_cache)
        .with_media(Arc::clone(&self.timeline_media));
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
        let timeline_widget: Element<'_, Message> = TimelineWidget::new(timeline)
            .width(Fill)
            .height(Length::FillPortion(3))
            .into();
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
        let tool_button = |tool: TimelineTool| {
            let label = match tool {
                TimelineTool::Scrub => "Scrub",
                TimelineTool::Razor => "Razor",
                TimelineTool::Move => "Move",
            };
            let active = self.timeline_tool == tool;
            let tokens = &self.tokens;
            button(text(label).size(11.0 * scale).font(fonts::GEIST_MONO))
                .padding([3.0 * scale, 8.0 * scale])
                .on_press(Message::SetTimelineTool(tool))
                .style(move |_theme, status| {
                    if active {
                        button_primary(tokens, status)
                    } else {
                        button_secondary(tokens, status)
                    }
                })
        };
        let timeline_controls = container(
            row![
                row![
                    tool_button(TimelineTool::Scrub),
                    tool_button(TimelineTool::Razor),
                    tool_button(TimelineTool::Move),
                ]
                .spacing(5.0 * scale)
                .align_y(Alignment::Center),
                space::horizontal(),
                row![
                    button(text("−").size(12.0 * scale).font(fonts::GEIST_MONO))
                        .padding([3.0 * scale, 8.0 * scale])
                        .on_press(Message::TimelineZoomOut)
                        .style({
                            let tokens = self.tokens.clone();
                            move |_theme, status| button_ghost(&tokens, status)
                        }),
                    button(text("+").size(12.0 * scale).font(fonts::GEIST_MONO))
                        .padding([3.0 * scale, 8.0 * scale])
                        .on_press(Message::TimelineZoomIn)
                        .style({
                            let tokens = self.tokens.clone();
                            move |_theme, status| button_ghost(&tokens, status)
                        }),
                    button(text("Fit").size(11.0 * scale).font(fonts::GEIST_MONO))
                        .padding([3.0 * scale, 8.0 * scale])
                        .on_press(Message::TimelineFit)
                        .style({
                            let tokens = self.tokens.clone();
                            move |_theme, status| button_secondary(&tokens, status)
                        }),
                ]
                .spacing(4.0 * scale)
                .align_y(Alignment::Center),
            ]
            .spacing(6.0 * scale)
            .align_y(Alignment::Center)
            .width(Fill),
        )
        .width(Fill)
        .padding([3.0 * scale, 6.0 * scale])
        .style({
            let tokens = self.tokens.clone();
            move |_theme| panel_container(&tokens)
        });
        let mut content = column![
            toolbar,
            player_widget,
            transport_panel,
            meters_panel,
            timeline_controls,
        ];
        if let Some(error) = self.action_error.as_ref() {
            content = content.push(
                container(
                    row![
                        text(error.as_str())
                            .size(11.0 * scale)
                            .font(fonts::GEIST_MONO)
                            .width(Fill)
                            .wrapping(text::Wrapping::WordOrGlyph)
                            .color(self.tokens.ui.danger.to_iced()),
                        button(text("×").size(14.0 * scale).font(fonts::GEIST_MONO))
                            .padding([2.0 * scale, 7.0 * scale])
                            .on_press(Message::DismissActionError)
                            .style(|_theme, status| button_ghost(&self.tokens, status)),
                    ]
                    .spacing(6.0 * scale)
                    .align_y(Alignment::Center),
                )
                .width(Fill)
                .padding([4.0 * scale, 6.0 * scale])
                .style({
                    let tokens = self.tokens.clone();
                    move |_theme| error_banner(&tokens)
                }),
            );
        }
        content
            .push(timeline_widget)
            .spacing(self.tokens.metrics.panel_gap)
            .padding(self.tokens.metrics.panel_gap)
            .into()
    }

    fn toolbar(&self) -> Element<'_, Message> {
        let tokens = self.tokens.clone();
        let scale = tokens.metrics.ui_scale;
        let can_undo = self.engine.can_undo();
        let can_redo = self.engine.can_redo();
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
        let undo_tokens = tokens.clone();
        controls = controls.push(
            button(text("Undo").size(11.0 * scale).font(fonts::GEIST_MONO))
                .padding([4.0 * scale, 8.0 * scale])
                .on_press_maybe(can_undo.then_some(Message::Undo))
                .style(move |_theme, status| button_secondary(&undo_tokens, status)),
        );
        let redo_tokens = tokens.clone();
        controls = controls.push(
            button(text("Redo").size(11.0 * scale).font(fonts::GEIST_MONO))
                .padding([4.0 * scale, 8.0 * scale])
                .on_press_maybe(can_redo.then_some(Message::Redo))
                .style(move |_theme, status| button_secondary(&redo_tokens, status)),
        );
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
        let toolbar_tokens = tokens;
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
        let media_events = timeline_media_event_subscription(Arc::clone(&self.timeline_media));
        let system_fonts_scan = if self.system_fonts_scan_started {
            Subscription::none()
        } else {
            // Start the system-font scan only after the first presented frame.
            iced::window::frames().map(|_| Message::SystemFontsScan)
        };
        let system_fonts_events = if self.system_fonts_scan_started && !self.system_fonts_reloaded {
            system_fonts_event_subscription(Arc::clone(&self.system_fonts))
        } else {
            Subscription::none()
        };
        let device_lost = device_lost_subscription(Arc::clone(&self.device_lost_monitor));
        // Keep the debounce subscription tied to the scrubbing state, not the transient
        // deadline: after the timer fires and clears its deadline, the already-produced
        // Message::ScrubDebounce can still be in flight while an unrelated view update
        // recomputes subscriptions.
        let scrub_debounce = if self.interactive_scrub {
            scrub_debounce_subscription(Arc::clone(&self.scrub_debounce))
        } else {
            Subscription::none()
        };
        Subscription::batch([
            window_open,
            color_space,
            transport_events,
            media_events,
            system_fonts_scan,
            system_fonts_events,
            device_lost,
            scrub_debounce,
        ])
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

#[derive(Clone)]
struct TimelineMediaSubscriptionKey(Arc<TimelineMediaService>);

impl std::hash::Hash for TimelineMediaSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

type TimelineMediaEventStream =
    std::pin::Pin<Box<dyn iced::futures::Stream<Item = ()> + Send + 'static>>;

fn timeline_media_event_stream(key: &TimelineMediaSubscriptionKey) -> TimelineMediaEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(weak, |weak| async move {
        loop {
            let service = weak.upgrade()?;
            let notify = service.subscribe_notify();
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if service.take_wake() {
                drop(service);
                return Some(((), weak));
            }
            drop(service);
            notified.await;
        }
    }))
}

fn timeline_media_event_subscription(service: Arc<TimelineMediaService>) -> Subscription<Message> {
    Subscription::run_with(
        TimelineMediaSubscriptionKey(service),
        timeline_media_event_stream,
    )
    .map(|()| Message::TimelineMediaReady)
}

#[derive(Clone)]
struct SystemFontsSubscriptionKey(Arc<fonts::SystemFontLoader>);

impl std::hash::Hash for SystemFontsSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

type SystemFontsEventStream =
    std::pin::Pin<Box<dyn iced::futures::Stream<Item = ()> + Send + 'static>>;

fn system_fonts_event_stream(key: &SystemFontsSubscriptionKey) -> SystemFontsEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(weak, |weak| async move {
        loop {
            let loader = weak.upgrade()?;
            let notify = loader.subscribe_notify();
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if loader.take_done() {
                drop(loader);
                return Some(((), weak));
            }
            drop(loader);
            notified.await;
        }
    }))
}

fn system_fonts_event_subscription(loader: Arc<fonts::SystemFontLoader>) -> Subscription<Message> {
    Subscription::run_with(
        SystemFontsSubscriptionKey(loader),
        system_fonts_event_stream,
    )
    .map(|()| Message::SystemFontsLoaded)
}

#[derive(Clone)]
struct DeviceLostSubscriptionKey(Arc<DeviceLostMonitor>);

impl std::hash::Hash for DeviceLostSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

type DeviceLostEventStream =
    std::pin::Pin<Box<dyn iced::futures::Stream<Item = DeviceLostInfo> + Send + 'static>>;

fn device_lost_event_stream(key: &DeviceLostSubscriptionKey) -> DeviceLostEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(
        (weak, None::<u64>),
        |(weak, last_seen)| async move {
            let monitor = weak.upgrade()?;
            let (id, info) = monitor.wait_event_after(last_seen).await;
            drop(monitor);
            Some((info, (weak, Some(id))))
        },
    ))
}

fn device_lost_subscription(monitor: Arc<DeviceLostMonitor>) -> Subscription<Message> {
    Subscription::run_with(DeviceLostSubscriptionKey(monitor), device_lost_event_stream)
        .map(Message::DeviceLost)
}

#[derive(Clone)]
struct ScrubDebounceSubscriptionKey(Arc<ScrubDebounceState>);

impl std::hash::Hash for ScrubDebounceSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

type ScrubDebounceEventStream =
    std::pin::Pin<Box<dyn iced::futures::Stream<Item = u64> + Send + 'static>>;

fn scrub_debounce_event_stream(key: &ScrubDebounceSubscriptionKey) -> ScrubDebounceEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(weak, |weak| async move {
        loop {
            let state = weak.upgrade()?;
            let notify = Arc::clone(&state.notify);
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let deadline = {
                let inner = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
                inner.deadline
            };
            drop(state);
            let Some((generation, deadline)) = deadline else {
                notified.await;
                continue;
            };
            tokio::select! {
                () = &mut notified => continue,
                () = tokio::time::sleep_until(deadline) => {}
            }
            let state = weak.upgrade()?;
            let fired = {
                let mut inner = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
                if inner.deadline == Some((generation, deadline)) {
                    inner.deadline = None;
                    true
                } else {
                    false
                }
            };
            drop(state);
            if fired {
                return Some((generation, weak));
            }
        }
    }))
}

fn scrub_debounce_subscription(state: Arc<ScrubDebounceState>) -> Subscription<Message> {
    Subscription::run_with(
        ScrubDebounceSubscriptionKey(state),
        scrub_debounce_event_stream,
    )
    .map(Message::ScrubDebounce)
}

fn finish_application_run(
    gpu_slot: &GpuContextSlot,
    monitor: &DeviceLostMonitor,
    handler: Option<&DeviceLostHandler>,
) {
    if let Some(info) = monitor.take_pending()
        && let Some(handler) = handler
    {
        // The event loop exited before the subscription message was handled (for example a
        // window/render error); the stored report is still processed once on the main thread.
        handler(&info);
    }
    if let Some(context) = gpu_slot.current() {
        context.begin_shutdown();
    }
}

fn run_application(
    boot: impl Fn(Arc<GpuContextSlot>, Arc<DeviceLostMonitor>, Option<DeviceLostHandler>) -> App
    + 'static,
    adapter_policy: GpuAdapterPolicy,
    device_lost_handler: Option<DeviceLostHandler>,
) -> iced::Result {
    let gpu_slot = Arc::new(GpuContextSlot::new());
    let device_lost_monitor = Arc::new(DeviceLostMonitor::new());
    let hooks_guard = install_gpu_hooks(
        &adapter_policy,
        Arc::clone(&gpu_slot),
        Arc::clone(&device_lost_monitor),
    );
    let handler_for_boot = device_lost_handler.clone();
    let boot_gpu_slot = Arc::clone(&gpu_slot);
    let boot_monitor = Arc::clone(&device_lost_monitor);
    let mut application = iced::application(
        move || {
            let mut app = boot(
                Arc::clone(&boot_gpu_slot),
                Arc::clone(&boot_monitor),
                handler_for_boot.clone(),
            );
            let task = app.background_init_task();
            (app, task)
        },
        |state: &mut App, message: Message| state.update(message),
        App::view,
    )
    .theme(|state: &App| state.theme())
    .subscription(|state: &App| state.subscription())
    // MSAAx4 allocates and resolves a full 4x attachment over the Retina viewport on every
    // presented frame, pushing UI passes past the frame budget; Kerframe's GPU primitives
    // antialias in their shaders and the editor renders UI triangles single-sample.
    .antialiasing(false)
    .default_font(fonts::GEIST)
    .title("Kerframe");
    for bytes in fonts::EMBEDDED_FONTS {
        application = application.font(bytes);
    }
    let result = application.run();
    finish_application_run(
        &gpu_slot,
        &device_lost_monitor,
        device_lost_handler.as_ref(),
    );
    drop(hooks_guard);
    result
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
    let (settings, registry) = load_boot_assets();
    let policy = settings.hardware.gpu_adapter.clone();
    let init = Arc::new(Mutex::new(Some((settings, registry))));
    run_application(
        move |gpu_slot, monitor, handler| {
            let parts = init.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some((settings, registry)) = parts else {
                return App::from_settings_with_runtime(
                    Settings::default(),
                    ThemeRegistry::builtin(),
                    gpu_slot,
                    monitor,
                    handler,
                );
            };
            App::from_settings_with_runtime(settings, registry, gpu_slot, monitor, handler)
        },
        policy,
        None,
    )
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
    run_editor_with_init_and_handler(options, playback_factory, recovery_snapshot, None)
}

fn boot_editor_or_fallback(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    settings: Settings,
    registry: ThemeRegistry,
    gpu_slot: Arc<GpuContextSlot>,
    monitor: Arc<DeviceLostMonitor>,
    handler: Option<DeviceLostHandler>,
) -> App {
    let try_gpu_slot = Arc::clone(&gpu_slot);
    let try_monitor = Arc::clone(&monitor);
    let try_handler = handler.clone();
    let try_recovery = recovery_snapshot.clone();
    match App::try_from_editor_options_with_runtime(
        options,
        settings,
        registry,
        playback_factory,
        try_recovery,
        try_gpu_slot,
        try_monitor,
        try_handler,
    ) {
        Ok(app) => app,
        Err(error) => {
            tracing::error!(%error, "failed to initialize editor project; starting blank");
            App::from_settings_with_runtime_and_recovery(
                Settings::default(),
                ThemeRegistry::builtin(),
                gpu_slot,
                monitor,
                handler,
                recovery_snapshot,
            )
        }
    }
}

/// Runs the editor with an optional composition-root handler invoked on UI `DeviceLost`.
pub fn run_editor_with_init_and_handler(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    device_lost_handler: Option<DeviceLostHandler>,
) -> iced::Result {
    let (settings, registry) = load_boot_assets();
    let policy = settings.hardware.gpu_adapter.clone();
    let slot = Arc::new(Mutex::new(Some((
        options,
        playback_factory,
        recovery_snapshot,
        settings,
        registry,
    ))));
    run_application(
        move |gpu_slot, monitor, handler| {
            let init = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some((options, playback_factory, recovery_snapshot, settings, registry)) = init
            else {
                return App::from_settings_with_runtime(
                    Settings::default(),
                    ThemeRegistry::builtin(),
                    gpu_slot,
                    monitor,
                    handler,
                );
            };
            boot_editor_or_fallback(
                options,
                playback_factory,
                recovery_snapshot,
                settings,
                registry,
                gpu_slot,
                monitor,
                handler,
            )
        },
        policy,
        device_lost_handler,
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use iced::mouse;
    use iced::widget::canvas;
    use iced::{Point, Rectangle};
    use kerframe_core::{
        CanvasSettings, Clip, ClipId, EditCommand, EditSource, Project, Rational, TextClipData,
        TimeUs, Track, TrackId, TrackKind, Transaction,
    };

    use super::{
        App, EditorOptions, Message, TransportSubscriptionKey, scale_label, transport_event_stream,
    };
    use crate::settings::Settings;
    use crate::theme::{HexColor, ThemeOverrides, ThemeRegistry};
    use crate::timeline::{
        MIN_VIEW_SPAN_US, TimelineProgram, TimelineState, TimelineTool, TimelineView,
        TimelineViewport, timeline_bound_us,
    };
    use crate::transport::Transport;
    use kerframe_render::{PreviewOverride, PreviewScale};

    struct TestPreviewBackend {
        renderer: Arc<kerframe_render::PreviewRenderer<kerframe_render::RgbaFrame>>,
    }

    impl kerframe_render::PreviewBackend for TestPreviewBackend {
        fn request(&self, request: kerframe_render::PreviewRequest) {
            self.renderer.request(request);
        }

        fn clear(&self) {
            self.renderer.clear();
        }

        fn frame_for_current(
            &self,
            _playhead_us: TimeUs,
        ) -> Option<Arc<kerframe_render::PreviewFrame<kerframe_render::GpuPreviewImage>>> {
            None
        }

        fn current_view_key(&self) -> Option<[u8; 32]> {
            self.renderer.current_view_key()
        }

        fn is_current_complete(&self) -> bool {
            self.renderer.is_current_complete()
        }

        fn current_error(&self) -> Option<String> {
            self.renderer.current_error()
        }
    }

    fn test_preview_backend(
        renderer: &Arc<kerframe_render::PreviewRenderer<kerframe_render::RgbaFrame>>,
    ) -> Arc<dyn kerframe_render::PreviewBackend> {
        Arc::new(TestPreviewBackend {
            renderer: Arc::clone(renderer),
        })
    }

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
    fn changing_theme_swaps_tokens_and_invalidates_cached_timeline_layers()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
        let original = app.tokens().clone();
        *app.timeline_key.borrow_mut() = Some(super::TimelineKey {
            identity: app.snapshot().identity(),
            revision: app.snapshot().revision(),
            view: app.timeline_view(),
            theme_generation: app.theme_generation,
        });
        assert!(app.set_theme("catppuccin-latte"));
        assert_ne!(app.tokens(), &original);
        assert_eq!(app.tokens().id, "catppuccin-latte");
        assert_eq!(app.settings().theme, "catppuccin-latte");
        assert!(
            app.timeline_key.borrow().is_none(),
            "theme change must invalidate the cached static Canvas key"
        );
        assert!(!app.set_theme("catppuccin-latte"));
        assert!(!app.set_theme("does-not-exist"));
        assert_eq!(app.tokens().id, "catppuccin-latte");
        let _ = app.update(Message::SetTheme("tokyo-night".to_owned()));
        assert_eq!(app.tokens().id, "tokyo-night");
        assert!(app.timeline_key.borrow().is_none());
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
        let mut app = App::from_settings(broken, registry);
        assert!(app.set_theme("tokyo-night"));
        assert_eq!(
            app.tokens(),
            app.theme_registry
                .get("tokyo-night")
                .ok_or("missing theme")?
        );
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
        let preview_for_wait = Arc::clone(&renderer);
        *app.preview_slot
            .lock()
            .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
        let _ = app.update(Message::PreviewInitialized);
        assert!(app.preview.is_some());
        let expected = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&current_snapshot),
            playhead_us: 500_000,
            preview_scale: app.preview_scale(),
            viewport_width: app.snapshot().project().canvas.width,
            viewport_height: app.snapshot().project().canvas.height,
            preview_override: None,
            interactive_scrub: false,
        };
        let frame = preview_for_wait
            .wait_for_request(&expected, Duration::from_secs(2))
            .ok_or("deferred preview request with current snapshot/playhead")?;
        assert_eq!(frame.pts_us, 500_000);
        assert_eq!(current_snapshot.revision(), current_revision);
        Ok(())
    }

    #[test]
    fn seek_single_click_is_exact_and_series_uses_single_debounce_downscale()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
        track.clips.push(text_clip("title", 0, 5_000_000));
        project.push_track(track);
        let mut app = test_app_with_project(project)?;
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
        let backend = test_preview_backend(&renderer);
        *app.preview_slot
            .lock()
            .map_err(|_| "preview slot poisoned")? = Some(Ok(backend));
        let _ = app.update(Message::PreviewInitialized);

        // A single isolated click renders the exact selected scale immediately.
        let _ = app.update(Message::Seek(1_000_000));
        assert!(!app.preview_request().interactive_scrub);
        let exact_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: app.transport().playhead_us(),
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: false,
        };
        let exact_frame = renderer
            .wait_for_request(&exact_request, Duration::from_secs(2))
            .ok_or("single click exact preview frame")?;
        assert_eq!(exact_frame.dimensions(), (64, 36));

        // A rapid series enters interactive scrub with downscaled preview requests.
        let first_generation = app.scrub_generation;
        let _ = app.update(Message::Seek(2_000_000));
        let second_generation = app.scrub_generation;
        assert_ne!(first_generation, second_generation);
        assert!(app.preview_request().interactive_scrub);
        let scrub_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: app.transport().playhead_us(),
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: true,
        };
        let scrub_frame = renderer
            .wait_for_request(&scrub_request, Duration::from_secs(2))
            .ok_or("interactive scrub preview frame")?;
        assert_eq!(
            scrub_frame.dimensions(),
            (16, 9),
            "Full scrubbing must downscale to Quarter resolution"
        );

        // A further rapid seek reschedules the single debounce and invalidates the old one.
        let stale_generation = second_generation;
        let _ = app.update(Message::Seek(2_500_000));
        let latest_generation = app.scrub_generation;
        assert_ne!(stale_generation, latest_generation);
        let _ = app.update(Message::ScrubDebounce(stale_generation));
        assert!(
            app.preview_request().interactive_scrub,
            "stale debounce must not end active scrubbing"
        );
        assert!(app.scrub_debounce.has_pending());
        let _ = app.update(Message::ScrubDebounce(latest_generation));
        assert!(!app.preview_request().interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());
        let final_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: app.transport().playhead_us(),
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: false,
        };
        let final_frame = renderer
            .wait_for_request(&final_request, Duration::from_secs(2))
            .ok_or("final full-quality preview frame")?;
        assert_eq!(final_frame.dimensions(), (64, 36));
        assert_ne!(scrub_frame.root_node_hash, final_frame.root_node_hash);
        Ok(())
    }

    #[tokio::test]
    async fn scrub_debounce_stream_coalesces_rapid_updates_into_one_message()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::futures::StreamExt;
        let state = Arc::new(super::ScrubDebounceState::new());
        let key = super::ScrubDebounceSubscriptionKey(Arc::clone(&state));
        let mut stream = super::scrub_debounce_event_stream(&key);
        state.schedule(1);
        state.schedule(2);
        let started = std::time::Instant::now();
        let generation = tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .map_err(|_| "scrub debounce stream timed out")?
            .ok_or("scrub debounce stream ended")?;
        assert_eq!(generation, 2, "only the latest generation may fire");
        assert!(
            started.elapsed() >= Duration::from_millis(40),
            "debounce must wait for the 60ms quiet period"
        );
        // No stale timer/message burst remains after the single debounce fires.
        assert!(
            tokio::time::timeout(Duration::from_millis(25), stream.next())
                .await
                .is_err()
        );
        Ok(())
    }

    fn subscription_contains_scrub_debounce(app: &App) -> bool {
        use iced::advanced::subscription::{Hasher, into_recipes};
        use std::hash::Hasher as _;

        let scrub_recipe = super::scrub_debounce_subscription(Arc::clone(&app.scrub_debounce));
        let scrub_recipe = into_recipes(scrub_recipe)
            .pop()
            .expect("scrub debounce subscription has a recipe");
        let mut scrub_hasher = Hasher::default();
        scrub_recipe.hash(&mut scrub_hasher);
        let scrub_id = scrub_hasher.finish();
        into_recipes(app.subscription()).into_iter().any(|recipe| {
            let mut hasher = Hasher::default();
            recipe.hash(&mut hasher);
            hasher.finish() == scrub_id
        })
    }

    #[tokio::test]
    async fn scrub_debounce_subscription_survives_until_fired_message_is_delivered()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::futures::StreamExt;
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
        track.clips.push(text_clip("title", 0, 5_000_000));
        project.push_track(track);
        let mut app = test_app_with_project(project)?;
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
            .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
        let _ = app.update(Message::PreviewInitialized);

        // Enter interactive scrub so a debounce deadline and subscription exist.
        let _ = app.update(Message::Seek(1_000_000));
        let _ = app.update(Message::Seek(1_100_000));
        assert!(app.interactive_scrub);
        assert!(app.scrub_debounce.has_pending());
        assert!(subscription_contains_scrub_debounce(&app));

        // Simulate the subscription timer firing while its Message::ScrubDebounce is not yet
        // delivered to App::update: the stream clears the deadline before yielding.
        let key = super::ScrubDebounceSubscriptionKey(Arc::clone(&app.scrub_debounce));
        let mut stream = super::scrub_debounce_event_stream(&key);
        let fired_generation = tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .map_err(|_| "scrub debounce timer did not fire")?
            .ok_or("scrub debounce stream ended before firing")?;
        assert_eq!(fired_generation, app.scrub_generation);
        assert!(
            !app.scrub_debounce.has_pending(),
            "fired timer clears the deadline before delivery"
        );
        assert!(app.interactive_scrub);

        // An unrelated update before Message::ScrubDebounce arrives must not drop the
        // subscription or schedule another message.
        let _ = app.update(Message::DismissActionError);
        assert!(app.interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());
        assert!(
            subscription_contains_scrub_debounce(&app),
            "subscription must stay bound to interactive_scrub until delivery"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(25), stream.next())
                .await
                .is_err(),
            "fired debounce must not emit a duplicate message"
        );

        // Delivering the fired message ends scrub, drops the subscription and renders once.
        let _ = app.update(Message::ScrubDebounce(fired_generation));
        assert!(!app.interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());
        assert!(!subscription_contains_scrub_debounce(&app));
        let final_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: app.transport().playhead_us(),
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: false,
        };
        assert!(
            renderer
                .wait_for_request(&final_request, Duration::from_secs(2))
                .is_some(),
            "final full-scale preview request was not submitted"
        );

        // Stale or repeated debounce messages and reset_scrub are no-ops after idle.
        let generation = app.scrub_generation;
        let _ = app.update(Message::ScrubDebounce(generation));
        assert!(!app.interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());

        // A cancelled scrub drops the subscription and ignores its stale generation.
        let _ = app.update(Message::Seek(2_000_000));
        let _ = app.update(Message::Seek(2_100_000));
        assert!(app.interactive_scrub);
        assert!(subscription_contains_scrub_debounce(&app));
        let stale_generation = app.scrub_generation;
        app.reset_scrub();
        assert!(!app.interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());
        assert!(!subscription_contains_scrub_debounce(&app));
        let _ = app.update(Message::ScrubDebounce(stale_generation));
        assert!(!app.interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());
        Ok(())
    }

    #[test]
    fn transitions_cancel_scrub_and_pending_debounce_including_immediate_play()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
        track.clips.push(text_clip("title", 0, 5_000_000));
        project.push_track(track);
        let mut app = test_app_with_project(project)?;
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
            .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
        let _ = app.update(Message::PreviewInitialized);

        let enter_scrub = |app: &mut App| {
            app.scrub_last_seek_at = None;
            let _ = app.update(Message::Seek(1_000_000));
            let _ = app.update(Message::Seek(1_100_000));
            assert!(app.preview_request().interactive_scrub);
            assert!(app.scrub_debounce.has_pending());
        };

        // Immediate Play cancels scrub and the pending debounce, rendering exact playback.
        enter_scrub(&mut app);
        let _ = app.update(Message::TogglePlayback);
        assert!(app.transport().is_playing());
        assert!(!app.preview_request().interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());
        let _ = app.update(Message::TogglePlayback);

        // StepFrame cancels scrub.
        enter_scrub(&mut app);
        let _ = app.update(Message::StepFrame(1));
        assert!(!app.preview_request().interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());
        let stale_generation = app.scrub_generation;

        // Scale change cancels scrub and uses the new exact scale.
        enter_scrub(&mut app);
        let _ = app.update(Message::SetPreviewScale(PreviewScale::Half));
        assert!(!app.preview_request().interactive_scrub);
        assert_eq!(app.preview_scale(), PreviewScale::Half);
        assert!(!app.scrub_debounce.has_pending());

        // Undo/Redo and MoveClip/engine changes cancel scrub.
        let _ = app.apply_transaction(Transaction::new(
            "add track",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("t2"), TrackKind::Video, "Video"),
            }],
        ))?;
        enter_scrub(&mut app);
        let _ = app.update(Message::Undo);
        assert!(!app.preview_request().interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());
        enter_scrub(&mut app);
        let _ = app.update(Message::Redo);
        assert!(!app.preview_request().interactive_scrub);
        assert!(!app.scrub_debounce.has_pending());

        // Stale debounce from a cancelled scrub is ignored.
        enter_scrub(&mut app);
        let generation = app.scrub_generation;
        let _ = app.update(Message::TogglePlayback);
        let _ = app.update(Message::TogglePlayback);
        let _ = app.update(Message::ScrubDebounce(generation));
        assert!(!app.preview_request().interactive_scrub);
        let _ = stale_generation;
        Ok(())
    }

    #[test]
    fn drag_preview_override_survives_scrub_and_final_debounce()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        push_text_track(&mut project, "t1", &[("a", 1_000_000, 2_000_000)]);
        push_text_track(&mut project, "t2", &[]);
        let mut app = test_app_with_project(project)?;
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
            .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
        let _ = app.update(Message::PreviewInitialized);
        app.timeline_tool = TimelineTool::Move;
        app.scrub_last_seek_at = None;
        let _ = app.update(Message::Seek(1_500_000));
        let _ = app.update(Message::Seek(1_600_000));
        assert!(app.preview_request().interactive_scrub);
        let placement = PreviewOverride {
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: 2_200_000,
        };
        let _ = app.update(Message::ClipMovePreview(
            app.snapshot.identity(),
            Some(placement.clone()),
        ));
        let scrub_request = app.preview_request();
        assert_eq!(scrub_request.preview_override, Some(placement.clone()));
        assert!(scrub_request.interactive_scrub);
        let generation = app.scrub_generation;
        let _ = app.update(Message::ScrubDebounce(generation));
        let final_request = app.preview_request();
        assert!(!final_request.interactive_scrub);
        assert_eq!(final_request.preview_override, Some(placement));
        Ok(())
    }

    #[test]
    fn device_lost_message_invokes_composition_handler_once_and_acknowledges_monitor()
    -> Result<(), Box<dyn std::error::Error>> {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_handler = Arc::clone(&calls);
        let handler: crate::gpu_runtime::DeviceLostHandler = Arc::new(move |info| {
            if let Ok(mut calls) = calls_handler.lock() {
                calls.push(info.clone());
            }
        });
        let monitor = Arc::new(crate::gpu_runtime::DeviceLostMonitor::new());
        let mut app = App::try_from_editor_options_with_runtime(
            EditorOptions {
                project: Project::new(CanvasSettings::default()),
                project_dir: None,
                playback: None,
                playback_error: Some("test audio disabled".to_owned()),
            },
            Settings::default(),
            ThemeRegistry::builtin(),
            None,
            None,
            Arc::new(crate::gpu_runtime::GpuContextSlot::new()),
            Arc::clone(&monitor),
            Some(handler),
        )?;
        let info = crate::gpu_runtime::DeviceLostInfo {
            reason: "Lost".to_owned(),
            message: "simulated UI GPU loss".to_owned(),
        };
        monitor.report(info.reason.clone(), info.message.clone());
        let pending = monitor.pending().ok_or("monitor stored device lost")?;
        assert_eq!(pending, info);
        let _task = app.update(Message::DeviceLost(pending.clone()));
        assert!(
            monitor.pending().is_none(),
            "UI must acknowledge the report"
        );
        // Duplicate messages/callbacks for the same loss never invoke the handler twice.
        let _task = app.update(Message::DeviceLost(pending));
        let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
        assert_eq!(calls.as_slice(), &[info]);
        assert!(
            app.preview_error()
                .is_some_and(|error| error.contains("simulated UI GPU loss"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn device_lost_subscription_yields_once_until_acknowledged_and_keeps_late_subscriber()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::futures::StreamExt;
        let monitor = Arc::new(crate::gpu_runtime::DeviceLostMonitor::new());
        let key = super::DeviceLostSubscriptionKey(Arc::clone(&monitor));
        let mut stream = super::device_lost_event_stream(&key);
        assert!(iced::futures::poll!(stream.next()).is_pending());
        monitor.report("Lost".to_owned(), "wake".to_owned());
        let info = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .map_err(|_| "device lost stream timed out")?
            .ok_or("device lost stream ended")?;
        assert_eq!(info.message, "wake");
        // The subscription does not spam the same report while the UI handles it.
        assert!(iced::futures::poll!(stream.next()).is_pending());
        assert_eq!(monitor.pending(), Some(info.clone()));
        // A late subscriber still sees the unhandled report and yields it once.
        let late_key = super::DeviceLostSubscriptionKey(Arc::clone(&monitor));
        let mut late = super::device_lost_event_stream(&late_key);
        let late_info = tokio::time::timeout(Duration::from_secs(2), late.next())
            .await
            .map_err(|_| "late device lost stream timed out")?
            .ok_or("late device lost stream ended")?;
        assert_eq!(late_info, info);
        assert!(iced::futures::poll!(late.next()).is_pending());
        monitor.acknowledge(&info);
        assert!(monitor.pending().is_none());
        assert!(iced::futures::poll!(stream.next()).is_pending());
        Ok(())
    }

    #[tokio::test]
    async fn early_run_exit_still_processes_unhandled_device_lost_once()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::futures::StreamExt;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_handler = Arc::clone(&calls);
        let handler: crate::gpu_runtime::DeviceLostHandler = Arc::new(move |info| {
            if let Ok(mut calls) = calls_handler.lock() {
                calls.push(info.clone());
            }
        });
        let monitor = Arc::new(crate::gpu_runtime::DeviceLostMonitor::new());
        let slot = Arc::new(crate::gpu_runtime::GpuContextSlot::new());
        let key = super::DeviceLostSubscriptionKey(Arc::clone(&monitor));
        let mut stream = super::device_lost_event_stream(&key);
        monitor.report("Lost".to_owned(), "lost before UI message".to_owned());
        // Simulate the subscription reading the event while application.run() exits with an
        // error before Message::DeviceLost is delivered/handled.
        let read = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .map_err(|_| "device lost stream timed out")?
            .ok_or("device lost stream ended")?;
        assert_eq!(read.message, "lost before UI message");
        super::finish_application_run(&slot, &monitor, Some(&handler));
        super::finish_application_run(&slot, &monitor, Some(&handler));
        let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].message, "lost before UI message");
        assert!(monitor.pending().is_none());
        Ok(())
    }

    #[test]
    fn boot_fallback_keeps_runtime_objects_handler_and_empty_recovery_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let slot = Arc::new(crate::gpu_runtime::GpuContextSlot::new());
        let monitor = Arc::new(crate::gpu_runtime::DeviceLostMonitor::new());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_handler = Arc::clone(&calls);
        let handler: crate::gpu_runtime::DeviceLostHandler = Arc::new(move |info| {
            if let Ok(mut calls) = calls_handler.lock() {
                calls.push(info.clone());
            }
        });
        let recovery_slot =
            Arc::new(kerframe_core::ArcSwapOption::<kerframe_core::ProjectSnapshot>::empty());
        let invalid_project = Project::new(CanvasSettings {
            width: 0,
            height: 0,
            ..CanvasSettings::default()
        });
        let mut app = super::boot_editor_or_fallback(
            EditorOptions {
                project: invalid_project,
                project_dir: None,
                playback: None,
                playback_error: Some("test audio disabled".to_owned()),
            },
            None,
            Some(Arc::clone(&recovery_slot)),
            Settings::default(),
            ThemeRegistry::builtin(),
            Arc::clone(&slot),
            Arc::clone(&monitor),
            Some(handler),
        );
        assert!(
            Arc::ptr_eq(&app.gpu_slot, &slot),
            "fallback must keep the original GPU context slot"
        );
        assert!(
            Arc::ptr_eq(&app.device_lost_monitor, &monitor),
            "fallback must keep the original device-lost monitor"
        );
        let initial = recovery_slot
            .load_full()
            .ok_or("fallback stores an empty recovery project snapshot")?;
        assert_eq!(initial.revision(), 0);
        assert!(initial.project().timeline.tracks.is_empty());
        assert_eq!(initial.project().canvas, CanvasSettings::default());

        monitor.report("Lost".to_owned(), "fallback loss".to_owned());
        let info = monitor.pending().ok_or("monitor retains report")?;
        let _ = app.update(Message::DeviceLost(info));
        let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
        assert_eq!(calls.len(), 1, "fallback retains the composition handler");
        assert_eq!(calls[0].message, "fallback loss");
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

    fn text_clip(id: &str, start_us: TimeUs, duration_us: TimeUs) -> Arc<Clip> {
        Arc::new(Clip::new_text(
            ClipId::from(id),
            TextClipData::plain(id),
            start_us,
            duration_us,
        ))
    }

    fn push_text_track(project: &mut Project, track_id: &str, clips: &[(&str, TimeUs, TimeUs)]) {
        let mut track = Track::new(TrackId::from(track_id), TrackKind::OverlayText, track_id);
        for (clip_id, start_us, duration_us) in clips {
            track
                .clips
                .push(text_clip(clip_id, *start_us, *duration_us));
        }
        project.push_track(track);
    }

    fn project_with_clips(fps: Rational, clips: &[(&str, TimeUs, TimeUs)]) -> Project {
        let mut project = Project::new(CanvasSettings {
            fps,
            ..CanvasSettings::default()
        });
        push_text_track(&mut project, "t1", clips);
        project
    }

    fn timeline_program<'a>(app: &App, cache: &'a canvas::Cache) -> TimelineProgram<'a> {
        let viewport = app.timeline_view().viewport(1.0);
        let transport_playhead = Arc::clone(&app.transport);
        let transport_playing = Arc::clone(&app.transport);
        TimelineProgram::new(
            Arc::clone(&app.snapshot),
            app.tokens.clone(),
            viewport,
            Arc::new(move || transport_playhead.playhead_us()),
            Arc::new(move || transport_playing.is_playing()),
            cache,
        )
        .with_tool(app.timeline_tool())
        .with_locked_tracks(&app.locked_tracks)
    }

    fn timeline_mouse_update(
        program: &TimelineProgram<'_>,
        state: &mut TimelineState,
        event: &canvas::Event,
        bounds: Rectangle,
        point: Point,
    ) -> Option<(Option<Message>, iced::event::Status)> {
        let action = <TimelineProgram<'_> as canvas::Program<Message>>::update(
            program,
            state,
            event,
            bounds,
            mouse::Cursor::Available(point),
        )?;
        let (message, _, status) = action.into_inner();
        Some((message, status))
    }

    fn timeline_press(
        program: &TimelineProgram<'_>,
        state: &mut TimelineState,
        bounds: Rectangle,
        point: Point,
    ) -> Option<(Option<Message>, iced::event::Status)> {
        timeline_mouse_update(
            program,
            state,
            &canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            point,
        )
    }

    fn timeline_wheel(
        program: &TimelineProgram<'_>,
        state: &mut TimelineState,
        bounds: Rectangle,
        delta: mouse::ScrollDelta,
        point: Point,
    ) -> Option<(Option<Message>, iced::event::Status)> {
        timeline_mouse_update(
            program,
            state,
            &canvas::Event::Mouse(mouse::Event::WheelScrolled { delta }),
            bounds,
            point,
        )
    }

    #[test]
    fn timeline_view_session_survives_navigation_edits_and_resets_on_project_load()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 12_000_000)]);
        let mut app = test_app_with_project(project)?;
        assert_eq!(app.timeline_view(), TimelineView::fit(12_000_000));
        assert_eq!(
            app.timeline_view(),
            TimelineView {
                start_us: 0,
                span_us: 12_000_000
            }
        );
        assert_eq!(app.timeline_tool(), TimelineTool::Scrub);
        assert!(!app.can_undo());
        assert!(!app.can_redo());

        assert!(app.set_timeline_view(TimelineView {
            start_us: 1_000_000,
            span_us: 3_000_000
        }));
        let manual = app.timeline_view();
        let wide = app.timeline_viewport(1_920.0);
        let narrow = app.timeline_viewport(480.0);
        assert_eq!(
            (wide.start_us, wide.end_us),
            (manual.start_us, manual.end_us())
        );
        assert_eq!(
            (narrow.start_us, narrow.end_us),
            (manual.start_us, manual.end_us())
        );
        assert_eq!(narrow.width, 480.0);

        let _ = app.update(Message::Seek(2_000_000));
        assert_eq!(app.transport().playhead_us(), 2_000_000);
        assert_eq!(app.timeline_view(), manual);
        let _ = app.update(Message::StepFrame(3));
        assert_eq!(app.timeline_view(), manual);
        let _ = app.update(Message::PreviewInitialized);
        assert_eq!(app.timeline_view(), manual);
        let _ = app.update(Message::TogglePlayback);
        assert_eq!(app.timeline_view(), manual);
        let _ = app.update(Message::TogglePlayback);
        assert_eq!(app.timeline_view(), manual);
        let playhead = app.transport().playhead_us();

        app.apply_transaction(Transaction::new(
            "add overlay",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2"),
            }],
        ))?;
        assert_eq!(app.timeline_view(), manual);
        assert_eq!(app.transport().playhead_us(), playhead);
        app.undo()?;
        assert_eq!(app.timeline_view(), manual);
        assert_eq!(app.transport().playhead_us(), playhead);
        app.redo()?;
        assert_eq!(app.timeline_view(), manual);

        let _ = app.update(Message::TimelineZoomIn);
        assert!(app.timeline_view().span_us < manual.span_us);
        let _ = app.update(Message::TimelineFit);
        assert_eq!(app.timeline_view(), TimelineView::fit(12_000_000));

        assert!(app.set_timeline_view(TimelineView {
            start_us: 1_000_000,
            span_us: 2_000_000
        }));
        let replacement = project_with_clips(Rational::new(30, 1), &[("new", 0, 20_000_000)]);
        app.set_timeline_tool(TimelineTool::Razor);
        let loaded = app.load_project(replacement)?;
        assert_eq!(app.timeline_tool(), TimelineTool::Scrub);
        assert_eq!(app.timeline_view(), TimelineView::fit(20_000_000));
        assert_eq!(app.transport().playhead_us(), 0);
        assert!(!app.can_undo());
        assert!(!app.can_redo());
        assert_eq!(
            loaded.project().timeline.tracks[0].clips[0].id,
            ClipId::from("new")
        );

        assert!(app.set_timeline_view(TimelineView {
            start_us: 2_000_000,
            span_us: 5_000_000
        }));
        let before_view = app.timeline_view();
        let before_revision = app.snapshot().revision();
        let mut invalid = Project::new(CanvasSettings {
            width: 1,
            ..CanvasSettings::default()
        });
        invalid.metadata.name = "broken".to_owned();
        assert!(app.load_project(invalid).is_err());
        assert_eq!(app.timeline_view(), before_view);
        assert_eq!(app.snapshot().revision(), before_revision);
        assert_eq!(
            app.snapshot().project().timeline.tracks[0].clips[0].id,
            ClipId::from("new")
        );
        assert!(
            app.action_error()
                .is_some_and(|error| error.contains("Open rejected"))
        );
        app.load_project(project_with_clips(
            Rational::new(30, 1),
            &[("final", 0, 5_000_000)],
        ))?;
        assert_eq!(app.timeline_view(), TimelineView::fit(10_000_000));
        assert!(app.action_error().is_none());
        Ok(())
    }

    #[test]
    fn dismissing_rejected_cut_only_clears_the_banner() -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 5_000_000)]);
        let mut app = test_app_with_project(project)?;
        let _ = app.update(Message::Seek(1_000_000));
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
        let _ = app.update(Message::SplitClip {
            clip_id: ClipId::from("clip"),
            at_us: 0,
        });
        assert!(app.action_error().is_some());
        let revision = app.snapshot().revision();
        let _ = app.update(Message::DismissActionError);
        assert!(app.action_error().is_none());
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.transport().playhead_us(), 1_000_000);
        assert_eq!(app.timeline_tool(), TimelineTool::Razor);
        assert!(!app.can_undo());
        assert!(!app.can_redo());
        Ok(())
    }

    #[test]
    fn razor_split_uses_project_frame_grid_once_and_undo_redo_controls()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(
            Rational::new(30_000, 1_001),
            &[("clip-a", 0, 2_000_000), ("clip-b", 2_000_000, 2_000_000)],
        );
        let mut app = test_app_with_project(project)?;
        let bounds = Rectangle {
            x: 40.0,
            y: 20.0,
            width: 1_000.0,
            height: 300.0,
        };
        let cache = canvas::Cache::new();
        let mut state = TimelineState::default();
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
        assert_eq!(app.timeline_tool(), TimelineTool::Razor);

        let viewport = app.timeline_view().viewport(bounds.width);
        let point_a = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 50.0);
        let program = timeline_program(&app, &cache);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<Message>>::mouse_interaction(
                &program,
                &state,
                bounds,
                mouse::Cursor::Available(point_a),
            ),
            mouse::Interaction::Crosshair
        );
        let (message, status) =
            timeline_press(&program, &mut state, bounds, point_a).ok_or("razor press")?;
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(
            message,
            Some(Message::SplitClip {
                clip_id: ClipId::from("clip-a"),
                at_us: 1_001_000
            })
        );
        if let Some(message) = message {
            let _ = app.update(message);
        }
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.engine.undo_label(), Some("Razor split"));
        assert!(app.can_undo());
        assert!(!app.can_redo());
        let snapshot = app.snapshot();
        let clips = &snapshot.project().timeline.tracks[0].clips;
        assert_eq!(clips.len(), 3);
        assert_eq!(clips[0].duration, 1_001_000);
        assert_eq!(clips[1].timeline_start, 1_001_000);
        assert_eq!(clips[1].timeline_end(), 2_000_000);
        assert_eq!(clips[2].id, ClipId::from("clip-b"));

        let release = canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        assert!(
            timeline_mouse_update(&program, &mut state, &release, bounds, point_a).is_none(),
            "release must not make a second cut"
        );
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);

        let program = timeline_program(&app, &cache);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, point_a).ok_or("same-point press")?;
        assert_eq!(message, None, "rounded boundary equals clip edge");
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);

        let point_b = Point::new(bounds.x + viewport.time_to_x(3_000_000), bounds.y + 50.0);
        let program = timeline_program(&app, &cache);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, point_b).ok_or("second split press")?;
        assert_eq!(
            message,
            Some(Message::SplitClip {
                clip_id: ClipId::from("clip-b"),
                at_us: 3_003_000
            })
        );
        if let Some(message) = message {
            let _ = app.update(message);
        }
        assert_eq!(app.snapshot().revision(), 2);
        assert_eq!(app.engine.undo_depth(), 2);
        assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 4);

        assert!(app.set_timeline_view(TimelineView {
            start_us: 500_000,
            span_us: 4_000_000
        }));
        let _ = app.update(Message::Seek(750_000));
        let manual = app.timeline_view();
        let playhead = app.transport().playhead_us();
        let _ = app.update(Message::Undo);
        assert_eq!(app.snapshot().revision(), 3);
        assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 3);
        assert!(app.can_undo());
        assert!(app.can_redo());
        assert_eq!(app.timeline_view(), manual);
        assert_eq!(app.transport().playhead_us(), playhead);
        let _ = app.update(Message::Undo);
        assert_eq!(app.snapshot().revision(), 4);
        assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 2);
        assert!(!app.can_undo());
        assert!(app.can_redo());
        let _ = app.update(Message::Undo);
        assert_eq!(app.snapshot().revision(), 4);
        assert!(
            app.action_error()
                .is_some_and(|error| error.contains("Undo failed"))
        );
        let _ = app.update(Message::Redo);
        assert_eq!(app.snapshot().revision(), 5);
        assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 3);
        assert!(app.can_undo());
        assert!(app.can_redo());
        assert!(app.action_error().is_none());
        assert_eq!(app.timeline_view(), manual);
        assert_eq!(app.transport().playhead_us(), playhead);
        let _ = app.update(Message::Redo);
        assert_eq!(app.snapshot().revision(), 6);
        assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 4);
        assert!(!app.can_redo());
        let _ = app.update(Message::Redo);
        assert_eq!(app.snapshot().revision(), 6);
        assert!(
            app.action_error()
                .is_some_and(|error| error.contains("Redo failed"))
        );
        let _ = app.update(Message::SplitClip {
            clip_id: ClipId::from("clip-a"),
            at_us: 0,
        });
        assert_eq!(app.snapshot().revision(), 6);
        assert!(
            app.action_error()
                .is_some_and(|error| error.contains("Edit rejected"))
        );
        let _ = app.update(Message::Undo);
        assert_eq!(app.snapshot().revision(), 7);
        assert!(app.action_error().is_none());
        Ok(())
    }

    #[test]
    fn razor_hit_testing_rejects_seams_empty_outside_locked_and_keeps_ruler_scrub()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_clips(
            Rational::new(30, 1),
            &[("left", 0, 2_000_000), ("right", 2_000_000, 2_000_000)],
        );
        push_text_track(&mut project, "t2", &[("other", 0, 4_000_000)]);
        let mut app = test_app_with_project(project)?;
        let bounds = Rectangle {
            x: 40.0,
            y: 30.0,
            width: 800.0,
            height: 300.0,
        };
        let cache = canvas::Cache::new();
        let mut state = TimelineState::default();
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
        let viewport = app.timeline_view().viewport(bounds.width);
        let track0_y = bounds.y + 50.0;
        let track1_y = bounds.y + 106.0;

        let seam_x = bounds.x + viewport.time_to_x(2_000_000);
        let program = timeline_program(&app, &cache);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, Point::new(seam_x, track0_y))
                .ok_or("seam press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let (message, _) = timeline_press(
            &program,
            &mut state,
            bounds,
            Point::new(bounds.x + viewport.time_to_x(6_000_000), track0_y),
        )
        .ok_or("empty press")?;
        assert_eq!(message, None);
        assert_eq!(
            timeline_press(
                &program,
                &mut state,
                bounds,
                Point::new(bounds.x - 5.0, track0_y),
            ),
            None,
            "press outside bounds is ignored"
        );
        assert_eq!(app.snapshot().revision(), 0);
        assert_eq!(app.engine.undo_depth(), 0);

        app.set_track_locked(TrackId::from("t1"), true);
        let _ = app.update(Message::SplitClip {
            clip_id: ClipId::from("left"),
            at_us: 1_000_000,
        });
        assert!(!app.can_undo());
        let program = timeline_program(&app, &cache);
        let left_point = Point::new(bounds.x + viewport.time_to_x(1_000_000), track0_y);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, left_point).ok_or("locked press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<Message>>::mouse_interaction(
                &program,
                &state,
                bounds,
                mouse::Cursor::Available(left_point),
            ),
            mouse::Interaction::NotAllowed
        );
        assert_eq!(app.snapshot().revision(), 0);

        app.set_track_locked(TrackId::from("t1"), false);
        app.set_track_locked(TrackId::from("t2"), true);
        let program = timeline_program(&app, &cache);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, Point::new(seam_x, track1_y))
                .ok_or("locked second track press")?;
        assert_eq!(message, None);
        app.set_track_locked(TrackId::from("t2"), false);
        let program = timeline_program(&app, &cache);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, left_point).ok_or("split press")?;
        assert_eq!(
            message,
            Some(Message::SplitClip {
                clip_id: ClipId::from("left"),
                at_us: 1_000_000
            })
        );
        if let Some(message) = message {
            let _ = app.update(message);
        }
        assert_eq!(app.snapshot().revision(), 1);

        let ruler_y = bounds.y + 10.0;
        let program = timeline_program(&app, &cache);
        let ruler_point = Point::new(bounds.x + viewport.time_to_x(1_500_000), ruler_y);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, ruler_point).ok_or("ruler press")?;
        assert_eq!(message, Some(Message::Seek(1_500_000)));
        assert_eq!(status, iced::event::Status::Captured);
        if let Some(message) = message {
            let _ = app.update(message);
        }
        assert_eq!(app.transport().playhead_us(), 1_500_000);
        assert_eq!(app.snapshot().revision(), 1);
        let release = canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &release,
            bounds,
            Point::new(bounds.x + viewport.time_to_x(3_000_000), ruler_y),
        )
        .ok_or("ruler release")?;
        assert_eq!(message, Some(Message::Seek(3_000_000)));

        let _ = app.update(Message::SetTimelineTool(TimelineTool::Scrub));
        assert_eq!(app.timeline_tool(), TimelineTool::Scrub);
        let mut state = TimelineState::default();
        let program = timeline_program(&app, &cache);
        let point = Point::new(bounds.x + viewport.time_to_x(500_000), track0_y);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<Message>>::mouse_interaction(
                &program,
                &state,
                bounds,
                mouse::Cursor::Available(point),
            ),
            mouse::Interaction::Grab
        );
        let (message, _) =
            timeline_press(&program, &mut state, bounds, point).ok_or("scrub press")?;
        assert_eq!(message, Some(Message::Seek(500_000)));
        if let Some(message) = message {
            let _ = app.update(message);
        }
        assert_eq!(app.transport().playhead_us(), 500_000);
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<Message>>::mouse_interaction(
                &program,
                &state,
                bounds,
                mouse::Cursor::Available(point),
            ),
            mouse::Interaction::Grabbing
        );
        Ok(())
    }

    #[test]
    fn zoom_scroll_wheel_and_fit_do_not_rerender_preview_or_change_playhead()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 5_000_000)]);
        let mut app = test_app_with_project(project)?;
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
            .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
        let _ = app.update(Message::PreviewInitialized);
        assert!(app.preview.is_some());
        let _ = app.update(Message::Seek(1_000_000));
        let expected = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot),
            playhead_us: 1_000_000,
            preview_scale: app.preview_scale(),
            viewport_width: app.snapshot().project().canvas.width,
            viewport_height: app.snapshot().project().canvas.height,
            preview_override: None,
            interactive_scrub: false,
        };
        let frame = renderer
            .wait_for_request(&expected, Duration::from_secs(2))
            .ok_or("initial preview render")?;
        assert_eq!(frame.pts_us, 1_000_000);
        let rendered = renderer.rendered_count();
        let view_key = renderer.current_view_key();
        let revision = app.snapshot().revision();
        let playhead = app.transport().playhead_us();

        assert!(app.zoom_timeline(2.0));
        assert_ne!(app.timeline_view(), TimelineView::fit(10_000_000));
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.transport().playhead_us(), playhead);
        assert!(app.action_error().is_none());

        let bounds = Rectangle {
            x: 40.0,
            y: 20.0,
            width: 1_000.0,
            height: 300.0,
        };
        let cache = canvas::Cache::new();
        let mut state = TimelineState::default();
        assert!(app.set_timeline_view(TimelineView {
            start_us: 1_000_000,
            span_us: 4_000_000
        }));
        let manual = app.timeline_view();
        let program = timeline_program(&app, &cache);
        let center = Point::new(bounds.x + 500.0, bounds.y + 50.0);
        let (message, status) = timeline_wheel(
            &program,
            &mut state,
            bounds,
            mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
            center,
        )
        .ok_or("vertical wheel")?;
        assert_eq!(status, iced::event::Status::Captured);
        let zoom = message.ok_or("missing wheel zoom")?;
        let _ = app.update(zoom.clone());
        assert_eq!(app.timeline_view().span_us, 3_200_000);
        assert_eq!(app.timeline_view().start_us, 1_400_000);
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.transport().playhead_us(), playhead);

        assert!(app.set_timeline_view(manual));
        let program = timeline_program(&app, &cache);
        let (message, _) = timeline_wheel(
            &program,
            &mut state,
            bounds,
            mouse::ScrollDelta::Pixels { x: -100.0, y: 3.0 },
            center,
        )
        .ok_or("horizontal wheel")?;
        let _ = app.update(message.ok_or("missing horizontal wheel pan")?);
        assert_eq!(
            app.timeline_view(),
            TimelineView {
                start_us: 1_400_000,
                span_us: 4_000_000
            }
        );

        let _ = app.update(Message::TimelineZoomIn);
        assert!(app.timeline_view().span_us < 4_000_000);
        let _ = app.update(Message::TimelineZoomOut);
        let _ = app.update(Message::TimelineFit);
        assert_eq!(app.timeline_view(), TimelineView::fit(10_000_000));
        let _ = app.update(zoom.clone());
        let _ = app.update(zoom);
        assert_eq!(app.timeline_view().span_us, 6_400_000);
        app.set_timeline_view(TimelineView {
            start_us: i64::MAX,
            span_us: 10,
        });
        let normalized = app.timeline_view();
        assert_eq!(normalized.span_us, MIN_VIEW_SPAN_US);
        assert!(normalized.end_us() <= timeline_bound_us(app.snapshot().project()));
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.transport().playhead_us(), playhead);
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(renderer.rendered_count(), rendered);
        assert_eq!(renderer.current_view_key(), view_key);
        Ok(())
    }

    fn move_test_project() -> Project {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        push_text_track(&mut project, "t1", &[("a", 1_000_000, 2_000_000)]);
        push_text_track(&mut project, "t2", &[]);
        project
    }

    fn move_drag_event(point: Point) -> canvas::Event {
        canvas::Event::Mouse(mouse::Event::CursorMoved { position: point })
    }

    fn timeline_redraw(
        program: &TimelineProgram<'_>,
        state: &mut TimelineState,
        bounds: Rectangle,
        point: Point,
    ) -> Option<(Option<Message>, iced::event::Status)> {
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        timeline_mouse_update(program, state, &redraw, bounds, point)
    }

    fn timeline_move_drag(
        program: &TimelineProgram<'_>,
        state: &mut TimelineState,
        bounds: Rectangle,
        point: Point,
    ) -> Option<(Option<Message>, iced::event::Status)> {
        let pointer =
            timeline_mouse_update(program, state, &move_drag_event(point), bounds, point)?;
        assert_eq!(
            pointer.0, None,
            "CursorMoved must not publish per-move messages"
        );
        assert_eq!(pointer.1, iced::event::Status::Captured);
        timeline_redraw(program, state, bounds, point).or(Some(pointer))
    }

    #[test]
    fn move_messages_queued_before_switching_tools_are_ignored()
    -> Result<(), Box<dyn std::error::Error>> {
        for tool in [TimelineTool::Scrub, TimelineTool::Razor] {
            let mut app = test_app_with_project(move_test_project())?;
            app.set_timeline_tool(TimelineTool::Move);
            let snapshot_id = app.snapshot.identity();
            let placement = PreviewOverride {
                clip_id: ClipId::from("a"),
                source_start: 1_000_000,
                target_track_id: TrackId::from("t2"),
                timeline_start: 3_000_000,
            };
            let _ = app.update(Message::SetTimelineTool(tool));
            let _ = app.update(Message::ClipMovePreview(
                snapshot_id,
                Some(placement.clone()),
            ));
            assert!(app.preview_override().is_none());
            let _ = app.update(Message::MoveClip {
                snapshot_id,
                clip_id: placement.clip_id,
                target_track_id: placement.target_track_id,
                timeline_start: placement.timeline_start,
            });
            assert_eq!(app.snapshot.identity(), snapshot_id);
            assert!(!app.can_undo());
        }
        Ok(())
    }

    #[test]
    fn move_preview_skips_audio_and_offscreen_moves_and_restores_base_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo};
        let mut project = move_test_project();
        let asset_id = AssetId::from("sound");
        project.assets.insert(
            asset_id.clone(),
            Arc::new(Asset::new(
                asset_id.clone(),
                AssetKind::Audio,
                "sound.wav",
                "",
                AssetMetadata {
                    duration_us: 7_000_000,
                    audio_streams: vec![AudioStreamInfo {
                        stream_index: 0,
                        codec: "pcm".into(),
                        sample_rate: 48_000,
                        channels: 2,
                        language: None,
                    }],
                    ..AssetMetadata::default()
                },
            )),
        );
        let mut audio = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        audio.push_clip(Clip::new_media(
            ClipId::from("sound-clip"),
            asset_id,
            0,
            0,
            7_000_000,
        ));
        project.push_track(audio);
        let mut app = test_app_with_project(project)?;
        let renderer = Arc::new(kerframe_render::PreviewRenderer::spawn(|_| {
            Ok(kerframe_render::RgbaFrame {
                width: 1,
                height: 1,
                data: vec![0; 4],
            })
        })?);
        app.preview = Some(test_preview_backend(&renderer));
        app.set_timeline_tool(TimelineTool::Move);
        let _ = app.update(Message::Seek(50_000));
        let base = renderer
            .wait_rendered(1, Duration::from_secs(2))
            .ok_or("base")?;
        assert_eq!(base.pts_us, 33_333);
        let base_key = renderer.current_view_key();
        let id = app.snapshot.identity();
        let movement = |start| PreviewOverride {
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: start,
        };
        let audio = PreviewOverride {
            clip_id: ClipId::from("sound-clip"),
            source_start: 0,
            target_track_id: TrackId::from("audio"),
            timeline_start: 10_000,
        };
        assert!(!audio.affects_preview(app.snapshot.project(), None));
        assert!(movement(4_000_000).affects_preview(app.snapshot.project(), None));
        for placement in [audio, movement(4_000_000), movement(33_334)] {
            let _ = app.update(Message::ClipMovePreview(id, Some(placement)));
            assert_eq!(renderer.current_view_key(), base_key);
        }
        assert_eq!(renderer.rendered_count(), 1);
        let _ = app.update(Message::ClipMovePreview(id, Some(movement(33_333))));
        renderer
            .wait_rendered(2, Duration::from_secs(2))
            .ok_or("visible drop")?;
        assert_ne!(renderer.current_view_key(), base_key);
        let _ = app.update(Message::ClipMovePreview(id, Some(movement(4_000_000))));
        let restored = renderer
            .wait_rendered(3, Duration::from_secs(2))
            .ok_or("restore")?;
        assert_eq!(restored.root_node_hash, base.root_node_hash);
        app.scrub_last_seek_at = None;
        let _ = app.update(Message::Seek(1_000_000));
        assert_ne!(renderer.current_view_key(), base_key);
        app.scrub_last_seek_at = None;
        let _ = app.update(Message::Seek(3_000_000));
        assert_eq!(renderer.current_view_key(), base_key);
        app.scrub_last_seek_at = None;
        let _ = app.update(Message::Seek(4_000_000));
        assert_ne!(renderer.current_view_key(), base_key);
        let _ = app.update(Message::ClipMovePreview(id, None));
        assert_eq!(renderer.current_view_key(), base_key);
        Ok(())
    }

    #[test]
    fn move_tool_drag_commits_single_transaction_and_preview_override_without_engine_churn()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(move_test_project())?;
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
            .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
        let _ = app.update(Message::Seek(1_500_000));
        let _ = app.update(Message::PreviewInitialized);
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
        assert_eq!(app.timeline_tool(), TimelineTool::Move);

        let bounds = Rectangle {
            x: 40.0,
            y: 30.0,
            width: 1_000.0,
            height: 300.0,
        };
        let cache = canvas::Cache::new();
        let mut state = TimelineState::default();
        let press_point = Point::new(bounds.x + 120.0, bounds.y + 50.0);
        let moved_point = Point::new(bounds.x + 310.0, bounds.y + 50.0);
        let program = timeline_program(&app, &cache);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, press_point).ok_or("move press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let (message, status) = timeline_mouse_update(
            &program,
            &mut state,
            &move_drag_event(moved_point),
            bounds,
            moved_point,
        )
        .ok_or("move drag")?;
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(
            message, None,
            "drag movement is coalesced until RedrawRequested"
        );
        let (message, status) =
            timeline_redraw(&program, &mut state, bounds, moved_point).ok_or("move redraw")?;
        assert_eq!(status, iced::event::Status::Ignored);
        let preview_override = PreviewOverride {
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t1"),
            timeline_start: 2_900_000,
        };
        assert_eq!(
            message,
            Some(Message::ClipMovePreview(
                app.snapshot.identity(),
                Some(preview_override.clone())
            ))
        );

        let snapshot_before = app.snapshot();
        let identity_before = snapshot_before.identity();
        let revision_before = snapshot_before.revision();
        let undo_before = app.engine.undo_depth();
        let playhead_before = app.transport().playhead_us();
        let _ = app.update(message.ok_or("preview message")?);
        assert_eq!(app.snapshot().identity(), identity_before);
        assert_eq!(app.snapshot().revision(), revision_before);
        assert_eq!(app.engine.undo_depth(), undo_before);
        assert_eq!(app.transport().playhead_us(), playhead_before);
        assert_eq!(app.preview_override(), Some(&preview_override));
        let expected_preview = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: app.transport().playhead_us(),
            preview_scale: app.preview_scale(),
            viewport_width: app.snapshot().project().canvas.width,
            viewport_height: app.snapshot().project().canvas.height,
            preview_override: Some(preview_override),
            interactive_scrub: false,
        };
        assert!(
            renderer
                .wait_for_request(&expected_preview, Duration::from_secs(2))
                .is_some(),
            "preview renderer must receive the transient override"
        );

        let program = timeline_program(&app, &cache);
        let (message, status) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            moved_point,
        )
        .ok_or("move release")?;
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(
            message,
            Some(Message::MoveClip {
                snapshot_id: app.snapshot.identity(),
                clip_id: ClipId::from("a"),
                target_track_id: TrackId::from("t1"),
                timeline_start: 2_900_000,
            })
        );
        let _ = app.update(message.ok_or("move commit message")?);
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.engine.undo_label(), Some("Move clip"));
        assert!(app.preview_override().is_none());
        assert!(app.action_error().is_none());
        let committed_snapshot = app.snapshot();
        let moved_clip = committed_snapshot
            .project()
            .find_clip(&ClipId::from("a"))
            .ok_or("moved clip")?
            .2;
        assert_eq!(moved_clip.timeline_start, 2_900_000);
        assert_eq!(revision_before, 0);

        let _ = app.update(Message::Undo);
        assert_eq!(app.snapshot().revision(), 2);
        assert_eq!(
            app.snapshot()
                .project()
                .find_clip(&ClipId::from("a"))
                .ok_or("undone clip")?
                .2
                .timeline_start,
            1_000_000
        );
        assert!(app.can_redo());
        let _ = app.update(Message::Redo);
        assert_eq!(app.snapshot().revision(), 3);
        assert_eq!(
            app.snapshot()
                .project()
                .find_clip(&ClipId::from("a"))
                .ok_or("redone clip")?
                .2
                .timeline_start,
            2_900_000
        );
        assert_eq!(app.engine.undo_depth(), 1);
        Ok(())
    }

    #[test]
    fn move_commit_guards_ignore_locked_noop_and_surface_invalid_transactions()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        push_text_track(
            &mut project,
            "t1",
            &[("a", 1_000_000, 2_000_000), ("b", 4_000_000, 1_000_000)],
        );
        push_text_track(&mut project, "t2", &[]);
        project.push_track(Track::new(TrackId::from("v1"), TrackKind::Video, "Video"));
        let mut app = test_app_with_project(project)?;
        app.set_timeline_tool(TimelineTool::Move);
        let preview = PreviewOverride {
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        };

        app.set_track_locked(TrackId::from("t2"), true);
        let _ = app.update(Message::ClipMovePreview(
            app.snapshot.identity(),
            Some(preview.clone()),
        ));
        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        });
        assert_eq!(app.snapshot().revision(), 0);
        assert_eq!(app.engine.undo_depth(), 0);
        assert!(app.preview_override().is_none());
        app.set_track_locked(TrackId::from("t2"), false);

        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 1_000_000,
        });
        assert_eq!(
            app.snapshot().revision(),
            0,
            "no-op move creates no transaction"
        );
        assert_eq!(app.engine.undo_depth(), 0);

        app.set_track_locked(TrackId::from("t1"), true);
        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        });
        assert_eq!(app.snapshot().revision(), 0);
        assert_eq!(app.engine.undo_depth(), 0);
        app.set_track_locked(TrackId::from("t1"), false);

        let _ = app.update(Message::ClipMovePreview(
            app.snapshot.identity(),
            Some(preview.clone()),
        ));
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Scrub));
        assert!(app.preview_override().is_none());
        assert_eq!(app.timeline_tool(), TimelineTool::Scrub);
        app.set_timeline_tool(TimelineTool::Move);

        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("v1"),
            timeline_start: 1_000_000,
        });
        assert_eq!(app.snapshot().revision(), 0);
        assert_eq!(app.engine.undo_depth(), 0);
        assert!(
            app.action_error()
                .is_some_and(|error| error.contains("Edit rejected"))
        );
        let _ = app.update(Message::DismissActionError);

        let _ = app.update(Message::ClipMovePreview(
            app.snapshot.identity(),
            Some(preview),
        ));
        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 3_000_000,
        });
        assert_eq!(app.snapshot().revision(), 0);
        assert_eq!(app.engine.undo_depth(), 0);
        assert!(app.preview_override().is_none());
        assert!(
            app.action_error()
                .is_some_and(|error| error.contains("Edit rejected"))
        );
        Ok(())
    }

    #[test]
    fn stale_move_drag_after_edit_and_project_load_never_commits()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(move_test_project())?;
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
        let bounds = Rectangle {
            x: 40.0,
            y: 30.0,
            width: 1_000.0,
            height: 300.0,
        };
        let cache = canvas::Cache::new();
        let mut state = TimelineState::default();
        let press_point = Point::new(bounds.x + 120.0, bounds.y + 50.0);
        let moved_point = Point::new(bounds.x + 310.0, bounds.y + 50.0);
        let mut program = timeline_program(&app, &cache);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, press_point).ok_or("stale press")?;
        assert_eq!(message, None);
        let (message, _) = timeline_move_drag(&program, &mut state, bounds, moved_point)
            .ok_or("stale drag move")?;
        let preview_message = message.ok_or("stale preview message")?;
        assert!(matches!(
            preview_message,
            Message::ClipMovePreview(_, Some(_))
        ));
        let original_id = app.snapshot.identity();
        let _ = app.update(preview_message.clone());
        assert!(app.preview_override().is_some());

        app.apply_transaction(Transaction::new(
            "add overlay track",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3"),
            }],
        ))?;
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);
        assert!(
            app.preview_override().is_none(),
            "project edits clear transient preview override"
        );

        program = timeline_program(&app, &cache);
        let (message, status) = timeline_move_drag(&program, &mut state, bounds, moved_point)
            .ok_or("stale cancel after edit")?;
        assert_eq!(status, iced::event::Status::Ignored);
        assert_eq!(message, Some(Message::ClipMovePreview(original_id, None)));
        let _ = app.update(preview_message);
        assert!(app.preview_override().is_none());
        let _ = app.update(Message::MoveClip {
            snapshot_id: original_id,
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 2_900_000,
        });
        assert!(!state.has_clip_drag());
        let _ = app.update(message.ok_or("stale preview cancel")?);
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(
            app.snapshot()
                .project()
                .find_clip(&ClipId::from("a"))
                .ok_or("clip after stale cancel")?
                .2
                .timeline_start,
            1_000_000
        );
        assert!(
            timeline_mouse_update(
                &program,
                &mut state,
                &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                bounds,
                moved_point,
            )
            .is_none(),
            "release after stale cancel must not commit"
        );

        let (message, _) =
            timeline_press(&program, &mut state, bounds, press_point).ok_or("load press")?;
        assert_eq!(message, None);
        let (message, _) = timeline_move_drag(&program, &mut state, bounds, moved_point)
            .ok_or("load drag move")?;
        let _ = app.update(message.ok_or("load preview message")?);
        assert!(app.preview_override().is_some());
        app.load_project(move_test_project())?;
        assert!(app.preview_override().is_none());
        assert_eq!(app.timeline_tool(), TimelineTool::Scrub);
        let loaded_revision = app.snapshot().revision();
        assert_eq!(app.engine.undo_depth(), 0);
        let loaded_program = timeline_program(&app, &cache);
        assert!(
            timeline_move_drag(&loaded_program, &mut state, bounds, moved_point).is_none(),
            "project load invalidates the old drag instead of committing it"
        );
        assert!(!state.has_clip_drag());
        assert_eq!(app.snapshot().revision(), loaded_revision);
        assert_eq!(app.engine.undo_depth(), 0);
        Ok(())
    }

    fn write_test_wav(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write as _;
        let sample_rate = 48_000u32;
        let frames = 24_000u32;
        let data_bytes = frames * 4;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for index in 0..frames {
            let phase = 2.0 * std::f32::consts::PI * 440.0 * index as f32 / sample_rate as f32;
            let sample = (phase.sin() * 0.5 * 32767.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let mut file = std::fs::File::create(path)?;
        file.write_all(&bytes)?;
        Ok(())
    }

    #[tokio::test]
    async fn paused_timeline_media_results_wake_app_and_render_gpu_frame_without_tick()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{TimelineMediaSubscriptionKey, timeline_media_event_stream};
        use iced::futures::StreamExt as _;
        use kerframe_core::{AssetId, AssetStatus};
        use kerframe_media::{asset_from_probe, probe_file};

        let dir = tempfile::tempdir()?;
        let wav = dir.path().join("tone.wav");
        write_test_wav(&wav)?;
        let probe = probe_file(&wav)?;
        let mut asset = asset_from_probe(AssetId::from("tone"), &wav, dir.path(), &probe);
        asset.status = AssetStatus::Online;
        let mut project = Project::new(CanvasSettings::default());
        project
            .assets
            .insert(asset.id.clone(), Arc::new(asset.clone()));
        let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        track.push_clip(Clip::new_media(
            ClipId::from("tone-clip"),
            asset.id.clone(),
            0,
            0,
            500_000,
        ));
        project.push_track(track);
        let mut app = App::try_from_editor_options(
            EditorOptions {
                project,
                project_dir: Some(dir.path().to_path_buf()),
                playback: None,
                playback_error: Some("test audio disabled".to_owned()),
            },
            Settings::default(),
            ThemeRegistry::builtin(),
        )?;
        app.timeline_media = Arc::new(
            crate::timeline_media::TimelineMediaService::with_cache_root(
                dir.path().join("cache"),
                app.project_generation,
            ),
        );
        assert!(!app.transport().is_playing());
        let key = TimelineMediaSubscriptionKey(Arc::clone(&app.timeline_media));
        let mut stream = timeline_media_event_stream(&key);
        let _ = app.update(Message::TimelineBounds {
            width: 800.0,
            height: 300.0,
        });
        assert!(app.timeline_media.pending_counts().0 > 0);
        let ready = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let Some(()) = stream.next().await else {
                    break false;
                };
                let _ = app.update(Message::TimelineMediaReady);
                let frame = app.timeline_media.build_gpu_frame(
                    &app.snapshot,
                    &app.tokens,
                    app.timeline_view.viewport(800.0),
                    800.0,
                    300.0,
                );
                if frame.peaks.as_ref().is_some_and(|peaks| peaks.count() > 0) {
                    break true;
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(
            ready,
            "paused app must process media readiness and draw waveforms"
        );
        assert!(!app.transport().is_playing());

        // Loading a project with the same AssetId/clip IDs must reset media session and stale
        // results; the new project is scheduled afresh.
        let replacement = {
            let mut project = Project::new(CanvasSettings::default());
            let mut missing = asset.clone();
            missing.status = AssetStatus::MissingMedia;
            project.assets.insert(missing.id.clone(), Arc::new(missing));
            let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
            track.push_clip(Clip::new_media(
                ClipId::from("tone-clip"),
                AssetId::from("tone"),
                0,
                0,
                500_000,
            ));
            project.push_track(track);
            project
        };
        app.load_project(replacement)?;
        assert_eq!(app.timeline_media.session(), app.project_generation);
        assert_eq!(app.timeline_media.pending_counts(), (0, 0));
        let frame = app.timeline_media.build_gpu_frame(
            &app.snapshot,
            &app.tokens,
            app.timeline_view.viewport(800.0),
            800.0,
            300.0,
        );
        assert!(frame.peaks.is_none());
        Ok(())
    }
}
