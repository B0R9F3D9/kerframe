//! Iced GUI for Kerframe: timeline/player primitives, property inspector, export monitor,
//! command palette and HUD.

pub mod app;
pub use app::boot;
pub use app::boot::commands;
pub use app::boot::commands::modals;
pub use app::boot::commands::modals::panes;
mod format;
pub mod gpu_primitives;
#[path = "panes/telemetry/jobs.rs"]
pub mod jobs;
#[cfg(test)]
mod test_support;

pub use app::layout::ui_layout::{
    DEFAULT_INSPECTOR_WIDTH_PX, DEFAULT_LEFT_WIDTH_PX, DEFAULT_TIMELINE_HEIGHT_PX, InspectorTab,
    LeftTab, MIN_INSPECTOR_WIDTH_PX, MIN_LEFT_WIDTH_PX, MIN_PLAYER_HEIGHT_PX,
    MIN_TIMELINE_HEIGHT_PX, UI_LAYOUT_SCHEMA_VERSION, UiLayout, UiLayoutError, clamp_layout_values,
    ui_layout_path,
};
pub use panes::viewport::overlay::{SafeZoneMode, ViewportDisplayOptions};
