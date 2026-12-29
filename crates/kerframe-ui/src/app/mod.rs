//! Native `iced` application shell wiring themes, fonts, timeline, player and meters.

mod browser;
pub use runtime::command_palette;
use runtime::inspector;
pub use runtime::inspector::{
    AudioEffectKind, AudioEffectTarget, HexColorTarget, InspectorEffectKind, InspectorField,
};
mod headers;
mod importing;
use kerframe_session::autosave::{AutosaveConfig, AutosaveEvent, AutosaveService};
use kerframe_session::control::{Bridge, Delivery, McpView};
mod media_panel;
mod model;
mod panels;
mod project_io;
mod runtime;
mod settings;

mod settings_support;
#[path = "../telemetry_ui/mod.rs"]
mod telemetry_ui;
use model::toast;
mod top_menu;
mod widgets;
pub use widgets::export_modal;

#[cfg(feature = "bench")]
#[doc(hidden)]
pub mod bench_support;

pub struct EditorDiagnostics {
    pub system_summary: fn() -> String,
    pub current_log: PathBuf,
    pub export: Box<DiagnosticExporter>,
}
type DiagnosticExporter =
    dyn Fn(&std::path::Path, &Project, Option<&GpuContext>) -> Result<(), String> + Send + Sync;

pub use model::Action;
pub use model::view_mode::ViewMode;
pub use runtime::subscriptions::{
    run, run_editor, run_editor_with_diagnostics, run_editor_with_diagnostics_and_export,
    run_editor_with_init, run_editor_with_init_and_handler,
};
pub use top_menu::TopMenu;

pub(crate) use model::{actions, media_model, view_mode};
use top_menu::{MenuItemId, SafeTriangle, SubmenuId};
type MenuTarget = (iced::Point, Option<ClipId>, Option<TrackId>, TimeUs);
use kerframe_core::{PropertyChange, TrackKind};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::export_modal::{
    ExportBridge, ExportModalMessage, ExportModalState, ExportProjectSnapshot,
};
use iced::Theme;
use iced::widget::canvas;
use kerframe_audio::DevicePlayback;
use kerframe_core::{
    ActiveRecoveryTarget, ApplyOutcome, ArcSwapOption, AssetId, CanvasSettings, ClipId, CoreError,
    EditCommand, EditSource, EffectId, EncoderInfo, ExportStatus, FitMode, JournalOp, MarkerColor,
    MarkerId, MediaBinId, Project, ProjectEngine, ProjectSnapshot, RecoveryCandidate, TimeUs,
    TrackId, Transaction,
};
use kerframe_render::{
    DEFAULT_VSYNC_INTERVAL, GpuContext, MasterClock, PreviewBackend, PreviewOverride,
    PreviewRenderer, PreviewRendererConfig, PreviewScale,
};

use crate::gpu_runtime::{DeviceLostHandler, DeviceLostInfo, DeviceLostMonitor, GpuContextSlot};
use crate::player::overlay::{GizmoEdit, SafeZoneMode, ViewportDisplayOptions, fit_control_target};
use crate::settings_modal::{SettingsMessage, SettingsModalState};
use crate::timeline::{
    TimelineMessage, TimelineTool, TimelineView, TimelineViewport, timeline_bound_us,
    timeline_end_us,
};
use crate::timeline_media::TimelineMediaService;
use crate::ui_layout::{InspectorTab, LeftTab, UiLayout};
use kerframe_core::AppSettings as Settings;
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::theme::{DEFAULT_THEME_ID, ThemeRegistry, ThemeTokens, fallback_shadcn_zinc};
use kerframe_session::persist::LatestFileWriter;
use kerframe_session::playback::preview_control::{ActiveInteractiveEdit, PreviewController};
use kerframe_session::playback::transport::{Transport, TransportPlaybackEvent};
use runtime::inspector::{ColorPickerEvent, ColorPickerState};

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

/// Top-toolbar save indicator, including crash-recovered projects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveState {
    Saved,
    Unsaved,
    Recovered,
}

