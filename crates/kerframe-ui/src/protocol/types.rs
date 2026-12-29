//! Shared UI message payloads and lightweight editor DTOs.

use iced::Point;
use kerframe_core::{AssetId, ClipId, Crop, MediaBinId, TimeUs, Vec2};
use kerframe_session::RecoveryCandidate;
use std::path::PathBuf;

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
pub struct ProjectSettingsDraft {
    pub width: String,
    pub height: String,
    pub custom: bool,
    pub fps_num: String,
    pub fps_den: String,
    pub sample_rate: String,
}

/// Pending `Recover / Discard` modal state populated before loading a project.
#[derive(Clone, Debug)]
pub struct RecoveryPromptState {
    pub candidates: Vec<RecoveryCandidate>,
    pub requested_path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopMenu {
    File,
    Edit,
    View,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmenuId {
    OpenRecent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuItemId {
    NewProject,
    OpenProject,
    OpenRecent,
    Save,
    SaveAs,
    ProjectSettings,
    Export,
    ExportStill,
    OpenLogs,
    ExportDiagnostics,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SafeTriangle {
    pub points: [Point; 3],
    pub anchor: Point,
}

/// Active timeline pointer tool.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TimelineTool {
    Razor,
    #[default]
    Move,
}

/// Safe-zone guide mode stored in session UI state (never mutates the project).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SafeZoneMode {
    #[default]
    Off,
    Broadcast16x9,
    VerticalShorts9x16,
}

/// Session-only viewport display flags. These never enter `Project`, `Undo/Redo`,
/// `PreviewOverride` or export/render_frame pipelines and never create `BusyInteractiveEdit`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewportDisplayOptions {
    pub bypass_all_fx: bool,
    pub safe_zones: SafeZoneMode,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GizmoEditValue {
    Position(Vec2),
    Scale(f32),
    Rotation(f32),
    Crop(Crop),
}

#[derive(Clone, Debug, PartialEq)]
pub struct GizmoEdit {
    pub snapshot_id: u64,
    pub revision: u64,
    pub clip_id: ClipId,
    pub local_time_us: TimeUs,
    pub value: GizmoEditValue,
}
