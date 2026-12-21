//! Native `iced` application shell wiring themes, fonts, timeline, player and meters.

mod actions;
mod attributes;
mod browser;
mod elided;
mod headers;
mod importing;
mod media_panel;
mod menu;
mod panels;
mod project_io;
mod still_frame;
mod top_menu;
pub use actions::Action;
use elided::ElidedText;
pub use top_menu::TopMenu;
use top_menu::{MenuItemId, SafeTriangle, SubmenuId};
type MenuTarget = (iced::Point, Option<ClipId>, Option<TrackId>, TimeUs);
use kerframe_core::{PropertyChange, Track, TrackKind};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iced::widget::{button, canvas, column, container, row, shader, space, text};
use iced::{Alignment, Element, Fill, Length, Subscription, Task, Theme};
use kerframe_audio::DevicePlayback;
use kerframe_core::{
    ApplyOutcome, ArcSwapOption, AssetId, CanvasSettings, ClipId, CoreError, EditCommand,
    EditSource, GpuAdapterPolicy, MediaBinId, Project, ProjectEngine, ProjectSnapshot, TimeUs,
    TrackId, Transaction,
};
use kerframe_render::{
    DEFAULT_VSYNC_INTERVAL, GpuContext, MasterClock, PreviewBackend, PreviewOverride,
    PreviewRenderer, PreviewRendererConfig, PreviewScale,
};

use crate::fonts;
use crate::gpu_runtime::{
    DeviceLostHandler, DeviceLostInfo, DeviceLostMonitor, GpuContextSlot, install_gpu_hooks,
};
use crate::macos;
use crate::persist::LatestFileWriter;
use crate::player::{MetersProgram, PlayerFrameState, PlayerProgram};
use crate::preview_control::{ActiveInteractiveEdit, PreviewController};
use crate::settings::Settings;
use crate::style;
use crate::style::{button_ghost, button_primary, panel_container};
use crate::theme::{
    DEFAULT_THEME_ID, ThemeOverrides, ThemeRegistry, ThemeTokens, fallback_shadcn_zinc, iced_theme,
};
use crate::timeline::{
    TimecodeProgram, TimelineMessage, TimelineMode, TimelineProgram, TimelineTool, TimelineView,
    TimelineViewport, TimelineWidget, ZOOM_BUTTON_FACTOR, timeline_bound_us, timeline_end_us,
};
use crate::timeline_media::TimelineMediaService;
use crate::transport::{Transport, TransportPlaybackEvent, transport_monotonic_ns};
use crate::ui_layout::{InspectorTab, LeftTab, UiLayout};

#[derive(Default, Clone)]
struct TimelineClipboard {
    clips: Vec<(usize, TrackKind, kerframe_core::Clip)>,
    anchor_us: TimeUs,
}
const MAX_COLOR_SPACE_ATTEMPTS: u8 = 16;
const PREVIEW_SCALES: [PreviewScale; 4] = [
    PreviewScale::Full,
    PreviewScale::Half,
    PreviewScale::Quarter,
    PreviewScale::Eighth,
];

struct PreviewErrorIcon<'a>(&'a ThemeTokens);

impl canvas::Program<Message> for PreviewErrorIcon<'_> {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: iced::Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let s = self.0.ui_scale;
        let color = self.0.ui.danger.to_iced();
        let path = canvas::Path::new(|path| {
            path.rectangle(
                iced::Point::new(3.0 * s, 4.0 * s),
                iced::Size::new(22.0 * s, 16.0 * s),
            );
            path.move_to(iced::Point::new(9.0 * s, 8.0 * s));
            path.line_to(iced::Point::new(19.0 * s, 8.0 * s));
            path.move_to(iced::Point::new(9.0 * s, 16.0 * s));
            path.line_to(iced::Point::new(19.0 * s, 16.0 * s));
            path.move_to(iced::Point::new(5.0 * s, 22.0 * s));
            path.line_to(iced::Point::new(23.0 * s, 2.0 * s));
        });
        frame.stroke(
            &path,
            canvas::Stroke::default()
                .with_width(1.6 * s)
                .with_color(color),
        );
        vec![frame.into_geometry()]
    }
}

/// Destructive project action gated by the Unsaved changes dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DestructiveIntent {
    NewProject,
    Open,
    OpenRecent(PathBuf),
    CloseWindow,
}

/// User choice in the `Save / Don't Save / Cancel` modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsavedDecision {
    Save,
    DontSave,
    Cancel,
}

/// Collapsible shell panels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKind {
    Left,
    Inspector,
    Timeline,
}

/// Panel splitters that commit a new logical size on `MouseUp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitterKind {
    LeftWidth,
    InspectorWidth,
    TimelineHeight,
}

/// Editable canvas fields in the Project Settings dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectSettingsField {
    Width,
    Height,
    FpsNum,
    FpsDen,
    SampleRate,
}

/// Aspect-ratio presets in Project Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AspectPreset {
    Widescreen16x9,
    Vertical9x16,
    Square1x1,
}

/// Panels/targets of the Media Pool panel context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaMenuTarget {
    Bin(MediaBinId),
    Asset(AssetId),
    Empty,
}

