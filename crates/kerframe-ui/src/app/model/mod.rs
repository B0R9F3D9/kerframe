//! Shared application domain models, editing actions and import/view contracts.

pub(crate) mod actions;
pub(crate) mod autosave_hooks;
pub(crate) mod import_contract;
mod mcp_control;
pub(crate) mod media_model;
pub(crate) mod session_save;
pub(crate) mod view_mode;

pub use actions::Action;
pub(in crate::app) mod toast;
