//! Shared editor protocol messages and DTOs.

pub mod browser;
pub mod command_palette;
pub mod export;
pub mod export_presets;
pub mod inspector;
pub mod jobs;
pub mod settings;
pub mod timeline;
pub mod types;
pub mod ui_layout;

pub use browser::{BrowserEvent, DirSnapshot, DragPayload, EntryKind, ViewMode};
pub use command_palette::CommandPaletteEvent;
pub use export::{ExportModalMessage, ExportTab};
pub use inspector::{
    AudioEffectKind, AudioEffectTarget, ColorPickerEvent, HexColorTarget, InspectorEffectKind,
    InspectorField,
};
pub use settings::{LimitField, SettingsField, SettingsMessage, SettingsTab};
pub use timeline::TimelineMessage;
pub use types::TimelineTool;
pub use types::{
    AspectPreset, DestructiveIntent, GizmoEdit, GizmoEditValue, MediaMenuTarget, MenuItemId,
    PanelKind, ProjectSettingsDraft, ProjectSettingsField, RecoveryPromptState, RelinkTarget,
    SafeTriangle, SafeZoneMode, SaveState, SplitterKind, SubmenuId, TopMenu, UnsavedDecision,
    ViewportDisplayOptions,
};

use crate::boot::gpu_runtime::DeviceLostInfo;
use crate::commands::Action;
use crate::protocol::ui_layout::{InspectorTab, LeftTab};
use kerframe_core::export::ExportStatus;
use kerframe_core::{
    AssetId, ClipId, EditCommand, EffectId, FitMode, MarkerColor, MarkerId, MediaBinId, Project,
    PropertyChange, TimeUs, TrackId, TrackKind,
};
use kerframe_session::PreviewScale;
use kerframe_session::RecoveryCandidate;
use kerframe_session::autosave::AutosaveEvent;
use kerframe_session::control::Delivery;
use kerframe_session::playback::transport::TransportPlaybackEvent;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Mcp(Delivery),
    DismissAgentHighlight(u64),
    OpenMcp,
    ToggleTelemetry,
    ToggleJobs,
    CloseHud,
    TelemetryTick,
    PurgeMemory,
    MemoryPurged(u64),
    CancelJob(u64),
    ClearFinished,
    Palette(CommandPaletteEvent),
    ExportModal(ExportModalMessage),
    ExportStatus(ExportStatus),
    Browser(BrowserEvent),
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
    WindowMoved,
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
        result: Result<Box<kerframe_session::RecoveredProject>, String>,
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
    SetMatchFirstClipPolicy(kerframe_core::settings::MatchFirstClipPolicy),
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
    InspectorNormalizePeak(ClipId),
    InspectorPeakReady {
        identity: u64,
        revision: u64,
        result: Result<Option<PropertyChange>, String>,
    },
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
