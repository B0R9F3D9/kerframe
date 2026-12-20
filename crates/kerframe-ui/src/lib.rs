//! Iced GUI for Kerframe: theme tokens, custom timeline/player primitives, property
//! inspector, export monitor, command palette and HUD (Phase 3).

pub mod app;
pub mod fonts;
mod format;
pub mod gpu_primitives;
pub mod gpu_runtime;
pub mod macos;
pub mod persist;
pub mod player;
pub mod preview_control;
pub mod settings;
pub mod style;
pub mod theme;
pub mod timeline;
pub mod timeline_media;
pub mod transport;
pub mod ui_layout;

pub use preview_control::{ActiveInteractiveEdit, ActivePreviewOverride, InteractiveEditKind};
pub use ui_layout::{
    DEFAULT_INSPECTOR_WIDTH_PX, DEFAULT_LEFT_WIDTH_PX, DEFAULT_TIMELINE_HEIGHT_PX, InspectorTab,
    LeftTab, MIN_INSPECTOR_WIDTH_PX, MIN_LEFT_WIDTH_PX, MIN_PLAYER_HEIGHT_PX,
    MIN_TIMELINE_HEIGHT_PX, UI_LAYOUT_SCHEMA_VERSION, UiLayout, UiLayoutError, clamp_layout_values,
    ui_layout_path,
};
