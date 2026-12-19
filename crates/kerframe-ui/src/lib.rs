//! Iced GUI for Kerframe: theme tokens, custom timeline/player primitives, property
//! inspector, export monitor, command palette and HUD (Phase 3).

pub mod app;
pub mod fonts;
pub mod gpu_primitives;
pub mod gpu_runtime;
pub mod macos;
pub mod player;
pub mod preview_control;
pub mod settings;
pub mod style;
pub mod theme;
pub mod timeline;
pub mod timeline_media;
pub mod transport;

pub use preview_control::{ActiveInteractiveEdit, ActivePreviewOverride, InteractiveEditKind};
