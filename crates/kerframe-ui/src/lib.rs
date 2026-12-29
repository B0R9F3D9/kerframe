//! Iced GUI for Kerframe: theme tokens, custom timeline/player primitives, property
//! inspector, export monitor, command palette and HUD (Phase 3).

pub mod app;
#[path = "support/autosave/mod.rs"]
pub mod autosave;
pub use app::export_modal;
#[path = "support/fonts.rs"]
pub mod fonts;
#[path = "support/format.rs"]
mod format;
pub mod gpu_primitives;
#[path = "support/gpu_runtime.rs"]
pub mod gpu_runtime;
#[path = "telemetry_ui/jobs.rs"]
pub mod jobs;
#[path = "support/macos.rs"]
pub mod macos;
#[path = "support/mcp_bridge.rs"]
pub mod mcp_bridge;
#[path = "support/persist.rs"]
pub mod persist;
pub mod player;
pub mod preview_control;
#[path = "support/settings.rs"]
pub mod settings;
pub mod settings_modal;
pub mod style;
#[cfg(test)]
#[path = "support/test_support.rs"]
mod test_support;
pub mod theme;
pub mod timeline;
pub(crate) mod timeline_geometry;
pub mod timeline_media;
pub mod transport;
#[path = "support/ui_layout.rs"]
pub mod ui_layout;
mod widgets;

pub use player::overlay::{SafeZoneMode, ViewportDisplayOptions};
pub use preview_control::{ActiveInteractiveEdit, ActivePreviewOverride, InteractiveEditKind};
pub use ui_layout::{
    DEFAULT_INSPECTOR_WIDTH_PX, DEFAULT_LEFT_WIDTH_PX, DEFAULT_TIMELINE_HEIGHT_PX, InspectorTab,
    LeftTab, MIN_INSPECTOR_WIDTH_PX, MIN_LEFT_WIDTH_PX, MIN_PLAYER_HEIGHT_PX,
    MIN_TIMELINE_HEIGHT_PX, UI_LAYOUT_SCHEMA_VERSION, UiLayout, UiLayoutError, clamp_layout_values,
    ui_layout_path,
};
