//! Export modal: progressive-disclosure form, capability gating, custom templates
//! and render monitor. Talks to `ExportService` only through `ExportBridge`.
#[path = "../settings/mod.rs"]
pub mod settings;

mod controls;
mod fields;
mod monitor;
pub mod presets;
pub(crate) mod runtime;
mod state;
#[cfg(test)]
mod tests;
mod view;

use std::path::Path;

use iced::Element;
use kerframe_core::{EncoderInfo, ExportDefaults, Project};

use kerframe_design::theme::ThemeTokens;
pub use kerframe_session::export::{ExportBridge, ExportProjectSnapshot};
pub use presets::ExportTemplate;
pub use state::{
    BUILTIN_PRESETS, ExportField, ExportModalAction, ExportModalMessage, ExportModalState,
    ExportTab,
};

/// Creates modal state prefilled from project, settings defaults and work area.
#[must_use]
pub fn open(
    project: &Project,
    project_dir: Option<&Path>,
    defaults: &ExportDefaults,
    encoders: &[EncoderInfo],
) -> ExportModalState {
    ExportModalState::open(project, project_dir, defaults, encoders)
}

/// Applies a modal message and returns the requested side effect.
pub fn update(
    state: &mut ExportModalState,
    message: ExportModalMessage,
    project: &Project,
    encoders: &[EncoderInfo],
) -> ExportModalAction {
    state.update(message, project, encoders)
}

/// Builds the modal view element.
pub fn view<'a>(
    state: &'a ExportModalState,
    tokens: &'a ThemeTokens,
    project: &'a Project,
    encoders: &'a [EncoderInfo],
) -> Element<'a, ExportModalMessage> {
    view::view(state, tokens, project, encoders)
}
