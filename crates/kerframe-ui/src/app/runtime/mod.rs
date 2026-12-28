//! Runtime cycle: bootstrap, update coordinator, subscriptions and view composition.

mod boot;
#[path = "../../command_palette/mod.rs"]
pub mod command_palette;
#[path = "../../inspector/mod.rs"]
pub(crate) mod inspector;
mod shortcuts;
mod still_frame;
pub(crate) mod subscriptions;
mod toast;
pub(crate) mod update;
mod view;
