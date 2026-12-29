//! Iced GUI for Kerframe: timeline/player primitives, property inspector, export monitor,
//! command palette and HUD.

pub mod app;
pub mod boot;
mod browser_directory;
pub mod browser_types;
pub mod commands;
pub mod export_presets;
mod format;
pub mod gpu_primitives;
pub mod jobs;
pub mod modals;
pub mod panes;
pub mod protocol;
#[cfg(test)]
mod test_support;
pub mod ui_layout;

pub use panes::viewport::overlay::{SafeZoneMode, ViewportDisplayOptions};
pub use ui_layout::{
    DEFAULT_INSPECTOR_WIDTH_PX, DEFAULT_LEFT_WIDTH_PX, DEFAULT_TIMELINE_HEIGHT_PX, InspectorTab,
    LeftTab, MIN_INSPECTOR_WIDTH_PX, MIN_LEFT_WIDTH_PX, MIN_PLAYER_HEIGHT_PX,
    MIN_TIMELINE_HEIGHT_PX, UI_LAYOUT_SCHEMA_VERSION, UiLayout, UiLayoutError, clamp_layout_values,
    ui_layout_path,
};
