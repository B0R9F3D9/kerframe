//! Native `iced` application shell wiring themes, fonts, timeline, player and meters.

mod controls;
pub mod importing;
pub(crate) mod model;
pub(crate) mod subscriptions;
pub(crate) mod update;
pub(crate) mod view;

pub(crate) use crate::panes::inspector::top_bar;
pub(crate) use importing::layout;
pub(crate) use importing::layout::toast_queue;
pub(crate) use importing::layout::toast_queue::runtime::mcp_control;
pub use importing::layout::toast_queue::runtime::mcp_control::subscription::project_io::boot;

use crate::panes::{browser, inspector, telemetry};
use kerframe_session::autosave::{AutosaveConfig, AutosaveEvent, AutosaveService};
use kerframe_session::control::{Bridge, Delivery, McpView};

pub use crate::commands::Action;
pub use crate::panes::inspector::{
    AudioEffectKind, AudioEffectTarget, HexColorTarget, InspectorEffectKind, InspectorField,
};
pub(crate) use crate::panes::inspector::{ColorPickerEvent, ColorPickerState};
pub use model::view_mode::ViewMode;
pub use subscriptions::{
    run, run_editor, run_editor_with_diagnostics, run_editor_with_diagnostics_and_export,
    run_editor_with_init, run_editor_with_init_and_handler,
};
pub use top_bar::TopMenu;

#[cfg(feature = "bench")]
#[doc(hidden)]
pub mod bench_support;

pub struct EditorDiagnostics {
    pub system_summary: fn() -> String,
    pub current_log: PathBuf,
    pub export: Box<DiagnosticExporter>,
}
pub(crate) type DiagnosticExporter =
    dyn Fn(&std::path::Path, &Project, Option<&GpuContext>) -> Result<(), String> + Send + Sync;

