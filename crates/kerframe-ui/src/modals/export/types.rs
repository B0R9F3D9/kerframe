//! Export modal state, field identifiers and actions.

use crate::protocol::export::ExportTab;
use crate::protocol::export_presets::ExportTemplate;
use kerframe_core::export::{ExportConfig, ExportPreset, ExportStatus, RateControlKind};
use std::path::PathBuf;

/// Built-in export presets.
pub const BUILTIN_PRESETS: [(ExportPreset, &str); 5] = [
    (ExportPreset::YouTube1080p60, "YouTube 1080p60"),
    (ExportPreset::YouTube4k60, "YouTube 4K60"),
    (ExportPreset::Discord10Mb, "Discord 10 MB"),
    (ExportPreset::Master10Bit, "Master 10-bit"),
    (ExportPreset::Av1Cpu10Bit, "AV1 CPU 10-bit"),
];

/// Capability-gated field used by UI tooltips and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportField {
    BitDepth10,
    RateControl(RateControlKind),
    ExportAlpha,
    BFrames,
    Lookahead,
    AqStrength,
}

/// Side effect requested by a modal interaction; `App` executes disk/UI tasks.
#[derive(Clone, Debug, PartialEq)]
pub enum ExportModalAction {
    None,
    Close,
    StartExport(ExportConfig),
    CancelExport,
    CopyConfigJson(String),
    BrowseOutputPath { directory: PathBuf },
    LoadTemplates,
    SaveTemplate { name: String, config: ExportConfig },
    DeleteTemplate { path: PathBuf },
}

/// Form state for the export modal; never persisted in `Project`.
#[derive(Clone, Debug)]
pub struct ExportModalState {
    pub config: ExportConfig,
    pub active_tab: ExportTab,
    pub active_preset: Option<ExportPreset>,
    pub selected_template: Option<String>,
    pub templates: Vec<ExportTemplate>,
    pub template_notice: Option<String>,
    pub dropdown_open: bool,
    pub menu_epoch: u32,
    pub advanced_open: bool,
    pub match_project: bool,
    pub width_text: String,
    pub height_text: String,
    pub fps_text: String,
    pub bitrate_text: String,
    pub max_bitrate_text: String,
    pub crf_text: String,
    pub qp_text: String,
    pub audio_bitrate_text: String,
    pub lufs_text: String,
    pub keyframe_text: String,
    pub b_frames_text: String,
    pub lookahead_text: String,
    pub aq_text: String,
    pub custom_preset_name: String,
    pub encoder_options_rows: Vec<(String, String)>,
    pub validation_error: Option<String>,
    pub active_status: Option<ExportStatus>,
    pub start_pending: bool,
}