/// Verified relocation plan entry produced on a background thread.
#[derive(Clone, Debug, PartialEq)]
pub struct RelinkTarget {
    pub asset_id: AssetId,
    pub relative_path: String,
    pub fallback_absolute_path: String,
    pub metadata: kerframe_core::AssetMetadata,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProjectSettingsDraft {
    pub width: String,
    pub height: String,
    pub custom: bool,
    pub fps_num: String,
    pub fps_den: String,
    pub sample_rate: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Browser(browser::Event),
    OpenAssetSource(AssetId),
    Action(Action),
    Menu(iced::Point, Option<ClipId>, Option<TrackId>, TimeUs),
    Edit(u64, u64, Box<EditCommand>),
    MoveClips(u64, u64, Vec<EditCommand>),
    MoveClipToNewTrack {
        snapshot_id: u64,
        revision: u64,
        clip_id: ClipId,
        kind: TrackKind,
        timeline_start: TimeUs,
    },
    Select(Option<ClipId>),
    SelectToggle(ClipId),
    SelectRange(ClipId),
    SelectMany(Vec<ClipId>, bool),
    GapMenu(iced::Point, Option<TrackId>, TimeUs),
    SetTrackHeight {
        track_id: TrackId,
        height: f32,
    },
    Property(Box<PropertyChange>),
    Rename(TrackId, String),
    BeginRename(TrackId),
    RenameFocus {
        track_id: TrackId,
        focused: bool,
    },
    CommitTrackGain {
        track_id: TrackId,
        gain_db: f32,
    },
    AddTrack(TrackKind),
    ToggleLoop,
    WindowOpened(iced::window::Id),
    DeviceLost(DeviceLostInfo),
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
    TransportStatus,
    PreviewInitialized,
    PlaybackInitialized,
    Undo,
    Redo,
    SetTimelineTool(TimelineTool),
    ToastTick,
    ToastHover(bool),
    Reveal,
    Revealed(Result<(), String>),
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
    NewProject,
    OpenProject,
    OpenRecent(PathBuf),
    RequestSave,
    RequestSaveAs,
    OpenProjectSettings,
    ProjectSettingsInput(ProjectSettingsField, String),
    Fps(&'static str),
    DismissWelcome,
    ProjectSettingsAspect(AspectPreset),
    ApplyProjectSettings,
    CancelProjectSettings,
    UnsavedDecision(UnsavedDecision),
    SavePickFinished {
        token: u64,
        path: Option<PathBuf>,
    },
    OpenPickFinished {
        token: u64,
        path: Option<PathBuf>,
    },
    SaveFinished {
        token: u64,
        path: PathBuf,
        project: Box<Project>,
        result: Result<(), String>,
    },
    OpenFinished {
        token: u64,
        path: PathBuf,
        result: Result<Box<Project>, String>,
    },
    CloseRequested,
    WindowResized(iced::Size),
    TogglePanel(PanelKind),
    SplitterCommitted(SplitterKind, f32),
    SetLeftTab(LeftTab),
    SetInspectorTab(InspectorTab),
    PanelMenu(iced::Point, PanelKind),
    TopMenu(TopMenu),
    TopMenuHover(TopMenu),
    TopMenuCursor(iced::Point),
    SubmenuGraceElapsed {
        generation: u64,
    },
    CloseTopMenu,
    ToggleSnap,
    ToggleLink,
    ToggleSafe,
    ToggleZoom,
    SplitSelected,
    OpenRecentMenu,
    ResetLayout,
    FileDropped(PathBuf),
    #[cfg(test)]
    ImportFinished {
        generation: u64,
        path: PathBuf,
        result: Result<importing::PreparedImport, String>,
    },
    MatchFirstClip,
    DismissMatchBanner,
    SetMatchFirstClipPolicy(kerframe_core::MatchFirstClipPolicy),
    CreateBin,
    CreateChildBin(MediaBinId),
    BeginRenameBin(MediaBinId),
    BinRenameInput(String),
    CommitBinRename,
    CancelBinRename,
    RemoveBin(MediaBinId),
    MoveAssetToBin(AssetId, Option<MediaBinId>),
    SelectAsset(AssetId),
    SelectBin(MediaBinId),
    MediaMenu(iced::Point, MediaMenuTarget),
    RelinkMissingMedia,
    RelinkPickFinished {
        generation: u64,
        path: Option<PathBuf>,
    },
    RelinkPicked(PathBuf),
    RelinkFinished {
        generation: u64,
        result: Result<Vec<RelinkTarget>, String>,
    },
    StillPickFinished {
        token: u64,
        path: Option<PathBuf>,
    },
    StillExportFinished {
        path: PathBuf,
        result: Result<kerframe_render::StillFrameResult, String>,
    },
}

impl TimelineMessage for Message {
    fn menu(p: iced::Point, c: Option<ClipId>, time: TimeUs) -> Option<Self> {
        Some(Self::Menu(p, c, None, time))
    }
    fn edit(i: u64, r: u64, c: EditCommand) -> Option<Self> {
        Some(Self::Edit(i, r, Box::new(c)))
    }
    fn select(id: Option<ClipId>) -> Option<Self> {
        Some(Self::Select(id))
    }

    fn select_toggle(clip: ClipId) -> Option<Self> {
        Some(Self::SelectToggle(clip))
    }

    fn select_range(clip: ClipId) -> Option<Self> {
        Some(Self::SelectRange(clip))
    }

    fn box_select(clips: Vec<ClipId>, additive: bool) -> Option<Self> {
        Some(Self::SelectMany(clips, additive))
    }

    fn empty_menu(p: iced::Point, track: Option<TrackId>, time: TimeUs) -> Option<Self> {
        Some(Self::GapMenu(p, track, time))
    }

    fn move_clips(snapshot_id: u64, revision: u64, commands: Vec<EditCommand>) -> Option<Self> {
        Some(Self::MoveClips(snapshot_id, revision, commands))
    }

    fn move_clip_to_new_track(
        snapshot_id: u64,
        revision: u64,
        clip_id: ClipId,
        kind: TrackKind,
        timeline_start: TimeUs,
    ) -> Option<Self> {
        Some(Self::MoveClipToNewTrack {
            snapshot_id,
            revision,
            clip_id,
            kind,
            timeline_start,
        })
    }

    fn timeline_wheel(delta: iced::mouse::ScrollDelta, x: f32, width: f32) -> Option<Self> {
        Some(Self::TimelineWheel { delta, x, width })
    }

    fn split_clip(clip_id: ClipId, at_us: TimeUs) -> Option<Self> {
        Some(Self::SplitClip { clip_id, at_us })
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
    /// Path of the explicitly opened `.kerframe.json`, when started from the CLI.
    pub project_path: Option<PathBuf>,
    pub playback: Option<DevicePlayback>,
    pub playback_error: Option<String>,
}

/// Deferred playback creation executed after the first window is shown.
pub type PlaybackFactory = Box<dyn FnOnce() -> Result<DevicePlayback, String> + Send + 'static>;

type PreviewInitSlot = Arc<Mutex<Option<Result<Arc<dyn PreviewBackend>, String>>>>;
type PlaybackInitSlot = Arc<Mutex<Option<Result<DevicePlayback, String>>>>;

#[derive(Clone, Copy)]
struct TimelineKey {
    identity: u64,
    revision: u64,
    view: TimelineView,
    theme_generation: u64,
}

pub struct App {
    browser: browser::Browser,
    cursor_tracker: Arc<Mutex<iced::Point>>,
    player_viewport: Arc<Mutex<(u32, u32)>>,
    engine: ProjectEngine,
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    settings: Settings,
    theme_registry: ThemeRegistry,
    theme_generation: u64,
    timeline_cache: canvas::Cache,
    timeline_label_cache: canvas::Cache,
    ruler_cache: canvas::Cache,
    timeline_key: RefCell<Option<TimelineKey>>,
    timeline_view: TimelineView,
    timeline_tool: TimelineTool,
    selected_clips: BTreeSet<ClipId>,
    selection_anchor: Option<ClipId>,
    attributes_clipboard: Option<attributes::ClipAttributes>,
    proxy_assets: BTreeSet<AssetId>,
    clipboard: TimelineClipboard,
    menu: Option<MenuTarget>,
    gap_menu: Option<(iced::Point, Option<TrackId>, TimeUs)>,
    track_heights: std::collections::BTreeMap<TrackId, f32>,
    export: Option<kerframe_core::ExportConfig>,
    rename: Option<(TrackId, String)>,
    rename_focus: Option<TrackId>,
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
    preview_controller: Arc<PreviewController>,
    preview_scale: PreviewScale,
    preview_error: Option<String>,
    project_generation: u64,
    meter_generation: Arc<AtomicU64>,
    project_dir: Option<PathBuf>,
    playback_factory: Option<PlaybackFactory>,
    preview_slot: PreviewInitSlot,
    playback_slot: PlaybackInitSlot,
    preview_init_started: bool,
    startup_started: Option<Instant>,
    gpu_slot: Arc<GpuContextSlot>,
    device_lost_monitor: Arc<DeviceLostMonitor>,
    device_lost_handler: Option<DeviceLostHandler>,
    device_lost_handled: bool,
    project_path: Option<PathBuf>,
    saved_project: Option<Project>,
    show_welcome: bool,
    unsaved_prompt: Option<DestructiveIntent>,
    pending_destructive: Option<DestructiveIntent>,
    project_settings: Option<ProjectSettingsDraft>,
    save_generation: u64,
    save_latest: Arc<AtomicU64>,
    save_lock: Arc<tokio::sync::Mutex<()>>,
    save_as_generation: u64,
    pending_save_as_intent: Option<DestructiveIntent>,
    open_generation: u64,
    startup_project_path: Option<PathBuf>,
    layout: UiLayout,
    layout_writer: Option<LatestFileWriter<UiLayout>>,
    settings_writer: Option<LatestFileWriter<Settings>>,
    viewport_size: iced::Size,
    panel_menu: Option<(iced::Point, PanelKind)>,
    active_menu: Option<TopMenu>,
    submenu_open: Option<SubmenuId>,
    cursor_pos: iced::Point,
    safe_triangle: Option<SafeTriangle>,
    submenu_timer_gen: u64,
    pending_parent_hover: Option<MenuItemId>,
    submenu_timer_pending: bool,
    snap_enabled: bool,
    link_selection: bool,
    safe_zones: bool,
    native_zoom: bool,
    match_banner: Option<CanvasSettings>,
    asset_selection: Option<AssetId>,
    bin_rename: Option<(MediaBinId, String)>,
    media_menu: Option<(iced::Point, MediaMenuTarget)>,
    relink_generation: u64,
    still_generation: u64,
    pending_still_time_us: TimeUs,
    toast_ticks: u8,
    toast_hover: bool,
    toast_path: Option<PathBuf>,
    status_notice: Option<String>,
}

fn resolve_theme_for(
    registry: &ThemeRegistry,
    id: &str,
    overrides: &ThemeOverrides,
    ui_scale: f32,
) -> Option<ThemeTokens> {
    let base = registry.get(id)?;
    let mut tokens = base.clone();
    tokens.ui_scale = ui_scale;
    if let Err(error) = crate::theme::apply_theme_overrides(overrides, &mut tokens) {
        tracing::warn!(theme=id,%error,"invalid theme override; loading selected theme without overrides");
        let mut tokens = base.clone();
        tokens.ui_scale = ui_scale;
        return Some(tokens);
    }
    Some(tokens)
}

fn resolve_theme(registry: &ThemeRegistry, settings: &Settings) -> ThemeTokens {
    let ui_scale = settings.appearance.ui_scale;
    resolve_theme_for(
        registry,
        &settings.theme,
        &settings.theme_overrides,
        ui_scale,
    )
    .or_else(|| {
        tracing::warn!(theme = %settings.theme, "unknown theme id; loading default theme");
        resolve_theme_for(
            registry,
            DEFAULT_THEME_ID,
            &settings.theme_overrides,
            ui_scale,
        )
    })
    .unwrap_or_else(|| {
        let mut tokens = fallback_shadcn_zinc();
        tokens.ui_scale = ui_scale;
        tokens
    })
}

fn transport_end_us(project: &Project) -> TimeUs {
    timeline_end_us(project).max(project.timeline.work_area.map_or(0, |(_, end)| end))
}

fn current_unix_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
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

#[derive(Clone, Copy, Debug, PartialEq)]
struct EditorLayoutMetrics {
    timeline_height: f32,
    meter_width: f32,
}

fn editor_layout_metrics(size: iced::Size, scale: f32, panel_gap: f32) -> EditorLayoutMetrics {
    let toolbar_height = (style::CONTROL_HEIGHT + 8.0) * scale;
    let transport_height = (style::CONTROL_HEIGHT + 6.0) * scale;
    let controls_height = (style::CONTROL_HEIGHT + 6.0) * scale;
    let content_height = (size.height - 2.0 * panel_gap).max(0.0);
    let fixed = toolbar_height + transport_height + controls_height + 4.0 * panel_gap;
    let remaining = (content_height - fixed).max(0.0);
    let min_timeline = (crate::timeline::RULER_HEIGHT
        + crate::timeline::DEFAULT_TRACK_HEIGHT
        + headers::FOOTER_HEIGHT)
        * scale;
    let desired_timeline = remaining * 3.0 / 8.0;
    let timeline_height = desired_timeline.max(min_timeline).min(remaining);
    let meter_width = crate::player::meters_width_for_timeline_height(timeline_height, scale);
    EditorLayoutMetrics {
        timeline_height,
        meter_width,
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
    let started = Instant::now();
    let clock: Arc<dyn MasterClock> = transport;
    let config = PreviewRendererConfig {
        clock: Some(clock),
        vsync_interval: DEFAULT_VSYNC_INTERVAL,
    };
    let renderer = PreviewRenderer::spawn_gpu(gpu, project_dir, config)
        .map_err(|error| format!("Preview renderer failed: {error}"))?;
    tracing::info!(
        elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0,
        "preview initialization finished"
    );
    Ok(Arc::new(renderer))
}

impl App {
    /// Boots state from `settings.json`, user themes and a blank project canvas.
    #[must_use]
    pub fn boot() -> Self {
        let settings = crate::settings::load_or_default();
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
        let timeline_media = Arc::new(TimelineMediaService::with_session(1));
        timeline_media.set_show_thumbnails(settings.appearance.show_timeline_thumbnails);
        let preview_controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::clone(&transport),
        );
        let startup_project_path =
            if settings.general.startup == kerframe_core::StartupBehavior::LastProject {
                settings
                    .recent_projects
                    .iter()
                    .find(|recent| recent.is_available())
                    .map(|recent| recent.path.clone())
            } else {
                None
            };
        let saved_project = Some(snapshot.project().clone());
        let show_welcome = startup_project_path.is_none()
            || settings.general.startup == kerframe_core::StartupBehavior::Welcome;
        let app = Self {
            engine,
            snapshot,
            tokens,
            settings,
            theme_registry,
            theme_generation: 0,
            timeline_cache: canvas::Cache::new(),
            timeline_label_cache: canvas::Cache::new(),
            ruler_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            timeline_view,
            timeline_tool: TimelineTool::Move,
            selected_clips: BTreeSet::new(),
            selection_anchor: None,
            attributes_clipboard: None,
            proxy_assets: BTreeSet::new(),
            clipboard: TimelineClipboard::default(),
            menu: None,
            gap_menu: None,
            track_heights: std::collections::BTreeMap::new(),
            export: None,
            rename: None,
            rename_focus: None,
            timeline_media,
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
            preview_controller,
            preview_scale: PreviewScale::Full,
            preview_error: None,
            project_generation: 1,
            meter_generation: Arc::new(AtomicU64::new(1)),
            project_dir: None,
            playback_factory: None,
            preview_slot: Arc::new(Mutex::new(None)),
            playback_slot: Arc::new(Mutex::new(None)),
            preview_init_started: false,
            startup_started: None,
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            device_lost_handled: false,
            project_path: None,
            saved_project,
            show_welcome,
            unsaved_prompt: None,
            pending_destructive: None,
            project_settings: None,
            save_generation: 0,
            save_latest: Arc::new(AtomicU64::new(0)),
            save_lock: Arc::new(tokio::sync::Mutex::new(())),
            save_as_generation: 0,
            pending_save_as_intent: None,
            open_generation: 0,
            startup_project_path,
            layout: UiLayout::default(),
            layout_writer: None,
            settings_writer: None,
            viewport_size: iced::Size::new(1280.0, 800.0),
            panel_menu: None,
            active_menu: None,
            submenu_open: None,
            cursor_pos: iced::Point::ORIGIN,
            safe_triangle: None,
            submenu_timer_gen: 0,
            pending_parent_hover: None,
            submenu_timer_pending: false,
            snap_enabled: true,
            link_selection: false,
            safe_zones: false,
            native_zoom: false,
            match_banner: None,
            browser: Default::default(),
            cursor_tracker: Arc::new(Mutex::new(iced::Point::ORIGIN)),
            player_viewport: Arc::new(Mutex::new((0, 0))),
            asset_selection: None,
            bin_rename: None,
            media_menu: None,
            relink_generation: 0,
            still_generation: 0,
            pending_still_time_us: 0,
            toast_ticks: 0,
            toast_hover: false,
            toast_path: None,
            status_notice: None,
        };
        app.configure_browser_busy_probe();
        app
    }

    fn configure_browser_busy_probe(&self) {
        let transport = Arc::clone(&self.transport);
        let preview = Arc::clone(&self.preview_controller);
        let scrubbing = Arc::clone(&self.browser.source_scrubbing);
        self.browser.cards.set_busy_probe(move || {
            transport.is_playing()
                || preview.is_interactive_scrub()
                || scrubbing.load(Ordering::Acquire)
        });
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
            project_path,
            playback,
            playback_error,
        } = options;
        let mut settings = settings;
        if let Some(path) = &project_path {
            settings.record_recent_project(path.clone(), current_unix_s());
        }
        let tokens = resolve_theme(&registry, &settings);
        let theme_registry = registry;
        let engine = match recovery_snapshot {
            Some(slot) => ProjectEngine::new_with_recovery_snapshot(project, slot)?,
            None => ProjectEngine::new(project)?,
        };
        let snapshot = engine.snapshot();
        let timeline_view = TimelineView::fit(timeline_bound_us(snapshot.project()));
        let end_us = transport_end_us(snapshot.project());
        let has_deferred_playback = playback_factory.is_some();
        let transport = Arc::new(Transport::new(playback, playback_error, end_us));
        if has_deferred_playback {
            transport.set_default_status("Audio: starting");
            transport.set_status("Audio: starting");
        }
        transport.update_project(Arc::clone(&snapshot));
        let timeline_media = Arc::new(TimelineMediaService::with_session(1));
        timeline_media.set_show_thumbnails(settings.appearance.show_timeline_thumbnails);
        let preview_controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::clone(&transport),
        );
        let explicit_project = project_path.is_some();
        let startup_project_path = if !explicit_project
            && settings.general.startup == kerframe_core::StartupBehavior::LastProject
        {
            settings
                .recent_projects
                .iter()
                .find(|recent| recent.is_available())
                .map(|recent| recent.path.clone())
        } else {
            None
        };
        let saved_project = Some(snapshot.project().clone());
        let show_welcome = !explicit_project
            && (settings.general.startup == kerframe_core::StartupBehavior::Welcome
                || startup_project_path.is_none());
        let app = Self {
            engine,
            snapshot,
            tokens,
            settings,
            theme_registry,
            theme_generation: 0,
            timeline_cache: canvas::Cache::new(),
            timeline_label_cache: canvas::Cache::new(),
            ruler_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            timeline_view,
            timeline_tool: TimelineTool::Move,
            selected_clips: BTreeSet::new(),
            selection_anchor: None,
            attributes_clipboard: None,
            proxy_assets: BTreeSet::new(),
            clipboard: TimelineClipboard::default(),
            menu: None,
            gap_menu: None,
            track_heights: std::collections::BTreeMap::new(),
            export: None,
            rename: None,
            rename_focus: None,
            timeline_media,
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
            preview_controller,
            preview_scale: PreviewScale::Full,
            preview_error: None,
            project_generation: 1,
            meter_generation: Arc::new(AtomicU64::new(1)),
            project_dir,
            playback_factory,
            preview_slot: Arc::new(Mutex::new(None)),
            playback_slot: Arc::new(Mutex::new(None)),
            preview_init_started: false,
            startup_started: Some(Instant::now()),
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            device_lost_handled: false,
            project_path,
            saved_project,
            show_welcome,
            unsaved_prompt: None,
            pending_destructive: None,
            project_settings: None,
            save_generation: 0,
            save_latest: Arc::new(AtomicU64::new(0)),
            save_lock: Arc::new(tokio::sync::Mutex::new(())),
            save_as_generation: 0,
            pending_save_as_intent: None,
            open_generation: 0,
            startup_project_path,
            layout: UiLayout::default(),
            layout_writer: None,
            settings_writer: None,
            viewport_size: iced::Size::new(1280.0, 800.0),
            panel_menu: None,
            active_menu: None,
            submenu_open: None,
            cursor_pos: iced::Point::ORIGIN,
            safe_triangle: None,
            submenu_timer_gen: 0,
            pending_parent_hover: None,
            submenu_timer_pending: false,
            snap_enabled: true,
            link_selection: false,
            safe_zones: false,
            native_zoom: false,
            match_banner: None,
            browser: Default::default(),
            cursor_tracker: Arc::new(Mutex::new(iced::Point::ORIGIN)),
            player_viewport: Arc::new(Mutex::new((0, 0))),
            asset_selection: None,
            bin_rename: None,
            media_menu: None,
            relink_generation: 0,
            still_generation: 0,
            pending_still_time_us: 0,
            toast_ticks: 0,
            toast_hover: false,
            toast_path: None,
            status_notice: None,
        };
        app.configure_browser_busy_probe();
        Ok(app)
    }

    /// Schedules heavy GPU preview initialization and deferred audio worker startup after the
    /// first window frame is presented. Errors and readiness arrive as iced tasks; the latest
    /// project snapshot and playhead are used when initialization finishes.
    fn start_preview_init_task(&mut self) -> Task<Message> {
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
                        build_preview_renderer(gpu, project_dir, transport)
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

    fn background_init_task(&mut self) -> Task<Message> {
        let mut tasks = vec![self.browse_home()];
        if self.startup_project_path.is_some() {
            if let Some(path) = self.startup_project_path.take() {
                tasks.push(self.begin_open_path(&path));
            }
        } else if !self.preview_init_started {
            tasks.push(self.start_preview_init_task());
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
            self.settings.appearance.ui_scale,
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
        self.schedule_settings_save();
        self.clear_timeline_caches();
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
    pub fn preview_override(&self) -> Option<PreviewOverride> {
        self.preview_controller.preview_override()
    }

    /// Active pointer edit for a future MCP `BusyInteractiveEdit` guard.
    #[must_use]
    pub fn active_interactive_edit(&self) -> Option<ActiveInteractiveEdit> {
        self.preview_controller.active_edit()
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
        self.with_track_heights(self.timeline_view.viewport(width))
    }

    fn with_track_heights(&self, viewport: TimelineViewport) -> TimelineViewport {
        let heights = self
            .snapshot
            .project()
            .timeline
            .tracks
            .iter()
            .map(|track| {
                self.track_heights
                    .get(&track.id)
                    .copied()
                    .unwrap_or(crate::timeline::DEFAULT_TRACK_HEIGHT)
            })
            .collect();
        let mut view = viewport.with_track_heights(heights);
        view.track_heights
            .arrange(self.snapshot.project(), self.snap_enabled);
        view
    }

    /// Session-only track height in logical pixels; never touches `Project`, `Undo/Redo` or
    /// `revision` (`CORE_SCHEMA.md` 3.4).
    #[must_use]
    pub fn track_height(&self, track_id: &TrackId) -> f32 {
        self.track_heights
            .get(track_id)
            .copied()
            .unwrap_or(crate::timeline::DEFAULT_TRACK_HEIGHT)
    }

    /// Updates one track's session display height (clamped to a usable range), invalidating
    /// timeline caches without creating an engine transaction.
    pub fn set_track_height(&mut self, track_id: TrackId, height: f32) -> bool {
        if !height.is_finite() {
            return false;
        }
        let height = height.clamp(36.0, 180.0);
        let current = self.track_height(&track_id);
        if (current - height).abs() <= f32::EPSILON {
            return false;
        }
        self.track_heights.insert(track_id, height);
        if self.timeline_bounds.0 > 0.0 && self.timeline_bounds.1 > 0.0 {
            self.clear_timeline_caches();
            self.sync_timeline_media();
        }
        true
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
        self.preview_controller.cancel_interactions(true);
    }

    pub fn set_track_locked(&mut self, track_id: TrackId, locked: bool) {
        let _ = self.apply_transaction(Transaction::new(
            "Track lock",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TrackLocked { track_id, locked },
            }],
        ));
    }

    /// Session-only marker for assets whose clips should show the `proxy` badge.
    pub fn set_asset_proxy_active(&mut self, asset_id: AssetId, active: bool) {
        if active {
            self.proxy_assets.insert(asset_id);
        } else {
            self.proxy_assets.remove(&asset_id);
        }
        self.timeline_label_cache.clear();
    }
    #[must_use]
    pub fn is_track_locked(&self, track_id: &TrackId) -> bool {
        self.snapshot
            .project()
            .find_track(track_id)
            .is_some_and(|(_, t)| t.locked)
    }

    /// Normalizes and stores a session viewport without touching playhead, preview or undo.
    pub fn set_timeline_view(&mut self, view: TimelineView) -> bool {
        let next = view.normalize(timeline_bound_us(self.snapshot.project()));
        if next == self.timeline_view {
            return false;
        }
        self.timeline_view = next;
        self.clear_timeline_caches();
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

    fn notify(&mut self, notice: String, path: Option<PathBuf>) {
        self.status_notice = Some(notice);
        self.toast_ticks = 45;
        self.toast_hover = false;
        self.toast_path = path;
    }
    fn record_action_error(&mut self, message: String) {
        tracing::warn!(%message, "editor action rejected");
        self.notify(message.clone(), None);
        self.action_error = Some(message);
    }

    fn normalize_timeline_view(&mut self) {
        let next = self
            .timeline_view
            .normalize(timeline_bound_us(self.snapshot.project()));
        if next != self.timeline_view {
            self.timeline_view = next;
            self.clear_timeline_caches();
        }
    }

    fn clear_timeline_caches(&self) {
        self.timeline_cache.clear();
        self.timeline_label_cache.clear();
        self.ruler_cache.clear();
    }

    fn reset_scrub(&mut self) {
        self.preview_controller.reset_scrub();
    }

    fn ordered_clip_ids(project: &Project) -> Vec<ClipId> {
        project
            .timeline
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter().map(|clip| clip.id.clone()))
            .collect()
    }

    fn select_single(&mut self, id: Option<ClipId>) {
        self.selection_anchor = id.clone();
        self.selected_clips = id.into_iter().collect();
        if self.link_selection
            && let Some(group) = self
                .selection_anchor
                .as_ref()
                .and_then(|id| self.snapshot.project().find_clip(id))
                .and_then(|(_, _, clip)| clip.link_group.as_ref())
        {
            self.selected_clips.extend(
                self.snapshot
                    .project()
                    .timeline
                    .tracks
                    .iter()
                    .filter(|t| !t.locked)
                    .flat_map(|t| t.clips.iter())
                    .filter(|c| c.link_group.as_ref() == Some(group))
                    .map(|c| c.id.clone()),
            );
        }
        self.clear_timeline_caches();
    }

    fn toggle_clip_selection(&mut self, id: ClipId) {
        if self.selected_clips.contains(&id) {
            self.selected_clips.remove(&id);
            if self.selection_anchor.as_ref() == Some(&id) {
                self.selection_anchor = self.selected_clips.iter().next().cloned();
            }
        } else {
            self.selected_clips.insert(id.clone());
            self.selection_anchor = Some(id);
        }
        self.clear_timeline_caches();
    }

    fn select_clip_range(&mut self, id: ClipId) {
        let project = self.snapshot.project();
        let ordered: Vec<ClipId> = crate::timeline::display_order(project)
            .into_iter()
            .map(|i| &project.timeline.tracks[i])
            .filter(|track| !track.locked)
            .flat_map(|track| track.clips.iter().map(|clip| clip.id.clone()))
            .collect();
        let Some(target_index) = ordered.iter().position(|candidate| candidate == &id) else {
            return;
        };
        let anchor = self
            .selection_anchor
            .clone()
            .and_then(|anchor| ordered.iter().position(|candidate| candidate == &anchor))
            .unwrap_or(target_index);
        let (start, end) = if anchor <= target_index {
            (anchor, target_index)
        } else {
            (target_index, anchor)
        };
        self.selected_clips = ordered[start..=end].iter().cloned().collect();
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(id);
        }
        self.clear_timeline_caches();
    }

    fn select_box(&mut self, ids: Vec<ClipId>, additive: bool) {
        if additive {
            self.selected_clips.extend(ids.iter().cloned());
        } else {
            self.selected_clips = ids.into_iter().collect();
        }
        if self
            .selection_anchor
            .as_ref()
            .is_none_or(|id| !self.selected_clips.contains(id))
        {
            self.selection_anchor = self.selected_clips.iter().next().cloned();
        }
        self.clear_timeline_caches();
    }

    fn primary_selected_clip(&self) -> Option<ClipId> {
        self.selection_anchor
            .as_ref()
            .filter(|id| self.selected_clips.contains(*id))
            .cloned()
            .or_else(|| self.selected_clips.iter().next().cloned())
    }

    /// Copies reusable visual/audio attributes of the primary selected clip into session state.
    pub fn copy_clip_attributes(&mut self) -> bool {
        let Some(id) = self.primary_selected_clip() else {
            return false;
        };
        let Some((track, _, clip)) = self.snapshot.project().find_clip(&id) else {
            return false;
        };
        self.attributes_clipboard = Some(attributes::ClipAttributes::from_clip(clip, track.kind));
        true
    }

    /// Pastes copied attributes onto every selected clip as one atomic transaction.
    pub fn paste_clip_attributes(&mut self) -> bool {
        let Some(clipboard) = self.attributes_clipboard.clone() else {
            return false;
        };
        let commands = {
            let project = self.snapshot.project();
            let mut commands = Vec::new();
            for id in Self::ordered_clip_ids(project) {
                if !self.selected_clips.contains(&id) {
                    continue;
                }
                let Some((track, _, clip)) = project.find_clip(&id) else {
                    continue;
                };
                commands.extend(attributes::paste_attribute_commands(
                    &clipboard,
                    project,
                    &self.engine,
                    &id,
                    clip,
                    track.kind,
                ));
            }
            commands
        };
        if commands.is_empty() {
            return false;
        }
        self.apply_gesture_transaction(Transaction::new(
            "Paste attributes",
            EditSource::Human,
            commands,
        ))
        .is_ok()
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
        self.browser.drag.store(None);
        self.browser.active = false;
        self.browser.source = None;
        self.browser.reset_media_stats();
        self.browser.open += 1;
        self.project_generation = self.project_generation.wrapping_add(1).max(1);
        self.meter_generation
            .store(self.project_generation, Ordering::Release);
        self.timeline_media.reset_project(self.project_generation);
        self.preview_controller.cancel_interactions(false);
        if let Some(preview) = &self.preview {
            preview.clear();
        }
        self.transport.seek(0);
        self.action_error = None;
        self.selected_clips.clear();
        self.selection_anchor = None;
        self.attributes_clipboard = None;
        self.proxy_assets.clear();
        self.clipboard = TimelineClipboard::default();
        self.menu = None;
        self.gap_menu = None;
        self.panel_menu = None;
        self.close_top_menu();
        self.project_settings = None;
        self.saved_project = Some(snapshot.project().clone());
        self.asset_selection = None;
        self.bin_rename = None;
        self.media_menu = None;
        self.match_banner = None;
        self.unsaved_prompt = None;
        self.pending_destructive = None;
        self.track_heights.clear();
        self.export = None;
        self.rename = None;
        self.rename_focus = None;
        self.timeline_tool = TimelineTool::Move;
        self.timeline_view = TimelineView::fit(timeline_bound_us(snapshot.project()));
        self.clear_timeline_caches();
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

    /// Applies an independent pointer/inspector gesture. The series is ended on both sides so a
    /// single-command gesture never joins a keyboard series before or after it.
    fn apply_gesture_transaction(
        &mut self,
        transaction: Transaction,
    ) -> Result<ApplyOutcome, CoreError> {
        self.engine.end_undo_coalescing_series();
        let result = self.apply_transaction(transaction);
        if result.is_ok() {
            self.engine.end_undo_coalescing_series();
        }
        result
    }

    fn commit_clip_move(
        &mut self,
        clip_id: ClipId,
        target_track_id: TrackId,
        timeline_start: TimeUs,
    ) {
        let project = self.snapshot.project();
        let Some((source_track, _, source_clip)) = project.find_clip(&clip_id) else {
            self.preview_controller.cancel_interactions(true);
            return;
        };
        let source_locked = source_track.locked;
        let target_locked = self.is_track_locked(&target_track_id);
        let target_exists = project.find_track(&target_track_id).is_some();
        let unchanged =
            source_track.id == target_track_id && source_clip.timeline_start == timeline_start;
        if source_locked || target_locked || !target_exists || unchanged {
            self.preview_controller.cancel_interactions(true);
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
        // A pointer gesture is an independent editing unit; never merge it with adjacent
        // keyboard/inspector series.
        if self.apply_gesture_transaction(transaction).is_err() {
            self.preview_controller.cancel_interactions(true);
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

    fn sync_after_engine_change(&mut self, snapshot: &Arc<ProjectSnapshot>) {
        self.menu = None;
        self.gap_menu = None;
        self.selected_clips.retain(|id| {
            snapshot
                .project()
                .find_clip(id)
                .is_some_and(|(track, _, _)| !track.locked)
        });
        if self
            .selection_anchor
            .as_ref()
            .is_some_and(|id| !self.selected_clips.contains(id))
        {
            self.selection_anchor = self.selected_clips.iter().next().cloned();
        }
        let audio_only = self.snapshot.revision() != snapshot.revision()
            && kerframe_core::projects_equivalent_ignoring_audio_mix_params(
                self.snapshot.project(),
                snapshot.project(),
            );
        self.snapshot = Arc::clone(snapshot);
        if let Some(src) = self.browser.source.as_ref().filter(|_| self.browser.active) {
            let source_snapshot = Arc::clone(&src.snapshot);
            self.preview_controller.on_project_changed(source_snapshot);
        } else if audio_only {
            self.preview_controller
                .on_project_changed_audio_only(Arc::clone(&self.snapshot));
        } else {
            self.preview_controller
                .on_project_changed(Arc::clone(&self.snapshot));
        }
        if self.browser.active && self.browser.source.is_some() {
            if let Some(src) = &self.browser.source {
                self.transport.update_project(Arc::clone(&src.snapshot));
                self.transport.update_end_us(src.len());
            }
        } else {
            self.transport
                .update_end_us(transport_end_us(snapshot.project()));
            self.transport.update_project(Arc::clone(&self.snapshot));
        }
        self.normalize_timeline_view();
        if !audio_only {
            self.submit_preview_request();
            self.sync_timeline_media();
        }
    }

    fn sync_timeline_media(&self) {
        self.timeline_media
            .set_show_thumbnails(self.settings.appearance.show_timeline_thumbnails);
        let (width, height) = self.timeline_bounds;
        if !width.is_finite() || !height.is_finite() || width < 1.0 || height < 1.0 {
            return;
        }
        let viewport = self
            .with_track_heights(self.timeline_view.viewport(width))
            .without_ruler();
        self.timeline_media.sync_visible(
            self.project_generation,
            self.snapshot.project(),
            self.project_dir.as_deref(),
            viewport,
            width,
            height,
            self.tokens.ui_scale,
            self.tokens.metrics.border_width,
        );
    }

    fn cursor_over_media_pool(&self) -> bool {
        if self.layout.active_left_tab != LeftTab::Media {
            return false;
        }
        let layout = self.effective_layout(self.viewport_size);
        if layout.left_collapsed {
            return false;
        }
        let Ok(point) = self.cursor_tracker.lock().map(|point| *point) else {
            return false;
        };
        let scale = self.tokens.ui_scale;
        let left = layout.left_width_px * scale;
        let timeline_top = if layout.timeline_collapsed {
            self.viewport_size.height
        } else {
            (self.viewport_size.height - layout.timeline_height_px * scale).max(0.0)
        };
        point.x >= 0.0 && point.x <= left && point.y >= 0.0 && point.y <= timeline_top
    }

    fn submit_preview_request(&self) {
        if let Ok(guard) = self.player_viewport.lock() {
            let (width, height) = *guard;
            if width > 0 && height > 0 {
                self.preview_controller.set_viewport_size(width, height);
            }
        }
        self.preview_controller.submit_current();
    }

    fn preview_needs_redraw(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let preview = self.preview.clone();
        let transport = Arc::clone(&self.transport);
        Arc::new(move || {
            !transport.is_playing()
                && preview
                    .as_ref()
                    .is_some_and(|preview| !preview.is_current_complete())
        })
    }

    #[cfg(test)]
    fn preview_request(&self) -> kerframe_render::PreviewRequest {
        self.preview_controller.current_request()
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
                self.preview_controller.set_backend(self.preview.clone());
                self.preview_error = None;
                self.submit_preview_request();
            }
            Some(Err(error)) => {
                tracing::warn!(%error, "preview initialization failed");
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
                let snapshot = self
                    .browser
                    .source
                    .as_ref()
                    .filter(|_| self.browser.active)
                    .map_or(&self.snapshot, |src| &src.snapshot);
                playback.update_project(Arc::clone(snapshot));
                self.transport.update_end_us(
                    self.browser
                        .source
                        .as_ref()
                        .filter(|_| self.browser.active)
                        .map_or_else(
                            || transport_end_us(self.snapshot.project()),
                            browser::Source::len,
                        ),
                );
                self.transport.attach_playback(playback);
            }
            Some(Err(error)) => {
                self.transport
                    .set_audio_status(format!("Audio unavailable: {error}"));
            }
            None => {}
        }
    }

    fn rename_active(&self) -> bool {
        self.rename_focus.is_some() || self.rename.is_some()
    }

    fn clear_rename_state(&mut self) {
        self.rename = None;
        self.rename_focus = None;
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        if !matches!(
            message,
            Message::Browser(..)
                | Message::TransportEvent(_)
                | Message::TransportStatus
                | Message::PreviewInitialized
                | Message::PlaybackInitialized
                | Message::TimelineMediaReady
                | Message::ToastTick
                | Message::ToastHover(_)
                | Message::Reveal
                | Message::Revealed(_)
                | Message::DismissActionError
                | Message::Frame
                | Message::ColorSpaceChecked { .. }
                | Message::WindowOpened(_)
                | Message::WindowResized(_)
                | Message::SystemFontsScan
                | Message::SystemFontsLoaded
                | Message::TopMenuCursor(_)
                | Message::SubmenuGraceElapsed { .. }
        ) {
            self.browser.options = false;
        }
        if matches!(message, Message::Action(Action::Close)) && self.active_menu.is_some() {
            self.dismiss_top_menu();
            return Task::none();
        }
        if self.active_menu.is_some()
            && matches!(
                message,
                Message::NewProject
                    | Message::OpenProject
                    | Message::RequestSave
                    | Message::RequestSaveAs
                    | Message::OpenProjectSettings
                    | Message::OpenRecent(_)
                    | Message::Action(_)
                    | Message::Undo
                    | Message::Redo
                    | Message::TogglePanel(_)
                    | Message::SetPreviewScale(_)
                    | Message::ResetLayout
            )
        {
            self.close_top_menu();
        }
        if matches!(
            message,
            Message::Action(_)
                | Message::Edit(..)
                | Message::MoveClips(..)
                | Message::MoveClipToNewTrack { .. }
                | Message::AddTrack(_)
                | Message::SplitClip { .. }
                | Message::Property(_)
        ) {
            self.menu = None;
            self.gap_menu = None;
        }
        let was_renaming = self.rename_active();
        let keep_rename = match &message {
            Message::Rename(..) | Message::RenameFocus { .. } => true,
            Message::Property(change) => matches!(**change, PropertyChange::TrackName { .. }),
            Message::Undo | Message::Redo => true,
            Message::Menu(..)
            | Message::GapMenu(..)
            | Message::BeginRename(_)
            | Message::Edit(..)
            | Message::MoveClips(..)
            | Message::MoveClipToNewTrack { .. }
            | Message::Select(_)
            | Message::SelectToggle(_)
            | Message::SelectRange(_)
            | Message::SelectMany(..)
            | Message::AddTrack(_)
            | Message::SplitClip { .. }
            | Message::MoveClip { .. } => false,
            _ => true,
        };
        if !keep_rename {
            self.clear_rename_state();
        }
        match message {
            Message::Browser(event) => self.browser_event(event),
            Message::Action(a) => {
                if a == Action::Close {
                    self.browser.drag.store(None);
                }
                if self.browser.active
                    && matches!(a, Action::In | Action::Out)
                    && let Some(src) = &mut self.browser.source
                {
                    src.pos = self
                        .transport
                        .playhead_us()
                        .clamp(0, src.len().saturating_sub(1).max(0));
                    src.mark(a);
                    return Task::none();
                }
                if a == Action::ExportStill {
                    self.clear_rename_state();
                    return self.export_still_frame();
                }
                if a == Action::Close {
                    self.clear_rename_state();
                    self.action(a);
                    if was_renaming {
                        return iced::advanced::widget::operate(
                            iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                        );
                    }
                } else if !self.rename_active() && self.active_interactive_edit().is_none() {
                    self.action(a);
                }
                Task::none()
            }
            Message::Menu(point, c, t, time) => {
                self.clear_rename_state();
                self.gap_menu = None;
                if let Some(id) = &c
                    && !self.selected_clips.contains(id)
                {
                    self.selected_clips = BTreeSet::from([id.clone()]);
                    self.selection_anchor = Some(id.clone());
                    self.clear_timeline_caches();
                } else if let Some(id) = &c {
                    self.selection_anchor = Some(id.clone());
                }
                self.menu = Some((point, c, t, time));
                if was_renaming {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::GapMenu(point, track, time) => {
                self.clear_rename_state();
                self.menu = None;
                self.gap_menu = Some((point, track, time));
                if was_renaming {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }

            Message::Select(id) => {
                self.select_single(id);
                Task::none()
            }
            Message::SelectToggle(id) => {
                self.toggle_clip_selection(id);
                Task::none()
            }
            Message::SelectRange(id) => {
                self.select_clip_range(id);
                Task::none()
            }
            Message::SelectMany(ids, additive) => {
                self.select_box(ids, additive);
                Task::none()
            }
            Message::Edit(i, r, c) => {
                if self.snapshot.identity() == i && self.snapshot.revision() == r {
                    let _ = self.apply_gesture_transaction(Transaction::new(
                        "Timeline edit",
                        EditSource::Human,
                        vec![*c],
                    ));
                }
                Task::none()
            }
            Message::MoveClips(snapshot_id, revision, commands) => {
                if snapshot_id == self.snapshot.identity()
                    && revision == self.snapshot.revision()
                    && !commands.is_empty()
                    && self
                        .apply_gesture_transaction(Transaction::new(
                            "Move clips",
                            EditSource::Human,
                            commands,
                        ))
                        .is_err()
                {
                    self.preview_controller.cancel_interactions(true);
                }
                Task::none()
            }
            Message::SetTrackHeight { track_id, height } => {
                let _ = self.set_track_height(track_id, height);
                Task::none()
            }
            Message::ToggleLoop => {
                self.transport.toggle_loop();
                Task::none()
            }
            Message::Rename(id, name) => {
                self.rename = Some((id, name));
                Task::none()
            }
            Message::RenameFocus { track_id, focused } => {
                if focused {
                    let Some((_, track)) = self.snapshot.project().find_track(&track_id) else {
                        return Task::none();
                    };
                    if self.rename.as_ref().is_none_or(|(id, _)| id != &track_id) {
                        self.rename = Some((track_id.clone(), track.name.clone()));
                    }
                    self.rename_focus = Some(track_id);
                } else if self.rename_focus.as_ref() == Some(&track_id)
                    || self.rename.as_ref().is_some_and(|(id, _)| id == &track_id)
                {
                    self.clear_rename_state();
                }
                Task::none()
            }
            Message::BeginRename(track_id) => {
                let Some((_, track)) = self.snapshot.project().find_track(&track_id) else {
                    return Task::none();
                };
                let name = track.name.clone();
                let input_id = headers::track_name_input_id(&track_id);
                self.rename = Some((track_id.clone(), name));
                self.rename_focus = Some(track_id);
                self.menu = None;
                Task::batch([
                    iced::widget::operation::focus(input_id.clone()),
                    iced::widget::operation::select_all(input_id),
                ])
            }
            Message::CommitTrackGain { track_id, gain_db } => {
                let result = self.apply_gesture_transaction(Transaction::new(
                    "Track gain",
                    EditSource::Human,
                    vec![EditCommand::SetProperty {
                        change: PropertyChange::TrackGain { track_id, gain_db },
                    }],
                ));
                if result.is_err() {
                    self.transport.clear_track_gain_preview();
                }
                Task::none()
            }
            Message::Property(change) => {
                let is_track_name = matches!(*change, PropertyChange::TrackName { .. });
                let result = self.apply_transaction(Transaction::new(
                    "Track settings",
                    EditSource::Human,
                    vec![EditCommand::SetProperty { change: *change }],
                ));
                if is_track_name && result.is_ok() {
                    self.clear_rename_state();
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::AddTrack(kind) => {
                let (base, name) = match kind {
                    TrackKind::Video => ("track_video", "Video"),
                    TrackKind::Audio => ("track_audio", "Audio"),
                    TrackKind::OverlayText => ("track_text", "Text"),
                };
                let track = Track::new(self.engine.fresh_track_id(base), kind, name);
                let _ = self.apply_transaction(Transaction::new(
                    "Add track",
                    EditSource::Human,
                    vec![EditCommand::AddTrack { track }],
                ));
                Task::none()
            }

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
            Message::TogglePlayback | Message::StepFrame(_)
                if self.browser.active
                    && self
                        .browser
                        .source
                        .as_ref()
                        .is_some_and(browser::Source::still) =>
            {
                Task::none()
            }
            Message::TogglePlayback => {
                self.reset_scrub();
                self.preview_controller.toggle_playback();
                self.browser.cards.wake_workers();
                if self.browser.active
                    && !self.transport.is_playing()
                    && let Some(src) = &mut self.browser.source
                {
                    src.pos = self
                        .transport
                        .playhead_us()
                        .clamp(0, src.len().saturating_sub(1).max(0));
                }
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
                self.preview_controller.set_backend(None);
                self.preview_error = Some(format!("GPU device lost: {}", info.message));
                if let Some(handler) = self.device_lost_handler.take() {
                    handler(&info);
                }
                iced::exit()
            }
            Message::Seek(time_us) => {
                self.preview_controller.programmatic_seek(time_us);
                Task::none()
            }
            Message::StepFrame(delta) => {
                if self.browser.active && self.browser.source.is_some() {
                    return self.browser_event(browser::Event::StepSource(delta));
                }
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
                if self.preview_scale != scale || self.preview_controller.is_interactive_scrub() {
                    self.reset_scrub();
                    self.preview_scale = scale;
                    self.preview_controller.set_preview_scale(scale);
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::TransportEvent(event) => {
                let ended = matches!(event.event, kerframe_audio::PlaybackEvent::EndOfInput);
                let refresh = self.transport.apply_transport_event(event);
                if refresh
                    && ended
                    && !self.transport.is_playing()
                    && self.browser.active
                    && let Some(src) = self.browser.source.as_mut()
                {
                    src.pos = src.last_frame();
                    self.transport.seek(src.pos);
                    self.browser.cards.wake_workers();
                }
                if refresh {
                    self.reset_scrub();
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::TransportStatus => Task::none(),
            Message::PreviewInitialized => {
                self.install_preview_result();
                Task::none()
            }
            Message::PlaybackInitialized => {
                self.install_playback_result();
                Task::none()
            }
            Message::Undo => {
                if !self.rename_active() {
                    self.clear_rename_state();
                    let _ = self.undo();
                }
                Task::none()
            }
            Message::Redo => {
                if !self.rename_active() {
                    self.clear_rename_state();
                    let _ = self.redo();
                }
                Task::none()
            }
            Message::SetTimelineTool(tool) => {
                self.set_timeline_tool(tool);
                Task::none()
            }
            Message::ToastTick => {
                if !self.toast_hover {
                    self.toast_ticks = self.toast_ticks.saturating_sub(1);
                    if self.toast_ticks == 0 {
                        self.status_notice = None;
                        self.toast_path = None;
                    }
                }
                Task::none()
            }
            Message::ToastHover(h) => {
                self.toast_hover = h;
                Task::none()
            }
            Message::Reveal => {
                let Some(path) = self.toast_path.clone() else {
                    return Task::none();
                };
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || panels::reveal(&path))
                            .await
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())
                    },
                    Message::Revealed,
                )
            }
            Message::Revealed(result) => {
                if let Err(err) = result {
                    self.record_action_error(err);
                }
                Task::none()
            }
            Message::DismissActionError => {
                self.toast_ticks = 0;
                self.toast_hover = false;
                self.status_notice = None;
                self.toast_path = None;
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
                if let Some((track, _, _)) = self.snapshot.project().find_clip(&clip_id)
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
            Message::MoveClipToNewTrack {
                snapshot_id,
                revision,
                clip_id,
                kind,
                timeline_start,
            } => {
                if snapshot_id == self.snapshot.identity()
                    && revision == self.snapshot.revision()
                    && self.timeline_tool == TimelineTool::Move
                {
                    self.reset_scrub();
                    let source_track = self
                        .snapshot
                        .project()
                        .find_clip(&clip_id)
                        .map(|(track, _, _)| track.id.clone());
                    if let Some(source_track) = source_track
                        && !self.is_track_locked(&source_track)
                    {
                        let (base, name) = match kind {
                            TrackKind::Video => ("track_video", "Video"),
                            TrackKind::Audio => ("track_audio", "Audio"),
                            TrackKind::OverlayText => ("track_text", "Text"),
                        };
                        let track = Track::new(self.engine.fresh_track_id(base), kind, name);
                        let target_track_id = track.id.clone();
                        let transaction = Transaction::new(
                            "Move clip to new track",
                            EditSource::Human,
                            vec![
                                EditCommand::AddTrack { track },
                                EditCommand::MoveClip {
                                    clip_id,
                                    target_track_id,
                                    timeline_start,
                                },
                            ],
                        );
                        if self.apply_gesture_transaction(transaction).is_err() {
                            self.preview_controller.cancel_interactions(true);
                        }
                    } else {
                        self.preview_controller.cancel_interactions(true);
                    }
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
                    self.clear_timeline_caches();
                    self.timeline_label_cache.clear();
                    *self.timeline_key.borrow_mut() = None;
                }
                Task::none()
            }
            Message::NewProject => self.request_destructive(DestructiveIntent::NewProject),
            Message::OpenProject => self.request_destructive(DestructiveIntent::Open),
            Message::OpenRecent(path) => {
                self.request_destructive(DestructiveIntent::OpenRecent(path))
            }
            Message::RequestSave => self.request_save(),
            Message::RequestSaveAs => self.request_save_as(),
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
                if let Some(d) = self.project_settings.as_mut() {
                    d.custom = label == "Custom";
                    if let Some((_, n, k)) = panels::FPS.iter().find(|v| v.0 == label) {
                        d.fps_num = n.to_string();
                        d.fps_den = k.to_string();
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
            Message::UnsavedDecision(decision) => self.apply_unsaved_decision(decision),
            Message::SavePickFinished { token, path } => self.handle_save_pick(token, path),
            Message::OpenPickFinished { token, path } => self.handle_open_pick(token, path),
            Message::SaveFinished {
                token,
                path,
                project,
                result,
            } => self.handle_save_finished(token, path, project, result),
            Message::OpenFinished {
                token,
                path,
                result,
            } => self.handle_open_finished(token, path, result),
            Message::CloseRequested => self.request_destructive(DestructiveIntent::CloseWindow),
            Message::WindowResized(size) => {
                self.viewport_size = size;
                self.clamp_layout_to_viewport();
                Task::none()
            }
            Message::TogglePanel(kind) => {
                match kind {
                    PanelKind::Left => self.layout.left_collapsed = !self.layout.left_collapsed,
                    PanelKind::Inspector => {
                        self.layout.inspector_collapsed = !self.layout.inspector_collapsed;
                    }
                    PanelKind::Timeline => {
                        self.layout.timeline_collapsed = !self.layout.timeline_collapsed;
                    }
                }
                self.schedule_layout_save();
                Task::none()
            }
            Message::SplitterCommitted(kind, size) => {
                self.commit_splitter(kind, size);
                Task::none()
            }
            Message::SetLeftTab(tab) => {
                let mut refresh = Task::none();
                if self.layout.active_left_tab != tab {
                    self.browser.drag.store(None);
                    self.layout.active_left_tab = tab;
                    self.schedule_layout_save();
                    if tab == LeftTab::Explorer && !self.browser.dir.as_os_str().is_empty() {
                        let path = self.browser.dir.clone();
                        refresh = self.browser_event(browser::Event::Refresh(path));
                    }
                }
                refresh
            }
            Message::SetInspectorTab(tab) => {
                if self.layout.active_inspector_tab != tab {
                    self.layout.active_inspector_tab = tab;
                    self.schedule_layout_save();
                }
                Task::none()
            }
            Message::PanelMenu(point, kind) => {
                self.menu = None;
                self.gap_menu = None;
                self.close_top_menu();
                self.panel_menu = Some((point, kind));
                Task::none()
            }
            Message::TopMenu(menu) => {
                self.toggle_top_menu(menu);
                Task::none()
            }
            Message::TopMenuHover(menu) => {
                self.hover_top_menu(menu);
                Task::none()
            }
            Message::TopMenuCursor(point) => self.handle_top_menu_cursor(point),
            Message::SubmenuGraceElapsed { generation } => {
                self.handle_submenu_grace_elapsed(generation);
                Task::none()
            }
            Message::CloseTopMenu => {
                self.close_top_menu();
                Task::none()
            }
            Message::SplitSelected => {
                if let Some(clip_id) = self.primary_selected_clip() {
                    self.update(Message::SplitClip {
                        clip_id,
                        at_us: self.transport.playhead_us(),
                    })
                } else {
                    Task::none()
                }
            }
            Message::ToggleLink => {
                self.link_selection = !self.link_selection;
                Task::none()
            }
            Message::ToggleSafe => {
                self.safe_zones = !self.safe_zones;
                self.native_zoom = false;
                Task::none()
            }
            Message::ToggleZoom => {
                self.native_zoom = !self.native_zoom;
                self.safe_zones = false;
                Task::none()
            }
            Message::ToggleSnap => {
                self.snap_enabled = !self.snap_enabled;
                Task::none()
            }
            Message::OpenRecentMenu => {
                self.menu = None;
                self.gap_menu = None;
                self.panel_menu = None;
                self.open_recent_submenu_at(self.cursor_pos);
                Task::none()
            }
            Message::ResetLayout => {
                self.panel_menu = None;
                self.reset_layout();
                Task::none()
            }
            Message::FileDropped(path) => self.handle_file_dropped(path),
            #[cfg(test)]
            Message::ImportFinished {
                generation,
                path,
                result,
            } => self.handle_import_finished(
                generation,
                path,
                result,
                browser::Destination::Timeline(self.transport.playhead_us(), None),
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
            Message::SelectAsset(asset_id) => {
                self.asset_selection = Some(asset_id);
                Task::none()
            }
            Message::OpenAssetSource(asset_id) => {
                if let Some(asset) = self.snapshot.project().find_asset(&asset_id) {
                    self.open_source(asset.clone());
                }
                self.asset_selection = Some(asset_id);
                Task::none()
            }
            Message::SelectBin(bin_id) => {
                if self.browser.selected_bin.as_ref() == Some(&bin_id) {
                    self.browser.selected_bin = None;
                } else {
                    self.browser.selected_bin = Some(bin_id);
                }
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
                self.handle_still_finished(path, result)
            }
        }
    }

    fn view<'a>(&'a self) -> Element<'a, Message> {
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
            self.clear_timeline_caches();
            self.timeline_label_cache.clear();
        }
        let base = iced::widget::responsive(move |size| self.editor_view(size));
        let base = self.overlay(base.into());
        let editor = menu::arrows(self.shell_overlays(base));
        let drag_guard = canvas(browser::list::DragOverlay { app: self })
            .width(Fill)
            .height(Fill);
        let editor: Element<'_, Message> = iced::widget::stack![editor, drag_guard]
            .width(Fill)
            .height(Fill)
            .into();
        self.toast(editor)
    }

    fn editor_view<'a>(&'a self, size: iced::Size) -> Element<'a, Message> {
        let viewport =
            self.with_track_heights(self.timeline_view.viewport(self.timeline_bounds.0.max(1.0)));
        let scale = self.tokens.ui_scale;
        let metrics = editor_layout_metrics(size, scale, self.tokens.metrics.panel_gap);
        let layout = self.effective_layout(size);
        let transport_playhead = Arc::clone(&self.transport);
        let playhead: Arc<dyn Fn() -> TimeUs + Send + Sync> =
            Arc::new(move || transport_playhead.playhead_us());
        let transport_playing = Arc::clone(&self.transport);
        let is_playing: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || transport_playing.is_playing());

        let needs_redraw = self.preview_needs_redraw();
        let player_background = self
            .tokens
            .viewport_background(self.settings.lock_viewport_neutral)
            .to_iced();
        let preview_for_frame = self.preview.clone();
        let source = self.browser.source.as_ref().filter(|_| self.browser.active);
        let empty_project = source.is_none() && project_is_empty(self.snapshot.project());
        let preview_failure = self.preview_failure();
        let controller = Arc::clone(&self.preview_controller);
        let c = source.map_or(&self.snapshot.project().canvas, |src| {
            &src.snapshot.project().canvas
        });
        let preview_fps = c.fps;
        let last = source.map(browser::Source::last_frame);
        let frame_state = Arc::new(move |playhead_us: TimeUs| -> PlayerFrameState {
            let playhead_us = last.map_or(playhead_us, |end| playhead_us.min(end));
            if empty_project {
                return PlayerFrameState::Clear;
            }
            let Some(preview) = &preview_for_frame else {
                return PlayerFrameState::Clear;
            };
            match preview.frame_for_current(
                controller
                    .preview_override()
                    .and_then(|p| p.boundary_frame(preview_fps))
                    .unwrap_or(playhead_us),
            ) {
                Some(frame) => PlayerFrameState::Frame(frame),
                None => PlayerFrameState::Waiting,
            }
        });
        let player = PlayerProgram::live_state(
            frame_state,
            Arc::clone(&playhead),
            Arc::clone(&is_playing),
            Arc::clone(&needs_redraw),
            self.project_generation,
            player_background,
        );
        let transport_for_meters = Arc::clone(&self.transport);
        let meter_generation = Arc::clone(&self.meter_generation);
        let meters = MetersProgram::new(
            self.tokens.clone(),
            Arc::new(move || transport_for_meters.try_meters()),
            Arc::clone(&is_playing),
        )
        .with_generation(Arc::new(move || meter_generation.load(Ordering::Acquire)));
        let timecode = TimecodeProgram::new(
            self.tokens.clone(),
            Arc::clone(&playhead),
            Arc::clone(&is_playing),
        );

        let playhead: Arc<dyn Fn() -> TimeUs + Send + Sync> = if self.browser.active {
            let saved = self.browser.program_playhead;
            Arc::new(move || saved)
        } else {
            playhead
        };
        let toolbar = self.toolbar(size);
        let ruler_program = TimelineProgram::new(
            Arc::clone(&self.snapshot),
            self.tokens.clone(),
            viewport.clone(),
            Arc::clone(&playhead),
            Arc::clone(&is_playing),
            &self.ruler_cache,
        )
        .with_tool(self.timeline_tool)
        .with_selection(&self.selected_clips)
        .with_proxy_assets(&self.proxy_assets)
        .with_preview_controller(Arc::clone(&self.preview_controller))
        .with_redraw_needed(Arc::clone(&needs_redraw))
        .with_clip_badges(self.settings.appearance.show_clip_badges)
        .without_bounds_message()
        .with_mode(TimelineMode::RulerOnly);
        let ruler_widget: Element<'_, Message> = TimelineWidget::new(ruler_program)
            .width(Fill)
            .height(Length::Fixed(crate::timeline::RULER_HEIGHT * scale))
            .into();
        let dimensions = (c.width, c.height);
        let player_widget = shader(player.with_canvas(dimensions, self.native_zoom))
            .width(Fill)
            .height(Fill);
        let mut player_widget = iced::widget::stack![player_widget].width(Fill).height(Fill);
        if self.safe_zones {
            let ratio = c.width as f32 / c.height.max(1) as f32;
            player_widget = player_widget.push(iced::widget::responsive(move |bounds| {
                let width = bounds.width.min(bounds.height * ratio);
                let height = width / ratio;
                let guide = |factor: f32| {
                    container(space())
                        .width(width * factor)
                        .height(height * factor)
                        .style(|_| container::Style {
                            border: iced::Border {
                                color: self.tokens.ui.text_primary.to_iced().scale_alpha(0.55),
                                width: self.tokens.metrics.border_width,
                                ..Default::default()
                            },
                            ..Default::default()
                        })
                };
                container(iced::widget::stack![
                    container(guide(0.9)).center(Fill),
                    container(guide(0.8)).center(Fill)
                ])
                .center(Fill)
                .into()
            }));
        }
        if let Some(error) = preview_failure {
            let tokens = self.tokens.clone();
            let card_tokens = self.tokens.clone();
            let error_width = (280.0 * scale).max(80.0);
            let card = container(
                column![
                    canvas(PreviewErrorIcon(&self.tokens))
                        .width(Length::Fixed(28.0 * scale))
                        .height(Length::Fixed(24.0 * scale)),
                    text("Preview unavailable")
                        .size(style::FONT_CONTROL * scale)
                        .font(fonts::GEIST)
                        .color(tokens.ui.text_primary.to_iced()),
                    container(ElidedText::new(
                        error,
                        style::FONT_HUD * scale,
                        fonts::GEIST_MONO,
                        tokens.ui.text_secondary.to_iced(),
                    ))
                    .width(Length::Fixed(error_width))
                    .center_x(Length::Fixed(error_width)),
                ]
                .spacing(4.0 * scale)
                .align_x(Alignment::Center),
            )
            .padding([10.0 * scale, 14.0 * scale])
            .style(move |_| container::Style {
                background: Some(card_tokens.ui.bg_surface.to_iced().scale_alpha(0.92).into()),
                border: iced::Border {
                    color: card_tokens.ui.danger.to_iced(),
                    width: card_tokens.metrics.border_width,
                    radius: card_tokens.metrics.radius_md.into(),
                },
                ..Default::default()
            });
            player_widget = player_widget.push(container(card).center(Fill));
        }
        let viewport_tracker = Arc::clone(&self.player_viewport);
        let viewport_controller = Arc::clone(&self.preview_controller);
        let viewport_reporter = iced::widget::responsive(move |size| {
            let width = size.width.max(1.0).round() as u32;
            let height = size.height.max(1.0).round() as u32;
            let changed = if let Ok(mut guard) = viewport_tracker.lock() {
                if *guard != (width, height) {
                    *guard = (width, height);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                viewport_controller.set_viewport_size(width, height);
            }
            space().into()
        });
        let player_widget: Element<'_, Message> = container(iced::widget::stack![
            player_widget,
            viewport_reporter.width(Fill).height(Fill)
        ])
        .width(Fill)
        .height(Fill)
        .clip(true)
        .into();
        let meters_widget = canvas(meters).width(Fill).height(Fill);
        let playing = self.transport.is_playing();
        let transport_group = row![
            self.toolbar_button("|‹", Message::Seek(0)),
            self.toolbar_button("-1f", Message::StepFrame(-1)),
            self.toolbar_toggle(
                if playing { "Pause" } else { "Play" },
                playing,
                Message::TogglePlayback,
            ),
            self.toolbar_button("+1f", Message::StepFrame(1)),
            self.toolbar_toggle("Loop", self.transport.loop_enabled(), Message::ToggleLoop),
        ]
        .spacing(2. * scale)
        .align_y(Alignment::Center);
        let transport_row = row![
            transport_group,
            self.divider(),
            canvas(timecode)
                .width(Length::Fixed(109.0 * scale))
                .height(Length::Fixed(style::CONTROL_HEIGHT * scale)),
            self.toolbar_button("Still", Message::Action(Action::ExportStill)),
        ]
        .spacing(8. * scale)
        .align_y(Alignment::Center);
        let transport_panel = container(transport_row)
            .center_x(Fill)
            .center_y(32. * scale)
            .clip(true)
            .style(|_| panel_container(&self.tokens));
        let meter_title = container(
            text("dB")
                .size(10. * scale)
                .font(fonts::GEIST_MONO)
                .color(self.tokens.ui.text_muted.to_iced()),
        )
        .center_x(Fill)
        .center_y(crate::timeline::RULER_HEIGHT * scale);
        let meters_panel = container(column![meter_title, meters_widget])
            .width(metrics.meter_width)
            .height(Fill)
            .clip(true)
            .style(|_| panel_container(&self.tokens));
        let tool_button = |tool: TimelineTool| {
            let label = match tool {
                TimelineTool::Razor => "Razor",
                TimelineTool::Move => "Select",
            };
            self.segment_button(
                label,
                self.timeline_tool == tool,
                Message::SetTimelineTool(tool),
            )
        };
        let timeline_controls_inner = container(
            row![
                self.segment(
                    row![
                        tool_button(TimelineTool::Move),
                        tool_button(TimelineTool::Razor),
                    ]
                    .spacing(scale)
                    .align_y(Alignment::Center)
                    .into()
                ),
                self.divider(),
                self.toolbar_toggle("Snap", self.snap_enabled, Message::ToggleSnap),
                self.toolbar_toggle("Link", self.link_selection, Message::ToggleLink),
                self.divider(),
                self.control_button(
                    "Split",
                    false,
                    self.primary_selected_clip().is_some(),
                    Message::SplitSelected
                ),
                space::horizontal(),
                row![
                    self.compact_button("-", false, Message::TimelineZoomOut),
                    self.compact_button("+", false, Message::TimelineZoomIn),
                    self.compact_button("Fit", false, Message::TimelineFit),
                ]
                .spacing(4.0 * scale)
                .align_y(Alignment::Center),
            ]
            .spacing(6.0 * scale)
            .align_y(Alignment::Center)
            .width(Fill),
        )
        .width(Fill)
        .padding([0., 6. * scale])
        .center_y(28. * scale)
        .clip(true)
        .style({
            let tokens = self.tokens.clone();
            move |_theme| panel_container(&tokens)
        });
        let timeline_controls = menu::right_click_area(0.0, timeline_controls_inner, |point| {
            Message::PanelMenu(point, PanelKind::Timeline)
        });
        let program_bar = container(
            row![
                self.toolbar_toggle(
                    "Source",
                    self.browser.active,
                    Message::Browser(browser::Event::Program(true))
                ),
                self.toolbar_toggle(
                    "Program",
                    !self.browser.active,
                    Message::Browser(browser::Event::Program(false))
                ),
                space::horizontal(),
                self.toolbar_toggle("Safe zones", self.safe_zones, Message::ToggleSafe),
                self.toolbar_toggle(
                    if self.native_zoom {
                        "100%"
                    } else {
                        "Fit to frame"
                    },
                    self.native_zoom,
                    Message::ToggleZoom
                )
            ]
            .align_y(Alignment::Center),
        )
        .padding([0., 8. * scale])
        .center_y(28. * scale)
        .width(Fill)
        .clip(true)
        .style(|_| panel_container(&self.tokens));
        let transport_panel: Element<'_, Message> = match source {
            Some(src) => self.source_controls(src),
            None => transport_panel.into(),
        };
        let player_widget: Element<'_, Message> = match source.and_then(|src| self.audio_view(src))
        {
            Some(audio) => container(audio).width(Fill).height(Fill).clip(true).into(),
            None => player_widget,
        };
        #[cfg(test)]
        let player_widget: Element<'_, Message> =
            Element::new(browser::Tagged::<browser::PlayerTag>::new(player_widget));
        #[cfg(test)]
        let transport_panel: Element<'_, Message> = Element::new(browser::Tagged::<
            browser::SourceControlsTag,
        >::new(transport_panel));
        let mut center_column = column![program_bar, player_widget, transport_panel];
        if let Some(canvas) = self.match_banner.as_ref() {
            let summary = importing::canvas_summary(canvas);
            center_column = center_column.push(
                container(
                    row![
                        text(format!("Match canvas to first clip? {summary}"))
                            .size(style::FONT_HUD * scale)
                            .font(fonts::GEIST_MONO)
                            .color(self.tokens.ui.text_primary.to_iced())
                            .width(Fill),
                        self.compact_button("Match Canvas", true, Message::MatchFirstClip),
                        self.compact_button("Keep Current", false, Message::DismissMatchBanner),
                    ]
                    .spacing(6.0 * scale)
                    .align_y(Alignment::Center),
                )
                .width(Fill)
                .padding([4.0 * scale, 6.0 * scale])
                .style({
                    let tokens = self.tokens.clone();
                    move |_| container::Style {
                        background: Some(tokens.ui.bg_surface.to_iced().into()),
                        border: iced::Border {
                            color: tokens.ui.warning.to_iced(),
                            width: tokens.metrics.border_width,
                            radius: tokens.metrics.radius_sm.into(),
                        },
                        ..container::Style::default()
                    }
                }),
            );
        }
        let header_width = self.headers_width();
        let tracks_height = (self
            .snapshot
            .project()
            .timeline
            .tracks
            .iter()
            .map(|track| self.track_height(&track.id))
            .sum::<f32>()
            * scale)
            .max(150. * scale);
        let ruler_height = crate::timeline::RULER_HEIGHT * scale;
        let fixed_header_cell: Element<'_, Message> = container(
            canvas(TimecodeProgram::new(
                self.tokens.clone(),
                Arc::clone(&playhead),
                Arc::clone(&is_playing),
            ))
            .width(128. * scale)
            .height(ruler_height),
        )
        .padding([0., 6. * scale])
        .width(header_width)
        .height(ruler_height)
        .clip(true)
        .style(|_| panel_container(&self.tokens))
        .into();
        let top_strip: Element<'_, Message> = row![fixed_header_cell, ruler_widget]
            .width(Fill)
            .height(Length::Fixed(ruler_height))
            .into();
        let footer: Element<'_, Message> = container(self.headers_footer())
            .width(Length::Fixed(header_width))
            .into();
        let footer_row: Element<'_, Message> =
            container(row![footer, space::horizontal()].align_y(Alignment::Center))
                .clip(true)
                .width(Fill)
                .style(|_| panel_container(&self.tokens))
                .into();
        let tracks_scroll = iced::widget::responsive(move |size| {
            let timeline = TimelineProgram::new(
                Arc::clone(&self.snapshot),
                self.tokens.clone(),
                viewport.clone(),
                Arc::clone(&playhead),
                Arc::clone(&is_playing),
                &self.timeline_cache,
            )
            .with_tool(self.timeline_tool)
            .with_selection(&self.selected_clips)
            .with_proxy_assets(&self.proxy_assets)
            .with_label_cache(&self.timeline_label_cache)
            .with_media(Arc::clone(&self.timeline_media))
            .with_preview_controller(Arc::clone(&self.preview_controller))
            .with_redraw_needed(Arc::clone(&needs_redraw))
            .with_clip_badges(self.settings.appearance.show_clip_badges)
            .with_mode(TimelineMode::TracksOnly);
            let timeline_widget: Element<'_, Message> = TimelineWidget::new(timeline)
                .width(Fill)
                .height(Fill)
                .into();
            container(
                iced::widget::scrollable(
                    row![
                        self.headers(),
                        container(iced::widget::stack![
                            timeline_widget,
                            canvas(browser::DropTarget(self, false))
                                .width(Fill)
                                .height(Fill)
                        ])
                        .width(Fill)
                        .height(Fill)
                        .clip(true)
                    ]
                    .height(Length::Fixed(tracks_height.max(size.height))),
                )
                .id("timeline-tracks")
                .width(Fill)
                .height(Fill),
            )
            .width(Fill)
            .height(Fill)
            .clip(true)
            .into()
        });
        let timeline_area: Element<'_, Message> = row![
            column![top_strip, tracks_scroll, footer_row]
                .clip(true)
                .width(Fill)
                .height(Fill),
            container(space())
                .width(self.tokens.metrics.border_width)
                .height(Fill)
                .style(|_| container::Style {
                    background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                    ..Default::default()
                }),
            meters_panel,
        ]
        .width(Fill)
        .height(Length::Fixed(layout.timeline_height_px * scale))
        .into();
        #[cfg(test)]
        let timeline_area: Element<'_, Message> = Element::new(browser::Tagged::<
            browser::TimelineAreaTag,
        >::new(timeline_area));
        let logical_width = size.width / scale.max(0.01);
        let logical_height = size.height / scale.max(0.01);
        let (max_left, _, _) = crate::clamp_layout_values(
            logical_width,
            logical_height,
            1_000_000.0,
            layout.inspector_width_px,
            layout.timeline_height_px,
        );
        let (_, max_inspector, _) = crate::clamp_layout_values(
            logical_width,
            logical_height,
            layout.left_width_px,
            1_000_000.0,
            layout.timeline_height_px,
        );
        let (_, _, max_timeline) = crate::clamp_layout_values(
            logical_width,
            logical_height,
            layout.left_width_px,
            layout.inspector_width_px,
            1_000_000.0,
        );
        let mut mid_row = row![].width(Fill).height(Fill).align_y(Alignment::Start);
        if !layout.left_collapsed {
            mid_row = mid_row
                .push(
                    container(self.left_panel(&layout))
                        .clip(true)
                        .width(Length::Fixed(layout.left_width_px * scale))
                        .height(Fill),
                )
                .push(self.splitter_handle(
                    SplitterKind::LeftWidth,
                    panels::SplitterOrientation::Vertical,
                    layout.left_width_px,
                    crate::MIN_LEFT_WIDTH_PX,
                    max_left,
                ));
        }
        mid_row = mid_row.push(
            container(center_column)
                .clip(true)
                .width(Fill)
                .height(Fill)
                .style({
                    let tokens = self.tokens.clone();
                    move |_| panel_container(&tokens)
                }),
        );
        if !layout.inspector_collapsed {
            mid_row = mid_row
                .push(self.splitter_handle(
                    SplitterKind::InspectorWidth,
                    panels::SplitterOrientation::Vertical,
                    layout.inspector_width_px,
                    crate::MIN_INSPECTOR_WIDTH_PX,
                    max_inspector,
                ))
                .push(
                    container(self.inspector_panel(&layout))
                        .clip(true)
                        .width(Length::Fixed(layout.inspector_width_px * scale))
                        .height(Fill),
                );
        }
        let seam = || space().height(self.tokens.metrics.border_width).width(Fill);
        let mut content = column![toolbar, seam(), mid_row];
        if !layout.timeline_collapsed {
            content = content
                .push(self.splitter_handle(
                    SplitterKind::TimelineHeight,
                    panels::SplitterOrientation::Horizontal,
                    layout.timeline_height_px,
                    crate::MIN_TIMELINE_HEIGHT_PX,
                    max_timeline,
                ))
                .push(timeline_controls)
                .push(seam())
                .push(timeline_area);
        }
        container(content.push(seam()).push(self.status_bar()))
            .clip(true)
            .width(Fill)
            .height(Fill)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                ..Default::default()
            })
            .into()
    }
    fn preview_failure(&self) -> Option<String> {
        if let Some(error) = self
            .preview_error
            .as_ref()
            .filter(|error| !error.is_empty())
        {
            return Some(error.clone());
        }
        self.preview
            .as_ref()
            .and_then(|preview| preview.current_error())
            .filter(|error| !error.is_empty())
    }

    fn status_line(&self) -> Option<(String, bool)> {
        if let Some(error) = self.preview_failure() {
            return Some((error, true));
        }
        let status = self.transport.status_text();
        (!status.is_empty()).then_some((status, false))
    }

    fn status_widget<'a>(&'a self, scale: f32) -> Element<'a, Message> {
        let Some((label, is_error)) = self.status_line() else {
            return space::horizontal().into();
        };
        let color = if is_error {
            self.tokens.ui.danger.to_iced()
        } else {
            self.tokens.ui.text_secondary.to_iced()
        };
        container(
            ElidedText::new(label, style::FONT_HUD * scale, fonts::GEIST_MONO, color).with_tooltip(
                elided::TooltipConfig::new(
                    fonts::GEIST_MONO,
                    style::FONT_HUD * scale,
                    self.tokens.ui.text_primary.to_iced(),
                    style::tooltip_box(&self.tokens),
                    4.0 * scale,
                    4.0 * scale,
                ),
            ),
        )
        .width(Fill)
        .height(Length::Fixed(style::COMPACT_HEIGHT * scale))
        .align_y(Alignment::Center)
        .into()
    }

    fn history_button(&self, msg: Message, enabled: bool) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let color = if enabled {
            self.tokens.ui.text_primary
        } else {
            self.tokens.ui.text_muted
        };
        button(
            container(
                canvas(panels::HistoryIcon(
                    matches!(msg, Message::Redo),
                    color.to_iced(),
                ))
                .width(14. * s)
                .height(14. * s),
            )
            .center(Fill),
        )
        .width(style::CONTROL_HEIGHT * s)
        .height(style::CONTROL_HEIGHT * s)
        .padding(0)
        .on_press_maybe(enabled.then_some(msg))
        .style(|_, st| button_ghost(&self.tokens, st))
        .into()
    }
    fn toolbar_button<'a>(&'a self, label: &'a str, msg: Message) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        button(style::button_label(
            label,
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::CONTROL_HEIGHT * s))
        .padding([0., 7. * s])
        .on_press(msg)
        .style(|_, status| button_ghost(&self.tokens, status))
        .into()
    }
    fn top_menu_button(&self, menu: TopMenu) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let tokens = self.tokens.clone();
        let active = self.active_menu == Some(menu);
        let button = button(style::button_label(
            menu.label(),
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::CONTROL_HEIGHT * s))
        .padding([0., 7. * s])
        .on_press(Message::TopMenu(menu))
        .style(move |_, status| {
            if active {
                button_ghost(&tokens, button::Status::Hovered)
            } else {
                button_ghost(&tokens, status)
            }
        });
        if self.active_menu.is_some() {
            iced::widget::mouse_area(button)
                .on_enter(Message::TopMenuHover(menu))
                .into()
        } else {
            button.into()
        }
    }
    fn toolbar_toggle<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        button(style::button_label(
            label,
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::CONTROL_HEIGHT * s))
        .padding([0., 7. * s])
        .on_press(msg)
        .style(move |_, status| style::button_toggle(&self.tokens, active, status))
        .into()
    }
    fn segment_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        button(style::button_label(
            label,
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::CONTROL_HEIGHT * s))
        .padding([0., 6. * s])
        .on_press(msg)
        .style(move |_, status| style::button_segment(&self.tokens, active, status))
        .into()
    }
    fn control_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        enabled: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let modal = matches!(
            label,
            "Cancel"
                | "Apply"
                | "Open…"
                | "New Project"
                | "Save"
                | "Don't Save"
                | "Whole Timeline"
                | "Close"
        );
        button(style::button_label(
            label,
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(
            if modal {
                style::MODAL_HEIGHT
            } else {
                style::CONTROL_HEIGHT
            } * s,
        ))
        .padding([0., 10. * s])
        .on_press_maybe(enabled.then_some(msg))
        .style(move |_, status| {
            if active && matches!(label, "New Project" | "Save" | "Apply" | "Export") {
                button_primary(&self.tokens, status)
            } else if modal {
                style::button_secondary(&self.tokens, status)
            } else if active {
                style::button_segment(&self.tokens, true, status)
            } else {
                button_ghost(&self.tokens, status)
            }
        })
        .into()
    }

    fn toolbar(&self, size: iced::Size) -> Element<'_, Message> {
        let tokens = self.tokens.clone();
        let scale = tokens.ui_scale;
        let full_title = self.snapshot.project().metadata.name.clone();
        let dirty = self.is_project_dirty();
        let status_label = if dirty { "Unsaved" } else { "Saved" };
        let status_color = if dirty {
            tokens.ui.warning.to_iced()
        } else {
            tokens.ui.text_muted.to_iced()
        };
        let title_cap = if size.width <= 640.0 {
            (size.width * 0.10).max(28.0)
        } else {
            184.0 * scale
        };
        let title = button(
            container(
                container(
                    row![
                        ElidedText::new(
                            full_title,
                            style::FONT_PRIMARY * scale,
                            fonts::GEIST,
                            tokens.ui.text_primary.to_iced(),
                        )
                        .with_tooltip(elided::TooltipConfig::new(
                            fonts::GEIST,
                            style::FONT_PRIMARY * scale,
                            tokens.ui.text_primary.to_iced(),
                            style::tooltip_box(&tokens),
                            4.0 * scale,
                            4.0 * scale,
                        )),
                        text(status_label)
                            .size(style::FONT_HUD * scale)
                            .font(fonts::GEIST_MONO)
                            .color(status_color),
                    ]
                    .spacing(6.0 * scale)
                    .align_y(Alignment::Center),
                )
                .width(Length::Shrink)
                .max_width(title_cap)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center),
            )
            .width(Length::Shrink)
            .height(Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
        )
        .width(Length::Shrink)
        .height(Length::Fixed(style::CONTROL_HEIGHT * scale))
        .padding([0., 10. * scale])
        .on_press(Message::OpenProjectSettings)
        .style(|_, st| button_ghost(&self.tokens, st));
        let narrow = size.width / scale < 810.;
        let mut left = row![
            self.top_menu_button(TopMenu::File),
            self.top_menu_button(TopMenu::Edit),
            self.top_menu_button(TopMenu::View)
        ]
        .spacing(3. * scale)
        .align_y(Alignment::Center);
        if !narrow {
            left = left
                .push(self.history_button(Message::Undo, self.can_undo()))
                .push(self.history_button(Message::Redo, self.can_redo()));
        }
        let mut right = row![].align_y(Alignment::Center).spacing(5. * scale);
        if !narrow {
            let mut scales = row![].spacing(scale);
            for option in PREVIEW_SCALES {
                scales = scales.push(self.segment_button(
                    scale_label(option),
                    option == self.preview_scale,
                    Message::SetPreviewScale(option),
                ));
            }
            right = right.push(self.segment(scales.into()));
            for (name, kind, shown) in [
                ("Left", PanelKind::Left, !self.layout.left_collapsed),
                (
                    "Timeline",
                    PanelKind::Timeline,
                    !self.layout.timeline_collapsed,
                ),
                (
                    "Inspector",
                    PanelKind::Inspector,
                    !self.layout.inspector_collapsed,
                ),
            ] {
                let icon = canvas(panels::DockIcon(
                    kind,
                    if shown {
                        tokens.ui.text_primary
                    } else {
                        tokens.ui.text_muted
                    }
                    .to_iced(),
                    scale,
                ))
                .width(18. * scale)
                .height(18. * scale);
                let toggle = button(container(icon).center(Fill))
                    .width(Length::Fixed(style::CONTROL_HEIGHT * scale))
                    .height(Length::Fixed(style::CONTROL_HEIGHT * scale))
                    .padding(0)
                    .on_press(Message::TogglePanel(kind))
                    .style(move |_, st| style::button_toggle(&self.tokens, shown, st));
                right = right.push(
                    iced::widget::tooltip(
                        toggle,
                        text(name).size(11. * scale),
                        iced::widget::tooltip::Position::Bottom,
                    )
                    .style(|_| style::tooltip_box(&self.tokens)),
                );
            }
        }
        right =
            right.push(self.control_button("Export", true, true, Message::Action(Action::Export)));
        container(
            row![
                container(left).width(Fill).clip(true),
                title,
                container(right).align_right(Fill).clip(true)
            ]
            .align_y(Alignment::Center),
        )
        .center_y(36. * scale)
        .padding([0., 6. * scale])
        .width(Fill)
        .clip(true)
        .style(|_| panel_container(&self.tokens))
        .into()
    }
    fn divider(&self) -> Element<'_, Message> {
        container(space())
            .width(self.tokens.metrics.border_width)
            .height(12. * self.tokens.ui_scale)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                ..Default::default()
            })
            .into()
    }
    fn segment<'a>(&'a self, items: Element<'a, Message>) -> Element<'a, Message> {
        container(items)
            .padding(2. * self.tokens.ui_scale)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.bg_base.to_iced().into()),
                ..style::card_surface(&self.tokens)
            })
            .into()
    }
    fn status_bar(&self) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let c = &self.snapshot.project().canvas;
        let gpu = self.gpu_slot.current().map_or_else(
            || "GPU: …".to_owned(),
            |ctx| format!("GPU: {} ({:?})", ctx.info().name, ctx.info().backend),
        );
        let label = |value: String| {
            text(value)
                .font(fonts::GEIST_MONO)
                .size(10. * s)
                .wrapping(text::Wrapping::None)
                .color(self.tokens.ui.text_secondary.to_iced())
        };
        let mut bar = row![
            label(format!("{}×{}", c.width, c.height)),
            label(format!("{} fps", crate::format::fps(c.fps))),
            self.divider(),
            self.status_widget(s)
        ]
        .spacing(8. * s)
        .align_y(Alignment::Center);
        if self.viewport_size.width > 800. * s {
            let (peaks, thumbs) = self.timeline_media.pending_counts();
            bar = bar
                .push(self.divider())
                .push(label(gpu))
                .push(self.divider())
                .push(label("MCP: offline".into()))
                .push(self.divider())
                .push(label(format!("Jobs: {}", peaks + thumbs)));
        }
        container(bar)
            .padding([0., 8. * s])
            .center_y(22. * s)
            .width(Fill)
            .clip(true)
            .style(|_| panel_container(&self.tokens))
            .into()
    }

    fn theme(&self) -> Theme {
        iced_theme(&self.tokens)
    }

    fn subscription(&self) -> Subscription<Message> {
        let window_open = iced::window::open_events().map(Message::WindowOpened);
        let window_close = iced::window::close_requests().map(|_| Message::CloseRequested);
        let window_resize =
            iced::window::resize_events().map(|(_, size)| Message::WindowResized(size));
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
        let cards_events = if matches!(
            self.layout.active_left_tab,
            LeftTab::Explorer | LeftTab::Media
        ) || self.browser.active
        {
            browser_cards_event_subscription(Arc::clone(&self.browser.cards))
        } else {
            Subscription::none()
        };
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
        let top_menu_cursor = if self.active_menu.is_some() {
            iced::event::listen_with(|event, _, _| {
                if let iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) = event {
                    Some(Message::TopMenuCursor(position))
                } else {
                    None
                }
            })
        } else {
            Subscription::none()
        };
        Subscription::batch([
            if self.layout.active_left_tab == LeftTab::Explorer {
                self.browser.watcher()
            } else {
                Subscription::none()
            },
            if self.toast_ticks > 0 && !self.toast_hover {
                iced::time::every(Duration::from_millis(100)).map(|_| Message::ToastTick)
            } else {
                Subscription::none()
            },
            iced::event::listen_with(runtime_event_message),
            window_open,
            window_close,
            window_resize,
            color_space,
            transport_events,
            media_events,
            cards_events,
            system_fonts_scan,
            system_fonts_events,
            device_lost,
            top_menu_cursor,
        ])
    }
}