use crate::app::top_bar::{MenuItemId, SafeTriangle, SubmenuId};
use crate::commands::ClipAttributes;
use crate::modals::command_palette;
pub(crate) type MenuTarget = (iced::Point, Option<ClipId>, Option<TrackId>, TimeUs);
use kerframe_core::{PropertyChange, TrackKind};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::modals::export::{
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

use crate::app::layout::ui_layout::{InspectorTab, LeftTab, UiLayout};
use crate::boot::gpu_runtime::{
    DeviceLostHandler, DeviceLostInfo, DeviceLostMonitor, GpuContextSlot,
};
use crate::modals::settings::{SettingsMessage, SettingsModalState};
use crate::panes::timeline::media::TimelineMediaService;
use crate::panes::timeline::{
    TimelineMessage, TimelineTool, TimelineView, TimelineViewport, timeline_bound_us,
    timeline_end_us,
};
use crate::panes::viewport::overlay::{
    GizmoEdit, SafeZoneMode, ViewportDisplayOptions, fit_control_target,
};
use kerframe_core::AppSettings as Settings;
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::theme::{DEFAULT_THEME_ID, ThemeRegistry, ThemeTokens, fallback_shadcn_zinc};
use kerframe_session::persist::LatestFileWriter;
use kerframe_session::playback::preview_control::{ActiveInteractiveEdit, PreviewController};
use kerframe_session::playback::transport::{Transport, TransportPlaybackEvent};

#[derive(Default, Clone)]
pub(crate) struct TimelineClipboard {
    pub(crate) clips: Vec<(usize, TrackKind, kerframe_core::Clip)>,
    pub(crate) anchor_us: TimeUs,
}
pub(crate) const MAX_COLOR_SPACE_ATTEMPTS: u8 = 16;
pub(crate) const PREVIEW_SCALES: [PreviewScale; 4] = [
    PreviewScale::Full,
    PreviewScale::Half,
    PreviewScale::Quarter,
    PreviewScale::Eighth,
];

pub(crate) struct PreviewErrorIcon<'a>(&'a ThemeTokens);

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
pub(crate) struct ProjectSettingsDraft {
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

pub(crate) type PreviewInitSlot = Arc<Mutex<Option<Result<Arc<dyn PreviewBackend>, String>>>>;
pub(crate) type PlaybackInitSlot = Arc<Mutex<Option<Result<DevicePlayback, String>>>>;

#[derive(Clone, Copy)]
pub(crate) struct TimelineKey {
    identity: u64,
    revision: u64,
    view: TimelineView,
    theme_generation: u64,
}

pub struct App {
    pub(crate) hud: telemetry::Hud,
    pub(crate) palette: command_palette::State,
    pub(crate) inspector: inspector::State,
    pub(crate) color_picker: ColorPickerState,
    pub(crate) browser: browser::Browser,
    pub(crate) cursor_tracker: Arc<Mutex<iced::Point>>,
    pub(crate) player_viewport: Arc<Mutex<(u32, u32)>>,
    pub(crate) engine: ProjectEngine,
    pub(crate) snapshot: Arc<ProjectSnapshot>,
    pub(crate) tokens: ThemeTokens,
    pub(crate) settings: Settings,
    pub(crate) boot_hardware: kerframe_core::HardwareSettings,
    pub(crate) settings_modal: Option<SettingsModalState>,
    pub(crate) mcp: McpView,
    pub(crate) mcp_bridge: Option<Bridge>,
    pub(crate) theme_registry: ThemeRegistry,
    pub(crate) theme_generation: u64,
    pub(crate) timeline_cache: canvas::Cache,
    pub(crate) timeline_label_cache: canvas::Cache,
    pub(crate) ruler_cache: canvas::Cache,
    pub(crate) timeline_key: RefCell<Option<TimelineKey>>,
    pub(crate) timeline_view: TimelineView,
    pub(crate) timeline_tool: TimelineTool,
    pub(crate) selected_clips: BTreeSet<ClipId>,
    pub(crate) selection_anchor: Option<ClipId>,
    pub(crate) attributes_clipboard: Option<ClipAttributes>,
    pub(crate) proxy_assets: BTreeSet<AssetId>,
    pub(crate) clipboard: TimelineClipboard,
    pub(crate) menu: Option<MenuTarget>,
    pub(crate) gap_menu: Option<(iced::Point, Option<TrackId>, TimeUs)>,
    pub(crate) marker_menu: Option<(iced::Point, MarkerId)>,
    pub(crate) marker_rename: Option<(MarkerId, String)>,
    pub(crate) track_heights: std::collections::BTreeMap<TrackId, f32>,
    pub(crate) export_modal: Option<ExportModalState>,
    pub(crate) export_bridge: Option<ExportBridge>,
    pub(crate) last_export_status: Option<ExportStatus>,
    pub(crate) encoders: Arc<[EncoderInfo]>,
    pub(crate) rename: Option<(TrackId, String)>,
    pub(crate) rename_focus: Option<TrackId>,
    pub(crate) timeline_media: Arc<TimelineMediaService>,
    pub(crate) timeline_bounds: (f32, f32),
    pub(crate) system_fonts: Arc<fonts::SystemFontLoader>,
    pub(crate) system_fonts_scan_started: bool,
    pub(crate) system_fonts_reloaded: bool,
    pub(crate) action_error: Option<String>,
    pub(crate) window: Option<iced::window::Id>,
    pub(crate) srgb_configured: bool,
    pub(crate) color_space_attempts: u8,
    pub(crate) transport: Arc<Transport>,
    pub(crate) preview: Option<Arc<dyn PreviewBackend>>,
    pub(crate) preview_controller: Arc<PreviewController>,
    pub(crate) preview_scale: PreviewScale,
    pub(crate) preview_error: Option<String>,
    pub(crate) project_generation: u64,
    pub(crate) meter_generation: Arc<AtomicU64>,
    pub(crate) project_dir: Option<PathBuf>,
    pub(crate) playback_factory: Option<PlaybackFactory>,
    pub(crate) shared_packet_rings: Arc<kerframe_media::SharedPacketRingCache>,
    pub(crate) preview_slot: PreviewInitSlot,
    pub(crate) playback_slot: PlaybackInitSlot,
    pub(crate) preview_init_started: bool,