/// Pending `Recover / Discard` modal state populated before loading a project.
#[derive(Clone, Debug)]
pub(crate) struct RecoveryPromptState {
    pub candidates: Vec<RecoveryCandidate>,
    pub requested_path: Option<PathBuf>,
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
    Mcp(Delivery),
    OpenMcp,
    ToggleTelemetry,
    ToggleJobs,
    CloseHud,
    TelemetryTick,
    PurgeMemory,
    MemoryPurged(u64),
    CancelJob(u64),
    ClearFinished,
    Palette(command_palette::Event),
    ExportModal(ExportModalMessage),
    ExportStatus(ExportStatus),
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
    AddMarkerAt(TimeUs),
    MarkerMenu(iced::Point, MarkerId),
    BeginRenameMarker(MarkerId),
    MarkerRenameInput(String),
    CommitMarkerRename,
    CancelMarkerRename,
    SetMarkerColor(MarkerId, Option<MarkerColor>),
    ShuttleForward,
    ShuttleReverse,
    ShuttleStop,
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
    DismissToast(u64),
    ToastHover(u64, bool),
    ToastAction(u64),
    SummaryCopied,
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
    SplitClipSingle {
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
    Settings(SettingsMessage),
    SystemFontsScan,
    SystemFontsLoaded,
    NewProject,
    OpenProject,
    OpenRecent(PathBuf),
    RequestSave,
    RequestSaveAs,
    OpenLogs,
    ExportDiagnostics,
    DiagnosticsFinished(Result<Option<PathBuf>, String>),
    OpenProjectSettings,
    ProjectSettingsInput(ProjectSettingsField, String),
    Fps(&'static str),
    DismissWelcome,
    ProjectSettingsAspect(AspectPreset),
    ApplyProjectSettings,
    CancelProjectSettings,
    UnsavedDecision(UnsavedDecision),
    RecoveryFound {
        token: u64,
        path: PathBuf,
        candidates: Vec<RecoveryCandidate>,
    },
    RecoveryLoaded {
        token: u64,
        index: usize,
        result: Result<Box<kerframe_core::RecoveredProject>, String>,
    },
    RecoveryDiscarded {
        token: u64,
        result: Result<Option<(PathBuf, Box<Project>)>, String>,
    },
    RecoveryRecover(usize),
    RecoveryDiscard(usize),
    RecoveryDiscardAll,
    AutosaveEvent(AutosaveEvent),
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
        revision: u64,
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
    ImportCompleted {
        generation: u64,
        path: PathBuf,
        destination: kerframe_session::importing::Destination,
        result: Box<Result<kerframe_session::importing::PreparedImport, String>>,
    },
    #[cfg(test)]
    ImportFinished {
        generation: u64,
        path: PathBuf,
        result: Result<kerframe_session::importing::PreparedImport, String>,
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
    SetSafeZoneMode(SafeZoneMode),
    ToggleBypassAllFx,
    SetClipFit(FitMode),
    CommitGizmoEdit(Box<GizmoEdit>),
    WindowScaleFactor(f32),
    InspectorCommit {
        field: InspectorField,
        value: f32,
        gesture: bool,
    },
    InspectorBeginText(InspectorField),
    InspectorText {
        field: InspectorField,
        text: String,
    },
    InspectorSubmitText(InspectorField),
    InspectorCancelText(InspectorField),
    InspectorCommand {
        label: &'static str,
        command: Box<EditCommand>,
    },
    InspectorAddColorGrade(ClipId),
    InspectorColorReset {
        clip_id: ClipId,
        effect_id: EffectId,
    },
    InspectorAddEffect {
        clip_id: ClipId,
        kind: InspectorEffectKind,
    },
    InspectorReorderEffect {
        clip_id: ClipId,
        effect_id: EffectId,
        direction: i32,
    },
    InspectorResetEffect {
        clip_id: ClipId,
        effect_id: EffectId,
    },
    InspectorRemoveEffect {
        clip_id: ClipId,
        effect_id: EffectId,
    },
    InspectorAddAudioEffect {
        target: AudioEffectTarget,
        kind: AudioEffectKind,
    },
    InspectorRemoveAudioEffect {
        target: AudioEffectTarget,
        index: usize,
    },
    InspectorDucking {
        track_id: TrackId,
        source_track_id: Option<TrackId>,
    },
    InspectorTruePeakEnabled(bool),
    InspectorFreezeFrame(ClipId),
    InspectorTimeRemapReverse(ClipId),
    InspectorToggleSection(String),
    InspectorHexInput {
        target: HexColorTarget,
        text: String,
    },
    InspectorHexSubmit(HexColorTarget),
    InspectorTextContentInput {
        clip_id: ClipId,
        text: String,
    },
    InspectorTextContentSubmit(ClipId),
    InspectorReveal(PathBuf),
    ColorPicker(ColorPickerEvent),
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

    fn split_clip_independent(clip_id: ClipId, at_us: TimeUs) -> Option<Self> {
        Some(Self::SplitClipSingle { clip_id, at_us })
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

    fn seek(time_us: TimeUs) -> Option<Self> {
        Some(Self::Seek(time_us))
    }

    fn marker_menu(p: iced::Point, marker_id: MarkerId) -> Option<Self> {
        Some(Self::MarkerMenu(p, marker_id))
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
pub type PlaybackFactory = Box<
    dyn FnOnce(Arc<kerframe_media::SharedPacketRingCache>) -> Result<DevicePlayback, String>
        + Send
        + 'static,
>;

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
    hud: telemetry_ui::Hud,
    palette: command_palette::State,
    inspector: inspector::State,
    color_picker: ColorPickerState,
    browser: browser::Browser,
    cursor_tracker: Arc<Mutex<iced::Point>>,
    player_viewport: Arc<Mutex<(u32, u32)>>,
    engine: ProjectEngine,
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    settings: Settings,
    boot_hardware: kerframe_core::HardwareSettings,
    settings_modal: Option<SettingsModalState>,
    mcp: McpView,
    mcp_bridge: Option<Bridge>,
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
    attributes_clipboard: Option<actions::ClipAttributes>,
    proxy_assets: BTreeSet<AssetId>,
    clipboard: TimelineClipboard,
    menu: Option<MenuTarget>,
    gap_menu: Option<(iced::Point, Option<TrackId>, TimeUs)>,
    marker_menu: Option<(iced::Point, MarkerId)>,
    marker_rename: Option<(MarkerId, String)>,
    track_heights: std::collections::BTreeMap<TrackId, f32>,
    export_modal: Option<ExportModalState>,
    export_bridge: Option<ExportBridge>,
    last_export_status: Option<ExportStatus>,
    encoders: Arc<[EncoderInfo]>,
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
    shared_packet_rings: Arc<kerframe_media::SharedPacketRingCache>,
    preview_slot: PreviewInitSlot,
    playback_slot: PlaybackInitSlot,
    preview_init_started: bool,

    diagnostics: Option<Arc<EditorDiagnostics>>,
    gpu_slot: Arc<GpuContextSlot>,
    device_lost_monitor: Arc<DeviceLostMonitor>,
    device_lost_handler: Option<DeviceLostHandler>,
    device_lost_handled: bool,
    project_path: Option<PathBuf>,
    saved_project: Option<Project>,
    recovered: bool,
    recovery_prompt: Option<RecoveryPromptState>,
    autosave: Option<kerframe_session::autosave::AutosaveHandle>,
    autosave_target: Arc<ArcSwapOption<ActiveRecoveryTarget>>,
    recovery_root: Option<PathBuf>,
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
    viewport_display: ViewportDisplayOptions,
    native_zoom: bool,
    window_scale_factor: f32,
    overlay_primitive_id: u64,
    match_banner: Option<CanvasSettings>,
    asset_selection: Option<AssetId>,
    bin_rename: Option<(MediaBinId, String)>,
    media_menu: Option<(iced::Point, MediaMenuTarget)>,
    relink_generation: u64,
    still_generation: u64,
    pending_still_time_us: TimeUs,

    notice: Option<toast::Toast>,
    notice_id: u64,
    toast_hover_owner: Option<u64>,
}

impl App {
    pub(crate) fn configure_export_bridge(&mut self) {
        let Some(tx) = self
            .export_bridge
            .as_ref()
            .map(|bridge| bridge.command_tx.clone())
        else {
            return;
        };
        self.hud.jobs.on_cancel_export(move |command| {
            let _ = tx.try_send(command);
        });
        self.publish_export_snapshot();
    }

    pub(crate) fn publish_export_snapshot(&self) {
        let Some(bridge) = &self.export_bridge else {
            return;
        };
        bridge.publish(ExportProjectSnapshot {
            project: Arc::clone(&self.snapshot),
            project_dir: self.project_dir.clone(),
            hardware: self.settings.hardware.clone(),
            encoders: Arc::clone(&self.encoders),
        });
    }
}

fn resolve_theme_for(
    registry: &ThemeRegistry,
    id: &str,
    overrides: &kerframe_core::ThemeOverrides,
    ui_scale: f32,
) -> Option<ThemeTokens> {
    let base = registry.get(id)?;
    let mut tokens = base.clone();
    tokens.ui_scale = ui_scale;
    let design_overrides =
        kerframe_design::theme::ThemeOverrides::from_values(overrides.values.clone());
    if let Err(error) =
        kerframe_design::theme::apply_theme_overrides(&design_overrides, &mut tokens)
    {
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
    reason: &'static str,
    gpu: &Arc<GpuContext>,
    project_dir: Option<PathBuf>,
    transport: Arc<Transport>,
    hardware: kerframe_core::HardwareSettings,
    shared_packet_rings: Arc<kerframe_media::SharedPacketRingCache>,
) -> Result<Arc<dyn PreviewBackend>, String> {
    let started = Instant::now();
    let clock: Arc<dyn MasterClock> = transport;
    let config = PreviewRendererConfig {
        clock: Some(clock),
        vsync_interval: DEFAULT_VSYNC_INTERVAL,
    };
    let renderer = PreviewRenderer::spawn_gpu_with_resources_and_shared_rings(
        gpu,
        project_dir,
        config,
        hardware,
        shared_packet_rings,
    )
    .map_err(|error| format!("Preview renderer failed: {error}"))?;
    tracing::info!(
        reason,
        elapsed_us = started.elapsed().as_micros(),
        since_start_ms = (reason == "boot").then(crate::gpu_runtime::since_start_ms),
        "preview_ready"
    );
    Ok(Arc::new(renderer))
}

impl App {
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
        if let Some(state) = self.settings_modal.as_mut() {
            state.fit_to_window(&self.tokens, self.viewport_size);
        }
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

    /// Session-only viewport display flags (never mutate `Project`, `Undo/Redo` or export).
    #[must_use]
    pub fn viewport_display_options(&self) -> ViewportDisplayOptions {
        self.viewport_display
    }

    #[must_use]
    pub fn bypass_all_fx(&self) -> bool {
        self.viewport_display.bypass_all_fx
    }

    #[must_use]
    pub fn safe_zone_mode(&self) -> SafeZoneMode {
        self.viewport_display.safe_zones
    }

    pub fn set_bypass_all_fx(&mut self, enabled: bool) -> bool {
        if self.viewport_display.bypass_all_fx == enabled {
            return false;
        }
        self.viewport_display.bypass_all_fx = enabled;
        self.preview_controller.set_bypass_all_fx(enabled);
        true
    }

    pub fn toggle_bypass_all_fx(&mut self) -> bool {
        let next = !self.viewport_display.bypass_all_fx;
        self.set_bypass_all_fx(next);
        next
    }

    pub fn set_safe_zone_mode(&mut self, mode: SafeZoneMode) -> bool {
        if self.viewport_display.safe_zones == mode {
            return false;
        }
        self.viewport_display.safe_zones = mode;
        true
    }

    /// Applies `PropertyChange::TransformFit` for the selected visual clip as one transaction.
    pub fn set_clip_fit(&mut self, mode: FitMode) -> bool {
        let project = self.snapshot.project();
        let primary = self.primary_selected_clip();
        let Some((clip_id, current)) = fit_control_target(
            project,
            &self.selected_clips,
            primary.as_ref(),
            self.browser.is_active(),
        ) else {
            return false;
        };
        if current == mode {
            return false;
        }
        let label = match mode {
            FitMode::Contain => "Set Fit: Contain",
            FitMode::Cover => "Set Fit: Cover",
        };
        self.apply_transaction(Transaction::new(
            label,
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TransformFit {
                    clip_id,
                    value: mode,
                },
            }],
        ))
        .is_ok()
    }

    fn fit_control_target(&self) -> Option<(ClipId, FitMode)> {
        let primary = self.primary_selected_clip();
        fit_control_target(
            self.snapshot.project(),
            &self.selected_clips,
            primary.as_ref(),
            self.browser.is_active(),
        )
    }

    /// Active pointer edit for the MCP `BusyInteractiveEdit` guard.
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
        self.with_track_heights(&self.timeline_view.viewport(width))
    }

    fn with_track_heights(&self, viewport: &TimelineViewport) -> TimelineViewport {
        crate::timeline_geometry::apply_track_heights(
            viewport,
            self.snapshot.project(),
            &self.track_heights,
            self.snap_enabled,
        )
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
        *self.timeline_key.borrow_mut() = None;
        self.clear_timeline_caches();
        if self.timeline_bounds.0 > 0.0 && self.timeline_bounds.1 > 0.0 {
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
            if self.proxy_assets.insert(asset_id) {
                self.notify("Proxy ready".into(), None);
            }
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

    fn toast_hidden(&self) -> bool {
        self.show_welcome
            || self.palette.open
            || self.project_settings.is_some()
            || self.unsaved_prompt.is_some()
            || self.recovery_prompt.is_some()
            || self.export_modal.is_some()
            || self.settings_modal.is_some()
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
                .and_then(|(_, _, clip)| clip.link_group.clone())
        {
            self.selected_clips.extend(
                self.snapshot
                    .project()
                    .timeline
                    .tracks
                    .iter()
                    .filter(|t| !t.locked)
                    .flat_map(|t| t.clips.iter())
                    .filter(|c| c.link_group.as_ref() == Some(&group))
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
        self.attributes_clipboard = Some(actions::ClipAttributes::from_clip(clip, track.kind));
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
                commands.extend(actions::paste_attribute_commands(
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
        self.dismiss_toast(self.notice_id);
        self.hud.store.reset_counters_for_project();
        self.hud.refresh();
        self.browser.reset_project_state();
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
        self.recovered = false;
        self.saved_project = Some(snapshot.project().clone());
        self.asset_selection = None;
        self.bin_rename = None;
        self.media_menu = None;
        self.match_banner = None;
        self.unsaved_prompt = None;
        self.pending_destructive = None;
        self.track_heights.clear();
        self.export_modal = None;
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
        let journal_transaction = self.autosave.is_some().then(|| transaction.clone());
        let outcome = match self.engine.apply(transaction) {
            Ok(outcome) => outcome,
            Err(error) => {
                self.record_action_error(format!("Edit rejected: {error}"));
                return Err(error);
            }
        };
        self.action_error = None;
        self.sync_after_engine_change(&outcome.snapshot);
        if let Some(transaction) = journal_transaction {
            self.record_autosave_op(JournalOp::Apply { transaction }, &outcome.snapshot);
        }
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
        self.record_autosave_op(JournalOp::Undo, &outcome.snapshot);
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
        self.record_autosave_op(JournalOp::Redo, &outcome.snapshot);
        Ok(outcome)
    }

    fn sync_after_engine_change(&mut self, snapshot: &Arc<ProjectSnapshot>) {
        inspector::reset_inspector_editing(self);
        self.menu = None;
        self.gap_menu = None;
        self.marker_menu = None;
        if self
            .marker_rename
            .as_ref()
            .is_some_and(|(id, _)| snapshot.project().find_marker(id).is_none())
        {
            self.marker_rename = None;
        }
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
        if matches!(self.notice.as_ref().and_then(|t|t.action.as_ref()),Some(toast::ToastAction::Undo{revision}) if *revision!=snapshot.revision())
        {
            self.dismiss_toast(self.notice_id);
        }
        if let Some(source_snapshot) = self.browser.active_source_snapshot() {
            self.preview_controller.on_project_changed(source_snapshot);
        } else if audio_only {
            self.preview_controller
                .on_project_changed_audio_only(Arc::clone(&self.snapshot));
        } else {
            self.preview_controller
                .on_project_changed(Arc::clone(&self.snapshot));
        }
        if let (Some(source), Some(len)) = (
            self.browser.active_source_snapshot(),
            self.browser.active_source_len(),
        ) {
            self.transport.update_project(source);
            self.transport.update_end_us(len);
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
        self.publish_export_snapshot();
    }

    fn sync_timeline_media(&self) {
        self.timeline_media
            .set_show_thumbnails(self.settings.appearance.show_timeline_thumbnails);
        let (width, height) = self.timeline_bounds;
        if !width.is_finite() || !height.is_finite() || width < 1.0 || height < 1.0 {
            return;
        }
        let viewport = self
            .with_track_heights(&self.timeline_view.viewport(width))
            .without_ruler();
        self.timeline_media.sync_visible(
            self.project_generation,
            self.snapshot.project(),
            self.project_dir.as_deref(),
            &viewport,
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
                preview.attach_telemetry(Arc::clone(&self.hud.store));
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
                playback.attach_telemetry(Arc::clone(&self.hud.store));
                let active_snapshot = self.browser.active_source_snapshot();
                let snapshot = active_snapshot.as_ref().unwrap_or(&self.snapshot);
                playback.update_project(Arc::clone(snapshot));
                self.transport.update_end_us(
                    self.browser
                        .active_source_len()
                        .unwrap_or_else(|| transport_end_us(self.snapshot.project())),
                );
                self.transport.attach_playback(playback);
                let config =
                    kerframe_audio::AudioOutputConfig::from_hardware(&self.settings.hardware);
                if config != kerframe_audio::AudioOutputConfig::default() {
                    self.transport.reconfigure_audio(config);
                }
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

    fn edit_input_blocked(&self) -> bool {
        self.inspector.text_input_active()
            || self.color_picker.is_open()
            || self.rename_active()
            || self.marker_rename.is_some()
            || self.project_settings.is_some()
            || self.settings_modal.is_some()
            || self.export_modal.is_some()
            || self.unsaved_prompt.is_some()
            || self.recovery_prompt.is_some()
            || self.show_welcome
            || self.active_interactive_edit().is_some()
    }

    fn clear_rename_state(&mut self) {
        self.rename = None;
        self.rename_focus = None;
    }
}

#[cfg(test)]
mod tests;

impl App {
    pub(in crate::app) fn schedule_settings_save(&self) {
        kerframe_session::persist::schedule_latest(self.settings_writer.as_ref(), &self.settings);
    }

    pub(in crate::app) fn schedule_layout_save(&self) {
        kerframe_session::persist::schedule_latest(self.layout_writer.as_ref(), &self.layout);
    }

    /// Starts the background autosave worker for explicit recovery/autosave directories.
    /// The window runner owns the service until the event loop returns.
    pub fn enable_autosave_paths(
        &mut self,
        recovery_root: PathBuf,
        autosaves_root: PathBuf,
    ) -> Option<AutosaveService> {
        let config = AutosaveConfig::new(
            recovery_root.clone(),
            autosaves_root,
            self.settings.general.autosave_interval_s,
            self.settings.general.autosave_depth,
        );
        match AutosaveService::start(config, Arc::clone(&self.autosave_target)) {
            Ok(service) => {
                self.autosave = Some(service.handle());
                self.recovery_root = Some(recovery_root);
                tracing::info!("autosave_service_started");
                Some(service)
            }
            Err(error) => {
                tracing::error!(%error, "failed to start autosave service");
                None
            }
        }
    }

    pub(crate) fn start_default_autosave(&mut self) -> Option<AutosaveService> {
        self.enable_autosave_paths(
            kerframe_core::default_recovery_root(),
            kerframe_core::default_autosaves_root(),
        )
    }

    pub(in crate::app) fn attach_autosave_current(
        &mut self,
        original_path: Option<PathBuf>,
        mark_dirty: bool,
        replace_session: Option<PathBuf>,
    ) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        handle.attach_project(
            Arc::clone(&self.snapshot),
            original_path,
            self.snapshot.revision(),
            mark_dirty,
            replace_session,
        );
    }

    pub(in crate::app) fn record_autosave_op(
        &mut self,
        op: JournalOp,
        snapshot: &Arc<ProjectSnapshot>,
    ) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        handle.record_change(Arc::clone(snapshot), snapshot.revision(), op);
    }

    pub(in crate::app) fn notify_autosave_saved(
        &mut self,
        project: &Project,
        path: &std::path::Path,
        revision: u64,
    ) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        let snapshot = Arc::new(ProjectSnapshot::new(revision, project.clone()));
        handle.notify_saved(snapshot, path.to_path_buf(), revision);
    }

    pub(in crate::app) fn update_autosave_config(&mut self) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        handle.update_config(
            self.settings.general.autosave_interval_s,
            self.settings.general.autosave_depth,
        );
    }

    pub(in crate::app) fn flush_autosave_and_close(&mut self) {
        let Some(handle) = self.autosave.take() else {
            return;
        };
        if !handle.mark_clean_and_close(std::time::Duration::from_secs(2)) {
            tracing::warn!("autosave worker did not acknowledge clean close");
        }
    }

    pub(crate) fn handle_autosave_event(&mut self, event: AutosaveEvent) {
        match event {
            AutosaveEvent::Error(message) => {
                self.record_action_warning(format!("Autosave failed: {message}"));
            }
        }
    }
}
