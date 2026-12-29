//! Export modal: progressive-disclosure form, capability gating, custom templates
//! and render monitor. Talks to `ExportService` only through `ExportBridge`.

mod controls;
mod estimate;
mod fields;
mod monitor;
mod parse;
mod state;
#[cfg(test)]
mod tests;
mod types;
mod update;
mod validation;
mod view;

use std::path::Path;

use iced::Element;
use kerframe_core::Project;
use kerframe_core::export::EncoderInfo;
use kerframe_core::settings::ExportDefaults;

pub use crate::protocol::export_presets::ExportTemplate;
use kerframe_design::theme::ThemeTokens;
pub use kerframe_session::export::{ExportBridge, ExportProjectSnapshot};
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