    pub(crate) diagnostics: Option<Arc<EditorDiagnostics>>,
    pub(crate) gpu_slot: Arc<GpuContextSlot>,
    pub(crate) device_lost_monitor: Arc<DeviceLostMonitor>,
    pub(crate) device_lost_handler: Option<DeviceLostHandler>,
    pub(crate) device_lost_handled: bool,
    pub(crate) project_path: Option<PathBuf>,
    pub(crate) saved_project: Option<Project>,
    pub(crate) recovered: bool,
    pub(crate) recovery_prompt: Option<RecoveryPromptState>,
    pub(crate) autosave: Option<kerframe_session::autosave::AutosaveHandle>,
    pub(crate) autosave_target: Arc<ArcSwapOption<ActiveRecoveryTarget>>,
    pub(crate) recovery_root: Option<PathBuf>,
    pub(crate) show_welcome: bool,
    pub(crate) unsaved_prompt: Option<DestructiveIntent>,
    pub(crate) pending_destructive: Option<DestructiveIntent>,
    pub(crate) project_settings: Option<ProjectSettingsDraft>,
    pub(crate) save_generation: u64,
    pub(crate) save_latest: Arc<AtomicU64>,
    pub(crate) save_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) save_as_generation: u64,
    pub(crate) pending_save_as_intent: Option<DestructiveIntent>,
    pub(crate) open_generation: u64,
    pub(crate) startup_project_path: Option<PathBuf>,
    pub(crate) layout: UiLayout,
    pub(crate) layout_writer: Option<LatestFileWriter<UiLayout>>,
    pub(crate) settings_writer: Option<LatestFileWriter<Settings>>,
    pub(crate) viewport_size: iced::Size,
    pub(crate) panel_menu: Option<(iced::Point, PanelKind)>,
    pub(crate) active_menu: Option<TopMenu>,
    pub(crate) submenu_open: Option<SubmenuId>,
    pub(crate) cursor_pos: iced::Point,
    pub(crate) safe_triangle: Option<SafeTriangle>,
    pub(crate) submenu_timer_gen: u64,
    pub(crate) pending_parent_hover: Option<MenuItemId>,
    pub(crate) submenu_timer_pending: bool,
    pub(crate) snap_enabled: bool,
    pub(crate) link_selection: bool,
    pub(crate) viewport_display: ViewportDisplayOptions,
    pub(crate) native_zoom: bool,
    pub(crate) window_scale_factor: f32,
    pub(crate) overlay_primitive_id: u64,
    pub(crate) match_banner: Option<CanvasSettings>,
    pub(crate) asset_selection: Option<AssetId>,
    pub(crate) bin_rename: Option<(MediaBinId, String)>,
    pub(crate) media_menu: Option<(iced::Point, MediaMenuTarget)>,
    pub(crate) relink_generation: u64,
    pub(crate) still_generation: u64,
    pub(crate) pending_still_time_us: TimeUs,

