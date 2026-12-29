//! Reusable generic widgets shared across Kerframe panels.

pub mod color_picker;
pub mod controls;
pub mod elided;
pub(crate) mod gpu_instances;
pub mod menu;
pub mod scrub_number;
pub mod sparkline;
pub mod toast;
pub mod wheel;

pub use scrub_number::{ScrubNumber, ScrubNumberEvent};
