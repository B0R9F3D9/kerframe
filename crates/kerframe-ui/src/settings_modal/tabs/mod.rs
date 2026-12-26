//! Subject-split Settings tab views.

mod appearance;
mod audio;
mod export_mcp_diag;
mod general;
mod hardware;
pub(crate) mod keymaps;
mod storage;

use iced::Element;

use crate::theme::ThemeTokens;

use super::{SettingsMessage, SettingsModalState, SettingsTab};

pub(super) fn tab_content<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    match state.tab {
        SettingsTab::General => general::view(state, tokens),
        SettingsTab::Appearance => appearance::view(state, tokens),
        SettingsTab::Keymaps => keymaps::view(state, tokens),
        SettingsTab::GpuRender => hardware::gpu_render_view(state, tokens),
        SettingsTab::Hardware => hardware::hardware_view(state, tokens),
        SettingsTab::CacheStorage => storage::cache_view(state, tokens),
        SettingsTab::Proxies => storage::proxies_view(state, tokens),
        SettingsTab::Audio => audio::view(state, tokens),
        SettingsTab::Export => export_mcp_diag::export_view(state, tokens),
        SettingsTab::Mcp => export_mcp_diag::mcp_view(state, tokens),
        SettingsTab::Diagnostics => export_mcp_diag::diagnostics_view(state, tokens),
    }
}