fn runtime_event_message(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    if let iced::Event::Window(iced::window::Event::FileDropped(path)) = &event {
        return Some(Message::FileDropped(path.clone()));
    }
    if status == iced::event::Status::Ignored {
        actions::shortcut(event)
    } else {
        None
    }
}

#[derive(Clone)]
struct TransportSubscriptionKey(Arc<Transport>);

impl std::hash::Hash for TransportSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TransportStreamEvent {
    Playback(TransportPlaybackEvent),
    Status,
}

type TransportEventStream =
    std::pin::Pin<Box<dyn iced::futures::Stream<Item = TransportStreamEvent> + Send + 'static>>;

fn transport_event_stream(key: &TransportSubscriptionKey) -> TransportEventStream {
    let weak = Arc::downgrade(&key.0);
    let initial_generation = key.0.status_generation();
    Box::pin(iced::futures::stream::unfold(
        (weak, initial_generation),
        |(weak, seen_generation)| async move {
            loop {
                let transport = weak.upgrade()?;
                if let Some(envelope) = transport.try_tagged_playback_event() {
                    let item = TransportPlaybackEvent::from_envelope(envelope);
                    drop(transport);
                    return Some((
                        TransportStreamEvent::Playback(item),
                        (weak, seen_generation),
                    ));
                }
                if let Some(item) = transport.take_silent_end_event() {
                    drop(transport);
                    return Some((
                        TransportStreamEvent::Playback(item),
                        (weak, seen_generation),
                    ));
                }
                if let Some(item) = transport.take_worker_stopped_event() {
                    drop(transport);
                    return Some((
                        TransportStreamEvent::Playback(item),
                        (weak, seen_generation),
                    ));
                }
                let generation = transport.status_generation();
                if generation != seen_generation {
                    drop(transport);
                    return Some((TransportStreamEvent::Status, (weak, generation)));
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
        },
    ))
}

fn transport_event_subscription(transport: Arc<Transport>) -> Subscription<Message> {
    Subscription::run_with(TransportSubscriptionKey(transport), transport_event_stream).map(
        |event| match event {
            TransportStreamEvent::Playback(event) => Message::TransportEvent(event),
            TransportStreamEvent::Status => Message::TransportStatus,
        },
    )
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
struct BrowserCardsSubscriptionKey(Arc<browser::BrowserCardsService>);

impl std::hash::Hash for BrowserCardsSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

fn browser_cards_event_stream(key: &BrowserCardsSubscriptionKey) -> TimelineMediaEventStream {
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

fn browser_cards_event_subscription(
    service: Arc<browser::BrowserCardsService>,
) -> Subscription<Message> {
    Subscription::run_with(
        BrowserCardsSubscriptionKey(service),
        browser_cards_event_stream,
    )
    .map(|()| Message::Browser(browser::Event::CardsReady))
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
            app.enable_default_persistence();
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
    .exit_on_close_request(false)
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
    let settings = crate::settings::load_or_default();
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
mod tests_34b;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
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
        Action, App, EditorOptions, Message, TransportSubscriptionKey, scale_label,
        transport_event_stream,
    };
    use crate::preview_control::{ActiveInteractiveEdit, InteractiveEditKind, SCRUB_DEBOUNCE};
    use crate::settings::Settings;
    use crate::theme::{HexColor, ThemeOverrides, ThemeRegistry};
    use crate::timeline::{
        MIN_VIEW_SPAN_US, TimelineProgram, TimelineState, TimelineTool, TimelineView,
        TimelineViewport, TimelineWidget, scrub_time_us, timeline_bound_us,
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

    fn paused_preview_request(
        app: &App,
        playhead_us: TimeUs,
        preview_override: Option<PreviewOverride>,
    ) -> kerframe_render::PreviewRequest {
        let snapshot = app.snapshot();
        kerframe_render::PreviewRequest {
            viewport_width: snapshot.project().canvas.width,
            viewport_height: snapshot.project().canvas.height,
            snapshot,
            playhead_us,
            preview_scale: app.preview_scale(),
            preview_override,
            interactive_scrub: false,
        }
    }

    pub(super) fn test_app_with_project(
        project: Project,
    ) -> Result<App, Box<dyn std::error::Error>> {
        App::try_from_editor_options(
            EditorOptions {
                project,
                project_dir: None,
                project_path: None,
                playback: None,
                playback_error: Some("test audio disabled".to_owned()),
            },
            Settings::default(),
            ThemeRegistry::builtin(),
        )
        .map_err(Into::into)
    }

    #[test]
    fn shrink_buttons_leave_room_for_siblings() -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::{layout, renderer::Headless, widget::Tree};
        let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let renderer = pollster::block_on(iced::Renderer::new(
            iced::Font::DEFAULT,
            iced::Pixels(14.),
            Some("tiny-skia"),
        ))
        .ok_or("missing renderer")?;
        let mut row: iced::Element<'_, Message> = iced::widget::row![
            app.control_button("Play", false, true, Message::TogglePlayback),
            app.compact_button("Lock", false, Message::TogglePlayback),
            app.control_button("Loop", false, true, Message::ToggleLoop)
        ]
        .into();
        let mut tree = Tree::new(&row);
        let node = row.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, iced::Size::new(400., 60.)),
        );
        assert_eq!(node.children().len(), 3);
        for child in node.children() {
            let b = child.bounds();
            assert!(
                b.width > 10. && b.width < 130. && b.x + b.width <= 400.,
                "{b:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn scrolled_tracks_and_headers_publish_window_menu_coordinates()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::{layout, renderer::Headless, widget::Tree};
        let renderer = pollster::block_on(iced::Renderer::new(
            iced::Font::DEFAULT,
            iced::Pixels(14.),
            Some("tiny-skia"),
        ))
        .ok_or("missing renderer")?;
        let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let cache = canvas::Cache::new();
        let widget = TimelineWidget::<Message>::new(
            timeline_program(&app, &cache).with_mode(crate::timeline::TimelineMode::TracksOnly),
        );
        let bounds = Rectangle {
            x: 200.,
            y: 100.,
            width: 600.,
            height: 500.,
        };
        let clip = Rectangle {
            y: 220.,
            height: 160.,
            ..bounds
        };
        let header = super::menu::right_click_area(112., iced::widget::text("V3"), |p| {
            Message::Menu(p, None, None, 0)
        });
        for (mut element, rect) in [
            (iced::Element::from(widget), bounds),
            (
                header,
                Rectangle {
                    y: 212.,
                    height: 56.,
                    ..bounds
                },
            ),
        ] {
            let mut messages = Vec::new();
            let mut tree = Tree::new(&element);
            let node = element
                .as_widget_mut()
                .layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(rect.size(), rect.size()),
                )
                .move_to(rect.position());
            for y in [215., 250.] {
                element.as_widget_mut().update(
                    &mut tree,
                    &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
                    layout::Layout::new(&node),
                    mouse::Cursor::Available(Point::new(320., y)),
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut iced::advanced::Shell::new(&mut messages),
                    &clip,
                );
            }
            assert!(
                matches!(messages.as_slice(), [Message::Menu(point, ..)] if *point == Point::new(320., 130.))
            );
        }
        Ok(())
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
                project_path: None,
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
        assert!(!app.preview_controller.is_interactive_scrub());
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
        let first_generation = app.preview_controller.scrub_generation();
        let _ = app.update(Message::Seek(2_000_000));
        let second_generation = app.preview_controller.scrub_generation();
        assert_ne!(first_generation, second_generation);
        assert!(app.preview_controller.is_interactive_scrub());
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

        // A further rapid seek reschedules the single debounce timer and invalidates the old one.
        let _ = app.update(Message::Seek(2_500_000));
        let latest_generation = app.preview_controller.scrub_generation();
        assert_ne!(second_generation, latest_generation);
        assert!(app.preview_controller.has_pending_scrub_debounce());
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
        assert!(!app.preview_controller.is_interactive_scrub());
        assert!(!app.preview_controller.has_pending_scrub_debounce());
        Ok(())
    }

    #[test]
    fn preview_controller_debounce_runs_without_app_messages_and_cancels_on_reset()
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

        let _ = app.update(Message::Seek(1_000_000));
        let _ = app.update(Message::Seek(1_100_000));
        let stale_generation = app.preview_controller.scrub_generation();
        let _ = app.update(Message::Seek(1_250_000));
        assert_ne!(
            stale_generation,
            app.preview_controller.scrub_generation(),
            "new movement invalidates the previous timer generation"
        );
        assert!(app.preview_controller.has_pending_scrub_debounce());
        let final_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: 1_250_000,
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
            "the controller timer must submit the final exact frame without an App message"
        );
        assert!(!app.preview_controller.has_pending_scrub_debounce());

        // Cancelling a pending debounce leaves no timer and no late exact request.
        let _ = app.update(Message::Seek(2_000_000));
        let _ = app.update(Message::Seek(2_100_000));
        assert!(app.preview_controller.has_pending_scrub_debounce());
        let interactive_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: 2_100_000,
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: true,
        };
        assert!(
            renderer
                .wait_for_request(&interactive_request, Duration::from_secs(2))
                .is_some(),
            "interactive downscaled frame is ready before cancellation"
        );
        app.preview_controller.reset_scrub();
        assert!(!app.preview_controller.has_pending_scrub_debounce());
        assert!(!app.preview_controller.is_interactive_scrub());
        let rendered_before = renderer.rendered_count();
        std::thread::sleep(SCRUB_DEBOUNCE + Duration::from_millis(20));
        assert_eq!(
            renderer.rendered_count(),
            rendered_before,
            "cancelled timer must not render a stale final frame"
        );
        assert!(!app.preview_controller.has_pending_scrub_debounce());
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
            app.preview_controller.reset_scrub();
            let _ = app.update(Message::Seek(1_000_000));
            let _ = app.update(Message::Seek(1_100_000));
            assert!(app.preview_controller.is_interactive_scrub());
            assert!(app.preview_controller.has_pending_scrub_debounce());
        };

        // Immediate Play cancels scrub and the pending debounce, rendering exact playback.
        enter_scrub(&mut app);
        let _ = app.update(Message::TogglePlayback);
        assert!(app.transport().is_playing());
        assert!(!app.preview_controller.is_interactive_scrub());
        assert!(!app.preview_controller.has_pending_scrub_debounce());
        let _ = app.update(Message::TogglePlayback);

        // StepFrame cancels scrub.
        enter_scrub(&mut app);
        let _ = app.update(Message::StepFrame(1));
        assert!(!app.preview_controller.is_interactive_scrub());
        assert!(!app.preview_controller.has_pending_scrub_debounce());

        // Scale change cancels scrub and uses the new exact scale.
        enter_scrub(&mut app);
        let _ = app.update(Message::SetPreviewScale(PreviewScale::Half));
        assert!(!app.preview_controller.is_interactive_scrub());
        assert_eq!(app.preview_scale(), PreviewScale::Half);
        assert!(!app.preview_controller.has_pending_scrub_debounce());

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
        assert!(!app.preview_controller.is_interactive_scrub());
        assert!(!app.preview_controller.has_pending_scrub_debounce());
        enter_scrub(&mut app);
        let _ = app.update(Message::Redo);
        assert!(!app.preview_controller.is_interactive_scrub());
        assert!(!app.preview_controller.has_pending_scrub_debounce());

        // A cancelled scrub leaves no timer behind.
        enter_scrub(&mut app);
        let _ = app.update(Message::TogglePlayback);
        let _ = app.update(Message::TogglePlayback);
        assert!(!app.preview_controller.has_pending_scrub_debounce());
        assert!(!app.preview_controller.is_interactive_scrub());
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
        let placement = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: 2_200_000,
        };
        let snapshot = app.snapshot();
        let token = app.preview_controller.begin_interactive_edit(
            InteractiveEditKind::MoveClip,
            snapshot.identity(),
            snapshot.revision(),
        );
        app.preview_controller
            .move_preview(token, Some(placement.clone()));
        app.preview_controller.reset_scrub();
        let _ = app.update(Message::Seek(1_500_000));
        let _ = app.update(Message::Seek(1_600_000));
        assert!(app.preview_controller.is_interactive_scrub());
        let scrub_request = app.preview_request();
        assert_eq!(scrub_request.preview_override, Some(placement.clone()));
        assert!(scrub_request.interactive_scrub);
        let final_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: 1_600_000,
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: Some(placement),
            interactive_scrub: false,
        };
        assert!(
            renderer
                .wait_for_request(&final_request, Duration::from_secs(2))
                .is_some(),
            "final debounce request must preserve the transient override"
        );
        assert!(!app.preview_request().interactive_scrub);
        app.preview_controller.finish_move_edit(token, true);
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
                project_path: None,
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
                project_path: None,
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
        assert!(
            app.transport()
                .apply_playback_event(kerframe_audio::PlaybackEvent::EndOfInput)
        );
        assert_eq!(app.transport().status_text(), "End of input");
        app.transport().seek(100_000);
        assert!(
            app.transport()
                .status_text()
                .contains("Audio unavailable: deferred device unavailable"),
            "seek back must restore the unavailable status, not a generic ready fallback"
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
        let super::TransportStreamEvent::Playback(item) = item else {
            return Err("expected playback event".into());
        };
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
        let viewport = app.timeline_viewport(1.0);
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
        .with_selection(&app.selected_clips)
        .with_proxy_assets(&app.proxy_assets)
        .with_preview_controller(Arc::clone(&app.preview_controller))
        .with_redraw_needed(app.preview_needs_redraw())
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
        assert_eq!(app.timeline_tool(), TimelineTool::Move);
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
        assert_eq!(app.timeline_tool(), TimelineTool::Move);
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
        let track0_y = bounds.y + 106.0;
        let track1_y = bounds.y + 50.0;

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
        assert_eq!(app.engine.undo_depth(), 1);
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
        assert_eq!(app.snapshot().revision(), 1);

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
        assert_eq!(app.snapshot().revision(), 5);

        let ruler_y = bounds.y + 10.0;
        let program = timeline_program(&app, &cache);
        let ruler_point = Point::new(bounds.x + viewport.time_to_x(1_500_000), ruler_y);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, ruler_point).ok_or("ruler press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(app.transport().playhead_us(), 1_500_000);
        assert_eq!(app.snapshot().revision(), 5);
        let release = canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        let (message, status) = timeline_mouse_update(
            &program,
            &mut state,
            &release,
            bounds,
            Point::new(bounds.x + viewport.time_to_x(3_000_000), ruler_y),
        )
        .ok_or("ruler release")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(app.transport().playhead_us(), 3_000_000);

        let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
        assert_eq!(app.timeline_tool(), TimelineTool::Move);
        let mut state = TimelineState::default();
        let program = timeline_program(&app, &cache);
        let point = Point::new(bounds.x + viewport.time_to_x(500_000), ruler_y);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<Message>>::mouse_interaction(
                &program,
                &state,
                bounds,
                mouse::Cursor::Available(point),
            ),
            mouse::Interaction::ResizingHorizontally
        );
        let (message, status) =
            timeline_press(&program, &mut state, bounds, point).ok_or("scrub press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(app.transport().playhead_us(), 500_000);
        assert_eq!(app.snapshot().revision(), 5);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<Message>>::mouse_interaction(
                &program,
                &state,
                bounds,
                mouse::Cursor::Available(point),
            ),
            mouse::Interaction::ResizingHorizontally
        );
        Ok(())
    }

    #[test]
    fn middle_drag_coalesces_pointer_motion() -> Result<(), Box<dyn std::error::Error>> {
        let app = test_app_with_project(widget_project())?;
        let cache = canvas::Cache::new();
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let bounds = widget_bounds();
        let start = Point::new(120., 70.);
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let mut send = |event, point| {
            timeline_mouse_update(&program, &mut state, &event, bounds, point).and_then(|v| v.0)
        };
        assert!(
            send(
                canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Middle)),
                start
            )
            .is_none()
        );
        for x in [125., 133., 145.] {
            let position = Point::new(x, 70.);
            assert!(
                send(
                    canvas::Event::Mouse(mouse::Event::CursorMoved { position }),
                    position
                )
                .is_none()
            );
        }
        assert!(matches!(
            send(
                canvas::Event::Window(iced::window::Event::RedrawRequested(
                    iced::time::Instant::now()
                )),
                start
            ),
            Some(Message::TimelineWheel {
                delta: mouse::ScrollDelta::Pixels { x: 25., y: 0. },
                ..
            })
        ));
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
        Some(
            timeline_mouse_update(program, state, &redraw, bounds, point)
                .unwrap_or((None, iced::event::Status::Ignored)),
        )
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
        timeline_redraw(program, state, bounds, point)
            .or(Some((None, iced::event::Status::Ignored)))
    }

    fn seed_timeline_geometry(
        program: &TimelineProgram<'_>,
        state: &mut TimelineState,
        bounds: Rectangle,
        point: Point,
    ) {
        let _ = timeline_redraw(program, state, bounds, point);
    }

    fn begin_move_preview(app: &App, placement: PreviewOverride) -> ActiveInteractiveEdit {
        let snapshot = app.snapshot();
        let token = app.preview_controller.begin_interactive_edit(
            InteractiveEditKind::MoveClip,
            snapshot.identity(),
            snapshot.revision(),
        );
        app.preview_controller.move_preview(token, Some(placement));
        token
    }

    #[derive(Debug)]
    struct WidgetEventResult {
        redraw: iced::window::RedrawRequest,
        captured: bool,
        widgets_invalid: bool,
        layout_invalid: bool,
    }

    fn widget_event(
        widget: &TimelineWidget<'_, Message>,
        state: &mut TimelineState,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
        messages: &mut Vec<Message>,
    ) -> WidgetEventResult {
        let mut shell = iced::advanced::Shell::new(messages);
        widget.update_input(state, event, bounds, cursor, &mut shell);
        WidgetEventResult {
            redraw: shell.redraw_request(),
            captured: shell.is_event_captured(),
            widgets_invalid: shell.are_widgets_invalid(),
            layout_invalid: shell.is_layout_invalid(),
        }
    }

    fn redraw_event() -> iced::Event {
        iced::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ))
    }

    fn mouse_event(event: mouse::Event) -> iced::Event {
        iced::Event::Mouse(event)
    }

    type PreviewRequestLog = Arc<Mutex<Vec<kerframe_render::PreviewRequest>>>;

    fn spawn_test_preview(
        app: &mut App,
    ) -> Result<
        (
            Arc<kerframe_render::PreviewRenderer<kerframe_render::RgbaFrame>>,
            PreviewRequestLog,
        ),
        Box<dyn std::error::Error>,
    > {
        let log: PreviewRequestLog = Arc::new(Mutex::new(Vec::new()));
        let render_log = Arc::clone(&log);
        let renderer = Arc::new(kerframe_render::PreviewRenderer::spawn(
            move |request: &kerframe_render::PreviewRequest| {
                render_log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(request.clone());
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
        Ok((renderer, log))
    }

    fn wait_logged_request(
        log: &PreviewRequestLog,
        timeout: Duration,
        predicate: impl Fn(&kerframe_render::PreviewRequest) -> bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(&predicate)
            {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err("preview worker did not receive the expected request".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_rendered_at_least(
        renderer: &kerframe_render::PreviewRenderer<kerframe_render::RgbaFrame>,
        count: u64,
        timeout: Duration,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let deadline = std::time::Instant::now() + timeout;
        while renderer.rendered_count() < count {
            if std::time::Instant::now() >= deadline {
                return Err("preview worker did not render the expected frame".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    fn seed_widget_geometry(
        widget: &TimelineWidget<'_, Message>,
        state: &mut TimelineState,
        app: &mut App,
        bounds: Rectangle,
        messages: &mut Vec<Message>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let result = widget_event(
            widget,
            state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Unavailable,
            messages,
        );
        assert!(!result.captured);
        assert!(!result.widgets_invalid && !result.layout_invalid);
        for message in messages.drain(..) {
            assert!(
                matches!(message, Message::TimelineBounds { .. }),
                "geometry seeding publishes only the layout bounds: {message:?}"
            );
            let _ = app.update(message);
        }
        Ok(())
    }

    #[test]
    fn stale_move_preview_and_commit_before_switching_tools_are_ignored()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(move_test_project())?;
        app.set_timeline_tool(TimelineTool::Move);
        let snapshot_id = app.snapshot.identity();
        let placement = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: 3_000_000,
        };
        let token = begin_move_preview(&app, placement.clone());
        assert_eq!(app.preview_override(), Some(placement.clone()));
        assert_eq!(app.active_interactive_edit(), Some(token));
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
        assert!(app.preview_override().is_none());
        assert!(app.active_interactive_edit().is_none());
        app.preview_controller
            .move_preview(token, Some(placement.clone()));
        assert!(
            app.preview_override().is_none(),
            "stale preview results must not restore an override after tool switch"
        );
        let _ = app.update(Message::MoveClip {
            snapshot_id,
            clip_id: placement.clip_id,
            target_track_id: placement.target_track_id,
            timeline_start: placement.timeline_start,
        });
        assert_eq!(app.snapshot().identity(), snapshot_id);
        assert!(!app.can_undo());
        Ok(())
    }

    #[test]
    fn move_preview_skips_audio_and_offscreen_moves_and_restores_base_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = audio_move_project();
        let mut app = test_app_with_project(project)?;
        // Switch tools before attaching the preview backend so no playhead-zero request can
        // race the first seek and clear its queued frame in a newer epoch.
        app.set_timeline_tool(TimelineTool::Move);
        let renderer = Arc::new(kerframe_render::PreviewRenderer::spawn(|_| {
            Ok(kerframe_render::RgbaFrame {
                width: 1,
                height: 1,
                data: vec![0; 4],
            })
        })?);
        let backend = test_preview_backend(&renderer);
        app.preview = Some(Arc::clone(&backend));
        app.preview_controller.set_backend(Some(backend));
        let _ = app.update(Message::Seek(50_000));
        let base_request = paused_preview_request(&app, 50_000, None);
        let base = renderer
            .wait_for_request(&base_request, Duration::from_secs(2))
            .ok_or("base")?;
        assert_eq!(base.pts_us, 33_333);
        let base_key = renderer.current_view_key();
        let id = app.snapshot().identity();
        let base_rendered = renderer.rendered_count();
        let token = app.preview_controller.begin_interactive_edit(
            InteractiveEditKind::MoveClip,
            id,
            app.snapshot().revision(),
        );
        let movement = |start| PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: start,
        };
        let audio_override = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("sound-clip"),
            source_start: 0,
            target_track_id: TrackId::from("audio"),
            timeline_start: 10_000,
        };
        assert!(!audio_override.affects_preview(app.snapshot.project(), Some(33_333)));
        assert!(movement(4_000_000).affects_preview(app.snapshot.project(), None));
        for placement in [audio_override, movement(4_000_000), movement(33_334)] {
            app.preview_controller.move_preview(token, Some(placement));
            assert_eq!(renderer.current_view_key(), base_key);
        }
        assert_eq!(renderer.rendered_count(), base_rendered);

        app.preview_controller
            .move_preview(token, Some(movement(33_333)));
        let visible_request = paused_preview_request(&app, 50_000, Some(movement(33_333)));
        let visible = renderer
            .wait_for_request(&visible_request, Duration::from_secs(2))
            .ok_or("visible drop")?;
        assert_ne!(visible.root_node_hash, base.root_node_hash);
        assert_ne!(renderer.current_view_key(), base_key);

        app.preview_controller
            .move_preview(token, Some(movement(4_000_000)));
        let restored = renderer
            .wait_for_request(&base_request, Duration::from_secs(2))
            .ok_or("restore")?;
        assert_eq!(restored.root_node_hash, base.root_node_hash);
        assert_eq!(restored.pts_us, base.pts_us);

        app.preview_controller.reset_scrub();
        let _ = app.update(Message::Seek(1_000_000));
        let seek_source_request =
            paused_preview_request(&app, 1_000_000, Some(movement(4_000_000)));
        renderer
            .wait_for_request(&seek_source_request, Duration::from_secs(2))
            .ok_or("source seek")?;
        assert_ne!(renderer.current_view_key(), base_key);

        app.preview_controller.reset_scrub();
        let _ = app.update(Message::Seek(3_000_000));
        let seek_gap_request = paused_preview_request(&app, 3_000_000, None);
        renderer
            .wait_for_request(&seek_gap_request, Duration::from_secs(2))
            .ok_or("gap seek")?;
        assert_eq!(renderer.current_view_key(), base_key);

        app.preview_controller.reset_scrub();
        let _ = app.update(Message::Seek(4_000_000));
        let seek_target_request =
            paused_preview_request(&app, 4_000_000, Some(movement(4_000_000)));
        renderer
            .wait_for_request(&seek_target_request, Duration::from_secs(2))
            .ok_or("target seek")?;
        assert_ne!(renderer.current_view_key(), base_key);

        app.preview_controller.move_preview(token, None);
        let cleared_request = paused_preview_request(&app, 4_000_000, None);
        renderer
            .wait_for_request(&cleared_request, Duration::from_secs(2))
            .ok_or("cleared override")?;
        assert_eq!(renderer.current_view_key(), base_key);
        app.preview_controller.finish_move_edit(token, false);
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
        let press_point = Point::new(bounds.x + 120.0, bounds.y + 106.0);
        let moved_point = Point::new(bounds.x + 310.0, bounds.y + 106.0);
        let program = timeline_program(&app, &cache);
        seed_timeline_geometry(&program, &mut state, bounds, moved_point);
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
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        let preview_override = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t1"),
            timeline_start: 2_900_000,
        };

        let snapshot_before = app.snapshot();
        let identity_before = snapshot_before.identity();
        let revision_before = snapshot_before.revision();
        let undo_before = app.engine.undo_depth();
        let playhead_before = app.transport().playhead_us();
        assert_eq!(app.snapshot().identity(), identity_before);
        assert_eq!(app.snapshot().revision(), revision_before);
        assert_eq!(app.engine.undo_depth(), undo_before);
        assert_eq!(app.transport().playhead_us(), playhead_before);
        assert_eq!(app.preview_override(), Some(preview_override.clone()));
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
                snapshot_id: app.snapshot().identity(),
                clip_id: ClipId::from("a"),
                target_track_id: TrackId::from("t1"),
                timeline_start: 2_900_000,
            })
        );
        assert!(
            app.preview_override().is_none(),
            "release finishes the transient edit before the commit message applies"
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
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        };

        app.set_track_locked(TrackId::from("t2"), true);
        let _ = begin_move_preview(&app, preview.clone());
        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        });
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);
        assert!(app.preview_override().is_none());
        assert!(app.active_interactive_edit().is_none());
        app.set_track_locked(TrackId::from("t2"), false);

        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 1_000_000,
        });
        assert_eq!(
            app.snapshot().revision(),
            2,
            "no-op move creates no transaction"
        );
        assert_eq!(app.engine.undo_depth(), 2);

        app.set_track_locked(TrackId::from("t1"), true);
        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        });
        assert_eq!(app.snapshot().revision(), 3);
        assert_eq!(app.engine.undo_depth(), 3);
        app.set_track_locked(TrackId::from("t1"), false);

        let _ = begin_move_preview(&app, preview.clone());
        assert!(app.preview_override().is_some());
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
        assert!(app.preview_override().is_none());
        assert_eq!(app.timeline_tool(), TimelineTool::Razor);
        app.set_timeline_tool(TimelineTool::Move);

        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("v1"),
            timeline_start: 1_000_000,
        });
        assert_eq!(app.snapshot().revision(), 4);
        assert_eq!(app.engine.undo_depth(), 4);
        assert!(
            app.action_error()
                .is_some_and(|error| error.contains("Edit rejected"))
        );
        let _ = app.update(Message::DismissActionError);

        let _ = begin_move_preview(&app, preview);
        let _ = app.update(Message::MoveClip {
            snapshot_id: app.snapshot.identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 3_000_000,
        });
        assert_eq!(app.snapshot().revision(), 4);
        assert_eq!(app.engine.undo_depth(), 4);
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
        let press_point = Point::new(bounds.x + 120.0, bounds.y + 106.0);
        let moved_point = Point::new(bounds.x + 310.0, bounds.y + 106.0);
        let mut program = timeline_program(&app, &cache);
        seed_timeline_geometry(&program, &mut state, bounds, moved_point);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, press_point).ok_or("stale press")?;
        assert_eq!(message, None);
        let (message, status) = timeline_move_drag(&program, &mut state, bounds, moved_point)
            .ok_or("stale drag move")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        let original_id = app.snapshot.identity();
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
        assert!(app.active_interactive_edit().is_none());

        program = timeline_program(&app, &cache);
        let (message, status) = timeline_move_drag(&program, &mut state, bounds, moved_point)
            .ok_or("stale cancel after edit")?;
        assert_eq!(status, iced::event::Status::Ignored);
        assert_eq!(message, None);
        assert!(app.preview_override().is_none());
        assert!(!state.has_clip_drag());
        let _ = app.update(Message::MoveClip {
            snapshot_id: original_id,
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 2_900_000,
        });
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

        let press_point = Point::new(press_point.x, press_point.y + 56.);
        let moved_point = Point::new(moved_point.x, moved_point.y + 56.);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, press_point).ok_or("load press")?;
        assert_eq!(message, None);
        let (message, status) = timeline_move_drag(&program, &mut state, bounds, moved_point)
            .ok_or("load drag move")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(app.preview_override().is_some());
        app.load_project(move_test_project())?;
        assert!(app.preview_override().is_none());
        assert_eq!(app.timeline_tool(), TimelineTool::Move);
        let loaded_revision = app.snapshot().revision();
        assert_eq!(app.engine.undo_depth(), 0);
        let loaded_program = timeline_program(&app, &cache);
        assert!(
            timeline_move_drag(&loaded_program, &mut state, bounds, moved_point)
                .is_none_or(|(msg, _)| msg.is_none()),
            "project load invalidates the old drag instead of committing it"
        );
        assert!(!state.has_clip_drag());
        assert_eq!(app.snapshot().revision(), loaded_revision);
        assert_eq!(app.engine.undo_depth(), 0);
        Ok(())
    }

    fn widget_project() -> Project {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        push_text_track(&mut project, "t1", &[("a", 1_000_000, 2_000_000)]);
        push_text_track(&mut project, "t2", &[]);
        project
    }

    fn widget_bounds() -> Rectangle {
        Rectangle {
            x: 40.0,
            y: 30.0,
            width: 1_000.0,
            height: 300.0,
        }
    }

    #[test]
    fn widget_move_gesture_publishes_zero_messages_intermediate_preview_and_single_commit()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(widget_project())?;
        let (renderer, log) = spawn_test_preview(&mut app)?;
        let _ = app.update(Message::Seek(1_500_000));
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
        let base_request = app.preview_request();
        let base = renderer
            .wait_for_request(&base_request, Duration::from_secs(2))
            .ok_or("base preview frame")?;
        let cache = canvas::Cache::new();
        let widget = TimelineWidget::new(timeline_program(&app, &cache));
        let mut state = TimelineState::default();
        let bounds = widget_bounds();
        let mut messages = Vec::new();
        seed_widget_geometry(&widget, &mut state, &mut app, bounds, &mut messages)?;

        let snapshot_before = app.snapshot();
        let identity = snapshot_before.identity();
        let revision = snapshot_before.revision();
        let undo_before = app.engine.undo_depth();
        let playhead_before = app.transport().playhead_us();
        let view_before = app.timeline_view();
        let viewport = app.timeline_view().viewport(bounds.width);
        let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(press.captured);
        assert!(!press.widgets_invalid && !press.layout_invalid);
        assert!(messages.is_empty());
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::MoveClip)
        );

        let mut last_point = press_point;
        let mut expected_hashes = BTreeSet::new();
        let mut final_preview = None;
        let mut pointer_time = 1_200_000;
        let mut rendered_frames = renderer.rendered_count();
        for group in 0..5 {
            for _ in 0..20 {
                let point = Point::new(
                    bounds.x + viewport.time_to_x(pointer_time),
                    bounds.y + 106.0,
                );
                pointer_time += 20_000;
                last_point = point;
                let moved = widget_event(
                    &widget,
                    &mut state,
                    &mouse_event(mouse::Event::CursorMoved { position: point }),
                    bounds,
                    mouse::Cursor::Available(point),
                    &mut messages,
                );
                assert!(moved.captured, "CursorMoved must be captured");
                assert!(!moved.widgets_invalid && !moved.layout_invalid);
                assert!(matches!(
                    moved.redraw,
                    iced::window::RedrawRequest::NextFrame
                ));
                assert!(messages.is_empty(), "no App messages on pointer moves");
            }
            let redraw = widget_event(
                &widget,
                &mut state,
                &redraw_event(),
                bounds,
                mouse::Cursor::Available(last_point),
                &mut messages,
            );
            assert!(
                !redraw.captured,
                "RedrawRequested must not capture the pointer event"
            );
            assert!(!redraw.widgets_invalid && !redraw.layout_invalid);
            assert!(
                matches!(redraw.redraw, iced::window::RedrawRequest::At(_))
                    || (matches!(redraw.redraw, iced::window::RedrawRequest::Wait)
                        && renderer.is_current_complete()),
                "pending paused preview must schedule a redraw without App messages"
            );
            assert!(
                messages.is_empty(),
                "drag preview and redraw must not publish App messages (group {group})"
            );
            assert_eq!(app.snapshot().identity(), identity);
            assert_eq!(app.snapshot().revision(), revision);
            assert_eq!(app.engine.undo_depth(), undo_before);
            assert_eq!(app.transport().playhead_us(), playhead_before);
            assert_eq!(app.timeline_view(), view_before);
            let preview = app
                .preview_override()
                .ok_or("active drag must publish a transient override")?;
            let request = app.preview_request();
            assert_eq!(request.preview_override, Some(preview.clone()));
            assert!(!request.interactive_scrub);
            wait_logged_request(&log, Duration::from_secs(2), |logged| {
                logged.root_node_hash() == request.root_node_hash()
                    && logged.preview_override == Some(preview.clone())
            })?;
            rendered_frames += 1;
            wait_rendered_at_least(&renderer, rendered_frames, Duration::from_secs(2))?;
            let current = renderer
                .frame_for_current(request.playhead_us)
                .ok_or("intermediate preview frame must be ready")?;
            expected_hashes.insert(current.root_node_hash);
            assert_ne!(
                current.root_node_hash, base.root_node_hash,
                "paused preview must visibly update during the drag"
            );
            final_preview = Some(preview);
        }
        assert!(
            expected_hashes.len() >= 2,
            "multiple intermediate drag frames must render distinct previews: {expected_hashes:?}"
        );
        let expected_preview = final_preview.ok_or("final intermediate preview")?;
        assert!(messages.is_empty());

        let release = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(last_point),
            &mut messages,
        );
        assert!(release.captured);
        assert!(!release.widgets_invalid && !release.layout_invalid);
        assert!(app.preview_override().is_none());
        assert!(app.active_interactive_edit().is_none());
        assert!(
            messages.len() == 1,
            "release must publish exactly one commit"
        );
        let commit = messages.remove(0);
        match &commit {
            Message::MoveClip {
                snapshot_id,
                clip_id,
                target_track_id,
                timeline_start,
            } => {
                assert_eq!(*snapshot_id, identity);
                assert_eq!(clip_id, &ClipId::from("a"));
                assert_eq!(target_track_id, &TrackId::from("t1"));
                assert_eq!(*timeline_start, expected_preview.timeline_start);
            }
            other => return Err(format!("unexpected release message: {other:?}").into()),
        }
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.engine.undo_depth(), undo_before);
        let _ = app.update(commit);
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.engine.undo_label(), Some("Move clip"));
        let moved = app
            .snapshot()
            .project()
            .find_clip(&ClipId::from("a"))
            .ok_or("moved clip")?
            .2
            .timeline_start;
        assert_eq!(moved, expected_preview.timeline_start);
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
        assert!(!app.can_undo());
        Ok(())
    }

    #[test]
    fn widget_scrub_gesture_publishes_zero_messages_tracks_playhead_interactive_and_exact_frames()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        push_text_track(&mut project, "t1", &[("title", 0, 8_000_000)]);
        let mut app = test_app_with_project(project)?;
        let (renderer, log) = spawn_test_preview(&mut app)?;
        let cache = canvas::Cache::new();
        let widget = TimelineWidget::new(timeline_program(&app, &cache));
        let mut state = TimelineState::default();
        let bounds = widget_bounds();
        let mut messages = Vec::new();
        seed_widget_geometry(&widget, &mut state, &mut app, bounds, &mut messages)?;
        let viewport = app.timeline_view().viewport(bounds.width);
        let press_point = Point::new(bounds.x + viewport.time_to_x(500_000), bounds.y + 10.0);
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(press.captured);
        assert!(!press.widgets_invalid && !press.layout_invalid);
        assert!(messages.is_empty());
        assert_eq!(app.transport().playhead_us(), 500_000);
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::Scrub)
        );
        let click_request = app.preview_request();
        assert!(!click_request.interactive_scrub);
        let click_frame = renderer
            .wait_for_request(&click_request, Duration::from_secs(2))
            .ok_or("single scrub click exact frame")?;
        assert_eq!(click_frame.dimensions(), (64, 36));

        let mut last_point = press_point;
        let mut pointer_time = 600_000;
        let mut rendered_frames = renderer.rendered_count();
        let mut intermediate_frames = BTreeSet::new();
        for group in 0..5 {
            for _ in 0..20 {
                let point =
                    Point::new(bounds.x + viewport.time_to_x(pointer_time), bounds.y + 10.0);
                pointer_time += 30_000;
                last_point = point;
                let moved = widget_event(
                    &widget,
                    &mut state,
                    &mouse_event(mouse::Event::CursorMoved { position: point }),
                    bounds,
                    mouse::Cursor::Available(point),
                    &mut messages,
                );
                assert!(moved.captured);
                assert!(!moved.widgets_invalid && !moved.layout_invalid);
                assert!(matches!(
                    moved.redraw,
                    iced::window::RedrawRequest::NextFrame
                ));
                assert!(messages.is_empty());
            }
            let redraw = widget_event(
                &widget,
                &mut state,
                &redraw_event(),
                bounds,
                mouse::Cursor::Available(last_point),
                &mut messages,
            );
            assert!(!redraw.captured);
            assert!(!redraw.widgets_invalid && !redraw.layout_invalid);
            assert!(
                matches!(redraw.redraw, iced::window::RedrawRequest::At(_)),
                "scrub preview/timer must schedule redraw without App messages"
            );
            assert!(
                messages.is_empty(),
                "scrubbing must not publish App messages (group {group})"
            );
            let expected_time = scrub_time_us(&viewport, bounds.width, last_point.x - bounds.x);
            assert_eq!(app.transport().playhead_us(), expected_time);
            assert_eq!(
                app.active_interactive_edit().map(|edit| edit.kind),
                Some(InteractiveEditKind::Scrub)
            );
            let request = app.preview_request();
            assert!(request.interactive_scrub);
            assert_eq!(request.playhead_us, expected_time);
            assert_eq!(request.render_dimensions(), (16, 9));
            let expected_hash = request.root_node_hash();
            wait_logged_request(&log, Duration::from_secs(2), |logged| {
                logged.interactive_scrub
                    && logged.root_node_hash() == expected_hash
                    && logged.playhead_us == request.render_playhead_us()
                    && logged.render_dimensions() == (16, 9)
            })?;
            rendered_frames += 1;
            wait_rendered_at_least(&renderer, rendered_frames, Duration::from_secs(2))?;
            let frame = renderer
                .frame_for_current(TimeUs::MAX)
                .ok_or("intermediate scrub frame")?;
            intermediate_frames.insert(frame.pts_us);
            assert!(
                messages.is_empty(),
                "preview readiness during scrub must not publish App messages"
            );
        }
        assert!(
            intermediate_frames.len() >= 2,
            "scrubbing must update rendered playhead frames: {intermediate_frames:?}"
        );
        let quiet_playhead = app.transport().playhead_us();
        let exact_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: quiet_playhead,
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: false,
        };
        let quiet_redraw = widget_event(
            &widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(last_point),
            &mut messages,
        );
        assert!(!quiet_redraw.captured);
        assert!(
            matches!(quiet_redraw.redraw, iced::window::RedrawRequest::At(_)),
            "the pending 60 ms debounce schedules its deadline redraw"
        );
        assert!(messages.is_empty());
        let exact_frame = renderer
            .wait_for_request(&exact_request, Duration::from_secs(2))
            .ok_or("60 ms quiet period must request full-resolution frame")?;
        assert_eq!(exact_frame.dimensions(), (64, 36));
        assert!(!app.preview_controller.is_interactive_scrub());
        assert!(!app.preview_controller.has_pending_scrub_debounce());
        assert!(state.is_scrubbing());
        assert!(messages.is_empty());
        let idle_redraw = widget_event(
            &widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(last_point),
            &mut messages,
        );
        assert!(!idle_redraw.captured);
        assert_eq!(
            idle_redraw.redraw,
            iced::window::RedrawRequest::Wait,
            "after the exact frame completes the paused timeline has no self-sustaining redraw"
        );
        assert!(messages.is_empty());

        // Fast release before the next redraw uses the last pending pointer position and
        // immediately requests the exact final frame.
        let mut release_point = last_point;
        for step in 0..3 {
            let point = Point::new(
                bounds.x + viewport.time_to_x(4_000_000 + step * 100_000),
                bounds.y + 10.0,
            );
            release_point = point;
            let moved = widget_event(
                &widget,
                &mut state,
                &mouse_event(mouse::Event::CursorMoved { position: point }),
                bounds,
                mouse::Cursor::Available(point),
                &mut messages,
            );
            assert!(moved.captured);
            assert!(messages.is_empty());
        }
        let release_expect = scrub_time_us(&viewport, bounds.width, release_point.x - bounds.x);
        let release = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Unavailable,
            &mut messages,
        );
        assert!(release.captured);
        assert!(!release.widgets_invalid && !release.layout_invalid);
        assert!(messages.is_empty());
        assert!(!state.is_scrubbing());
        assert!(app.active_interactive_edit().is_none());
        assert_eq!(app.transport().playhead_us(), release_expect);
        assert!(!app.preview_controller.has_pending_scrub_debounce());
        let release_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: release_expect,
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: false,
        };
        let release_frame = renderer
            .wait_for_request(&release_request, Duration::from_secs(2))
            .ok_or("release must immediately request exact full-size frame")?;
        assert_eq!(release_frame.dimensions(), (64, 36));
        let rendered_after_release = renderer.rendered_count();
        std::thread::sleep(SCRUB_DEBOUNCE + Duration::from_millis(20));
        assert_eq!(renderer.rendered_count(), rendered_after_release);
        assert!(!app.preview_controller.has_pending_scrub_debounce());

        // Unfocus cancels the gesture and its timer without capturing the window event.
        let cancel_press_point =
            Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 10.0);
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(cancel_press_point),
            &mut messages,
        );
        assert!(press.captured);
        let moved_point = Point::new(bounds.x + viewport.time_to_x(2_000_000), bounds.y + 10.0);
        let moved = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::CursorMoved {
                position: moved_point,
            }),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(moved.captured);
        let redraw = widget_event(
            &widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(!redraw.captured);
        assert!(app.preview_controller.is_interactive_scrub());
        assert!(app.preview_controller.has_pending_scrub_debounce());
        let unfocused = widget_event(
            &widget,
            &mut state,
            &iced::Event::Window(iced::window::Event::Unfocused),
            bounds,
            mouse::Cursor::Unavailable,
            &mut messages,
        );
        assert!(!unfocused.captured);
        assert!(!unfocused.widgets_invalid && !unfocused.layout_invalid);
        assert!(messages.is_empty());
        assert!(!state.is_scrubbing());
        assert!(app.active_interactive_edit().is_none());
        assert!(!app.preview_controller.has_pending_scrub_debounce());
        assert!(!app.preview_controller.is_interactive_scrub());
        assert_eq!(app.transport().playhead_us(), 2_000_000);
        let cancel_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: 2_000_000,
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: false,
        };
        let cancel_frame = renderer
            .wait_for_request(&cancel_request, Duration::from_secs(2))
            .ok_or("cancelled scrub must request exact frame")?;
        assert_eq!(cancel_frame.dimensions(), (64, 36));
        let rendered_after_cancel = renderer.rendered_count();
        std::thread::sleep(SCRUB_DEBOUNCE + Duration::from_millis(20));
        assert_eq!(renderer.rendered_count(), rendered_after_cancel);
        assert!(!app.preview_controller.has_pending_scrub_debounce());

        // Razor ruler scrubbing uses the same direct transport path without App messages.
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
        let razor_widget = TimelineWidget::new(timeline_program(&app, &cache));
        let mut razor_state = TimelineState::default();
        let mut razor_messages = Vec::new();
        seed_widget_geometry(
            &razor_widget,
            &mut razor_state,
            &mut app,
            bounds,
            &mut razor_messages,
        )?;
        let ruler_y = bounds.y + 10.0;
        let razor_press_point = Point::new(bounds.x + viewport.time_to_x(1_000_000), ruler_y);
        let press = widget_event(
            &razor_widget,
            &mut razor_state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(razor_press_point),
            &mut razor_messages,
        );
        assert!(press.captured);
        assert!(razor_messages.is_empty());
        assert_eq!(app.transport().playhead_us(), 1_000_000);
        let razor_release_point = Point::new(bounds.x + viewport.time_to_x(2_500_000), ruler_y);
        let release = widget_event(
            &razor_widget,
            &mut razor_state,
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(razor_release_point),
            &mut razor_messages,
        );
        assert!(release.captured);
        assert!(razor_messages.is_empty());
        assert_eq!(app.transport().playhead_us(), 2_500_000);
        assert!(!razor_state.is_scrubbing());
        let razor_request = kerframe_render::PreviewRequest {
            snapshot: Arc::clone(&app.snapshot()),
            playhead_us: 2_500_000,
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
            interactive_scrub: false,
        };
        let razor_frame = renderer
            .wait_for_request(&razor_request, Duration::from_secs(2))
            .ok_or("razor ruler release must request exact frame")?;
        assert_eq!(razor_frame.dimensions(), (64, 36));
        Ok(())
    }

    #[test]
    fn widget_move_cancel_noop_fast_release_snapshot_change_and_late_results()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(widget_project())?;
        let (_renderer, _log) = spawn_test_preview(&mut app)?;
        let _ = app.update(Message::Seek(1_500_000));
        let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
        let moved_point = Point::new(bounds.x + viewport.time_to_x(2_200_000), bounds.y + 106.0);
        let mut messages = Vec::new();

        // Escape captures and cancels even before the drag threshold.
        let widget = TimelineWidget::new(timeline_program(&app, &cache));
        let mut state = TimelineState::default();
        seed_widget_geometry(&widget, &mut state, &mut app, bounds, &mut messages)?;
        for redraw_first in [true, false] {
            for (event, point) in [
                (
                    mouse::Event::ButtonPressed(mouse::Button::Left),
                    press_point,
                ),
                (
                    mouse::Event::CursorMoved {
                        position: moved_point,
                    },
                    moved_point,
                ),
            ] {
                widget_event(
                    &widget,
                    &mut state,
                    &mouse_event(event),
                    bounds,
                    mouse::Cursor::Available(point),
                    &mut messages,
                );
            }
            assert!(app.active_interactive_edit().is_some());
            app.preview_controller.cancel_interactions(true);
            if redraw_first {
                widget_event(
                    &widget,
                    &mut state,
                    &redraw_event(),
                    bounds,
                    mouse::Cursor::Available(moved_point),
                    &mut messages,
                );
                assert!(!state.has_clip_drag());
            }
            widget_event(
                &widget,
                &mut state,
                &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
                bounds,
                mouse::Cursor::Available(moved_point),
                &mut messages,
            );
            assert!(messages.is_empty());
            assert!(!state.has_clip_drag());
        }
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(press.captured);
        assert!(messages.is_empty());
        let escape = iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
            location: iced::keyboard::Location::Standard,
            modifiers: iced::keyboard::Modifiers::NONE,
            text: None,
            repeat: false,
        });
        let cancelled = widget_event(
            &widget,
            &mut state,
            &escape,
            bounds,
            mouse::Cursor::Unavailable,
            &mut messages,
        );
        assert!(cancelled.captured);
        assert!(messages.is_empty());
        assert!(!state.has_clip_drag());
        assert!(app.preview_override().is_none());
        assert!(app.active_interactive_edit().is_none());
        assert_eq!(app.snapshot().revision(), 0);

        // Returning to the original slot clears the override and commits nothing.
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(press.captured);
        let moved = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::CursorMoved {
                position: moved_point,
            }),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(moved.captured);
        let redraw = widget_event(
            &widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(!redraw.captured);
        assert!(messages.is_empty());
        assert!(app.preview_override().is_some());
        let back = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::CursorMoved {
                position: press_point,
            }),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(back.captured);
        let redraw = widget_event(
            &widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(!redraw.captured);
        assert!(messages.is_empty());
        assert!(app.preview_override().is_none());
        let release = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(release.captured);
        assert!(messages.is_empty());
        assert!(!state.has_clip_drag());
        assert_eq!(app.snapshot().revision(), 0);
        assert_eq!(app.engine.undo_depth(), 0);

        // Quick release before the first redraw uses the pending position.
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(press.captured);
        let moved = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::CursorMoved {
                position: moved_point,
            }),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(moved.captured);
        assert!(messages.is_empty());
        let release = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Unavailable,
            &mut messages,
        );
        assert!(release.captured);
        assert_eq!(messages.len(), 1);
        let fast_commit = messages.remove(0);
        assert!(app.preview_override().is_none());
        assert!(app.active_interactive_edit().is_none());
        let _ = app.update(fast_commit);
        assert_eq!(app.snapshot().revision(), 1);
        assert_eq!(app.engine.undo_depth(), 1);
        let _ = app.update(Message::Undo);
        assert_eq!(app.snapshot().revision(), 2);
        assert!(!app.can_undo());

        // Snapshot/revision changes cancel the active gesture and clear its override.
        let widget = TimelineWidget::new(timeline_program(&app, &cache));
        let mut state = TimelineState::default();
        seed_widget_geometry(&widget, &mut state, &mut app, bounds, &mut messages)?;
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(press.captured);
        let moved = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::CursorMoved {
                position: moved_point,
            }),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(moved.captured);
        let redraw = widget_event(
            &widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(!redraw.captured);
        assert!(messages.is_empty());
        let old_token = app
            .active_interactive_edit()
            .ok_or("active edit before snapshot change")?;
        let old_preview = app
            .preview_override()
            .ok_or("active preview before change")?;
        let revision_before_edit = app.snapshot().revision();
        app.apply_transaction(Transaction::new(
            "add overlay track",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3"),
            }],
        ))?;
        let changed_revision = app.snapshot().revision();
        assert_eq!(changed_revision, revision_before_edit + 1);
        let undo_after_edit = app.engine.undo_depth();
        assert!(app.preview_override().is_none());
        assert!(app.active_interactive_edit().is_none());
        let refreshed_widget = TimelineWidget::new(timeline_program(&app, &cache));
        let stale_redraw = widget_event(
            &refreshed_widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(!stale_redraw.captured);
        assert!(messages.is_empty());
        assert!(!state.has_clip_drag());
        let stale_release = widget_event(
            &refreshed_widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(messages.is_empty());
        let _ = stale_release;
        assert_eq!(app.snapshot().revision(), changed_revision);
        assert_eq!(app.engine.undo_depth(), undo_after_edit);

        let press_point = Point::new(press_point.x, press_point.y + 56.);
        let moved_point = Point::new(moved_point.x, moved_point.y + 56.);
        // Late results from the old gesture never clobber a newer active gesture.
        let widget = TimelineWidget::new(timeline_program(&app, &cache));
        let mut state = TimelineState::default();
        seed_widget_geometry(&widget, &mut state, &mut app, bounds, &mut messages)?;
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(press.captured);
        let moved = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::CursorMoved {
                position: moved_point,
            }),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(moved.captured);
        let redraw = widget_event(
            &widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(moved_point),
            &mut messages,
        );
        assert!(!redraw.captured);
        assert!(messages.is_empty());
        let new_preview = app.preview_override().ok_or("newer override")?;
        app.preview_controller
            .move_preview(old_token, Some(old_preview));
        app.preview_controller.finish_move_edit(old_token, true);
        assert_eq!(app.preview_override(), Some(new_preview));
        assert!(app.active_interactive_edit().is_some());
        let escape = widget_event(
            &widget,
            &mut state,
            &escape,
            bounds,
            mouse::Cursor::Unavailable,
            &mut messages,
        );
        assert!(escape.captured);
        assert!(messages.is_empty());
        assert!(app.preview_override().is_none());
        assert!(app.active_interactive_edit().is_none());
        assert!(!state.has_clip_drag());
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
                project_path: None,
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
    fn audio_move_project() -> Project {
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
        project
    }
    #[test]
    fn timeline_handles_coalesce_and_commit_once() -> Result<(), Box<dyn std::error::Error>> {
        use InteractiveEditKind::{DuplicateClips, TrimClip, VolumeDrag, WorkAreaDrag};
        for (kind, x, y, dx, dy) in [
            (TrimClip, 101., 106., 50., 0.),
            (DuplicateClips, 150., 106., 300., 0.),
            (WorkAreaDrag, 100., 10., 50., 0.),
            (VolumeDrag, 150., 163., 0., 18.),
        ] {
            let mut project = audio_move_project();
            project.timeline.work_area = Some((1_000_000, 3_000_000));
            let mut app = test_app_with_project(project)?;
            app.set_timeline_tool(TimelineTool::Move);
            let cache = canvas::Cache::new();
            let program = timeline_program(&app, &cache);
            let bounds = widget_bounds();
            let mut state = TimelineState::default();
            let p = Point::new(bounds.x + x, bounds.y + y);
            seed_timeline_geometry(&program, &mut state, bounds, p);
            if kind == DuplicateClips {
                let _ = timeline_mouse_update(
                    &program,
                    &mut state,
                    &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                        iced::keyboard::Modifiers::ALT,
                    )),
                    bounds,
                    p,
                );
            }
            assert_eq!(
                timeline_press(&program, &mut state, bounds, p)
                    .ok_or("press")?
                    .0,
                None
            );
            assert_eq!(app.active_interactive_edit().map(|t| t.kind), Some(kind));
            let end = Point::new(p.x + dx, p.y + dy);
            for _ in 0..10 {
                let (m, status) =
                    timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                        .ok_or("motion")?;
                assert!(m.is_none());
                assert_eq!(status, iced::event::Status::Captured);
            }
            assert_eq!(
                timeline_redraw(&program, &mut state, bounds, end)
                    .ok_or("redraw")?
                    .0,
                None
            );
            assert_eq!(app.engine.undo_depth(), 0);
            if kind == TrimClip {
                assert!(app.preview_override().is_some_and(|p| p.trim.is_some()));
            }
            let message = timeline_mouse_update(
                &program,
                &mut state,
                &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                bounds,
                end,
            )
            .ok_or("release")?
            .0
            .ok_or("commit")?;
            let _ = app.update(message);
            assert_eq!(
                app.engine.undo_depth(),
                1,
                "{kind:?} {:?}",
                app.action_error()
            );
            assert!(app.active_interactive_edit().is_none());
            app.undo()?;
        }
        Ok(())
    }

    #[test]
    fn clipboard_and_export_range_are_session_state() -> Result<(), Box<dyn std::error::Error>> {
        use super::Action::*;
        let mut project = project_with_clips(
            Rational::new(30, 1),
            &[("a", 0, 1_000_000), ("b", 1_000_000, 1_000_000)],
        );
        project.timeline.work_area = Some((0, 1_000_000));
        for c in &mut Arc::make_mut(&mut project.timeline.tracks[0]).clips {
            Arc::make_mut(c).link_group = Some("pair".into());
        }
        let mut app = test_app_with_project(project)?;
        app.action(Export);
        assert_eq!(
            app.export.as_ref().and_then(|c| c.range),
            Some((0, 1_000_000))
        );
        app.action(Whole);
        assert_eq!(app.export.as_ref().and_then(|c| c.range), None);
        app.action(Close);
        app.action(Forward);
        app.action(Copy);
        assert_eq!(app.engine.undo_depth(), 0);
        app.action(Toggle);
        assert!(
            app.snapshot.project().timeline.tracks[0]
                .clips
                .iter()
                .all(|c| !c.enabled)
        );
        app.undo()?;
        app.action(Cut);
        assert_eq!(app.engine.undo_depth(), 1);
        assert!(app.snapshot.project().timeline.tracks[0].clips.is_empty());
        app.undo()?;
        app.action(Paste);
        let clips = &app.snapshot.project().timeline.tracks[0].clips;
        assert_eq!(clips.len(), 2);
        assert_ne!(clips[0].id, ClipId::from("a"));
        assert_eq!(clips[0].link_group, clips[1].link_group);
        assert_ne!(clips[0].link_group, Some("pair".into()));
        app.undo()?;
        app.set_track_locked("t1".into(), true);
        app.action(Forward);
        let revision = app.snapshot.revision();
        app.action(Cut);
        app.action(Paste);
        assert_eq!(app.snapshot.revision(), revision);
        assert_eq!(app.clipboard.clips.len(), 2);
        Ok(())
    }

    #[test]
    fn context_menu_closes_on_escape_and_outside_click() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(widget_project())?;
        let _ = app.update(Message::Menu(Point::new(20.0, 30.0), None, None, 0));
        assert!(app.menu.is_some());
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.menu.is_none());
        let _ = app.update(Message::Menu(Point::new(20.0, 30.0), None, None, 0));
        assert!(app.menu.is_some());
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.menu.is_none());
        let revision = app.snapshot().revision();
        app.set_asset_proxy_active(kerframe_core::AssetId::from("asset"), true);
        assert!(
            app.proxy_assets
                .contains(&kerframe_core::AssetId::from("asset"))
        );
        assert_eq!(app.snapshot().revision(), revision);
        app.set_asset_proxy_active(kerframe_core::AssetId::from("asset"), false);
        assert!(app.proxy_assets.is_empty());
        Ok(())
    }

    #[test]
    fn shortcuts_use_physical_keys_accept_alt_x_and_reject_shift_combinations() {
        use iced::keyboard::key::{Code, Physical};
        use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
        let key_event = |code: Code, character: &str, modifiers: Modifiers| {
            iced::Event::Keyboard(KeyEvent::KeyPressed {
                key: Key::Character(character.to_owned().into()),
                modified_key: Key::Character(character.to_owned().into()),
                physical_key: Physical::Code(code),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            })
        };
        let shortcut = super::actions::shortcut;
        assert_eq!(
            shortcut(key_event(Code::KeyC, "с", Modifiers::CTRL)),
            Some(Message::Action(Action::Copy))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyX, "ч", Modifiers::CTRL)),
            Some(Message::Action(Action::Cut))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyV, "м", Modifiers::CTRL)),
            Some(Message::Action(Action::Paste))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyZ, "я", Modifiers::CTRL)),
            Some(Message::Undo)
        );
        assert_eq!(
            shortcut(key_event(
                Code::KeyZ,
                "Я",
                Modifiers::CTRL | Modifiers::SHIFT
            )),
            Some(Message::Redo)
        );
        assert_eq!(
            shortcut(key_event(Code::KeyV, "м", Modifiers::NONE)),
            Some(Message::SetTimelineTool(TimelineTool::Move))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyC, "с", Modifiers::NONE)),
            Some(Message::SetTimelineTool(TimelineTool::Razor))
        );
        assert_eq!(
            shortcut(key_event(Code::Digit1, "1", Modifiers::SHIFT)),
            Some(Message::TogglePanel(super::PanelKind::Left))
        );
        assert_eq!(
            shortcut(key_event(Code::Digit2, "2", Modifiers::SHIFT)),
            Some(Message::TogglePanel(super::PanelKind::Inspector))
        );
        assert_eq!(
            shortcut(key_event(Code::Digit3, "3", Modifiers::SHIFT)),
            Some(Message::TogglePanel(super::PanelKind::Timeline))
        );
        assert_eq!(
            shortcut(key_event(Code::Digit2, "2", Modifiers::CTRL)),
            Some(Message::SetPreviewScale(PreviewScale::Half))
        );
        assert_eq!(
            shortcut(key_event(Code::Digit4, "4", Modifiers::CTRL)),
            Some(Message::SetPreviewScale(PreviewScale::Eighth))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyD, "в", Modifiers::NONE)),
            Some(Message::Action(Action::Toggle))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyA, "ф", Modifiers::NONE)),
            Some(Message::Action(Action::Forward))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyI, "ш", Modifiers::NONE)),
            Some(Message::Action(Action::In))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyO, "щ", Modifiers::NONE)),
            Some(Message::Action(Action::Out))
        );
        assert_eq!(
            shortcut(key_event(Code::KeyX, "≈", Modifiers::ALT)),
            Some(Message::Action(Action::Clear)),
            "Alt+X stays reachable on macOS Option+X layouts"
        );
        assert_eq!(shortcut(key_event(Code::KeyA, "A", Modifiers::SHIFT)), None);
        assert_eq!(
            shortcut(key_event(
                Code::KeyC,
                "C",
                Modifiers::CTRL | Modifiers::SHIFT
            )),
            None
        );
        assert_eq!(shortcut(key_event(Code::KeyD, "D", Modifiers::SHIFT)), None);
    }

    #[test]
    fn rename_input_blocks_timeline_actions_until_closed() -> Result<(), Box<dyn std::error::Error>>
    {
        let project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
        let mut app = test_app_with_project(project)?;
        app.action(Action::Forward);
        app.rename = Some((TrackId::from("t1"), "draft".to_owned()));
        let _ = app.update(Message::Action(Action::Delete));
        assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 1);
        assert_eq!(app.engine.undo_depth(), 0);
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.rename.is_none());
        app.action(Action::Forward);
        let _ = app.update(Message::Action(Action::Delete));
        assert!(app.snapshot().project().timeline.tracks[0].clips.is_empty());
        assert_eq!(app.engine.undo_depth(), 1);
        Ok(())
    }

    #[test]
    fn paste_and_add_track_ids_do_not_collide_after_reopen()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{from_json_str, to_json_string};
        let mut project = project_with_clips(
            Rational::new(30, 1),
            &[("a", 0, 1_000_000), ("paste_0", 2_000_000, 1_000_000)],
        );
        Arc::make_mut(&mut project.timeline.tracks[0]).id = TrackId::from("track_video");
        let json = to_json_string(&project)?;
        let reopened = from_json_str(&json)?;
        let mut app = test_app_with_project(reopened)?;
        assert_eq!(app.snapshot().revision(), 0);
        app.selected_clips = BTreeSet::from([ClipId::from("a")]);
        app.action(Action::Copy);
        app.action(Action::Paste);
        assert!(
            app.action_error().is_none(),
            "paste after reopen must not hit duplicate IDs: {:?}",
            app.action_error()
        );
        let snapshot = app.snapshot();
        let clips = &snapshot.project().timeline.tracks[0].clips;
        assert!(clips.iter().any(|clip| clip.id.as_str() == "paste_0_2"));
        assert_eq!(app.engine.undo_depth(), 1);

        let _ = app.update(Message::AddTrack(TrackKind::Video));
        let _ = app.update(Message::AddTrack(TrackKind::Video));
        assert!(app.action_error().is_none());
        let ids: Vec<_> = app
            .snapshot()
            .project()
            .timeline
            .tracks
            .iter()
            .map(|track| track.id.clone())
            .collect();
        let unique: BTreeSet<_> = ids.iter().cloned().collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(unique.len(), ids.len());
        assert!(!ids.contains(&TrackId::from("track_video_1")));
        assert!(ids.contains(&TrackId::from("track_video_2")));
        assert!(ids.contains(&TrackId::from("track_video_3")));
        Ok(())
    }

    #[test]
    fn parameter_edits_do_not_stop_playback() -> Result<(), Box<dyn std::error::Error>> {
        let project = audio_move_project();
        let mut app = test_app_with_project(project)?;
        app.transport().update_end_us(10_000_000);
        let _ = app.update(Message::TogglePlayback);
        assert!(app.transport().is_playing());
        let before = app.transport().playhead_us();
        let _ = app.update(Message::Property(Box::new(
            kerframe_core::PropertyChange::TrackGain {
                track_id: TrackId::from("audio"),
                gain_db: -9.0,
            },
        )));
        assert!(app.action_error().is_none());
        assert!(app.transport().is_playing(), "gain edit must keep playing");
        let _ = app.update(Message::Action(Action::In));
        assert!(app.action_error().is_none());
        assert!(
            app.transport().is_playing(),
            "work area edit must keep playing"
        );
        std::thread::sleep(Duration::from_millis(8));
        assert!(app.transport().playhead_us() >= before);
        assert!(app.transport().is_playing());
        app.transport().pause();
        Ok(())
    }

    #[test]
    fn scrub_tool_selects_clip_and_trims_with_clamped_live_preview()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
        let mut app = test_app_with_project(project)?;
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let clip_point = Point::new(bounds.x + viewport.time_to_x(2_000_000), bounds.y + 50.0);
        seed_timeline_geometry(&program, &mut state, bounds, clip_point);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, clip_point).ok_or("clip press")?;
        assert!(message.is_none());
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            clip_point,
        )
        .ok_or("release")?;
        assert_eq!(message, Some(Message::Select(Some(ClipId::from("a")))));
        assert_eq!(status, iced::event::Status::Captured);
        if let Some(message) = message {
            let _ = app.update(message);
        }
        assert!(app.selected_clips.contains(&ClipId::from("a")));

        let mut state = TimelineState::default();
        let program = timeline_program(&app, &cache);
        let edge_point = Point::new(
            bounds.x + viewport.time_to_x(1_000_000) + 1.0,
            bounds.y + 50.0,
        );
        seed_timeline_geometry(&program, &mut state, bounds, edge_point);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, edge_point).ok_or("trim press")?;
        assert_eq!(message, None);
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::TrimClip)
        );
        let outside = Point::new(bounds.x - 40.0, bounds.y + 50.0);
        let (message, status) = timeline_mouse_update(
            &program,
            &mut state,
            &move_drag_event(outside),
            bounds,
            outside,
        )
        .ok_or("trim motion")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::CursorLeft),
            bounds,
            outside,
        )
        .ok_or("trim cursor left")?;
        assert_eq!(message, None);
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::TrimClip),
            "leaving the canvas must not cancel an active trim"
        );
        assert_eq!(
            timeline_redraw(&program, &mut state, bounds, outside)
                .ok_or("trim redraw")?
                .0,
            None
        );
        let clip = app.preview_override().ok_or("trim preview")?;
        assert_eq!(clip.trim, Some((kerframe_core::TrimEdge::Start, 0)));
        assert_eq!(clip.timeline_start, 0);
        let message = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            outside,
        )
        .ok_or("trim release")?
        .0
        .ok_or("trim commit")?;
        let _ = app.update(message);
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        let trimmed = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(
            (trimmed.timeline_start, trimmed.timeline_end()),
            (0, 3_000_000)
        );
        assert!(app.active_interactive_edit().is_none());
        app.undo()?;
        Ok(())
    }

    #[test]
    fn alt_drag_duplicates_from_locked_source_track() -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        let mut source = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
        source.locked = true;
        source.push_clip(Clip::new_text(
            ClipId::from("a"),
            TextClipData::plain("a"),
            1_000_000,
            1_000_000,
        ));
        project.push_track(source);
        project.push_track(Track::new(
            TrackId::from("t2"),
            TrackKind::OverlayText,
            "T2",
        ));
        let mut app = test_app_with_project(project)?;
        app.set_timeline_tool(TimelineTool::Move);
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let start = Point::new(bounds.x + 150.0, bounds.y + 106.0);
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::ALT,
            )),
            bounds,
            start,
        );
        let (message, _) =
            timeline_press(&program, &mut state, bounds, start).ok_or("alt press")?;
        assert_eq!(message, None);
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::DuplicateClips)
        );
        let end = Point::new(bounds.x + 350.0, bounds.y + 50.0);
        let (message, status) =
            timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                .ok_or("alt motion")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let _ = timeline_redraw(&program, &mut state, bounds, end);
        let message = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("alt release")?
        .0
        .ok_or("alt commit")?;
        let _ = app.update(message);
        assert_eq!(app.engine.undo_depth(), 1, "{:?}", app.action_error());
        let snapshot = app.snapshot();
        let tracks = &snapshot.project().timeline.tracks;
        assert_eq!(tracks[0].clips.len(), 1);
        assert_eq!(tracks[1].clips.len(), 1);
        assert_eq!(tracks[1].clips[0].timeline_start, 3_000_000);
        assert_ne!(tracks[1].clips[0].id, ClipId::from("a"));
        assert!(app.active_interactive_edit().is_none());
        let depth = app.engine.undo_depth();

        // Releasing Alt+Drag outside every track must cancel the gesture and release its token.
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::ALT,
            )),
            bounds,
            start,
        );
        let (message, _) =
            timeline_press(&program, &mut state, bounds, start).ok_or("alt cancel press")?;
        assert_eq!(message, None);
        let outside = Point::new(bounds.x + 150.0, bounds.y + 250.0);
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &move_drag_event(outside),
            bounds,
            outside,
        );
        let _ = timeline_redraw(&program, &mut state, bounds, outside);
        let message = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            outside,
        )
        .ok_or("alt cancel release")?
        .0;
        assert_eq!(message, None);
        assert!(
            app.active_interactive_edit().is_none(),
            "cancelled Alt+Drag must clear active_interactive_edit"
        );
        assert_eq!(
            app.engine.undo_depth(),
            depth,
            "cancelled drag must not commit"
        );
        Ok(())
    }

    #[test]
    fn appearance_ui_scale_sets_runtime_theme_scale() -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let mut settings = Settings::default();
        settings.appearance.ui_scale = 1.5;
        let tokens = super::resolve_theme(&registry, &settings);
        assert!((tokens.ui_scale - 1.5).abs() < f32::EPSILON);
        assert!((tokens.metrics.radius_sm - 4.0).abs() < f32::EPSILON);
        let mut app = App::from_settings(settings, registry);
        assert!((app.tokens().ui_scale - 1.5).abs() < f32::EPSILON);
        assert!(app.set_theme("catppuccin-latte"));
        assert!((app.tokens().ui_scale - 1.5).abs() < f32::EPSILON);
        Ok(())
    }

    pub(super) fn ensure_test_fonts() {
        use std::sync::OnceLock;
        static FONTS: OnceLock<()> = OnceLock::new();
        FONTS.get_or_init(|| {
            if let Ok(mut font_system) = iced::advanced::graphics::text::font_system().write() {
                for font in crate::fonts::EMBEDDED_FONTS {
                    font_system.load_font(std::borrow::Cow::Borrowed(font));
                }
            }
        });
    }

    pub(super) fn test_renderer() -> Result<iced::Renderer, Box<dyn std::error::Error>> {
        use iced::advanced::renderer::Headless;
        pollster::block_on(iced::Renderer::new(
            crate::fonts::GEIST,
            iced::Pixels(16.),
            Some("tiny-skia"),
        ))
        .ok_or_else(|| "missing renderer".into())
    }

    #[derive(Default)]
    struct ScrollProbe {
        set_y: Option<f32>,
        translation: Option<iced::Vector>,
        bounds: Option<Rectangle>,
    }

    impl iced::advanced::widget::Operation for ScrollProbe {
        fn traverse(
            &mut self,
            operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
        ) {
            operate(self);
        }

        fn scrollable(
            &mut self,
            id: Option<&iced::widget::Id>,
            bounds: Rectangle,
            _content_bounds: Rectangle,
            translation: iced::Vector,
            state: &mut dyn iced::advanced::widget::operation::Scrollable,
        ) {
            if id != Some(&iced::widget::Id::new("timeline-tracks")) {
                return;
            }
            self.translation = Some(translation);
            self.bounds = Some(bounds);
            if let Some(y) = self.set_y.take() {
                state.scroll_to(
                    iced::advanced::widget::operation::scrollable::AbsoluteOffset {
                        x: Some(0.0),
                        y: Some(y),
                    },
                );
            }
        }
    }

    #[derive(Default)]
    struct TextProbe {
        texts: Vec<(String, Rectangle)>,
    }

    impl iced::advanced::widget::Operation for TextProbe {
        fn traverse(
            &mut self,
            operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
        ) {
            operate(self);
        }

        fn text(&mut self, _id: Option<&iced::widget::Id>, bounds: Rectangle, text: &str) {
            self.texts.push((text.to_owned(), bounds));
        }
    }

    struct FocusBoundsProbe {
        target: iced::widget::Id,
        bounds: Option<Rectangle>,
    }

    impl iced::advanced::widget::Operation for FocusBoundsProbe {
        fn traverse(
            &mut self,
            operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
        ) {
            operate(self);
        }

        fn focusable(
            &mut self,
            id: Option<&iced::widget::Id>,
            bounds: Rectangle,
            _state: &mut dyn iced::advanced::widget::operation::Focusable,
        ) {
            if id == Some(&self.target) {
                self.bounds = Some(bounds);
            }
        }
    }

    fn mount_view<'a>(
        app: &'a App,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        size: iced::Size,
    ) -> (iced::Element<'a, Message>, iced::advanced::layout::Node) {
        let mut element = app.view();
        tree.diff(element.as_widget());
        let node = element.as_widget_mut().layout(
            tree,
            renderer,
            &iced::advanced::layout::Limits::new(iced::Size::ZERO, size),
        );
        (element, node)
    }

    fn dispatch_view_event(
        element: &mut iced::Element<'_, Message>,
        tree: &mut iced::advanced::widget::Tree,
        node: &iced::advanced::layout::Node,
        renderer: &iced::Renderer,
        size: iced::Size,
        cursor: mouse::Cursor,
        event: &iced::Event,
    ) -> (Vec<Message>, bool) {
        let mut messages = Vec::new();
        let captured = {
            let mut shell = iced::advanced::Shell::new(&mut messages);
            element.as_widget_mut().update(
                tree,
                event,
                iced::advanced::Layout::new(node),
                cursor,
                renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::new(Point::ORIGIN, size),
            );
            shell.is_event_captured()
        };
        (messages, captured)
    }

    fn apply_messages(app: &mut App, messages: Vec<Message>) {
        for message in messages {
            let _ = app.update(message);
        }
    }

    fn video_project_with_work_area() -> Project {
        let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
        project.metadata.name = "Rename QA".to_owned();
        project.timeline.work_area = Some((0, 1_000_000));
        project
    }

    fn focus_track_name_by_click(
        app: &mut App,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        size: iced::Size,
    ) -> Result<(), Box<dyn std::error::Error>> {
        app.show_welcome = false;
        let track_id = TrackId::from("t1");
        let input_id = super::headers::track_name_input_id(&track_id);
        let (messages, captured) = {
            let (mut element, node) = mount_view(app, tree, renderer, size);
            let mut probe = FocusBoundsProbe {
                target: input_id,
                bounds: None,
            };
            element.as_widget_mut().operate(
                tree,
                iced::advanced::Layout::new(&node),
                renderer,
                &mut probe,
            );
            let bounds = probe.bounds.ok_or("rename input bounds")?;
            let point = Point::new(
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            );
            let cursor = mouse::Cursor::Available(point);
            dispatch_view_event(
                &mut element,
                tree,
                &node,
                renderer,
                size,
                cursor,
                &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            )
        };
        assert!(captured, "clicking the track name must be captured");
        assert!(
            messages.iter().any(|message| matches!(
                message,
                Message::RenameFocus {
                    track_id: id,
                    focused: true
                } if id == &track_id
            )),
            "first click must report real focus: {messages:?}"
        );
        apply_messages(app, messages);
        assert_eq!(app.rename_focus, Some(track_id.clone()));
        assert_eq!(app.rename, Some((track_id, "t1".to_owned())));
        Ok(())
    }

    struct ErrorPreviewBackend {
        error: Option<String>,
    }

    impl kerframe_render::PreviewBackend for ErrorPreviewBackend {
        fn request(&self, _request: kerframe_render::PreviewRequest) {}
        fn clear(&self) {}
        fn frame_for_current(
            &self,
            _playhead_us: TimeUs,
        ) -> Option<Arc<kerframe_render::PreviewFrame<kerframe_render::GpuPreviewImage>>> {
            None
        }
        fn current_view_key(&self) -> Option<[u8; 32]> {
            None
        }
        fn is_current_complete(&self) -> bool {
            true
        }
        fn current_error(&self) -> Option<String> {
            self.error.clone()
        }
    }

    fn many_track_project() -> Project {
        let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
        project.metadata.name = "Timeline QA".to_owned();
        for index in 2..10 {
            push_text_track(&mut project, &format!("t{index}"), &[]);
        }
        project
    }

    #[test]
    fn overlay_keeps_track_scroll_state_across_menu_open_and_close()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let mut app = test_app_with_project(many_track_project())?;
        app.show_welcome = false;
        app.fit_timeline();
        let size = iced::Size::new(1100.0, 760.0);
        let mut tree = Tree::new(app.view());
        let scrollable_bounds = {
            let mut element = app.view();
            tree.diff(element.as_widget());
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut probe = ScrollProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut probe,
            );
            assert_eq!(probe.translation.map(|v| v.y), Some(0.0));
            probe.bounds.ok_or("scrollable bounds")?
        };
        assert!(
            scrollable_bounds.height > 100.0,
            "tracks viewport {}",
            scrollable_bounds.height
        );

        let probe_translation = |app: &App,
                                 tree: &mut Tree,
                                 renderer: &iced::Renderer,
                                 size: iced::Size,
                                 set_y: Option<f32>|
         -> Result<(f32, Rectangle), Box<dyn std::error::Error>> {
            let mut element = app.view();
            tree.diff(element.as_widget());
            let node = element.as_widget_mut().layout(
                tree,
                renderer,
                &layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut probe = ScrollProbe {
                set_y,
                ..ScrollProbe::default()
            };
            element
                .as_widget_mut()
                .operate(tree, layout::Layout::new(&node), renderer, &mut probe);
            if set_y.is_some() {
                let mut read = ScrollProbe::default();
                element.as_widget_mut().operate(
                    tree,
                    layout::Layout::new(&node),
                    renderer,
                    &mut read,
                );
                return Ok((
                    read.translation.ok_or("translation")?.y,
                    read.bounds.ok_or("bounds")?,
                ));
            }
            Ok((
                probe.translation.ok_or("translation")?.y,
                probe.bounds.ok_or("bounds")?,
            ))
        };

        let _ = probe_translation(&app, &mut tree, &renderer, size, Some(112.0))?;
        let (scrolled, bounds) = probe_translation(&app, &mut tree, &renderer, size, None)?;
        assert!((scrolled.abs() - 112.0).abs() < 0.5, "scrolled={scrolled}");
        assert_eq!(bounds, scrollable_bounds);

        let _ = app.update(Message::Menu(Point::new(320.0, 560.0), None, None, 0));
        assert!(app.menu.is_some());
        let (menu_open, _) = probe_translation(&app, &mut tree, &renderer, size, None)?;
        assert!(
            (menu_open - scrolled).abs() < 0.5,
            "opening menu reset track scroll: {scrolled} -> {menu_open}"
        );
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.menu.is_none());
        let (menu_closed, _) = probe_translation(&app, &mut tree, &renderer, size, None)?;
        assert!(
            (menu_closed - scrolled).abs() < 0.5,
            "closing menu reset track scroll: {scrolled} -> {menu_closed}"
        );

        let _ = app.update(Message::Action(Action::Export));
        assert!(app.export.is_some());
        let (export_open, _) = probe_translation(&app, &mut tree, &renderer, size, None)?;
        assert!((export_open - scrolled).abs() < 0.5);
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.export.is_none());
        let (export_closed, _) = probe_translation(&app, &mut tree, &renderer, size, None)?;
        assert!((export_closed - scrolled).abs() < 0.5);

        for resized in [
            iced::Size::new(1280.0, 820.0),
            iced::Size::new(850.0, 580.0),
            iced::Size::new(1100.0, 760.0),
        ] {
            let (after_resize, _) = probe_translation(&app, &mut tree, &renderer, resized, None)?;
            assert!(
                (after_resize - scrolled).abs() < 0.5,
                "resizing to {}x{} reset track scroll: {scrolled} -> {after_resize}",
                resized.width,
                resized.height
            );
        }
        Ok(())
    }

    #[test]
    fn compact_layout_keeps_whole_track_meter_ticks_and_elided_title()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let panel_gap = 1.0;
        for (width, height, scale) in [
            (440.0_f32, 400.0_f32, 1.0_f32),
            (640.0, 480.0, 1.5),
            (800.0, 600.0, 1.5),
            (1100.0, 760.0, 1.0),
            (1440.0, 1000.0, 1.0),
        ] {
            let metrics =
                super::editor_layout_metrics(iced::Size::new(width, height), scale, panel_gap);
            let min_timeline =
                (crate::timeline::RULER_HEIGHT + crate::timeline::DEFAULT_TRACK_HEIGHT + 28.0)
                    * scale;
            assert!(
                metrics.timeline_height + 0.01 >= min_timeline,
                "{width}x{height}@{scale}: timeline {} < {min_timeline}",
                metrics.timeline_height
            );
            let expected_meter = if width <= 800.0 {
                56.0 * scale
            } else {
                64.0 * scale
            };
            assert_eq!(
                metrics.meter_width, expected_meter,
                "{width}x{height}@{scale}"
            );

            let mut settings = Settings::default();
            settings.appearance.ui_scale = scale;
            let mut app = App::try_from_editor_options(
                EditorOptions {
                    project: many_track_project(),
                    project_dir: None,
                    project_path: None,
                    playback: None,
                    playback_error: Some("test audio disabled".to_owned()),
                },
                settings,
                ThemeRegistry::builtin(),
            )?;
            app.fit_timeline();
            let size = iced::Size::new(width, height);
            let mut element = app.view();
            let mut tree = Tree::new(&element);
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut scroll_probe = ScrollProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut scroll_probe,
            );
            let scroll_bounds = scroll_probe.bounds.ok_or("scroll bounds")?;
            assert!(
                scroll_bounds.height + 0.5 >= crate::timeline::DEFAULT_TRACK_HEIGHT * scale,
                "{width}x{height}@{scale}: one whole track must fit, viewport height {} < {}",
                scroll_bounds.height,
                crate::timeline::DEFAULT_TRACK_HEIGHT * scale
            );
            let mut text_probe = TextProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut text_probe,
            );
            let title_texts: Vec<&str> = text_probe
                .texts
                .iter()
                .map(|(text, _)| text.as_str())
                .filter(|text| {
                    text == &"Timeline QA" || text.contains('…') && text.starts_with("Tim")
                })
                .collect();
            if width <= 640.0 {
                assert!(
                    title_texts.iter().any(|text| text.ends_with('…')),
                    "{width}x{height}@{scale}: title must elide with ellipsis, got {title_texts:?}"
                );
            } else {
                assert!(
                    title_texts.contains(&"Timeline QA"),
                    "{width}x{height}@{scale}: full title must fit, got {title_texts:?}"
                );
            }
            let status = app.status_line().ok_or("status line")?;
            assert!(status.0.contains("test audio disabled"));
        }
        Ok(())
    }

    #[test]
    fn transport_status_prefers_preview_errors_and_updates_async()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        assert_eq!(
            app.status_line(),
            Some(("Audio unavailable: test audio disabled".to_owned(), false))
        );
        let no_device = App::try_from_editor_options(
            EditorOptions {
                project: Project::new(CanvasSettings::default()),
                project_dir: None,
                project_path: None,
                playback: None,
                playback_error: None,
            },
            Settings::default(),
            ThemeRegistry::builtin(),
        )?;
        assert_eq!(
            no_device.status_line(),
            Some(("Audio: no playback device".to_owned(), false))
        );

        app.preview = Some(Arc::new(ErrorPreviewBackend {
            error: Some("Preview render failed".to_owned()),
        }));
        assert_eq!(
            app.status_line(),
            Some(("Preview render failed".to_owned(), true))
        );
        app.preview_error = Some("GPU device lost: boom".to_owned());
        assert_eq!(
            app.status_line(),
            Some(("GPU device lost: boom".to_owned(), true)),
            "preview_error takes priority over backend current_error and transport"
        );

        let mut async_app = App::try_from_editor_options(
            EditorOptions {
                project: Project::new(CanvasSettings::default()),
                project_dir: None,
                project_path: None,
                playback: None,
                playback_error: None,
            },
            Settings::default(),
            ThemeRegistry::builtin(),
        )?;
        *async_app
            .preview_slot
            .lock()
            .map_err(|_| "preview slot poisoned")? =
            Some(Err("Preview GPU unavailable: async".to_owned()));
        let _ = async_app.update(Message::PreviewInitialized);
        assert_eq!(
            async_app.preview_error(),
            Some("Preview GPU unavailable: async")
        );
        assert_eq!(
            async_app.status_line(),
            Some(("Preview GPU unavailable: async".to_owned(), true))
        );
        *async_app
            .preview_slot
            .lock()
            .map_err(|_| "preview slot poisoned")? =
            Some(Ok(Arc::new(ErrorPreviewBackend { error: None })));
        let _ = async_app.update(Message::PreviewInitialized);
        assert!(async_app.preview_error().is_none());
        assert_eq!(
            async_app.status_line(),
            Some(("Audio: no playback device".to_owned(), false))
        );
        *async_app
            .playback_slot
            .lock()
            .map_err(|_| "playback slot poisoned")? =
            Some(Err("deferred device unavailable".to_owned()));
        let _ = async_app.update(Message::PlaybackInitialized);
        assert_eq!(
            async_app.status_line(),
            Some((
                "Audio unavailable: deferred device unavailable".to_owned(),
                false
            ))
        );
        Ok(())
    }

    #[test]
    fn history_panel_renders_ui_and_mcp_bracketed_badges_across_undo()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        app.apply_transaction(Transaction::new(
            "human edit",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("t-ui"), TrackKind::Video, "UI"),
            }],
        ))?;
        app.apply_transaction(Transaction::new(
            "agent edit",
            EditSource::Agent,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("t-mcp"), TrackKind::Video, "MCP"),
            }],
        ))?;
        let _ = app.update(Message::SetLeftTab(crate::ui_layout::LeftTab::History));
        let collect_labels = |app: &App| -> Result<Vec<String>, Box<dyn std::error::Error>> {
            let mut element = app.view();
            let mut tree = Tree::new(&element);
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, iced::Size::new(1280.0, 800.0)),
            );
            let mut probe = TextProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut probe,
            );
            Ok(probe.texts.into_iter().map(|(text, _)| text).collect())
        };
        let labels = collect_labels(&app)?;
        assert!(labels.iter().any(|text| text == "[UI]"), "{labels:?}");
        assert!(labels.iter().any(|text| text == "[MCP]"), "{labels:?}");
        assert!(labels.iter().any(|text| text == "human edit"), "{labels:?}");
        assert!(labels.iter().any(|text| text == "agent edit"), "{labels:?}");

        app.undo()?;
        let labels = collect_labels(&app)?;
        assert!(labels.iter().any(|text| text == "[UI]"), "{labels:?}");
        assert!(labels.iter().any(|text| text == "[MCP]"), "{labels:?}");
        Ok(())
    }

    #[test]
    fn preview_failure_draws_visible_fallback_with_error_text()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let mut app = test_app_with_project(widget_project())?;
        app.preview = Some(Arc::new(ErrorPreviewBackend {
            error: Some("decoder failed at frame 7".to_owned()),
        }));
        let mut element = app.view();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, iced::Size::new(1280.0, 800.0)),
        );
        let mut probe = TextProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        let texts: Vec<&str> = probe.texts.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            texts.contains(&"Preview unavailable"),
            "missing fallback title: {texts:?}"
        );
        assert!(
            texts.iter().any(|text| text.contains("decoder failed")),
            "missing fallback error text: {texts:?}"
        );
        Ok(())
    }

    #[test]
    fn header_menu_offers_rename_and_backspace_edits_name_instead_of_deleting_clip()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        use iced::advanced::widget::operation::focusable;
        use iced::advanced::widget::operation::text_input as text_input_op;
        use iced::keyboard::key::{Code, Named, Physical};
        use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let mut app = test_app_with_project(widget_project())?;
        let track_id = TrackId::from("t1");
        let clip_id = ClipId::from("a");
        app.selected_clips = BTreeSet::from([clip_id.clone()]);
        let menu_id = track_id.clone();
        let _ = app.update(Message::Menu(
            Point::new(60.0, 120.0),
            None,
            Some(menu_id),
            0,
        ));
        let size = iced::Size::new(1100.0, 760.0);
        {
            let mut element = app.view();
            let mut tree = Tree::new(&element);
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut texts = TextProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut texts,
            );
            assert!(
                texts.texts.iter().any(|(text, _)| text == "Rename Track"),
                "header context menu must include Rename Track"
            );
        }
        let _ = app.update(Message::Action(Action::Close));

        let input_id = super::headers::track_name_input_id(&track_id);
        let _ = app.update(Message::BeginRename(track_id.clone()));
        assert!(app.menu.is_none());
        let expected_name = app
            .snapshot()
            .project()
            .find_track(&track_id)
            .ok_or("track")?
            .1
            .name
            .clone();
        assert_eq!(app.rename, Some((track_id.clone(), expected_name.clone())));

        // Focus the stable track-name input directly on the widget tree. With
        // rename state cleared, a leaked Backspace/Delete shortcut would remove the
        // selected clip; the focused text input must capture both Backspace at the
        // start of the name and Backspace over a selection, publishing only Rename.
        app.rename = None;
        let key_event = iced::Event::Keyboard(KeyEvent::KeyPressed {
            key: Key::Named(Named::Backspace),
            modified_key: Key::Named(Named::Backspace),
            physical_key: Physical::Code(Code::Backspace),
            location: Location::Standard,
            modifiers: Modifiers::NONE,
            text: None,
            repeat: false,
        });
        let (captured, messages) = {
            let mut element = app.view();
            let mut tree = Tree::new(&element);
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut focus = focusable::focus::<()>(input_id.clone());
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut focus,
            );
            let mut move_front = text_input_op::move_cursor_to_front::<()>(input_id.clone());
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut move_front,
            );
            let mut messages = Vec::new();
            let mut captured = false;
            let send_backspace = |element: &mut iced::Element<'_, Message>,
                                  tree: &mut Tree,
                                  node: &layout::Node,
                                  messages: &mut Vec<Message>|
             -> bool {
                let mut shell = iced::advanced::Shell::new(messages);
                element.as_widget_mut().update(
                    tree,
                    &key_event,
                    layout::Layout::new(node),
                    mouse::Cursor::Available(Point::new(100.0, 100.0)),
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut shell,
                    &Rectangle::new(Point::ORIGIN, size),
                );
                shell.is_event_captured()
            };
            captured |= send_backspace(&mut element, &mut tree, &node, &mut messages);
            let mut select_all = text_input_op::select_all::<()>(input_id);
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut select_all,
            );
            captured |= send_backspace(&mut element, &mut tree, &node, &mut messages);
            (captured, messages)
        };
        assert!(captured);
        assert_eq!(
            messages,
            vec![
                Message::Rename(track_id.clone(), expected_name),
                Message::Rename(track_id.clone(), String::new()),
            ],
            "focused name input must consume Backspace as text editing"
        );
        let shortcut = if captured {
            None
        } else {
            super::actions::shortcut(key_event.clone())
        };
        assert_eq!(shortcut, None);
        assert_eq!(
            super::actions::shortcut(key_event),
            Some(Message::Action(Action::Delete)),
            "raw Backspace is still a global Delete shortcut when Ignored"
        );
        for message in messages {
            let _ = app.update(message);
        }
        assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 1);
        assert_eq!(
            app.snapshot().project().timeline.tracks[0].clips[0].id,
            clip_id
        );
        assert_eq!(app.engine.undo_depth(), 0);
        assert_eq!(app.rename, Some((track_id, String::new())));
        Ok(())
    }

    #[test]
    fn rename_focus_tracks_first_click_blurs_on_outside_click_and_escape()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::widget::Tree;
        use iced::keyboard::key::{Code, Named, Physical};
        use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let size = iced::Size::new(1100.0, 760.0);
        let track_id = TrackId::from("t1");

        for label in ["Play", "Loop", "Select", "+", "Fit"] {
            let mut app = test_app_with_project(video_project_with_work_area())?;
            let before_span = app.timeline_view().span_us;
            let mut tree = Tree::new(app.view());
            focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
            let point = {
                let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
                let mut probe = TextProbe::default();
                element.as_widget_mut().operate(
                    &mut tree,
                    iced::advanced::Layout::new(&node),
                    &renderer,
                    &mut probe,
                );
                let (_, bounds) = probe
                    .texts
                    .iter()
                    .find(|(text, _)| text == label)
                    .ok_or_else(|| format!("missing button label {label}"))?;
                Point::new(
                    bounds.x + bounds.width / 2.0,
                    bounds.y + bounds.height / 2.0,
                )
            };
            let cursor = mouse::Cursor::Available(point);
            let (messages, _) = {
                let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
                dispatch_view_event(
                    &mut element,
                    &mut tree,
                    &node,
                    &renderer,
                    size,
                    cursor,
                    &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                )
            };
            assert!(
                messages.iter().any(|message| matches!(
                    message,
                    Message::RenameFocus {
                        track_id: id,
                        focused: false
                    } if id == &track_id
                )),
                "clicking {label} must blur the name input: {messages:?}"
            );
            apply_messages(&mut app, messages);
            assert!(app.rename_focus.is_none(), "focus after clicking {label}");
            assert!(app.rename.is_none(), "draft after clicking {label}");
            let (messages, _) = {
                let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
                dispatch_view_event(
                    &mut element,
                    &mut tree,
                    &node,
                    &renderer,
                    size,
                    cursor,
                    &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                )
            };
            apply_messages(&mut app, messages);
            match label {
                "Play" => {
                    assert!(
                        app.transport.is_playing(),
                        "Play button must work after blur"
                    );
                    app.transport.pause();
                }
                "Loop" => assert!(app.transport.loop_enabled()),
                "Select" => assert_eq!(app.timeline_tool, TimelineTool::Move),
                "+" => assert!(app.timeline_view().span_us < before_span),
                "Fit" => assert_eq!(app.timeline_view().span_us, before_span),
                _ => {}
            }
        }

        // Clicking the player also blurs the rename field.
        {
            let mut app = test_app_with_project(video_project_with_work_area())?;
            let mut tree = Tree::new(app.view());
            focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
            let point = Point::new(550.0, 180.0);
            let (messages, _) = {
                let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
                dispatch_view_event(
                    &mut element,
                    &mut tree,
                    &node,
                    &renderer,
                    size,
                    mouse::Cursor::Available(point),
                    &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                )
            };
            assert!(messages.iter().any(|message| matches!(
                message,
                Message::RenameFocus {
                    track_id: id,
                    focused: false
                } if id == &track_id
            )));
            apply_messages(&mut app, messages);
            assert!(app.rename_focus.is_none());
            assert!(app.rename.is_none());
        }

        // Escape is captured by the focused input, unfocuses it and reports blur.
        {
            let mut app = test_app_with_project(video_project_with_work_area())?;
            let mut tree = Tree::new(app.view());
            focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
            let escape = iced::Event::Keyboard(KeyEvent::KeyPressed {
                key: Key::Named(Named::Escape),
                modified_key: Key::Named(Named::Escape),
                physical_key: Physical::Code(Code::Escape),
                location: Location::Standard,
                modifiers: Modifiers::NONE,
                text: None,
                repeat: false,
            });
            let (messages, captured) = {
                let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
                dispatch_view_event(
                    &mut element,
                    &mut tree,
                    &node,
                    &renderer,
                    size,
                    mouse::Cursor::Unavailable,
                    &escape,
                )
            };
            assert!(captured);
            assert!(messages.iter().any(|message| matches!(
                message,
                Message::RenameFocus {
                    track_id: id,
                    focused: false
                } if id == &track_id
            )));
            apply_messages(&mut app, messages);
            assert!(app.rename_focus.is_none());
            assert!(app.rename.is_none());
        }
        Ok(())
    }

    #[test]
    fn rename_focus_blocks_shortcuts_until_blur_then_restores_them()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let size = iced::Size::new(1100.0, 760.0);
        let track_id = TrackId::from("t1");
        let mut app = test_app_with_project(video_project_with_work_area())?;
        app.selected_clips = BTreeSet::from([ClipId::from("a")]);
        app.action(Action::Toggle);
        assert_eq!(app.engine.undo_depth(), 1);
        assert!(!app.snapshot().project().timeline.tracks[0].clips[0].enabled);
        let before_revision = app.snapshot().revision();
        let before_project = app.snapshot().project().clone();
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        for message in [
            Message::Undo,
            Message::Redo,
            Message::Action(Action::Clear),
            Message::Action(Action::Delete),
            Message::Action(Action::Toggle),
            Message::Action(Action::Copy),
        ] {
            let _ = app.update(message);
            assert_eq!(app.snapshot().revision(), before_revision);
            assert_eq!(app.snapshot().project(), &before_project);
            assert_eq!(app.engine.undo_depth(), 1);
            assert_eq!(app.rename_focus, Some(track_id.clone()));
        }
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Available(Point::new(550.0, 180.0)),
                &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            )
        };
        apply_messages(&mut app, messages);
        assert!(app.rename_focus.is_none());
        assert!(app.rename.is_none());

        let _ = app.update(Message::Undo);
        assert_eq!(app.engine.undo_depth(), 0);
        assert!(app.snapshot().project().timeline.tracks[0].clips[0].enabled);
        let _ = app.update(Message::Redo);
        assert_eq!(app.engine.undo_depth(), 1);
        assert!(!app.snapshot().project().timeline.tracks[0].clips[0].enabled);
        let _ = app.update(Message::Action(Action::Clear));
        assert!(app.snapshot().project().timeline.work_area.is_none());
        Ok(())
    }

    #[test]
    fn right_click_in_focused_track_name_clears_focus_before_menu()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        use iced::futures::StreamExt;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let size = iced::Size::new(1100.0, 760.0);
        let track_id = TrackId::from("t1");
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        let input_id = super::headers::track_name_input_id(&track_id);
        let click = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            let mut probe = FocusBoundsProbe {
                target: input_id.clone(),
                bounds: None,
            };
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut probe,
            );
            let bounds = probe.bounds.ok_or("rename input bounds")?;
            Point::new(
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            )
        };
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Available(click),
                &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
            )
        };
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, Message::Menu(..))),
            "right click inside the name field must still open the header menu: {messages:?}"
        );
        let mut tasks = Vec::new();
        for message in messages {
            tasks.push(app.update(message));
        }
        assert!(app.menu.is_some());
        assert!(app.rename_focus.is_none());
        assert!(app.rename.is_none());

        struct FocusStateProbe {
            target: iced::widget::Id,
            focused: bool,
        }
        impl iced::advanced::widget::Operation for FocusStateProbe {
            fn traverse(
                &mut self,
                operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
            ) {
                operate(self);
            }
            fn focusable(
                &mut self,
                id: Option<&iced::widget::Id>,
                _bounds: Rectangle,
                state: &mut dyn iced::advanced::widget::operation::Focusable,
            ) {
                if id == Some(&self.target) {
                    self.focused = state.is_focused();
                }
            }
        }

        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        for task in tasks {
            let Some(mut stream) = iced_runtime::task::into_stream(task) else {
                continue;
            };
            while let Some(action) = pollster::block_on(stream.next()) {
                if let iced_runtime::Action::Widget(mut operation) = action {
                    element.as_widget_mut().operate(
                        &mut tree,
                        layout::Layout::new(&node),
                        &renderer,
                        &mut *operation,
                    );
                }
            }
        }
        let mut focus = FocusStateProbe {
            target: input_id,
            focused: true,
        };
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut focus,
        );
        assert!(
            !focus.focused,
            "opening the menu must unfocus the name input"
        );
        Ok(())
    }

    #[test]
    fn enter_commits_rename_unfocuses_input_and_restores_shortcuts()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        use iced::futures::StreamExt;
        use iced::keyboard::key::{Code, Named, Physical};
        use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let size = iced::Size::new(1100.0, 760.0);
        let track_id = TrackId::from("t1");
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        let _ = app.update(Message::Rename(track_id.clone(), "Renamed".into()));
        let enter = iced::Event::Keyboard(KeyEvent::KeyPressed {
            key: Key::Named(Named::Enter),
            modified_key: Key::Named(Named::Enter),
            physical_key: Physical::Code(Code::Enter),
            location: Location::Standard,
            modifiers: Modifiers::NONE,
            text: None,
            repeat: false,
        });
        let (messages, captured) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Unavailable,
                &enter,
            )
        };
        assert!(captured);
        assert!(messages.iter().any(|message| matches!(
            message,
            Message::Property(change)
                if matches!(**change, kerframe_core::PropertyChange::TrackName { .. })
        )));
        let mut tasks = Vec::new();
        for message in messages {
            tasks.push(app.update(message));
        }
        assert!(app.rename.is_none());
        assert!(app.rename_focus.is_none());
        assert_eq!(
            app.snapshot()
                .project()
                .find_track(&track_id)
                .ok_or("track")?
                .1
                .name,
            "Renamed"
        );

        struct FocusStateProbe {
            target: iced::widget::Id,
            focused: bool,
        }
        impl iced::advanced::widget::Operation for FocusStateProbe {
            fn traverse(
                &mut self,
                operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
            ) {
                operate(self);
            }
            fn focusable(
                &mut self,
                id: Option<&iced::widget::Id>,
                _bounds: Rectangle,
                state: &mut dyn iced::advanced::widget::operation::Focusable,
            ) {
                if id == Some(&self.target) {
                    self.focused = state.is_focused();
                }
            }
        }

        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        for task in tasks {
            let Some(mut stream) = iced_runtime::task::into_stream(task) else {
                continue;
            };
            while let Some(action) = pollster::block_on(stream.next()) {
                if let iced_runtime::Action::Widget(mut operation) = action {
                    element.as_widget_mut().operate(
                        &mut tree,
                        layout::Layout::new(&node),
                        &renderer,
                        &mut *operation,
                    );
                }
            }
        }
        let mut probe = FocusStateProbe {
            target: super::headers::track_name_input_id(&track_id),
            focused: true,
        };
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        assert!(!probe.focused, "Enter must unfocus the track name input");
        drop(element);

        let revision = app.snapshot().revision();
        let _ = app.update(Message::Undo);
        assert_eq!(app.snapshot().revision(), revision + 1);
        assert_eq!(
            app.snapshot()
                .project()
                .find_track(&track_id)
                .ok_or("track after undo")?
                .1
                .name,
            "t1"
        );
        assert!(app.snapshot().project().timeline.work_area.is_some());
        let _ = app.update(Message::Action(Action::Clear));
        assert!(app.snapshot().project().timeline.work_area.is_none());
        Ok(())
    }

    #[test]
    fn begin_rename_cursor_move_before_focus_task_keeps_draft()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let size = iced::Size::new(1100.0, 760.0);
        let track_id = TrackId::from("t1");
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let mut tree = Tree::new(app.view());
        let _ = app.update(Message::BeginRename(track_id.clone()));
        assert_eq!(app.rename_focus, Some(track_id.clone()));
        assert!(app.rename.is_some());
        let events = [
            iced::Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(550.0, 300.0),
            }),
            iced::Event::Window(iced::window::Event::RedrawRequested(
                std::time::Instant::now(),
            )),
        ];
        for event in events {
            let (messages, _) = {
                let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
                dispatch_view_event(
                    &mut element,
                    &mut tree,
                    &node,
                    &renderer,
                    size,
                    mouse::Cursor::Available(Point::new(550.0, 300.0)),
                    &event,
                )
            };
            assert!(
                !messages
                    .iter()
                    .any(|message| matches!(message, Message::RenameFocus { focused: false, .. })),
                "events before the async focus task must not cancel BeginRename: {messages:?}"
            );
            apply_messages(&mut app, messages);
            assert_eq!(app.rename_focus, Some(track_id.clone()));
            assert!(app.rename.is_some());
        }
        Ok(())
    }

    #[tokio::test]
    async fn ruler_click_after_end_restores_status_and_notifies_stream()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::futures::StreamExt;
        let app = App::try_from_editor_options(
            EditorOptions {
                project: video_project_with_work_area(),
                project_dir: None,
                project_path: None,
                playback: None,
                playback_error: None,
            },
            Settings::default(),
            ThemeRegistry::builtin(),
        )?;
        let transport = Arc::clone(&app.transport);
        assert!(transport.apply_playback_event(kerframe_audio::PlaybackEvent::EndOfInput));
        assert_eq!(
            app.status_line().map(|(status, _)| status),
            Some("End of input".to_owned())
        );
        let key = TransportSubscriptionKey(Arc::clone(&transport));
        let mut stream = transport_event_stream(&key);
        let cache = canvas::Cache::new();
        let program = timeline_program(&app, &cache);
        let bounds = widget_bounds();
        let mut state = TimelineState::default();
        let point = Point::new(bounds.x + 50.0, bounds.y + 10.0);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, point).ok_or("ruler press")?;
        assert_eq!(message, None, "ruler scrub press stays zero-message");
        assert_eq!(
            app.status_line().map(|(status, _)| status),
            Some("Audio: no playback device".to_owned()),
            "zero-message ruler scrub must restore the displayed status immediately"
        );
        let item = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .map_err(|_| "status stream timed out")?
            .ok_or("status stream ended")?;
        assert!(
            matches!(item, super::TransportStreamEvent::Status),
            "status change must wake the UI subscription without a button press"
        );
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            point,
        )
        .ok_or("ruler release")?;
        assert_eq!(message, None, "ruler scrub release stays zero-message");
        Ok(())
    }

    #[test]
    fn handle_release_without_cursor_uses_local_point_at_nonzero_origin()
    -> Result<(), Box<dyn std::error::Error>> {
        use InteractiveEditKind::{TrimClip, VolumeDrag, WorkAreaDrag};
        let run = |kind: InteractiveEditKind,
                   x: f32,
                   y: f32,
                   dx: f32,
                   dy: f32,
                   cursor_unavailable: bool|
         -> Result<Project, Box<dyn std::error::Error>> {
            let mut project = audio_move_project();
            project.timeline.work_area = Some((1_000_000, 3_000_000));
            let mut app = test_app_with_project(project)?;
            app.set_timeline_tool(TimelineTool::Move);
            let cache = canvas::Cache::new();
            let program = timeline_program(&app, &cache);
            let bounds = widget_bounds();
            assert!((bounds.x - 40.0).abs() < f32::EPSILON);
            let mut state = TimelineState::default();
            let p = Point::new(bounds.x + x, bounds.y + y);
            seed_timeline_geometry(&program, &mut state, bounds, p);
            assert_eq!(
                timeline_press(&program, &mut state, bounds, p)
                    .ok_or("press")?
                    .0,
                None
            );
            assert_eq!(app.active_interactive_edit().map(|e| e.kind), Some(kind));
            let end = Point::new(p.x + dx, p.y + dy);
            let (message, status) =
                timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                    .ok_or("motion")?;
            assert_eq!(message, None);
            assert_eq!(status, iced::event::Status::Captured);
            assert_eq!(
                timeline_redraw(&program, &mut state, bounds, end)
                    .ok_or("redraw")?
                    .0,
                None
            );
            let message = if cursor_unavailable {
                let action = <TimelineProgram<'_> as canvas::Program<Message>>::update(
                    &program,
                    &mut state,
                    &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                    bounds,
                    mouse::Cursor::Unavailable,
                )
                .ok_or("release")?;
                let (message, _, _) = action.into_inner();
                message.ok_or("commit")?
            } else {
                timeline_mouse_update(
                    &program,
                    &mut state,
                    &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                    bounds,
                    end,
                )
                .ok_or("release")?
                .0
                .ok_or("commit")?
            };
            let _ = app.update(message);
            assert_eq!(
                app.engine.undo_depth(),
                1,
                "{kind:?} {:?}",
                app.action_error()
            );
            Ok(app.snapshot().project().clone())
        };
        for (kind, x, y, dx, dy) in [
            (TrimClip, 101.0, 106.0, 50.0, 0.0),
            (WorkAreaDrag, 100.0, 10.0, 50.0, 0.0),
            (VolumeDrag, 150.0, 163.0, 0.0, 18.0),
        ] {
            let with_cursor = run(kind, x, y, dx, dy, false)?;
            let without_cursor = run(kind, x, y, dx, dy, true)?;
            assert_eq!(
                with_cursor, without_cursor,
                "{kind:?} release without cursor must commit the same edit at nonzero origin"
            );
        }
        Ok(())
    }

    #[test]
    fn scrub_tool_alt_drag_duplicates_clip_like_move() -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        let mut source = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
        source.push_clip(Clip::new_text(
            ClipId::from("a"),
            TextClipData::plain("a"),
            1_000_000,
            1_000_000,
        ));
        project.push_track(source);
        project.push_track(Track::new(
            TrackId::from("t2"),
            TrackKind::OverlayText,
            "T2",
        ));
        let mut app = test_app_with_project(project)?;
        assert_eq!(app.timeline_tool(), TimelineTool::Move);
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let start = Point::new(bounds.x + 150.0, bounds.y + 106.0);
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::ALT,
            )),
            bounds,
            start,
        );
        assert_eq!(
            timeline_press(&program, &mut state, bounds, start)
                .ok_or("press")?
                .0,
            None
        );
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::DuplicateClips)
        );
        let end = Point::new(bounds.x + 350.0, bounds.y + 50.0);
        let (message, status) =
            timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                .ok_or("motion")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(
            timeline_redraw(&program, &mut state, bounds, end)
                .ok_or("redraw")?
                .0,
            None
        );
        let message = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("release")?
        .0
        .ok_or("commit")?;
        let _ = app.update(message);
        assert_eq!(app.engine.undo_depth(), 1, "{:?}", app.action_error());
        let snapshot = app.snapshot();
        let tracks = &snapshot.project().timeline.tracks;
        assert_eq!(tracks[0].clips.len(), 1);
        assert_eq!(tracks[1].clips.len(), 1);
        assert_ne!(tracks[1].clips[0].id, ClipId::from("a"));
        assert!(app.active_interactive_edit().is_none());
        Ok(())
    }

    #[test]
    fn transient_action_errors_do_not_reserve_editor_layout_space() {
        for size in [
            iced::Size::new(1280.0, 800.0),
            iced::Size::new(440.0, 400.0),
        ] {
            let metrics = super::editor_layout_metrics(size, 1.0, 1.0);
            let min_timeline = crate::timeline::RULER_HEIGHT
                + crate::timeline::DEFAULT_TRACK_HEIGHT
                + super::headers::FOOTER_HEIGHT;
            assert!(
                metrics.timeline_height + 0.01 >= min_timeline,
                "{size:?}: timeline {} < {min_timeline}",
                metrics.timeline_height
            );
        }
    }

    #[test]
    fn appearance_toggles_are_wired_to_timeline_media_and_badges()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{Asset, AssetKind, AssetMetadata};
        let mut project = Project::new(CanvasSettings {
            width: 320,
            height: 180,
            ..CanvasSettings::default()
        });
        let asset = Asset::new(
            kerframe_core::AssetId::from("video"),
            AssetKind::Video,
            "clip.mp4",
            "",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 320,
                height: 180,
                ..AssetMetadata::default()
            },
        );
        project
            .assets
            .insert(asset.id.clone(), Arc::new(asset.clone()));
        let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
        track.push_clip(Clip::new_media(
            ClipId::from("clip"),
            asset.id,
            0,
            0,
            2_000_000,
        ));
        project.push_track(track);
        let mut settings = Settings::default();
        settings.appearance.show_timeline_thumbnails = false;
        settings.appearance.show_clip_badges = false;
        let mut app = App::try_from_editor_options(
            EditorOptions {
                project: project.clone(),
                project_dir: None,
                project_path: None,
                playback: None,
                playback_error: Some("test audio disabled".to_owned()),
            },
            settings,
            ThemeRegistry::builtin(),
        )?;
        let _ = app.update(Message::TimelineBounds {
            width: 800.0,
            height: 300.0,
        });
        assert_eq!(
            app.timeline_media.pending_counts().1,
            0,
            "thumbnails must stay disabled when appearance.show_timeline_thumbnails is false"
        );
        assert!(!app.settings().appearance.show_clip_badges);
        // The tracks program receives the appearance flags from App::view.
        let cache = canvas::Cache::new();
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(0, project));
        let program = TimelineProgram::new(
            snapshot,
            app.tokens().clone(),
            app.timeline_view().viewport(800.0),
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        assert!(program.shows_clip_badges());
        assert!(!program.with_clip_badges(false).shows_clip_badges());
        Ok(())
    }
    #[test]
    fn multi_selection_shift_ctrl_marquee_and_group_operations_use_one_transaction()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(
            Rational::new(30, 1),
            &[
                ("a", 1_000_000, 1_000_000),
                ("b", 2_500_000, 1_000_000),
                ("c", 4_000_000, 1_000_000),
            ],
        );
        let mut app = test_app_with_project(project)?;
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let point =
            |time_us: TimeUs| Point::new(bounds.x + viewport.time_to_x(time_us), bounds.y + 50.0);
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        seed_timeline_geometry(&program, &mut state, bounds, point(1_200_000));
        // Plain click selects one clip and establishes the range anchor.
        let (message, _) =
            timeline_press(&program, &mut state, bounds, point(1_200_000)).ok_or("plain press")?;
        assert!(message.is_none());
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            point(1_200_000),
        )
        .ok_or("release")?;
        assert_eq!(message, Some(Message::Select(Some(ClipId::from("a")))));
        let _ = app.update(message.ok_or("select")?);
        assert_eq!(app.selected_clips, BTreeSet::from([ClipId::from("a")]));
        // Shift-click selects the contiguous range from the anchor.
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::SHIFT,
            )),
            bounds,
            point(4_200_000),
        );
        let (message, _) =
            timeline_press(&program, &mut state, bounds, point(4_200_000)).ok_or("shift press")?;
        assert_eq!(message, Some(Message::SelectRange(ClipId::from("c"))));
        let _ = app.update(message.ok_or("range")?);
        assert_eq!(
            app.selected_clips,
            BTreeSet::from([ClipId::from("a"), ClipId::from("b"), ClipId::from("c"),])
        );
        // Ctrl-click toggles a single clip without discarding the rest.
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::CTRL,
            )),
            bounds,
            point(2_700_000),
        );
        let (message, _) =
            timeline_press(&program, &mut state, bounds, point(2_700_000)).ok_or("ctrl press")?;
        assert_eq!(message, Some(Message::SelectToggle(ClipId::from("b"))));
        let _ = app.update(message.ok_or("toggle")?);
        assert_eq!(
            app.selected_clips,
            BTreeSet::from([ClipId::from("a"), ClipId::from("c")])
        );

        // Group toggle and delete are single transactions over the selection.
        app.action(Action::Toggle);
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        let track = &snapshot.project().timeline.tracks[0];
        assert!(!track.clips[0].enabled);
        assert!(track.clips[1].enabled);
        assert!(!track.clips[2].enabled);
        app.undo()?;
        app.action(Action::Delete);
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        let remaining = &snapshot.project().timeline.tracks[0].clips;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, ClipId::from("b"));
        app.undo()?;
        assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 3);

        // Marquee drag on empty track space publishes only on release and selects intersections.
        app.set_timeline_tool(TimelineTool::Move);
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let start = Point::new(bounds.x + viewport.time_to_x(500_000), bounds.y + 50.0);
        let end = Point::new(bounds.x + viewport.time_to_x(3_200_000), bounds.y + 60.0);
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, start).ok_or("marquee press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let (message, status) =
            timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                .ok_or("marquee move")?;
        assert_eq!(message, None, "motion must not publish App messages");
        assert_eq!(status, iced::event::Status::Captured);
        let _ = timeline_redraw(&program, &mut state, bounds, end);
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("marquee release")?;
        let Some(Message::SelectMany(ids, false)) = message else {
            panic!("expected box selection, got {message:?}");
        };
        assert_eq!(
            ids.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([ClipId::from("a"), ClipId::from("b")])
        );
        assert_eq!(app.engine.undo_depth(), 0);
        Ok(())
    }

    #[test]
    fn group_move_commits_selected_clips_in_one_transaction_on_mouse_up()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(
            Rational::new(30, 1),
            &[("a", 1_000_000, 1_000_000), ("b", 3_000_000, 1_000_000)],
        );
        let mut app = test_app_with_project(project)?;
        app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("b")]);
        app.selection_anchor = Some(ClipId::from("a"));
        app.set_timeline_tool(TimelineTool::Move);
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let program = timeline_program(&app, &cache);
        let viewport = app.timeline_view().viewport(bounds.width);
        let start = Point::new(bounds.x + viewport.time_to_x(1_200_000), bounds.y + 50.0);
        let end = Point::new(bounds.x + viewport.time_to_x(1_700_000), bounds.y + 50.0);
        let mut state = TimelineState::default();
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let (message, _) =
            timeline_press(&program, &mut state, bounds, start).ok_or("group move press")?;
        assert_eq!(message, None);
        let (message, status) =
            timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                .ok_or("group move motion")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let _ = timeline_redraw(&program, &mut state, bounds, end);
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("group move release")?;
        let Some(Message::MoveClips(identity, revision, commands)) = message else {
            panic!("expected group move, got {message:?}");
        };
        assert_eq!(identity, app.snapshot().identity());
        assert_eq!(revision, app.snapshot().revision());
        assert_eq!(commands.len(), 2);
        let _ = app.update(Message::MoveClips(identity, revision, commands));
        assert_eq!(app.engine.undo_depth(), 1);
        assert!(app.action_error().is_none());
        let snapshot = app.snapshot();
        let clips = &snapshot.project().timeline.tracks[0].clips;
        assert_eq!(clips[0].timeline_start, 1_500_000);
        assert_eq!(clips[1].timeline_start, 3_500_000);
        app.undo()?;
        let snapshot = app.snapshot();
        let clips = &snapshot.project().timeline.tracks[0].clips;
        assert_eq!(clips[0].timeline_start, 1_000_000);
        assert_eq!(clips[1].timeline_start, 3_000_000);
        Ok(())
    }

    #[test]
    fn copy_paste_attributes_preserves_keyframes_and_new_effect_ids_in_one_transaction()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{
            Animated, AudioChannelMode, Effect, EffectId, EffectKind, Keyframe, Vec2,
        };
        let mut project = project_with_clips(
            Rational::new(30, 1),
            &[
                ("a", 1_000_000, 2_000_000),
                ("b", 3_500_000, 2_000_000),
                ("c", 6_000_000, 2_000_000),
            ],
        );
        {
            let track = Arc::make_mut(&mut project.timeline.tracks[0]);
            let source = Arc::make_mut(&mut track.clips[0]);
            source.transform.position = Animated::Keyframed(vec![
                Keyframe::new(0, Vec2::new(0.2, 0.1), Default::default()),
                Keyframe::new(1_000_000, Vec2::new(-0.2, 0.3), Default::default()),
            ]);
            source.transform.opacity = Animated::Keyframed(vec![
                Keyframe::new(0, 0.4, Default::default()),
                Keyframe::new(1_500_000, 1.0, Default::default()),
            ]);
            source.crop.left = 0.125;
            source.layer_params.corner_radius = Animated::Static(0.2);
            source.video_fade_in_us = 200_000;
            source.video_fade_out_us = 350_000;
            source.audio.volume = Animated::Static(0.5);
            source.audio.pan = -0.25;
            source.audio.fade_in_us = 100_000;
            source.audio.fade_out_us = 150_000;
            source.audio.channel_mode = AudioChannelMode::MonoMix;
            source.effects.push(Effect::new(
                EffectId::from("grade"),
                EffectKind::color_grade(),
            ));
        }
        let mut app = test_app_with_project(project)?;
        app.selected_clips = BTreeSet::from([ClipId::from("a")]);
        app.selection_anchor = Some(ClipId::from("a"));
        assert!(app.copy_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 0);
        app.selected_clips = BTreeSet::from([ClipId::from("b"), ClipId::from("c")]);
        app.selection_anchor = Some(ClipId::from("b"));
        assert!(app.paste_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
        let snapshot = app.snapshot();
        let track = &snapshot.project().timeline.tracks[0];
        let source = &track.clips[0];
        for target in &track.clips[1..] {
            assert_eq!(target.transform.position, source.transform.position);
            assert_eq!(target.transform.opacity, source.transform.opacity);
            assert_eq!(target.crop, source.crop);
            assert_eq!(
                target.layer_params.corner_radius,
                source.layer_params.corner_radius
            );
            assert_eq!(
                (target.video_fade_in_us, target.video_fade_out_us),
                (200_000, 350_000)
            );
            // Text/visual targets do not receive audio attributes; their defaults stay intact.
            assert_eq!(target.audio.volume, Animated::Static(1.0));
            assert_eq!(target.audio.pan, 0.0);
            assert_eq!((target.audio.fade_in_us, target.audio.fade_out_us), (0, 0));
            assert_eq!(target.audio.channel_mode, AudioChannelMode::Stereo);
            assert_eq!(target.effects.len(), 1);
            assert_eq!(target.effects[0].kind, source.effects[0].kind);
            assert_ne!(target.effects[0].id, source.effects[0].id);
        }
        assert_ne!(track.clips[1].effects[0].id, track.clips[2].effects[0].id);
        app.undo()?;
        let snapshot = app.snapshot();
        let track = &snapshot.project().timeline.tracks[0];
        assert_eq!(track.clips[1].transform.opacity, Animated::Static(1.0));
        assert!(track.clips[1].effects.is_empty());
        Ok(())
    }

    #[test]
    fn fade_handles_edit_video_and_audio_fades_without_touching_opacity_keyframes()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{Animated, Keyframe};
        // Video fade on a visual clip keeps the opacity keyframes intact.
        let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
        {
            let track = Arc::make_mut(&mut project.timeline.tracks[0]);
            let clip = Arc::make_mut(&mut track.clips[0]);
            clip.transform.opacity = Animated::Keyframed(vec![
                Keyframe::new(0, 1.0, Default::default()),
                Keyframe::new(1_000_000, 0.5, Default::default()),
            ]);
        }
        let mut app = test_app_with_project(project)?;
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, start).ok_or("fade press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::FadeDrag)
        );
        let end = Point::new(
            bounds.x + viewport.time_to_x(1_500_000) + 0.0,
            bounds.y + 28.0,
        );
        let (message, _) =
            timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                .ok_or("fade move")?;
        assert_eq!(message, None);
        let _ = timeline_redraw(&program, &mut state, bounds, end);
        let preview = app
            .preview_override()
            .ok_or("video fade preview override")?;
        assert_eq!(
            preview.video_fade,
            Some((kerframe_core::TrimEdge::Start, 500_000))
        );
        let snapshot = app.snapshot();
        assert_eq!(
            snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
            0,
            "live preview must not mutate the project"
        );
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("fade release")?;
        assert!(
            app.preview_override().is_none(),
            "MouseUp clears live preview"
        );
        let Some(Message::Edit(_, _, command)) = message else {
            panic!("expected fade edit, got {message:?}");
        };
        assert!(matches!(
            command.as_ref(),
            EditCommand::SetProperty {
                change: kerframe_core::PropertyChange::VideoFade {
                    duration_us: 500_000,
                    ..
                }
            }
        ));
        // Message::Edit applies the single transaction on MouseUp.
        let _ = app.update(Message::Edit(
            app.snapshot().identity(),
            app.snapshot().revision(),
            command,
        ));
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.video_fade_in_us, 500_000);
        assert_eq!(
            clip.transform.opacity,
            Animated::Keyframed(vec![
                Keyframe::new(0, 1.0, Default::default()),
                Keyframe::new(1_000_000, 0.5, Default::default()),
            ])
        );

        // Audio fade handle edits AudioParams.fade_* on an Audio track.
        use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo};
        let asset_id = AssetId::from("sound");
        let mut audio_project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        audio_project.assets.insert(
            asset_id.clone(),
            Arc::new(Asset::new(
                asset_id.clone(),
                AssetKind::Audio,
                "sound.wav",
                "",
                AssetMetadata {
                    duration_us: 4_000_000,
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
        let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        audio_track.push_clip(Clip::new_media(
            ClipId::from("sound-clip"),
            asset_id,
            1_000_000,
            0,
            2_000_000,
        ));
        audio_project.push_track(audio_track);
        let mut audio_app = test_app_with_project(audio_project)?;
        let program = timeline_program(&audio_app, &cache);
        let mut state = TimelineState::default();
        let start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let _ = timeline_press(&program, &mut state, bounds, start).ok_or("audio fade press")?;
        assert_eq!(
            audio_app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::FadeDrag)
        );
        let end = Point::new(bounds.x + viewport.time_to_x(1_500_000), bounds.y + 28.0);
        let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("audio fade move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, end);
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("audio fade release")?;
        let Some(Message::Edit(_, _, command)) = message else {
            panic!("expected audio fade edit, got {message:?}");
        };
        let _ = audio_app.update(Message::Edit(
            audio_app.snapshot().identity(),
            audio_app.snapshot().revision(),
            command,
        ));
        assert_eq!(audio_app.engine.undo_depth(), 1);
        let snapshot = audio_app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.audio.fade_in_us, 500_000);
        assert_eq!(clip.audio.fade_out_us, 0);
        Ok(())
    }

    #[test]
    fn ripple_delete_gap_menu_and_revision_stay_inside_engine_transaction()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(
            Rational::new(30, 1),
            &[("a", 0, 1_000_000), ("b", 3_000_000, 1_000_000)],
        );
        let mut app = test_app_with_project(project)?;
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let empty = Point::new(bounds.x + viewport.time_to_x(2_000_000), bounds.y + 50.0);
        seed_timeline_geometry(&program, &mut state, bounds, empty);
        let (message, status) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
            bounds,
            empty,
        )
        .ok_or("right press")?;
        assert_eq!(status, iced::event::Status::Captured);
        let Some(Message::GapMenu(_, Some(track), time)) = message else {
            panic!("expected gap menu, got {message:?}");
        };
        assert_eq!(track, TrackId::from("t1"));
        assert_eq!(time, 2_000_000);
        let _ = app.update(Message::GapMenu(empty, Some(track.clone()), time));
        assert!(app.gap_menu.is_some());
        let _ = app.update(Message::Edit(
            app.snapshot().identity(),
            app.snapshot().revision(),
            Box::new(EditCommand::RippleDeleteGap {
                track_id: track,
                start_us: time,
                ripple_scope: kerframe_core::RippleScope::AllUnlockedTracks,
            }),
        ));
        assert!(app.gap_menu.is_none());
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        let track = &snapshot.project().timeline.tracks[0];
        assert_eq!(track.clips[0].timeline_start, 0);
        assert_eq!(track.clips[1].timeline_start, 1_000_000);
        app.undo()?;
        let snapshot = app.snapshot();
        let track = &snapshot.project().timeline.tracks[0];
        assert_eq!(track.clips[1].timeline_start, 3_000_000);
        Ok(())
    }

    #[test]
    fn mixed_track_rows_hit_the_original_model_indices() -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings::default());
        for (id, kind) in [
            ("v1", TrackKind::Video),
            ("a1", TrackKind::Audio),
            ("v2", TrackKind::Video),
            ("a2", TrackKind::Audio),
            ("t1", TrackKind::OverlayText),
        ] {
            project.push_track(Track::new(TrackId::from(id), kind, id));
        }
        let mut app = test_app_with_project(project)?;
        assert!(app.set_track_height(TrackId::from("v2"), 84.0));
        let viewport = app.timeline_viewport(800.0);
        let geometry = crate::timeline::TrackLayout::new(&viewport, 1.0);
        let mut y = geometry.ruler_height;
        for index in [4, 2, 0, 1, 3] {
            assert_eq!(geometry.track_top(index), y);
            y += geometry.track_height_at(index);
            assert_eq!(geometry.track_index_at_y(y - 1.0), index);
        }
        Ok(())
    }

    #[test]
    fn live_audio_preview_drag_writes_override_without_history_or_project_revision()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(audio_move_project())?;
        let revision = app.snapshot().revision();
        let undo_depth = app.engine.undo_depth();
        let history_len = app.engine.history_entries().len();
        let track = TrackId::from("audio");
        let clip = ClipId::from("sound-clip");

        app.transport.preview_track_gain(&track, -6.0);
        app.transport.preview_clip_volume(&clip, 0.5);
        let live = app.transport.live_audio_override();
        assert_eq!(live.track_gain_db(&track, revision), Some(-6.0));
        assert_eq!(live.clip_volume(&clip, revision), Some(0.5));
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.engine.undo_depth(), undo_depth);
        assert_eq!(app.engine.history_entries().len(), history_len);

        app.transport.clear_track_gain_preview();
        app.transport.clear_clip_volume_preview(&clip);
        let live = app.transport.live_audio_override();
        assert_eq!(live.track_gain_db(&track, revision), None);
        assert_eq!(live.clip_volume(&clip, revision), None);

        // MouseUp commits exactly one transaction / one history step.
        let _ = app.update(Message::CommitTrackGain {
            track_id: track,
            gain_db: -6.0,
        });
        assert_eq!(app.snapshot().revision(), revision + 1);
        assert_eq!(app.engine.undo_depth(), undo_depth + 1);
        assert_eq!(app.engine.history_entries().len(), history_len + 1);
        Ok(())
    }

    #[test]
    fn splitter_commit_uses_the_same_viewport_clamp_as_drag_limits()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let _ = app.update(Message::WindowResized(iced::Size::new(1280.0, 900.0)));
        let scale = app.tokens.ui_scale.max(0.01);
        let (_, _, expected_max) = crate::clamp_layout_values(
            1280.0 / scale,
            900.0 / scale,
            app.ui_layout().left_width_px,
            app.ui_layout().inspector_width_px,
            1_000_000.0,
        );
        let _ = app.update(Message::SplitterCommitted(
            super::SplitterKind::TimelineHeight,
            10_000.0,
        ));
        assert_eq!(app.ui_layout().timeline_height_px, expected_max);
        let (_, _, after) = crate::clamp_layout_values(
            1280.0 / scale,
            900.0 / scale,
            app.ui_layout().left_width_px,
            app.ui_layout().inspector_width_px,
            10_000.0,
        );
        assert_eq!(app.ui_layout().timeline_height_px, after);
        Ok(())
    }

    #[test]
    fn action_close_dismisses_welcome_settings_and_top_menu()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        assert!(app.show_welcome);
        let _ = app.update(Message::Action(Action::Close));
        assert!(!app.show_welcome);
        let _ = app.update(Message::OpenProjectSettings);
        assert!(app.project_settings.is_some());
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.project_settings.is_none());
        let _ = app.update(Message::TopMenu(super::TopMenu::File));
        assert!(app.active_menu.is_some());
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.active_menu.is_none());
        Ok(())
    }

    #[test]
    fn visual_tracks_follow_strict_z_order_and_new_text_tracks_append_on_top()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings::default());
        project.push_track(Track::new(TrackId::from("v1"), TrackKind::Video, "V1"));
        project.push_track(Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"));
        project.push_track(Track::new(
            TrackId::from("t1"),
            TrackKind::OverlayText,
            "T1",
        ));
        project.push_track(Track::new(TrackId::from("v2"), TrackKind::Video, "V2"));
        assert_eq!(crate::timeline::display_order(&project), vec![3, 2, 0, 1]);
        let mut app = test_app_with_project(project)?;
        let _ = app.update(Message::AddTrack(TrackKind::OverlayText));
        let snapshot = app.snapshot();
        let order = crate::timeline::display_order(snapshot.project());
        assert_eq!(order.first().copied(), Some(4));
        let tracks = &snapshot.project().timeline.tracks;
        let audio_row = order
            .iter()
            .position(|&index| tracks[index].kind == TrackKind::Audio)
            .ok_or("audio track")?;
        assert!(
            order[audio_row..]
                .iter()
                .all(|&index| tracks[index].kind == TrackKind::Audio),
            "all audio rows stay grouped below visual tracks"
        );
        Ok(())
    }

    #[test]
    fn toast_pause_and_fps_presets_preserve_project() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let revision = app.snapshot.revision();
        app.notify("Saved".into(), Some("frame.png".into()));
        let _ = app.update(Message::ToastHover(true));
        let _ = app.update(Message::ToastTick);
        assert_eq!(app.toast_ticks, 45);
        let _ = app.update(Message::ToastHover(false));
        for _ in 0..45 {
            let _ = app.update(Message::ToastTick);
        }
        assert!(app.status_notice.is_none() && app.toast_path.is_none());
        app.open_project_settings();
        let _ = app.update(Message::Fps("29.97"));
        let draft = app.project_settings.as_ref().ok_or("draft")?;
        assert_eq!(
            (draft.fps_num.as_str(), draft.fps_den.as_str()),
            ("30000", "1001")
        );
        let _ = app.update(Message::CancelProjectSettings);
        assert_eq!(app.snapshot.revision(), revision);
        Ok(())
    }
    #[test]
    fn track_height_resize_is_session_only_and_clamped() -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
        push_text_track(&mut project, "t2", &[("b", 1_500_000, 1_000_000)]);
        let mut app = test_app_with_project(project)?;
        let revision = app.snapshot().revision();
        assert_eq!(
            app.track_height(&TrackId::from("t1")),
            crate::timeline::DEFAULT_TRACK_HEIGHT
        );
        assert!(app.set_track_height(TrackId::from("t1"), 84.0));
        assert_eq!(app.track_height(&TrackId::from("t1")), 84.0);
        assert_eq!(app.track_height(&TrackId::from("t2")), 56.0);
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.engine.undo_depth(), 0);
        assert!(!app.can_undo());
        // Higher visual layers appear above the resized base layer.
        let viewport = app.timeline_viewport(800.0);
        let geometry = crate::timeline::TrackLayout::new(&viewport, 1.0);
        assert_eq!(geometry.track_height_at(0), 84.0);
        assert_eq!(geometry.track_top(0), geometry.ruler_height + 56.0);
        assert_eq!(geometry.track_index_at_y(geometry.ruler_height + 70.0), 0);
        assert_eq!(geometry.track_index_at_y(geometry.ruler_height + 20.0), 1);
        // Clamps to usable bounds and ignores non-finite values.
        assert!(app.set_track_height(TrackId::from("t1"), 5000.0));
        assert_eq!(app.track_height(&TrackId::from("t1")), 180.0);
        assert!(!app.set_track_height(TrackId::from("t1"), f32::NAN));
        // An edit keeps the session height without touching Undo metadata/selection.
        app.selected_clips = BTreeSet::from([ClipId::from("a")]);
        app.action(Action::Toggle);
        assert_eq!(app.track_height(&TrackId::from("t1")), 180.0);
        assert_eq!(app.engine.undo_depth(), 1);
        // Reload resets session heights and clears undo.
        app.load_project(project_with_clips(
            Rational::new(30, 1),
            &[("fresh", 0, 1_000_000)],
        ))?;
        assert_eq!(
            app.track_height(&TrackId::from("fresh")),
            crate::timeline::DEFAULT_TRACK_HEIGHT
        );
        assert_eq!(app.engine.undo_depth(), 0);
        Ok(())
    }

    #[test]
    fn ui_property_series_coalesce_while_gestures_and_discrete_toggles_stay_separate()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
        let mut app = test_app_with_project(project)?;
        for value in [0.9, 0.8, 0.7] {
            let _ = app.update(Message::Property(Box::new(
                kerframe_core::PropertyChange::Opacity {
                    clip_id: ClipId::from("a"),
                    value,
                },
            )));
        }
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.snapshot().revision(), 3);
        assert_eq!(
            app.snapshot()
                .project()
                .find_clip(&ClipId::from("a"))
                .ok_or("clip")?
                .2
                .transform
                .opacity,
            kerframe_core::Animated::Static(0.7)
        );
        // A pointer-style edit breaks the active keyboard series even for the same property.
        let identity = app.snapshot().identity();
        let revision = app.snapshot().revision();
        let _ = app.update(Message::Edit(
            identity,
            revision,
            Box::new(EditCommand::SetProperty {
                change: kerframe_core::PropertyChange::Opacity {
                    clip_id: ClipId::from("a"),
                    value: 0.65,
                },
            }),
        ));
        assert_eq!(app.engine.undo_depth(), 2);
        // A different property starts a new history step.
        let _ = app.update(Message::Property(Box::new(
            kerframe_core::PropertyChange::TransformScale {
                clip_id: ClipId::from("a"),
                value: 1.25,
            },
        )));
        assert_eq!(app.engine.undo_depth(), 3);
        // Independent pointer gestures never merge into each other.
        let identity = app.snapshot().identity();
        let revision = app.snapshot().revision();
        let _ = app.update(Message::Edit(
            identity,
            revision,
            Box::new(EditCommand::SetProperty {
                change: kerframe_core::PropertyChange::Opacity {
                    clip_id: ClipId::from("a"),
                    value: 0.55,
                },
            }),
        ));
        assert_eq!(app.engine.undo_depth(), 4);
        // Discrete keyboard toggle actions stay individual undo steps.
        app.selected_clips = BTreeSet::from([ClipId::from("a")]);
        for _ in 0..2 {
            app.action(Action::Toggle);
        }
        assert_eq!(app.engine.undo_depth(), 6);
        app.undo()?;
        assert_eq!(app.engine.undo_depth(), 5);
        Ok(())
    }
    #[test]
    fn context_menus_offer_copy_paste_attributes_and_ripple_delete_gap()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let size = iced::Size::new(1100.0, 760.0);
        let project = project_with_clips(
            Rational::new(30, 1),
            &[("a", 0, 1_000_000), ("b", 3_000_000, 1_000_000)],
        );
        let mut app = test_app_with_project(project)?;
        let _ = app.update(Message::Menu(
            Point::new(60.0, 120.0),
            Some(ClipId::from("a")),
            None,
            0,
        ));
        let labels = |app: &App| -> Vec<String> {
            let mut element = app.view();
            let mut tree = Tree::new(&element);
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut probe = TextProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut probe,
            );
            probe.texts.into_iter().map(|(text, _)| text).collect()
        };
        let clip_labels = labels(&app);
        for expected in ["Copy Attributes", "Paste Attributes"] {
            assert!(
                clip_labels.iter().any(|text| text == expected),
                "clip menu must contain {expected}: {clip_labels:?}"
            );
        }
        let _ = app.update(Message::Action(Action::Close));
        let _ = app.update(Message::GapMenu(
            Point::new(60.0, 120.0),
            Some(TrackId::from("t1")),
            2_000_000,
        ));
        let gap_labels = labels(&app);
        for expected in ["Ripple Delete Gap", "Ripple Delete Gap (Track Only)"] {
            assert!(
                gap_labels.iter().any(|text| text == expected),
                "empty timeline menu must contain {expected}: {gap_labels:?}"
            );
        }
        let _ = app.update(Message::Action(Action::Close));
        assert!(app.gap_menu.is_none());
        Ok(())
    }
    #[test]
    fn gesture_transactions_are_isolated_from_adjacent_same_key_property_series()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::Animated;
        let project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
        let mut app = test_app_with_project(project)?;
        let gesture = |app: &mut App, value: f32| {
            let _ = app.update(Message::Edit(
                app.snapshot().identity(),
                app.snapshot().revision(),
                Box::new(EditCommand::SetProperty {
                    change: kerframe_core::PropertyChange::Opacity {
                        clip_id: ClipId::from("a"),
                        value,
                    },
                }),
            ));
        };
        let property = |app: &mut App, value: f32| {
            let _ = app.update(Message::Property(Box::new(
                kerframe_core::PropertyChange::Opacity {
                    clip_id: ClipId::from("a"),
                    value,
                },
            )));
        };
        let opacity = |app: &App| {
            app.snapshot()
                .project()
                .find_clip(&ClipId::from("a"))
                .map(|(_, _, clip)| clip.transform.opacity.clone())
        };
        // Gesture followed by a same-key property edit: not merged; one undo returns to the
        // gesture result, not to the pre-gesture state.
        gesture(&mut app, 0.8);
        property(&mut app, 0.6);
        assert_eq!(app.engine.undo_depth(), 2);
        app.undo()?;
        assert_eq!(opacity(&app), Some(Animated::Static(0.8)));
        app.undo()?;
        assert_eq!(opacity(&app), Some(Animated::Static(1.0)));
        // Property series followed by a same-key gesture: the gesture breaks the series first.
        property(&mut app, 0.7);
        gesture(&mut app, 0.5);
        assert_eq!(app.engine.undo_depth(), 2);
        app.undo()?;
        assert_eq!(opacity(&app), Some(Animated::Static(0.7)));
        app.undo()?;
        assert_eq!(opacity(&app), Some(Animated::Static(1.0)));

        // Fader gesture commits (CommitTrackGain) are isolated the same way.
        let mut app = test_app_with_project(audio_move_project())?;
        let track_gain = |app: &App| {
            app.snapshot()
                .project()
                .find_track(&TrackId::from("audio"))
                .map(|(_, track)| track.gain_db)
        };
        let _ = app.update(Message::CommitTrackGain {
            track_id: TrackId::from("audio"),
            gain_db: -6.0,
        });
        let _ = app.update(Message::Property(Box::new(
            kerframe_core::PropertyChange::TrackGain {
                track_id: TrackId::from("audio"),
                gain_db: -3.0,
            },
        )));
        assert_eq!(app.engine.undo_depth(), 2);
        app.undo()?;
        assert_eq!(track_gain(&app), Some(-6.0));
        app.undo()?;
        assert_eq!(track_gain(&app), Some(0.0));
        let _ = app.update(Message::Property(Box::new(
            kerframe_core::PropertyChange::TrackGain {
                track_id: TrackId::from("audio"),
                gain_db: -9.0,
            },
        )));
        let _ = app.update(Message::CommitTrackGain {
            track_id: TrackId::from("audio"),
            gain_db: -4.0,
        });
        assert_eq!(app.engine.undo_depth(), 2);
        app.undo()?;
        assert_eq!(track_gain(&app), Some(-9.0));
        app.undo()?;
        assert_eq!(track_gain(&app), Some(0.0));
        Ok(())
    }

    #[test]
    fn single_command_paste_attributes_breaks_series_on_both_sides()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{Animated, PropertyChange};
        let mut project = project_with_clips(
            Rational::new(30, 1),
            &[("a", 0, 2_000_000), ("b", 3_000_000, 2_000_000)],
        );
        {
            let track = Arc::make_mut(&mut project.timeline.tracks[0]);
            Arc::make_mut(&mut track.clips[0]).transform.opacity = Animated::Static(0.4);
            Arc::make_mut(&mut track.clips[1]).transform.opacity = Animated::Static(0.8);
        }
        let mut app = test_app_with_project(project)?;
        let opacity = |app: &App, id: &str| {
            app.snapshot()
                .project()
                .find_clip(&ClipId::from(id))
                .map(|(_, _, clip)| clip.transform.opacity.clone())
        };
        // Start a keyboard/inspector series on the paste target.
        let _ = app.update(Message::Property(Box::new(PropertyChange::Opacity {
            clip_id: ClipId::from("b"),
            value: 0.6,
        })));
        assert_eq!(app.engine.undo_depth(), 1);
        app.selected_clips = BTreeSet::from([ClipId::from("a")]);
        app.selection_anchor = Some(ClipId::from("a"));
        assert!(app.copy_clip_attributes());
        app.selected_clips = BTreeSet::from([ClipId::from("b")]);
        app.selection_anchor = Some(ClipId::from("b"));
        // Only opacity differs between a and b, so Paste Attributes is a single SetProperty.
        assert!(app.paste_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 2);
        assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
        assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.4)));
        // A following property edit must not merge into the paste gesture either.
        let _ = app.update(Message::Property(Box::new(PropertyChange::Opacity {
            clip_id: ClipId::from("b"),
            value: 0.2,
        })));
        assert_eq!(app.engine.undo_depth(), 3);
        app.undo()?;
        assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.4)));
        app.undo()?;
        assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.6)));
        app.undo()?;
        assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.8)));
        Ok(())
    }
    #[test]
    fn compact_36px_header_fits_and_headers_share_geometry_beyond_32_tracks()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let mut project = Project::new(CanvasSettings::default());
        for index in 0..40 {
            let clip_id = format!("clip-{index}");
            push_text_track(
                &mut project,
                &format!("track-{index}"),
                &[(clip_id.as_str(), 0, 1_000_000)],
            );
        }
        let mut app = test_app_with_project(project)?;
        assert!(app.set_track_height(TrackId::from("track-39"), 36.0));
        assert!(app.set_track_height(TrackId::from("track-0"), 84.0));
        let viewport = app.timeline_viewport(800.0);
        let geometry = crate::timeline::TrackLayout::new(&viewport, 1.0);
        assert_eq!(geometry.track_height_at(39), 36.0);
        assert_eq!(geometry.track_height_at(0), 84.0);
        let expected_top = 22.0 + 36.0 + 38.0 * 56.0;
        assert!((geometry.track_top(0) - expected_top).abs() < 0.01);

        let mut element = app.headers();
        let mut tree = Tree::new(&element);
        let size = iced::Size::new(206.0, 3_000.0);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, size),
        );
        let mut probe = TextProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        let labels: Vec<&str> = probe.texts.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            labels.contains(&"T40"),
            "40th track header not rendered: {labels:?}"
        );
        let row0_texts: Vec<_> = probe
            .texts
            .iter()
            .filter(|(_, bounds)| bounds.y < 36.5)
            .collect();
        assert!(!row0_texts.is_empty());
        for (text, bounds) in &probe.texts {
            assert!(
                bounds.y >= -0.5,
                "header text {text} clipped above: {bounds:?}"
            );
        }
        for (text, bounds) in row0_texts {
            assert!(
                bounds.y + bounds.height <= 36.5,
                "compact 36px header text {text} clipped: {bounds:?}"
            );
        }
        let header_last_top = expected_top - crate::timeline::RULER_HEIGHT;
        let last_text = probe
            .texts
            .iter()
            .find(|(text, _)| text == "T1")
            .ok_or("T1 text")?;
        assert!(
            last_text.1.y >= header_last_top - 0.5,
            "T1 at {:?} expected >= {header_last_top}",
            last_text.1
        );
        assert!(last_text.1.y + last_text.1.height <= header_last_top + 84.5);
        Ok(())
    }
    fn drive_group_drag(
        app: &mut App,
        cache: &canvas::Cache,
        bounds: Rectangle,
        press: Point,
        end: Point,
        check_group_preview: Option<(ClipId, ClipId)>,
    ) -> Result<Option<Message>, Box<dyn std::error::Error>> {
        let program = timeline_program(app, cache);
        let mut state = TimelineState::default();
        seed_timeline_geometry(&program, &mut state, bounds, press);
        let (message, status) =
            timeline_press(&program, &mut state, bounds, press).ok_or("group press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let (message, status) =
            timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                .ok_or("group motion")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let _ = timeline_redraw(&program, &mut state, bounds, end);
        if let Some((primary, other)) = check_group_preview {
            let preview = app.preview_override().ok_or("group preview override")?;
            assert_eq!(preview.clip_id, primary);
            assert!(
                preview
                    .group
                    .iter()
                    .any(|placement| placement.clip_id == other),
                "selected group placement missing from preview: {preview:?}"
            );
        }
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("group release")?;
        drop(program);
        if let Some(message) = message {
            let _ = app.update(message.clone());
            Ok(Some(message))
        } else {
            Ok(None)
        }
    }

    #[test]
    fn ui_group_move_adjacent_clips_reverse_ids_across_tracks_and_undo()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        push_text_track(
            &mut project,
            "t1",
            &[("z", 1_000_000, 1_000_000), ("a", 2_000_000, 1_000_000)],
        );
        push_text_track(&mut project, "t2", &[]);
        push_text_track(&mut project, "t3", &[]);
        let mut app = test_app_with_project(project)?;
        app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("z")]);
        app.selection_anchor = Some(ClipId::from("z"));
        app.set_timeline_tool(TimelineTool::Move);
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
        let geometry = crate::timeline::TrackLayout::new(app.timeline_viewport(bounds.width), 1.);
        let y_track = |index: usize| bounds.y + geometry.track_top(index) + 50.;
        let track_starts = |app: &App, track: &str| -> Vec<(String, TimeUs)> {
            let snapshot = app.snapshot();
            snapshot
                .project()
                .find_track(&TrackId::from(track))
                .map(|(_, t)| {
                    t.clips
                        .iter()
                        .map(|c| (c.id.as_str().to_owned(), c.timeline_start))
                        .collect()
                })
                .unwrap_or_default()
        };
        // Move +0.5s with reverse timeline ID order in the selection (a sorts before z).
        let message = drive_group_drag(
            &mut app,
            &cache,
            bounds,
            Point::new(x_at(1_200_000), y_track(0)),
            Point::new(x_at(1_700_000), y_track(0)),
            Some((ClipId::from("z"), ClipId::from("a"))),
        )?
        .ok_or("move right commit")?;
        assert!(matches!(message, Message::MoveClips(_, _, ref commands) if commands.len() == 2));
        assert!(app.action_error().is_none());
        assert_eq!(
            track_starts(&app, "t1"),
            vec![("z".into(), 1_500_000), ("a".into(), 2_500_000),]
        );
        assert_eq!(app.engine.undo_depth(), 1);
        // Move back left by 0.5s.
        let message = drive_group_drag(
            &mut app,
            &cache,
            bounds,
            Point::new(x_at(1_700_000), y_track(0)),
            Point::new(x_at(1_200_000), y_track(0)),
            Some((ClipId::from("z"), ClipId::from("a"))),
        )?
        .ok_or("move left commit")?;
        assert!(matches!(message, Message::MoveClips(..)));
        assert!(app.action_error().is_none());
        assert_eq!(
            track_starts(&app, "t1"),
            vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
        );
        assert_eq!(app.engine.undo_depth(), 2);
        app.undo()?;
        assert_eq!(
            track_starts(&app, "t1"),
            vec![("z".into(), 1_500_000), ("a".into(), 2_500_000)]
        );
        app.redo()?;
        assert_eq!(
            track_starts(&app, "t1"),
            vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
        );

        // V1 -> V2.
        drive_group_drag(
            &mut app,
            &cache,
            bounds,
            Point::new(x_at(1_200_000), y_track(0)),
            Point::new(x_at(1_200_000), y_track(1)),
            Some((ClipId::from("z"), ClipId::from("a"))),
        )?
        .ok_or("V1->V2 commit")?;
        assert!(app.action_error().is_none(), "{:?}", app.action_error());
        assert!(track_starts(&app, "t1").is_empty());
        assert_eq!(
            track_starts(&app, "t2"),
            vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
        );
        // V2 -> V3.
        drive_group_drag(
            &mut app,
            &cache,
            bounds,
            Point::new(x_at(1_200_000), y_track(1)),
            Point::new(x_at(1_200_000), y_track(2)),
            Some((ClipId::from("z"), ClipId::from("a"))),
        )?
        .ok_or("V2->V3 commit")?;
        assert!(app.action_error().is_none());
        assert!(track_starts(&app, "t2").is_empty());
        assert_eq!(
            track_starts(&app, "t3"),
            vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
        );
        // V3 -> V2 back.
        drive_group_drag(
            &mut app,
            &cache,
            bounds,
            Point::new(x_at(1_200_000), y_track(2)),
            Point::new(x_at(1_200_000), y_track(1)),
            Some((ClipId::from("z"), ClipId::from("a"))),
        )?
        .ok_or("V3->V2 commit")?;
        assert!(track_starts(&app, "t3").is_empty());
        assert_eq!(
            track_starts(&app, "t2"),
            vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
        );
        // Undo all three track moves back to V1.
        app.undo()?;
        assert!(track_starts(&app, "t2").is_empty());
        assert_eq!(
            track_starts(&app, "t3"),
            vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
        );
        app.undo()?;
        assert!(track_starts(&app, "t3").is_empty());
        assert_eq!(
            track_starts(&app, "t2"),
            vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
        );
        app.undo()?;
        assert!(track_starts(&app, "t2").is_empty());
        assert_eq!(
            track_starts(&app, "t1"),
            vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
        );
        Ok(())
    }

    #[test]
    fn locked_tracks_are_excluded_from_range_marquee_and_pruned_from_stale_selection()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        push_text_track(&mut project, "t1", &[("a", 1_000_000, 1_000_000)]);
        push_text_track(&mut project, "t2", &[("b", 1_000_000, 1_000_000)]);
        push_text_track(&mut project, "t3", &[("c", 1_000_000, 1_000_000)]);
        Arc::make_mut(&mut project.timeline.tracks[1]).locked = true;
        let mut app = test_app_with_project(project)?;
        // Shift-range from a to c skips the locked track b.
        let _ = app.update(Message::Select(Some(ClipId::from("a"))));
        let _ = app.update(Message::SelectRange(ClipId::from("c")));
        assert_eq!(
            app.selected_clips,
            BTreeSet::from([ClipId::from("a"), ClipId::from("c")])
        );
        // Marquee skips locked tracks too.
        app.set_timeline_tool(TimelineTool::Move);
        let _ = app.update(Message::Select(None));
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let start = Point::new(bounds.x + 40.0, bounds.y + 30.0);
        let end = Point::new(bounds.x + 400.0, bounds.y + 220.0);
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let _ = timeline_press(&program, &mut state, bounds, start).ok_or("marquee press")?;
        let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("marquee move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, end);
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("marquee release")?;
        let Some(Message::SelectMany(ids, false)) = message else {
            panic!("expected box select, got {message:?}");
        };
        assert_eq!(
            ids.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([ClipId::from("a"), ClipId::from("c")])
        );
        // Locking a track prunes stale selection and updates the anchor.
        app.selected_clips =
            BTreeSet::from([ClipId::from("a"), ClipId::from("b"), ClipId::from("c")]);
        app.selection_anchor = Some(ClipId::from("a"));
        let _ = app.update(Message::Property(Box::new(
            kerframe_core::PropertyChange::TrackLocked {
                track_id: TrackId::from("t1"),
                locked: true,
            },
        )));
        assert_eq!(app.selected_clips, BTreeSet::from([ClipId::from("c")]));
        assert_eq!(app.selection_anchor, Some(ClipId::from("c")));
        Ok(())
    }

    #[test]
    fn rejected_move_clips_cancels_transient_preview_override()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        push_text_track(&mut project, "t1", &[("a", 1_000_000, 1_000_000)]);
        push_text_track(&mut project, "t2", &[("b", 3_000_000, 1_000_000)]);
        Arc::make_mut(&mut project.timeline.tracks[1]).locked = true;
        let mut app = test_app_with_project(project)?;
        let placement = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        };
        let _ = begin_move_preview(&app, placement);
        assert!(app.preview_override().is_some());
        let identity = app.snapshot().identity();
        let revision = app.snapshot().revision();
        let _ = app.update(Message::MoveClips(
            identity,
            revision,
            vec![EditCommand::MoveClip {
                clip_id: ClipId::from("a"),
                target_track_id: TrackId::from("t2"),
                timeline_start: 5_000_000,
            }],
        ));
        assert!(app.action_error().is_some());
        assert!(app.preview_override().is_none());
        assert!(app.active_interactive_edit().is_none());
        assert_eq!(app.snapshot().revision(), revision);
        Ok(())
    }
    #[test]
    fn gap_menu_offers_scopes_only_for_real_gap_and_clears_on_history_changes()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let size = iced::Size::new(1100.0, 760.0);
        let project = project_with_clips(
            Rational::new(30, 1),
            &[("a", 0, 1_000_000), ("b", 3_000_000, 1_000_000)],
        );
        let mut app = test_app_with_project(project)?;
        let has_gap_action = |app: &App| -> bool {
            let mut element = app.view();
            let mut tree = Tree::new(&element);
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut probe = TextProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut probe,
            );
            probe
                .texts
                .iter()
                .any(|(text, _)| text == "Ripple Delete Gap")
        };
        let open_gap_menu = |app: &mut App, time: TimeUs| {
            let _ = app.update(Message::GapMenu(
                Point::new(60.0, 120.0),
                Some(TrackId::from("t1")),
                time,
            ));
        };
        // Real gap between a and b: the action is shown.
        open_gap_menu(&mut app, 1_500_000);
        assert!(has_gap_action(&app));
        let _ = app.update(Message::Action(Action::Close));
        // Inside a clip.
        open_gap_menu(&mut app, 500_000);
        assert!(!has_gap_action(&app));
        let _ = app.update(Message::Action(Action::Close));
        // After the last clip.
        open_gap_menu(&mut app, 5_000_000);
        assert!(!has_gap_action(&app));
        let _ = app.update(Message::Action(Action::Close));
        // Locked track.
        app.set_track_locked(TrackId::from("t1"), true);
        open_gap_menu(&mut app, 1_500_000);
        assert!(!has_gap_action(&app));
        let _ = app.update(Message::Action(Action::Close));
        app.set_track_locked(TrackId::from("t1"), false);

        // Exact raw click time just before clip b is not rounded into the clip boundary.
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let program = timeline_program(&app, &cache);
        let viewport = app.timeline_view().viewport(bounds.width);
        let mut state = TimelineState::default();
        let raw_time = 2_990_000;
        let point = Point::new(bounds.x + viewport.time_to_x(raw_time), bounds.y + 50.0);
        seed_timeline_geometry(&program, &mut state, bounds, point);
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
            bounds,
            point,
        )
        .ok_or("right click gap")?;
        let Some(Message::GapMenu(_, Some(track), time)) = message else {
            panic!("expected gap menu, got {message:?}");
        };
        assert_eq!(track, TrackId::from("t1"));
        assert!(
            (1_000_000..3_000_000).contains(&time),
            "raw gap time {time} must not round into clip b"
        );
        let _ = app.update(Message::GapMenu(point, Some(track), time));
        assert!(has_gap_action(&app));

        // History transitions and project loads close the gap menu.
        let _ = app.update(Message::Property(Box::new(
            kerframe_core::PropertyChange::TransformScale {
                clip_id: ClipId::from("a"),
                value: 1.2,
            },
        )));
        open_gap_menu(&mut app, 1_500_000);
        app.undo()?;
        assert!(app.gap_menu.is_none());
        open_gap_menu(&mut app, 1_500_000);
        app.redo()?;
        assert!(app.gap_menu.is_none());
        open_gap_menu(&mut app, 1_500_000);
        app.load_project(project_with_clips(
            Rational::new(30, 1),
            &[("a", 0, 1_000_000), ("b", 3_000_000, 1_000_000)],
        ))?;
        assert!(app.gap_menu.is_none());
        Ok(())
    }
    #[test]
    fn paste_attributes_adapts_animated_effects_and_masks_to_short_target()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{
            Animated, Effect, EffectId, EffectKind, Keyframe, Mask, MaskKind, Vec2,
        };
        let mut project = project_with_clips(
            Rational::new(30, 1),
            &[("source", 0, 4_000_000), ("short", 5_000_000, 1_000_000)],
        );
        let source_effect = {
            let mut effect = Effect::new(
                EffectId::from("blur"),
                EffectKind::DualKawaseBlur {
                    radius: Animated::Keyframed(vec![
                        Keyframe::new(0, 10.0, Default::default()),
                        Keyframe::new(2_000_000, 100.0, Default::default()),
                        Keyframe::new(4_000_000, 200.0, Default::default()),
                    ]),
                },
            );
            effect.mask = Some(Mask {
                kind: MaskKind::Ellipse,
                center: Animated::Keyframed(vec![
                    Keyframe::new(0, Vec2::new(0.0, 0.0), Default::default()),
                    Keyframe::new(2_000_000, Vec2::new(0.5, -0.5), Default::default()),
                    Keyframe::new(4_000_000, Vec2::new(-0.5, 0.5), Default::default()),
                ]),
                size: Animated::Keyframed(vec![
                    Keyframe::new(0, Vec2::new(0.5, 0.5), Default::default()),
                    Keyframe::new(2_000_000, Vec2::new(1.0, 1.0), Default::default()),
                ]),
                rotation_deg: Animated::Keyframed(vec![
                    Keyframe::new(0, 0.0, Default::default()),
                    Keyframe::new(2_000_000, 90.0, Default::default()),
                ]),
                feather: Animated::Keyframed(vec![
                    Keyframe::new(0, 0.0, Default::default()),
                    Keyframe::new(2_000_000, 1.0, Default::default()),
                ]),
                invert: true,
            });
            effect
        };
        Arc::make_mut(&mut project.timeline.tracks[0]).clips[0] = Arc::new(Clip {
            effects: vec![source_effect.clone()],
            ..(*Arc::make_mut(&mut project.timeline.tracks[0]).clips[0]).clone()
        });
        let mut app = test_app_with_project(project)?;
        app.selected_clips = BTreeSet::from([ClipId::from("source")]);
        app.selection_anchor = Some(ClipId::from("source"));
        assert!(app.copy_clip_attributes());
        app.selected_clips = BTreeSet::from([ClipId::from("short")]);
        app.selection_anchor = Some(ClipId::from("short"));
        assert!(app.paste_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
        let snapshot = app.snapshot();
        let short = snapshot
            .project()
            .find_clip(&ClipId::from("short"))
            .ok_or("short target")?
            .2;
        assert_eq!(short.effects.len(), 1);
        let expected = source_effect.trimmed_to_duration(1_000_000);
        assert_eq!(short.effects[0].kind, expected.kind);
        assert_eq!(short.effects[0].mask, expected.mask);
        assert_ne!(short.effects[0].id, source_effect.id);
        let radius = match &short.effects[0].kind {
            EffectKind::DualKawaseBlur { radius } => radius.clone(),
            other => panic!("unexpected effect {other:?}"),
        };
        let Animated::Keyframed(keys) = radius else {
            panic!("expected trimmed keyframes");
        };
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].time_us, 0);
        assert_eq!(keys[1].time_us, 1_000_000);
        assert!((keys[1].value - 55.0).abs() < 1e-4);
        let mask = short.effects[0].mask.as_ref().ok_or("trimmed mask")?;
        let Animated::Keyframed(rotation) = &mask.rotation_deg else {
            panic!("expected mask rotation keys");
        };
        assert_eq!(rotation.last().map(|key| key.time_us), Some(1_000_000));
        assert!((rotation[1].value - 45.0).abs() < 1e-4);
        app.undo()?;
        let snapshot = app.snapshot();
        let short = snapshot
            .project()
            .find_clip(&ClipId::from("short"))
            .ok_or("short after undo")?
            .2;
        assert!(short.effects.is_empty());
        Ok(())
    }

    #[test]
    fn paste_attributes_mixed_selection_applies_visual_to_visual_and_audio_to_audio_only()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{
            Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioChannelMode, AudioStreamInfo,
            Effect, EffectId, EffectKind,
        };
        let asset_id = AssetId::from("av");
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.insert_asset(Asset::new(
            asset_id.clone(),
            AssetKind::Video,
            "av.mp4",
            "",
            AssetMetadata {
                duration_us: 10_000_000,
                width: 640,
                height: 360,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "aac".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ));
        let mut source_track = Track::new(TrackId::from("tv1"), TrackKind::Video, "V1");
        let mut source = Clip::new_media(ClipId::from("src"), asset_id.clone(), 0, 0, 2_000_000);
        source.transform.opacity = Animated::Static(0.4);
        source.transform.scale = Animated::Static(1.5);
        source.video_fade_in_us = 100_000;
        source.effects.push(Effect::new(
            EffectId::from("grade"),
            EffectKind::color_grade(),
        ));
        source.audio.volume = Animated::Static(0.5);
        source.audio.pan = 0.2;
        source.audio.fade_in_us = 100_000;
        source.audio.fade_out_us = 200_000;
        source.audio.channel_mode = AudioChannelMode::MonoMix;
        source
            .audio
            .effects
            .push(kerframe_core::AudioEffect::Eq3Band {
                low_db: 1.0,
                mid_db: 2.0,
                high_db: 3.0,
            });
        source_track.push_clip(source);
        project.push_track(source_track);
        let mut visual_track = Track::new(TrackId::from("tv2"), TrackKind::Video, "V2");
        visual_track.push_clip(Clip::new_media(
            ClipId::from("vtarget"),
            asset_id.clone(),
            0,
            0,
            2_000_000,
        ));
        project.push_track(visual_track);
        let mut audio_track = Track::new(TrackId::from("ta1"), TrackKind::Audio, "A1");
        let mut atarget = Clip::new_media(ClipId::from("atarget"), asset_id, 0, 0, 2_000_000);
        atarget.audio.volume = Animated::Static(0.8);
        atarget.audio.pan = -0.35;
        atarget.audio.fade_in_us = 50_000;
        atarget.audio.fade_out_us = 75_000;
        atarget.audio.channel_mode = AudioChannelMode::RightOnly;
        atarget
            .audio
            .effects
            .push(kerframe_core::AudioEffect::Eq3Band {
                low_db: -4.0,
                mid_db: -1.0,
                high_db: 2.0,
            });
        audio_track.push_clip(atarget);
        project.push_track(audio_track);

        let mut app = test_app_with_project(project)?;
        app.selected_clips = BTreeSet::from([ClipId::from("src")]);
        app.selection_anchor = Some(ClipId::from("src"));
        assert!(app.copy_clip_attributes());
        app.selected_clips = BTreeSet::from([ClipId::from("vtarget"), ClipId::from("atarget")]);
        app.selection_anchor = Some(ClipId::from("vtarget"));
        assert!(app.paste_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        let vtarget = snapshot
            .project()
            .find_clip(&ClipId::from("vtarget"))
            .ok_or("vtarget")?
            .2;
        assert_eq!(vtarget.transform.opacity, Animated::Static(0.4));
        assert_eq!(vtarget.transform.scale, Animated::Static(1.5));
        assert_eq!(vtarget.video_fade_in_us, 100_000);
        assert_eq!(vtarget.effects.len(), 1);
        assert_eq!(vtarget.audio.volume, Animated::Static(1.0));
        assert_eq!(vtarget.audio.pan, 0.0);
        assert_eq!(vtarget.audio.channel_mode, AudioChannelMode::Stereo);
        assert!(vtarget.audio.effects.is_empty());
        let atarget = snapshot
            .project()
            .find_clip(&ClipId::from("atarget"))
            .ok_or("atarget")?
            .2;
        assert_eq!(atarget.transform.opacity, Animated::Static(1.0));
        assert_eq!(atarget.transform.scale, Animated::Static(1.0));
        assert_eq!(atarget.video_fade_in_us, 0);
        assert!(atarget.effects.is_empty());
        // A Video-track source must not carry audio attributes onto the selected Audio clip
        // of the same A/V pair; the target keeps its own audio settings.
        assert_eq!(atarget.audio.volume, Animated::Static(0.8));
        assert_eq!(atarget.audio.pan, -0.35);
        assert_eq!(
            (atarget.audio.fade_in_us, atarget.audio.fade_out_us),
            (50_000, 75_000)
        );
        assert_eq!(atarget.audio.channel_mode, AudioChannelMode::RightOnly);
        assert_eq!(
            atarget.audio.effects,
            vec![kerframe_core::AudioEffect::Eq3Band {
                low_db: -4.0,
                mid_db: -1.0,
                high_db: 2.0,
            }]
        );
        app.undo()?;
        let snapshot = app.snapshot();
        assert_eq!(
            snapshot
                .project()
                .find_clip(&ClipId::from("vtarget"))
                .ok_or("vtarget undo")?
                .2
                .transform
                .opacity,
            Animated::Static(1.0)
        );
        assert_eq!(
            snapshot
                .project()
                .find_clip(&ClipId::from("atarget"))
                .ok_or("atarget undo")?
                .2
                .audio
                .volume,
            Animated::Static(0.8)
        );
        Ok(())
    }

    #[test]
    fn paste_attributes_skips_incompatible_pitch_preserved_for_reverse_freeze_and_speed()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{
            Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, AudioTimeStretch,
            TimeRemap,
        };
        let asset_id = AssetId::from("sound");
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.insert_asset(Asset::new(
            asset_id.clone(),
            AssetKind::Audio,
            "sound.wav",
            "",
            AssetMetadata {
                duration_us: 10_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ));
        let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        let mut source = Clip::new_media(ClipId::from("pitch"), asset_id.clone(), 0, 0, 2_000_000);
        source.time_remap = TimeRemap::Constant {
            speed: 2.0,
            reverse: false,
        };
        source.source_in = 0;
        source.audio.time_stretch = AudioTimeStretch::PitchPreserved;
        source.audio.volume = Animated::Static(0.7);
        track.push_clip(source);
        for (id, start, time_remap) in [
            (
                "reverse",
                3_000_000,
                TimeRemap::Constant {
                    speed: 2.0,
                    reverse: true,
                },
            ),
            (
                "freeze",
                6_000_000,
                TimeRemap::FreezeFrame {
                    source_time_us: 1_000_000,
                },
            ),
            (
                "fast",
                9_000_000,
                TimeRemap::Constant {
                    speed: 10.0,
                    reverse: false,
                },
            ),
        ] {
            let mut target =
                Clip::new_media(ClipId::from(id), asset_id.clone(), start, 0, 1_000_000);
            target.time_remap = time_remap;
            assert_eq!(target.audio.time_stretch, AudioTimeStretch::Varispeed);
            track.push_clip(target);
        }
        project.push_track(track);
        let mut app = test_app_with_project(project)?;
        app.selected_clips = BTreeSet::from([ClipId::from("pitch")]);
        app.selection_anchor = Some(ClipId::from("pitch"));
        assert!(app.copy_clip_attributes());
        app.selected_clips = BTreeSet::from([
            ClipId::from("reverse"),
            ClipId::from("freeze"),
            ClipId::from("fast"),
        ]);
        app.selection_anchor = Some(ClipId::from("reverse"));
        assert!(app.paste_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        for id in ["reverse", "freeze", "fast"] {
            let clip = snapshot
                .project()
                .find_clip(&ClipId::from(id))
                .ok_or("target clip")?
                .2;
            assert_eq!(clip.audio.volume, Animated::Static(0.7));
            assert_eq!(clip.audio.time_stretch, AudioTimeStretch::Varispeed);
        }
        app.undo()?;
        let snapshot = app.snapshot();
        for id in ["reverse", "freeze", "fast"] {
            let clip = snapshot
                .project()
                .find_clip(&ClipId::from(id))
                .ok_or("target undo clip")?
                .2;
            assert_eq!(clip.audio.volume, Animated::Static(1.0));
        }
        Ok(())
    }

    #[test]
    fn paste_attributes_audio_source_to_audio_target_copies_audio_only()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{
            Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioChannelMode, AudioEffect,
            AudioStreamInfo,
        };
        let asset_id = AssetId::from("av");
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.insert_asset(Asset::new(
            asset_id.clone(),
            AssetKind::Video,
            "av.mp4",
            "",
            AssetMetadata {
                duration_us: 10_000_000,
                width: 640,
                height: 360,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "aac".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ));
        let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "A1");
        let mut source = Clip::new_media(ClipId::from("asrc"), asset_id.clone(), 0, 0, 2_000_000);
        source.audio.volume = Animated::Static(0.6);
        source.audio.pan = -0.3;
        source.audio.fade_in_us = 120_000;
        source.audio.fade_out_us = 180_000;
        source.audio.channel_mode = AudioChannelMode::LeftOnly;
        source.audio.effects.push(AudioEffect::Eq3Band {
            low_db: -2.0,
            mid_db: 1.5,
            high_db: 4.0,
        });
        audio_track.push_clip(source);
        audio_track.push_clip(Clip::new_media(
            ClipId::from("atarget"),
            asset_id.clone(),
            3_000_000,
            0,
            2_000_000,
        ));
        project.push_track(audio_track);
        let mut video_track = Track::new(TrackId::from("video"), TrackKind::Video, "V1");
        let mut vtarget = Clip::new_media(ClipId::from("vtarget"), asset_id, 0, 0, 2_000_000);
        vtarget.transform.opacity = Animated::Static(1.0);
        video_track.push_clip(vtarget);
        project.push_track(video_track);

        let mut app = test_app_with_project(project)?;
        app.selected_clips = BTreeSet::from([ClipId::from("asrc")]);
        app.selection_anchor = Some(ClipId::from("asrc"));
        assert!(app.copy_clip_attributes());
        app.selected_clips = BTreeSet::from([ClipId::from("atarget"), ClipId::from("vtarget")]);
        app.selection_anchor = Some(ClipId::from("atarget"));
        assert!(app.paste_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        let atarget = snapshot
            .project()
            .find_clip(&ClipId::from("atarget"))
            .ok_or("atarget")?
            .2;
        assert_eq!(atarget.audio.volume, Animated::Static(0.6));
        assert_eq!(atarget.audio.pan, -0.3);
        assert_eq!(
            (atarget.audio.fade_in_us, atarget.audio.fade_out_us),
            (120_000, 180_000)
        );
        assert_eq!(atarget.audio.channel_mode, AudioChannelMode::LeftOnly);
        assert_eq!(atarget.audio.effects.len(), 1);
        assert_eq!(atarget.transform.opacity, Animated::Static(1.0));
        assert!(atarget.effects.is_empty());
        let vtarget = snapshot
            .project()
            .find_clip(&ClipId::from("vtarget"))
            .ok_or("vtarget")?
            .2;
        assert_eq!(vtarget.audio.volume, Animated::Static(1.0));
        assert_eq!(vtarget.audio.pan, 0.0);
        assert!(vtarget.audio.effects.is_empty());
        app.undo()?;
        let snapshot = app.snapshot();
        let atarget = snapshot
            .project()
            .find_clip(&ClipId::from("atarget"))
            .ok_or("atarget undo")?
            .2;
        assert_eq!(atarget.audio.volume, Animated::Static(1.0));
        Ok(())
    }

    #[test]
    fn fade_handle_regrab_uses_delta_keeps_tooltip_preview_and_cancels_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
        {
            let track = Arc::make_mut(&mut project.timeline.tracks[0]);
            Arc::make_mut(&mut track.clips[0]).video_fade_in_us = 500_000;
        }
        let mut app = test_app_with_project(project)?;
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let start = Point::new(bounds.x + viewport.time_to_x(1_500_000), bounds.y + 28.0);
        seed_timeline_geometry(&program, &mut state, bounds, start);
        let _ = timeline_press(&program, &mut state, bounds, start).ok_or("fade press")?;
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::FadeDrag)
        );
        let moved = Point::new(bounds.x + viewport.time_to_x(1_700_000), bounds.y + 28.0);
        let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
            .ok_or("fade move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, moved);
        assert_eq!(
            app.preview_override()
                .and_then(|preview| preview.video_fade),
            Some((kerframe_core::TrimEdge::Start, 700_000)),
            "re-grab must add drag delta to the existing fade"
        );
        // Return the pointer to the original position: tooltip/preview stay active, no commit.
        let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(start), bounds, start)
            .ok_or("fade return move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, start);
        {
            let snapshot = app.snapshot();
            assert_eq!(
                snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
                500_000
            );
        }
        assert_eq!(
            app.preview_override()
                .and_then(|preview| preview.video_fade),
            Some((kerframe_core::TrimEdge::Start, 500_000))
        );
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            start,
        )
        .ok_or("fade return release")?;
        assert!(message.is_none(), "returning to original must not commit");
        assert!(app.preview_override().is_none());
        assert_eq!(app.engine.undo_depth(), 0);
        // A fresh gesture commits once and undo restores the pre-gesture fade.
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let _ = timeline_press(&program, &mut state, bounds, start).ok_or("second press")?;
        let moved = Point::new(bounds.x + viewport.time_to_x(1_800_000), bounds.y + 28.0);
        let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
            .ok_or("second move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, moved);
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            moved,
        )
        .ok_or("second release")?;
        let Some(Message::Edit(_, _, command)) = message else {
            panic!("expected second fade commit, got {message:?}");
        };
        let _ = app.update(Message::Edit(
            app.snapshot().identity(),
            app.snapshot().revision(),
            command,
        ));
        assert_eq!(app.engine.undo_depth(), 1);
        {
            let snapshot = app.snapshot();
            assert_eq!(
                snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
                800_000
            );
        }
        app.undo()?;
        let snapshot = app.snapshot();
        assert_eq!(
            snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
            500_000
        );
        // Escape cancels a live fade drag without committing or leaving an override.
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        let _ = timeline_press(&program, &mut state, bounds, start).ok_or("escape press")?;
        let moved = Point::new(bounds.x + viewport.time_to_x(1_900_000), bounds.y + 28.0);
        let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
            .ok_or("escape move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, moved);
        assert!(app.preview_override().is_some());
        let escape = canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
            location: iced::keyboard::Location::Standard,
            modifiers: iced::keyboard::Modifiers::NONE,
            text: None,
            repeat: false,
        });
        let (message, _) = timeline_mouse_update(&program, &mut state, &escape, bounds, moved)
            .ok_or("escape cancel")?;
        assert!(message.is_none());
        assert!(app.preview_override().is_none());
        assert_eq!(app.engine.undo_depth(), 0);
        Ok(())
    }

    #[test]
    fn paste_attributes_adapts_animations_and_repeated_paste_is_noop()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{
            Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioEffect, AudioStreamInfo,
            Effect, EffectId, EffectKind, Keyframe, Vec2,
        };
        let video_asset = AssetId::from("video");
        let audio_asset = AssetId::from("audio");
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.insert_asset(Asset::new(
            video_asset.clone(),
            AssetKind::Video,
            "video.mp4",
            "",
            AssetMetadata {
                duration_us: 10_000_000,
                width: 640,
                height: 360,
                ..AssetMetadata::default()
            },
        ));
        project.insert_asset(Asset::new(
            audio_asset.clone(),
            AssetKind::Audio,
            "audio.wav",
            "",
            AssetMetadata {
                duration_us: 10_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ));

        let source_effect = Effect::new(
            EffectId::from("blur"),
            EffectKind::DualKawaseBlur {
                radius: Animated::Keyframed(vec![
                    Keyframe::new(0, 10.0, Default::default()),
                    Keyframe::new(2_000_000, 50.0, Default::default()),
                ]),
            },
        );
        let mut video_track = Track::new(TrackId::from("tv"), TrackKind::Video, "V1");
        let mut vsource = Clip::new_media(
            ClipId::from("vsource"),
            video_asset.clone(),
            0,
            0,
            4_000_000,
        );
        vsource.transform.opacity = Animated::Keyframed(vec![
            Keyframe::new(0, 0.0, Default::default()),
            Keyframe::new(2_000_000, 1.0, Default::default()),
        ]);
        vsource.transform.position = Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::ZERO, Default::default()),
            Keyframe::new(2_000_000, Vec2::new(2.0, -2.0), Default::default()),
        ]);
        vsource.layer_params.corner_radius = Animated::Keyframed(vec![
            Keyframe::new(0, 0.0, Default::default()),
            Keyframe::new(2_000_000, 0.5, Default::default()),
        ]);
        vsource.layer_params.border_width = Animated::Keyframed(vec![
            Keyframe::new(0, 0.0, Default::default()),
            Keyframe::new(2_000_000, 0.4, Default::default()),
        ]);
        vsource.effects.push(source_effect.clone());
        video_track.push_clip(vsource);
        video_track.push_clip(Clip::new_media(
            ClipId::from("vshort"),
            video_asset,
            5_000_000,
            0,
            1_000_000,
        ));
        project.push_track(video_track);

        let mut audio_track = Track::new(TrackId::from("ta"), TrackKind::Audio, "A1");
        let mut asource = Clip::new_media(
            ClipId::from("asource"),
            audio_asset.clone(),
            0,
            0,
            4_000_000,
        );
        asource.audio.volume = Animated::Keyframed(vec![
            Keyframe::new(0, 0.0, Default::default()),
            Keyframe::new(2_000_000, 1.0, Default::default()),
        ]);
        asource.audio.effects.push(AudioEffect::Eq3Band {
            low_db: 1.0,
            mid_db: 2.0,
            high_db: 3.0,
        });
        audio_track.push_clip(asource);
        audio_track.push_clip(Clip::new_media(
            ClipId::from("ashort"),
            audio_asset,
            5_000_000,
            0,
            1_000_000,
        ));
        project.push_track(audio_track);

        let mut app = test_app_with_project(project)?;

        // Scalar, vector and effect animations are trimmed with the core TrimClip end rules.
        app.selected_clips = BTreeSet::from([ClipId::from("vsource")]);
        app.selection_anchor = Some(ClipId::from("vsource"));
        assert!(app.copy_clip_attributes());
        app.selected_clips = BTreeSet::from([ClipId::from("vshort")]);
        app.selection_anchor = Some(ClipId::from("vshort"));
        assert!(app.paste_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
        let expected_effect = source_effect.trimmed_to_duration(1_000_000);
        let pasted_effect_id = {
            let snapshot = app.snapshot();
            let clip = snapshot
                .project()
                .find_clip(&ClipId::from("vshort"))
                .ok_or("vshort")?
                .2;
            let Animated::Keyframed(opacity) = &clip.transform.opacity else {
                panic!("expected trimmed opacity keyframes");
            };
            assert_eq!(opacity.len(), 2);
            assert_eq!(opacity[0].time_us, 0);
            assert_eq!(opacity[1].time_us, 1_000_000);
            assert!((opacity[0].value - 0.0).abs() < 1e-6);
            assert!((opacity[1].value - 0.5).abs() < 1e-6);
            let Animated::Keyframed(position) = &clip.transform.position else {
                panic!("expected trimmed position keyframes");
            };
            assert_eq!(position.len(), 2);
            assert_eq!(position[1].time_us, 1_000_000);
            assert!((position[1].value.x - 1.0).abs() < 1e-6);
            assert!((position[1].value.y + 1.0).abs() < 1e-6);
            let Animated::Keyframed(corner) = &clip.layer_params.corner_radius else {
                panic!("expected trimmed corner radius keyframes");
            };
            assert_eq!(corner.len(), 2);
            assert_eq!(corner[1].time_us, 1_000_000);
            assert!((corner[1].value - 0.25).abs() < 1e-6);
            let Animated::Keyframed(border) = &clip.layer_params.border_width else {
                panic!("expected trimmed border width keyframes");
            };
            assert_eq!(border.len(), 2);
            assert_eq!(border[1].time_us, 1_000_000);
            assert!((border[1].value - 0.2).abs() < 1e-6);
            assert_eq!(clip.effects.len(), 1);
            assert_eq!(clip.effects[0].kind, expected_effect.kind);
            assert_ne!(clip.effects[0].id, source_effect.id);
            clip.effects[0].id.clone()
        };
        let revision = app.snapshot().revision();
        let before = app.snapshot().project().clone();
        assert!(
            !app.paste_clip_attributes(),
            "repeated paste of adapted attributes must be a no-op"
        );
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.snapshot().project(), &before);
        assert_eq!(
            app.snapshot()
                .project()
                .find_clip(&ClipId::from("vshort"))
                .ok_or("vshort after repeat")?
                .2
                .effects[0]
                .id,
            pasted_effect_id
        );
        app.undo()?;
        assert_eq!(app.engine.undo_depth(), 0);
        let snapshot = app.snapshot();
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from("vshort"))
            .ok_or("vshort after undo")?
            .2;
        assert_eq!(clip.transform.opacity, Animated::Static(1.0));
        assert_eq!(clip.transform.position, Animated::Static(Vec2::ZERO));
        assert_eq!(clip.layer_params.corner_radius, Animated::Static(0.0));
        assert_eq!(clip.layer_params.border_width, Animated::Static(0.0));
        assert!(clip.effects.is_empty());

        // Audio volume uses the same trim-end adaptation and repeated-paste no-op contract.
        app.selected_clips = BTreeSet::from([ClipId::from("asource")]);
        app.selection_anchor = Some(ClipId::from("asource"));
        assert!(app.copy_clip_attributes());
        app.selected_clips = BTreeSet::from([ClipId::from("ashort")]);
        app.selection_anchor = Some(ClipId::from("ashort"));
        assert!(app.paste_clip_attributes());
        assert_eq!(app.engine.undo_depth(), 1);
        {
            let snapshot = app.snapshot();
            let clip = snapshot
                .project()
                .find_clip(&ClipId::from("ashort"))
                .ok_or("ashort")?
                .2;
            let Animated::Keyframed(volume) = &clip.audio.volume else {
                panic!("expected trimmed volume keyframes");
            };
            assert_eq!(volume.len(), 2);
            assert_eq!(volume[0].time_us, 0);
            assert_eq!(volume[1].time_us, 1_000_000);
            assert!((volume[0].value - 0.0).abs() < 1e-6);
            assert!((volume[1].value - 0.5).abs() < 1e-6);
            assert_eq!(clip.audio.effects.len(), 1);
        }
        let revision = app.snapshot().revision();
        let before = app.snapshot().project().clone();
        assert!(!app.paste_clip_attributes());
        assert_eq!(app.snapshot().revision(), revision);
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.snapshot().project(), &before);
        app.undo()?;
        let snapshot = app.snapshot();
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from("ashort"))
            .ok_or("ashort after undo")?
            .2;
        assert_eq!(clip.audio.volume, Animated::Static(1.0));
        assert!(clip.audio.effects.is_empty());
        Ok(())
    }

    #[test]
    fn fade_handles_drag_to_zero_at_both_clip_boundaries_with_grab_offset_and_undo()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
        {
            let track = Arc::make_mut(&mut project.timeline.tracks[0]);
            let clip = Arc::make_mut(&mut track.clips[0]);
            clip.video_fade_in_us = 500_000;
            clip.video_fade_out_us = 400_000;
        }
        let mut app = test_app_with_project(project)?;
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);

        // Fade-in handle sits at the envelope end (clip start + 500 ms), not at the clip edge.
        let in_handle = Point::new(
            bounds.x + viewport.time_to_x(1_500_000) - 3.0,
            bounds.y + 28.0,
        );
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        seed_timeline_geometry(&program, &mut state, bounds, in_handle);
        let _ = timeline_press(&program, &mut state, bounds, in_handle).ok_or("in press")?;
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::FadeDrag)
        );
        let clip_start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &move_drag_event(clip_start),
            bounds,
            clip_start,
        )
        .ok_or("in move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, clip_start);
        assert_eq!(
            app.preview_override()
                .and_then(|preview| preview.video_fade),
            Some((kerframe_core::TrimEdge::Start, 0))
        );
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            clip_start,
        )
        .ok_or("in release")?;
        let Some(Message::Edit(_, _, command)) = message else {
            panic!("expected fade-in commit, got {message:?}");
        };
        assert!(matches!(
            command.as_ref(),
            EditCommand::SetProperty {
                change: kerframe_core::PropertyChange::VideoFade {
                    edge: kerframe_core::TrimEdge::Start,
                    duration_us: 0,
                    ..
                }
            }
        ));
        let _ = app.update(Message::Edit(
            app.snapshot().identity(),
            app.snapshot().revision(),
            command,
        ));
        assert_eq!(app.engine.undo_depth(), 1);
        {
            let snapshot = app.snapshot();
            let clip = &snapshot.project().timeline.tracks[0].clips[0];
            assert_eq!(clip.video_fade_in_us, 0);
            assert_eq!(clip.video_fade_out_us, 400_000);
        }
        app.undo()?;
        assert_eq!(app.engine.undo_depth(), 0);
        {
            let snapshot = app.snapshot();
            let clip = &snapshot.project().timeline.tracks[0].clips[0];
            assert_eq!(clip.video_fade_in_us, 500_000);
            assert_eq!(clip.video_fade_out_us, 400_000);
        }

        // Fade-out handle sits at clip end - 400 ms; dragging to the right boundary clears it.
        let out_handle = Point::new(
            bounds.x + viewport.time_to_x(2_600_000) + 3.0,
            bounds.y + 28.0,
        );
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        seed_timeline_geometry(&program, &mut state, bounds, out_handle);
        let _ = timeline_press(&program, &mut state, bounds, out_handle).ok_or("out press")?;
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::FadeDrag)
        );
        let clip_end = Point::new(bounds.x + viewport.time_to_x(3_000_000), bounds.y + 28.0);
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &move_drag_event(clip_end),
            bounds,
            clip_end,
        )
        .ok_or("out move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, clip_end);
        assert_eq!(
            app.preview_override()
                .and_then(|preview| preview.video_fade),
            Some((kerframe_core::TrimEdge::End, 0))
        );
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            clip_end,
        )
        .ok_or("out release")?;
        let Some(Message::Edit(_, _, command)) = message else {
            panic!("expected fade-out commit, got {message:?}");
        };
        let _ = app.update(Message::Edit(
            app.snapshot().identity(),
            app.snapshot().revision(),
            command,
        ));
        assert_eq!(app.engine.undo_depth(), 1);
        {
            let snapshot = app.snapshot();
            let clip = &snapshot.project().timeline.tracks[0].clips[0];
            assert_eq!(clip.video_fade_in_us, 500_000);
            assert_eq!(clip.video_fade_out_us, 0);
        }
        app.undo()?;
        let snapshot = app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.video_fade_in_us, 500_000);
        assert_eq!(clip.video_fade_out_us, 400_000);
        assert_eq!(app.engine.undo_depth(), 0);
        Ok(())
    }

    #[test]
    fn audio_fade_handle_uses_audio_envelope_and_fallback_values()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo};
        let asset_id = AssetId::from("sound");
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.insert_asset(Asset::new(
            asset_id.clone(),
            AssetKind::Audio,
            "sound.wav",
            "",
            AssetMetadata {
                duration_us: 10_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ));
        let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        let mut clip = Clip::new_media(
            ClipId::from("sound-clip"),
            asset_id,
            1_000_000,
            0,
            2_000_000,
        );
        clip.video_fade_in_us = 700_000;
        clip.video_fade_out_us = 100_000;
        clip.audio.fade_in_us = 300_000;
        clip.audio.fade_out_us = 250_000;
        track.push_clip(clip);
        project.push_track(track);
        let mut app = test_app_with_project(project)?;
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let handle = Point::new(bounds.x + viewport.time_to_x(1_300_000), bounds.y + 28.0);
        let program = timeline_program(&app, &cache);
        let mut state = TimelineState::default();
        seed_timeline_geometry(&program, &mut state, bounds, handle);
        let _ = timeline_press(&program, &mut state, bounds, handle).ok_or("audio press")?;
        assert_eq!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::FadeDrag)
        );
        let moved = Point::new(bounds.x + viewport.time_to_x(1_600_000), bounds.y + 28.0);
        let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
            .ok_or("audio move")?;
        let _ = timeline_redraw(&program, &mut state, bounds, moved);
        let (message, _) = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            moved,
        )
        .ok_or("audio release")?;
        let Some(Message::Edit(_, _, command)) = message else {
            panic!("expected audio fade commit, got {message:?}");
        };
        assert!(matches!(
            command.as_ref(),
            EditCommand::SetProperty {
                change: kerframe_core::PropertyChange::AudioFade {
                    fade_in_us: 600_000,
                    fade_out_us: 250_000,
                    ..
                }
            }
        ));
        let _ = app.update(Message::Edit(
            app.snapshot().identity(),
            app.snapshot().revision(),
            command,
        ));
        {
            let snapshot = app.snapshot();
            let clip = &snapshot.project().timeline.tracks[0].clips[0];
            assert_eq!(clip.audio.fade_in_us, 600_000);
            assert_eq!(clip.audio.fade_out_us, 250_000);
            assert_eq!(clip.video_fade_in_us, 700_000);
            assert_eq!(clip.video_fade_out_us, 100_000);
        }
        app.undo()?;
        let snapshot = app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.audio.fade_in_us, 300_000);
        assert_eq!(clip.audio.fade_out_us, 250_000);
        Ok(())
    }

    #[test]
    fn single_linked_clip_copy_paste_and_delete_clear_orphaned_group()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings::default());
        push_text_track(&mut project, "t1", &[("video-only", 0, 1_000_000)]);
        push_text_track(&mut project, "t2", &[("audio-only", 0, 1_000_000)]);
        for track in &mut project.timeline.tracks {
            let track = Arc::make_mut(track);
            let clip = track.clip_mut(0).ok_or("clip")?;
            clip.link_group = Some("pair".into());
        }
        let mut app = test_app_with_project(project)?;
        app.selected_clips = BTreeSet::from([ClipId::from("video-only")]);
        app.action(Action::Copy);
        app.action(Action::Paste);
        assert!(app.action_error().is_none(), "{:?}", app.action_error());
        let pasted_group = app
            .snapshot()
            .project()
            .timeline
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| {
                clip.id != ClipId::from("video-only") && clip.id != ClipId::from("audio-only")
            })
            .ok_or("pasted clip")?
            .link_group
            .clone();
        assert_eq!(
            pasted_group, None,
            "single pasted member must not stay linked"
        );
        app.undo()?;

        let mut app = test_app_with_project({
            let mut project = Project::new(CanvasSettings::default());
            push_text_track(&mut project, "t1", &[("video-only", 0, 1_000_000)]);
            push_text_track(&mut project, "t2", &[("audio-only", 0, 1_000_000)]);
            for track in &mut project.timeline.tracks {
                let track = Arc::make_mut(track);
                let clip = track.clip_mut(0).ok_or("clip")?;
                clip.link_group = Some("pair".into());
            }
            project
        })?;
        app.selected_clips = BTreeSet::from([ClipId::from("video-only")]);
        app.action(Action::Delete);
        let remaining_group = app.snapshot().project().timeline.tracks[1].clips[0]
            .link_group
            .clone();
        assert_eq!(remaining_group, None);
        app.undo()?;
        assert_eq!(
            app.snapshot().project().timeline.tracks[1].clips[0].link_group,
            Some("pair".into())
        );
        Ok(())
    }

    #[test]
    fn drag_overwrite_splits_underlying_clip_and_is_one_undo_step()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        push_text_track(
            &mut project,
            "t1",
            &[("a", 0, 1_000_000), ("b", 2_000_000, 2_000_000)],
        );
        let mut app = test_app_with_project(project)?;
        app.set_timeline_tool(TimelineTool::Move);
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
        let geometry = crate::timeline::TrackLayout::new(app.timeline_viewport(bounds.width), 1.);
        let y_track = bounds.y + geometry.track_top(0) + 30.0;
        let message = drive_group_drag(
            &mut app,
            &cache,
            bounds,
            Point::new(x_at(250_000), y_track),
            Point::new(x_at(2_750_000), y_track),
            None,
        )?
        .ok_or("overwrite commit")?;
        assert!(
            matches!(message, Message::MoveClips(_, _, ref commands) if commands.len() == 2),
            "unexpected overwrite message: {message:?}"
        );
        assert!(app.action_error().is_none(), "{:?}", app.action_error());
        let snapshot = app.snapshot();
        let track = &snapshot.project().timeline.tracks[0];
        let intervals: Vec<(ClipId, TimeUs, TimeUs)> = track
            .clips
            .iter()
            .map(|clip| (clip.id.clone(), clip.timeline_start, clip.timeline_end()))
            .collect();
        assert_eq!(intervals.len(), 3, "overwrite must split the covered clip");
        assert_eq!(intervals[0].1, 2_000_000);
        assert_eq!(intervals[0].2, 2_500_000);
        assert_eq!(intervals[1].0, ClipId::from("a"));
        assert_eq!((intervals[1].1, intervals[1].2), (2_500_000, 3_500_000));
        assert_eq!(intervals[2].1, 3_500_000);
        assert_eq!(intervals[2].2, 4_000_000);
        assert_eq!(app.engine.undo_depth(), 1);
        app.undo()?;
        let snapshot = app.snapshot();
        let track = &snapshot.project().timeline.tracks[0];
        assert_eq!(track.clips.len(), 2);
        assert_eq!(track.clips[0].id, ClipId::from("a"));
        assert_eq!(
            (track.clips[0].timeline_start, track.clips[0].timeline_end()),
            (0, 1_000_000)
        );
        assert_eq!(
            (track.clips[1].timeline_start, track.clips[1].timeline_end()),
            (2_000_000, 4_000_000)
        );
        Ok(())
    }

    #[test]
    fn dragging_beyond_top_video_or_bottom_audio_track_creates_track_atomically()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata};
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        project.insert_asset(Asset::new(
            AssetId::from("video-asset"),
            AssetKind::Video,
            "v.mp4",
            "",
            AssetMetadata {
                duration_us: 5_000_000,
                width: 64,
                height: 36,
                ..AssetMetadata::default()
            },
        ));
        let mut video = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
        video.push_clip(Clip::new_media(
            ClipId::from("video-clip"),
            AssetId::from("video-asset"),
            1_000_000,
            0,
            1_000_000,
        ));
        project.push_track(video);
        let mut app = test_app_with_project(project)?;
        app.set_timeline_tool(TimelineTool::Move);
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
        let geometry = crate::timeline::TrackLayout::new(app.timeline_viewport(bounds.width), 1.);
        let y_track = bounds.y + geometry.track_top(0) + 30.0;
        let message = drive_group_drag(
            &mut app,
            &cache,
            bounds,
            Point::new(x_at(1_250_000), y_track),
            Point::new(x_at(1_250_000), bounds.y + 5.0),
            None,
        )?
        .ok_or("new video track commit")?;
        assert!(matches!(
            message,
            Message::MoveClipToNewTrack {
                kind: TrackKind::Video,
                ..
            }
        ));
        assert!(app.action_error().is_none(), "{:?}", app.action_error());
        let snapshot = app.snapshot();
        let project = snapshot.project();
        assert_eq!(project.timeline.tracks.len(), 2);
        assert!(project.timeline.tracks[0].clips.is_empty());
        assert_eq!(project.timeline.tracks[1].kind, TrackKind::Video);
        assert_eq!(project.timeline.tracks[1].clips.len(), 1);
        assert_eq!(
            project.timeline.tracks[1].clips[0].id,
            ClipId::from("video-clip")
        );
        assert_eq!(
            project.timeline.tracks[1].clips[0].timeline_start,
            1_000_000
        );
        assert_eq!(app.engine.undo_depth(), 1);
        app.undo()?;
        assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
        Ok(())
    }

    #[test]
    fn dragging_audio_clip_below_bottom_track_creates_audio_track()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(audio_move_project())?;
        app.set_timeline_tool(TimelineTool::Move);
        let cache = canvas::Cache::new();
        let bounds = widget_bounds();
        let viewport = app.timeline_view().viewport(bounds.width);
        let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
        let geometry = crate::timeline::TrackLayout::new(app.timeline_viewport(bounds.width), 1.);
        let audio_track_index = app
            .snapshot()
            .project()
            .timeline
            .tracks
            .iter()
            .position(|track| track.kind == TrackKind::Audio)
            .ok_or("audio track")?;
        let (audio_clip_top, _) = geometry.clip_vertical_range(audio_track_index);
        let press_y = bounds.y + audio_clip_top + 6.0;
        let below_y = bounds.y
            + geometry.track_top(audio_track_index)
            + geometry.track_height_at(audio_track_index)
            + 20.0;
        let message = drive_group_drag(
            &mut app,
            &cache,
            bounds,
            Point::new(x_at(500_000), press_y),
            Point::new(x_at(500_000), below_y),
            None,
        )?
        .ok_or("new audio track commit")?;
        assert!(
            matches!(
                message,
                Message::MoveClipToNewTrack {
                    kind: TrackKind::Audio,
                    ..
                }
            ),
            "unexpected message: {message:?}"
        );
        assert!(app.action_error().is_none(), "{:?}", app.action_error());
        let snapshot = app.snapshot();
        let tracks = &snapshot.project().timeline.tracks;
        assert_eq!(tracks.len(), 4);
        let new_track = tracks.last().ok_or("new track")?;
        assert_eq!(new_track.kind, TrackKind::Audio);
        assert_eq!(new_track.clips.len(), 1);
        assert_eq!(new_track.clips[0].id, ClipId::from("sound-clip"));
        assert_eq!(new_track.clips[0].timeline_start, 0);
        assert_eq!(app.engine.undo_depth(), 1);
        Ok(())
    }

    #[test]
    fn menus_measure_compact_width_and_use_del_hint() -> Result<(), Box<dyn std::error::Error>> {
        ensure_test_fonts();
        let mut edit = super::menu::MenuWidth::new(1.0);
        edit.add("Paste Attributes", None, false);
        edit.add("Undo", Some("⌘Z"), false);
        edit.add("Redo", Some("⇧⌘Z"), false);
        let edit_width = edit.width();
        assert!(
            (152.0..=260.0).contains(&edit_width),
            "edit width {edit_width}"
        );
        assert!(
            edit_width < 212.0,
            "Edit menu should shrink below the old fixed width: {edit_width}"
        );
        let mut view = super::menu::MenuWidth::new(1.0);
        view.add("Quarter resolution", Some("Shift+3"), true);
        let view_width = view.width();
        assert!(view_width >= edit_width);
        assert!(view_width <= 260.0);
        assert_eq!(App::menu_hint("Delete", None), "Del");
        assert_eq!(App::menu_hint("Paste Attributes", None), "");
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let _ = app.update(Message::TopMenu(super::TopMenu::Edit));
        assert_eq!(app.active_menu, Some(super::TopMenu::Edit));
        Ok(())
    }
    #[test]
    fn top_menu_hover_safe_triangle_and_grace_timer_state_machine()
    -> Result<(), Box<dyn std::error::Error>> {
        ensure_test_fonts();
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        app.settings.recent_projects = vec![
            kerframe_core::RecentProject {
                path: std::path::PathBuf::from("/tmp/one.kerframe.json"),
                opened_at_unix_s: 1,
            },
            kerframe_core::RecentProject {
                path: std::path::PathBuf::from("/tmp/two.kerframe.json"),
                opened_at_unix_s: 2,
            },
        ];
        let _ = app.update(Message::WindowResized(iced::Size::new(1280.0, 800.0)));

        // Closed menu: hover never opens anything and emits no cursor state changes.
        let closed_gen = app.submenu_timer_gen;
        let _ = app.update(Message::TopMenuHover(super::TopMenu::Edit));
        assert_eq!(app.active_menu, None);
        assert_eq!(app.submenu_open, None);
        assert_eq!(app.submenu_timer_gen, closed_gen);

        let _ = app.update(Message::TopMenu(super::TopMenu::File));
        assert_eq!(app.active_menu, Some(super::TopMenu::File));
        assert_eq!(app.submenu_open, None);
        let _ = app.update(Message::TopMenu(super::TopMenu::File));
        assert_eq!(
            app.active_menu, None,
            "repeat click on the open item closes it"
        );
        let _ = app.update(Message::TopMenu(super::TopMenu::File));

        let layout = app.top_menu_layout();
        let row_point = Point::new(
            layout.open_recent_row.x + 10.0,
            layout.open_recent_row.y + layout.open_recent_row.height * 0.5,
        );
        let _ = app.update(Message::TopMenuCursor(row_point));
        assert_eq!(
            app.submenu_open,
            Some(super::top_menu::SubmenuId::OpenRecent)
        );
        assert_eq!(app.pending_parent_hover, None);
        assert!(!app.submenu_timer_pending);
        let triangle = app.safe_triangle.ok_or("row hover builds safe triangle")?;
        assert!((triangle.anchor.x - row_point.x).abs() < 0.001);

        // Moving through the safe triangle keeps the submenu even over a File item.
        let save = layout
            .item_rect(super::top_menu::MenuItemId::Save)
            .ok_or("save item geometry")?;
        let save_point = Point::new(save.x + save.width - 4.0, save.center_y());
        assert!(save.contains(save_point));
        assert!(triangle.contains(save_point));
        let _ = app.update(Message::TopMenuCursor(save_point));
        assert_eq!(
            app.submenu_open,
            Some(super::top_menu::SubmenuId::OpenRecent),
            "traversing other parent rows inside the triangle keeps the submenu"
        );
        assert_eq!(app.pending_parent_hover, None);
        assert!(!app.submenu_timer_pending);
        assert_eq!(app.safe_triangle.map(|tri| tri.anchor), Some(save_point));

        let inside_triangle = Point::new(
            layout.submenu.x - 2.0,
            layout.open_recent_row.y + layout.open_recent_row.height + 12.0,
        );
        assert!(!layout.submenu.contains(inside_triangle));
        assert!(!layout.open_recent_row.contains(inside_triangle));
        let advanced = app.safe_triangle.ok_or("updated triangle")?;
        assert!(advanced.contains(inside_triangle));
        let _ = app.update(Message::TopMenuCursor(inside_triangle));
        assert_eq!(
            app.submenu_open,
            Some(super::top_menu::SubmenuId::OpenRecent)
        );
        assert_eq!(
            app.safe_triangle.map(|tri| tri.anchor),
            Some(inside_triangle)
        );

        // Leaving row/submenu/triangle starts one grace timer with the current generation.
        let export = layout
            .item_rect(super::top_menu::MenuItemId::ExportStill)
            .ok_or("export item geometry")?;
        let outside_point = export.center();
        let _ = app.update(Message::TopMenuCursor(outside_point));
        assert_eq!(
            app.pending_parent_hover,
            Some(super::top_menu::MenuItemId::ExportStill)
        );
        assert!(app.submenu_timer_pending);
        let grace_gen = app.submenu_timer_gen;
        let _ = app.update(Message::TopMenuCursor(Point::new(
            outside_point.x + 1.0,
            outside_point.y,
        )));
        assert!(app.submenu_timer_pending);
        assert_eq!(app.submenu_timer_gen, grace_gen, "one timer per exit");

        // Returning into the submenu cancels that timer and invalidates its generation.
        let submenu_point = layout.submenu.center();
        let _ = app.update(Message::TopMenuCursor(submenu_point));
        assert_eq!(
            app.submenu_open,
            Some(super::top_menu::SubmenuId::OpenRecent)
        );
        assert_eq!(app.pending_parent_hover, None);
        assert!(!app.submenu_timer_pending);
        assert_ne!(app.submenu_timer_gen, grace_gen);
        let _ = app.update(Message::SubmenuGraceElapsed {
            generation: grace_gen,
        });
        assert_eq!(
            app.submenu_open,
            Some(super::top_menu::SubmenuId::OpenRecent),
            "stale grace generation must be ignored"
        );

        // Exit again; only the new generation closes the submenu.
        let _ = app.update(Message::TopMenuCursor(outside_point));
        assert!(app.submenu_timer_pending);
        let second_gen = app.submenu_timer_gen;
        assert_ne!(second_gen, grace_gen);
        let _ = app.update(Message::SubmenuGraceElapsed {
            generation: grace_gen,
        });
        assert_eq!(
            app.submenu_open,
            Some(super::top_menu::SubmenuId::OpenRecent)
        );
        let _ = app.update(Message::SubmenuGraceElapsed {
            generation: second_gen,
        });
        assert_eq!(app.submenu_open, None);
        assert_eq!(app.safe_triangle, None);
        assert_eq!(app.active_menu, Some(super::TopMenu::File));

        // Hovering another top-bar item switches immediately and cancels the submenu.
        let _ = app.update(Message::TopMenuCursor(row_point));
        assert_eq!(
            app.submenu_open,
            Some(super::top_menu::SubmenuId::OpenRecent)
        );
        let _ = app.update(Message::TopMenuCursor(Point::new(60.0, 10.0)));
        assert_eq!(app.active_menu, Some(super::TopMenu::Edit));
        assert_eq!(app.submenu_open, None);
        assert_eq!(app.safe_triangle, None);
        let _ = app.update(Message::TopMenuHover(super::TopMenu::View));
        assert_eq!(app.active_menu, Some(super::TopMenu::View));
        let _ = app.update(Message::TopMenu(super::TopMenu::View));
        assert_eq!(app.active_menu, None);

        // Escape closes the submenu first, then the main menu.
        let _ = app.update(Message::TopMenu(super::TopMenu::File));
        let _ = app.update(Message::TopMenuCursor(row_point));
        assert_eq!(
            app.submenu_open,
            Some(super::top_menu::SubmenuId::OpenRecent)
        );
        let _ = app.update(Message::Action(Action::Close));
        assert_eq!(app.submenu_open, None);
        assert_eq!(app.active_menu, Some(super::TopMenu::File));
        let _ = app.update(Message::Action(Action::Close));
        assert_eq!(app.active_menu, None);
        Ok(())
    }

    #[test]
    fn widget_ruler_scrub_during_playback_pauses_and_rearms_once_without_locate_spam()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        push_text_track(&mut project, "t1", &[("title", 0, 8_000_000)]);
        let mut app = test_app_with_project(project)?;
        let _ = app.update(Message::TogglePlayback);
        assert!(app.transport().is_playing());
        let _ = app.transport().take_test_command_log();

        let cache = canvas::Cache::new();
        let widget = TimelineWidget::new(timeline_program(&app, &cache));
        let mut state = TimelineState::default();
        let bounds = widget_bounds();
        let mut messages = Vec::new();
        seed_widget_geometry(&widget, &mut state, &mut app, bounds, &mut messages)?;
        let viewport = app.timeline_view().viewport(bounds.width);
        let ruler_y = bounds.y + 10.0;
        let press_time = 500_000;
        let press_point = Point::new(bounds.x + viewport.time_to_x(press_time), ruler_y);
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(press_point),
            &mut messages,
        );
        assert!(press.captured);
        assert!(!app.transport().is_playing(), "ruler press pauses audio");
        assert_eq!(app.transport().playhead_us(), press_time);
        let commands = app.transport().take_test_command_log();
        assert!(
            matches!(
                commands.as_slice(),
                [kerframe_audio::PlaybackCommand::Pause]
            ),
            "only Pause on press: {commands:?}"
        );

        for pointer_time in [1_000_000, 2_000_000] {
            let point = Point::new(bounds.x + viewport.time_to_x(pointer_time), ruler_y);
            let moved = widget_event(
                &widget,
                &mut state,
                &mouse_event(mouse::Event::CursorMoved { position: point }),
                bounds,
                mouse::Cursor::Available(point),
                &mut messages,
            );
            assert!(moved.captured);
            let redraw = widget_event(
                &widget,
                &mut state,
                &redraw_event(),
                bounds,
                mouse::Cursor::Available(point),
                &mut messages,
            );
            assert!(!redraw.captured);
            assert_eq!(app.transport().playhead_us(), pointer_time);
            assert!(
                app.transport().take_test_command_log().is_empty(),
                "drag moves must not emit Locate or Pause commands"
            );
            assert!(messages.is_empty());
        }
        let release_time = 2_500_000;
        let release_point = Point::new(bounds.x + viewport.time_to_x(release_time), ruler_y);
        let release = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(release_point),
            &mut messages,
        );
        assert!(release.captured);
        assert!(messages.is_empty());
        assert!(!state.is_scrubbing());
        assert!(app.transport().is_playing());
        assert_eq!(app.transport().anchor_us(), release_time);
        assert!(app.transport().playhead_us() >= release_time);
        let commands = app.transport().take_test_command_log();
        assert_eq!(
            commands.len(),
            2,
            "drag release arms exactly once: {commands:?}"
        );
        let token = match commands[0] {
            kerframe_audio::PlaybackCommand::Arm {
                timeline_us, token, ..
            } => {
                assert_eq!(timeline_us, release_time);
                token
            }
            ref other => return Err(format!("expected Arm, got {other:?}").into()),
        };
        assert_eq!(
            commands[1],
            kerframe_audio::PlaybackCommand::StartArmed { token }
        );

        // A quick ruler click during playback equally pauses on press and arms once on release.
        let click_time = 3_000_000;
        let click_point = Point::new(bounds.x + viewport.time_to_x(click_time), ruler_y);
        let press = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(click_point),
            &mut messages,
        );
        assert!(press.captured);
        assert!(!app.transport().is_playing());
        let commands = app.transport().take_test_command_log();
        assert!(matches!(
            commands.as_slice(),
            [kerframe_audio::PlaybackCommand::Pause]
        ));
        let release = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::CursorMoved {
                position: click_point,
            }),
            bounds,
            mouse::Cursor::Available(click_point),
            &mut messages,
        );
        assert!(release.captured);
        let release = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(click_point),
            &mut messages,
        );
        assert!(release.captured);
        assert!(messages.is_empty());
        assert!(app.transport().is_playing());
        assert_eq!(app.transport().anchor_us(), click_time);
        assert!(app.transport().playhead_us() >= click_time);
        let commands = app.transport().take_test_command_log();
        assert_eq!(
            commands.len(),
            2,
            "click release arms exactly once: {commands:?}"
        );
        let token = match commands[0] {
            kerframe_audio::PlaybackCommand::Arm {
                timeline_us, token, ..
            } => {
                assert_eq!(timeline_us, click_time);
                token
            }
            ref other => return Err(format!("expected Arm, got {other:?}").into()),
        };
        assert_eq!(
            commands[1],
            kerframe_audio::PlaybackCommand::StartArmed { token }
        );
        Ok(())
    }
    #[test]
    fn runtime_event_message_ignores_captured_text_input_shortcuts() {
        use iced::keyboard::key::{Code, Physical};
        use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
        let space = iced::Event::Keyboard(KeyEvent::KeyPressed {
            key: Key::Named(iced::keyboard::key::Named::Space),
            modified_key: Key::Named(iced::keyboard::key::Named::Space),
            physical_key: Physical::Code(Code::Space),
            location: Location::Standard,
            modifiers: Modifiers::empty(),
            text: Some(" ".into()),
            repeat: false,
        });
        let window = iced::window::Id::unique();
        assert!(
            super::runtime_event_message(space.clone(), iced::event::Status::Captured, window)
                .is_none(),
            "shortcuts must not fire while a text input captures the key"
        );
        assert_eq!(
            super::runtime_event_message(space, iced::event::Status::Ignored, window),
            Some(Message::TogglePlayback)
        );
    }

    #[test]
    fn source_controls_do_not_overlap_player_or_timeline_for_video_and_still()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        use std::any::Any;
        use std::marker::PhantomData;

        #[derive(Default)]
        struct BoundsProbe {
            player: Option<Rectangle>,
            controls: Option<Rectangle>,
            scrubber: Option<Rectangle>,
            timecode: Option<Rectangle>,
            buttons: Option<Rectangle>,
            timeline: Option<Rectangle>,
        }
        impl iced::advanced::widget::Operation for BoundsProbe {
            fn traverse(
                &mut self,
                operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
            ) {
                operate(self);
            }
            fn custom(
                &mut self,
                _: Option<&iced::widget::Id>,
                bounds: Rectangle,
                state: &mut dyn Any,
            ) {
                if state.is::<PhantomData<super::browser::PlayerTag>>() {
                    self.player = Some(bounds);
                } else if state.is::<PhantomData<super::browser::SourceControlsTag>>() {
                    self.controls = Some(bounds);
                } else if state.is::<PhantomData<super::browser::SourceScrubberTag>>() {
                    self.scrubber = Some(bounds);
                } else if state.is::<PhantomData<super::browser::SourceTimecodeTag>>() {
                    self.timecode = Some(bounds);
                } else if state.is::<PhantomData<super::browser::SourceButtonsTag>>() {
                    self.buttons = Some(bounds);
                } else if state.is::<PhantomData<super::browser::TimelineAreaTag>>() {
                    self.timeline = Some(bounds);
                }
            }
        }
        fn overlaps(a: Rectangle, b: Rectangle) -> bool {
            a.x < b.x + b.width
                && b.x < a.x + a.width
                && a.y < b.y + b.height
                && b.y < a.y + a.height
        }

        ensure_test_fonts();
        let mut renderer = test_renderer()?;
        let size = iced::Size::new(1200.0, 800.0);
        for (kind, name) in [
            (kerframe_core::AssetKind::Video, "source.mp4"),
            (kerframe_core::AssetKind::Image, "source.png"),
        ] {
            let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
            app.show_welcome = false;
            let metadata = kerframe_core::AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                fps: Some(Rational::new(30, 1)),
                ..Default::default()
            };
            app.open_source(kerframe_core::Asset::new(
                "source".into(),
                kind,
                name,
                format!("/tmp/{name}"),
                metadata,
            ));
            let mut element = app.view();
            let mut tree = Tree::new(&element);
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut probe = BoundsProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut probe,
            );
            let player = probe.player.ok_or("missing player bounds")?;
            let controls = probe.controls.ok_or("missing source controls bounds")?;
            let timeline = probe.timeline.ok_or("missing timeline bounds")?;
            assert!(
                player.y + player.height <= controls.y + 0.01,
                "{kind:?}: player {player:?} overlaps source controls {controls:?}"
            );
            assert!(
                controls.y + controls.height <= timeline.y + 0.01,
                "{kind:?}: source controls {controls:?} overlaps timeline {timeline:?}"
            );
            assert!(
                controls.y >= player.y && controls.height < player.height,
                "{kind:?}: source controls must shrink below the fill player"
            );
            if kind == kerframe_core::AssetKind::Video {
                let scrubber = probe.scrubber.ok_or("missing scrubber bounds")?;
                let timecode = probe.timecode.ok_or("missing timecode bounds")?;
                let buttons = probe.buttons.ok_or("missing source buttons bounds")?;
                assert!(
                    (scrubber.height - 18.0 * app.tokens.ui_scale).abs() < 0.01,
                    "scrubber is a pure 18px bar: {scrubber:?}"
                );
                assert!(!overlaps(scrubber, timecode));
                assert!(!overlaps(scrubber, buttons));
                assert!(!overlaps(timecode, buttons));
                assert!(scrubber.y + scrubber.height <= timecode.y + 0.01);
                assert!(timecode.y + timecode.height <= buttons.y + 0.01);
                for inner in [scrubber, timecode, buttons] {
                    assert!(
                        inner.y >= controls.y
                            && inner.y + inner.height <= controls.y + controls.height + 0.01,
                        "{kind:?}: inner {inner:?} escapes controls {controls:?}"
                    );
                }
            }
            element.as_widget().draw(
                &tree,
                &mut renderer,
                &app.theme(),
                &iced::advanced::renderer::Style::default(),
                layout::Layout::new(&node),
                mouse::Cursor::Unavailable,
                &node.bounds(),
            );
        }
        Ok(())
    }
}