    pub(crate) notice: Option<toast_queue::Toast>,
    pub(crate) notice_id: u64,
    pub(crate) toast_hover_owner: Option<u64>,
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

pub(crate) fn resolve_theme_for(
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

pub(crate) fn resolve_theme(registry: &ThemeRegistry, settings: &Settings) -> ThemeTokens {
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

pub(crate) fn transport_end_us(project: &Project) -> TimeUs {
    timeline_end_us(project).max(project.timeline.work_area.map_or(0, |(_, end)| end))
}

pub(crate) fn current_unix_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub(crate) fn blank_engine() -> ProjectEngine {
    match ProjectEngine::new(Project::new(CanvasSettings::default())) {
        Ok(engine) => engine,
        Err(error) => {
            tracing::error!(%error, "default canvas project was rejected");
            unreachable!("default canvas settings are valid")
        }
    }
}

pub(crate) fn scale_label(scale: PreviewScale) -> &'static str {
    match scale {
        PreviewScale::Full => "Full",
        PreviewScale::Half => "1/2",
        PreviewScale::Quarter => "1/4",
        PreviewScale::Eighth => "1/8",
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EditorLayoutMetrics {
    timeline_height: f32,
    meter_width: f32,
}

pub(crate) fn editor_layout_metrics(
    size: iced::Size,
    scale: f32,
    panel_gap: f32,
) -> EditorLayoutMetrics {
    let toolbar_height = (style::CONTROL_HEIGHT + 8.0) * scale;
    let transport_height = (style::CONTROL_HEIGHT + 6.0) * scale;
    let controls_height = (style::CONTROL_HEIGHT + 6.0) * scale;
    let content_height = (size.height - 2.0 * panel_gap).max(0.0);
    let fixed = toolbar_height + transport_height + controls_height + 4.0 * panel_gap;
    let remaining = (content_height - fixed).max(0.0);
    let min_timeline = (crate::panes::timeline::RULER_HEIGHT
        + crate::panes::timeline::DEFAULT_TRACK_HEIGHT
        + top_bar::FOOTER_HEIGHT)
        * scale;
    let desired_timeline = remaining * 3.0 / 8.0;
    let timeline_height = desired_timeline.max(min_timeline).min(remaining);
    let meter_width =
        crate::panes::viewport::meters_width_for_timeline_height(timeline_height, scale);
    EditorLayoutMetrics {
        timeline_height,
        meter_width,
    }
}

pub(crate) fn project_is_empty(project: &Project) -> bool {
    project
        .timeline
        .tracks
        .iter()
        .all(|track| track.clips.is_empty())
}

pub(crate) fn build_preview_renderer(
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
        since_start_ms = (reason == "boot").then(boot::gpu_runtime::since_start_ms),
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

    pub(crate) fn fit_control_target(&self) -> Option<(ClipId, FitMode)> {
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

    pub(crate) fn with_track_heights(&self, viewport: &TimelineViewport) -> TimelineViewport {
        crate::panes::timeline::geometry::apply_track_heights(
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
            .unwrap_or(crate::panes::timeline::DEFAULT_TRACK_HEIGHT)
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

    pub(crate) fn toast_hidden(&self) -> bool {
        self.show_welcome
            || self.palette.open
            || self.project_settings.is_some()
            || self.unsaved_prompt.is_some()
            || self.recovery_prompt.is_some()
            || self.export_modal.is_some()
            || self.settings_modal.is_some()
    }

    pub(crate) fn normalize_timeline_view(&mut self) {
        let next = self
            .timeline_view
            .normalize(timeline_bound_us(self.snapshot.project()));
        if next != self.timeline_view {
            self.timeline_view = next;
            self.clear_timeline_caches();
        }
    }

    pub(crate) fn clear_timeline_caches(&self) {
        self.timeline_cache.clear();
        self.timeline_label_cache.clear();
        self.ruler_cache.clear();
    }

    pub(crate) fn reset_scrub(&mut self) {
        self.preview_controller.reset_scrub();
    }

    pub(crate) fn ordered_clip_ids(project: &Project) -> Vec<ClipId> {
        project
            .timeline
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter().map(|clip| clip.id.clone()))
            .collect()
    }

    pub(crate) fn select_single(&mut self, id: Option<ClipId>) {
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

    pub(crate) fn toggle_clip_selection(&mut self, id: ClipId) {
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

    pub(crate) fn select_clip_range(&mut self, id: ClipId) {
        let project = self.snapshot.project();
        let ordered: Vec<ClipId> = crate::panes::timeline::display_order(project)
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

    pub(crate) fn select_box(&mut self, ids: Vec<ClipId>, additive: bool) {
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

    pub(crate) fn primary_selected_clip(&self) -> Option<ClipId> {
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
        self.attributes_clipboard = Some(ClipAttributes::from_clip(clip, track.kind));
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
                commands.extend(crate::commands::paste_attribute_commands(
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
    pub(crate) fn apply_gesture_transaction(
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

    pub(crate) fn commit_clip_move(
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

    pub(crate) fn sync_after_engine_change(&mut self, snapshot: &Arc<ProjectSnapshot>) {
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
        if matches!(self.notice.as_ref().and_then(|t|t.action.as_ref()),Some(toast_queue::ToastAction::Undo { revision }) if *revision!=snapshot.revision())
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

    pub(crate) fn sync_timeline_media(&self) {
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

    pub(crate) fn cursor_over_media_pool(&self) -> bool {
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

    pub(crate) fn submit_preview_request(&self) {
        if let Ok(guard) = self.player_viewport.lock() {
            let (width, height) = *guard;
            if width > 0 && height > 0 {
                self.preview_controller.set_viewport_size(width, height);
            }
        }
        self.preview_controller.submit_current();
    }

    pub(crate) fn preview_needs_redraw(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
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
    pub(crate) fn preview_request(&self) -> kerframe_render::PreviewRequest {
        self.preview_controller.current_request()
    }

    pub(crate) fn install_preview_result(&mut self) {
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

    pub(crate) fn install_playback_result(&mut self) {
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

    pub(crate) fn rename_active(&self) -> bool {
        self.rename_focus.is_some() || self.rename.is_some()
    }

    pub(crate) fn edit_input_blocked(&self) -> bool {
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

    pub(crate) fn clear_rename_state(&mut self) {
        self.rename = None;
        self.rename_focus = None;
    }
}

#[cfg(test)]
pub(crate) mod tests;

impl App {
    pub(crate) fn schedule_settings_save(&self) {
        kerframe_session::persist::schedule_latest(self.settings_writer.as_ref(), &self.settings);
    }

    pub(crate) fn schedule_layout_save(&self) {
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

    pub(crate) fn attach_autosave_current(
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

    pub(crate) fn record_autosave_op(&mut self, op: JournalOp, snapshot: &Arc<ProjectSnapshot>) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        handle.record_change(Arc::clone(snapshot), snapshot.revision(), op);
    }

    pub(crate) fn notify_autosave_saved(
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

    pub(crate) fn update_autosave_config(&mut self) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        handle.update_config(
            self.settings.general.autosave_interval_s,
            self.settings.general.autosave_depth,
        );
    }

    pub(crate) fn flush_autosave_and_close(&mut self) {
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
