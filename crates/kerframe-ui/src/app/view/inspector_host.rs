use crate::app::App;
use crate::panes::inspector::{ColorPickerState, InspectorHost, State};
use crate::protocol::Message;
use crate::protocol::PanelKind;
use crate::protocol::ui_layout::UiLayout;
use iced::Element;
use kerframe_core::{
    ApplyOutcome, AssetId, ClipId, CoreError, ProjectEngine, ProjectSnapshot, Transaction,
};
use kerframe_session::playback::preview_control::PreviewController;
use std::collections::BTreeSet;
use std::sync::Arc;

impl InspectorHost for App {
    fn insp_tokens(&self) -> &kerframe_design::theme::ThemeTokens {
        &self.tokens
    }

    fn insp_snapshot(&self) -> &Arc<ProjectSnapshot> {
        &self.snapshot
    }

    fn insp_inspector(&self) -> &State {
        &self.inspector
    }

    fn insp_inspector_mut(&mut self) -> &mut State {
        &mut self.inspector
    }

    fn insp_color_picker(&self) -> &ColorPickerState {
        &self.color_picker
    }

    fn insp_color_picker_mut(&mut self) -> &mut ColorPickerState {
        &mut self.color_picker
    }

    fn insp_close_palette(&mut self) {
        self.palette.close();
    }

    fn insp_prepare_color_picker_open(&mut self) {
        self.palette.close();
        self.menu = None;
        self.gap_menu = None;
        self.marker_menu = None;
        self.panel_menu = None;
        self.media_menu = None;
        self.browser.set_options_closed();
        self.close_top_menu();
    }

    fn insp_effective_layout(&self, size: iced::Size) -> UiLayout {
        self.effective_layout(size)
    }

    fn insp_pointer_position(&self) -> Option<iced::Point> {
        let point = self.cursor_tracker.lock().ok().map(|point| *point)?;
        (point != iced::Point::ORIGIN).then_some(point)
    }

    fn insp_preview_controller(&self) -> &Arc<PreviewController> {
        &self.preview_controller
    }

    fn insp_engine(&self) -> &ProjectEngine {
        &self.engine
    }

    fn insp_layout(&self) -> &UiLayout {
        &self.layout
    }

    fn insp_viewport_display(&self) -> &crate::ViewportDisplayOptions {
        &self.viewport_display
    }

    fn insp_asset_selection(&self) -> Option<&AssetId> {
        self.asset_selection.as_ref()
    }

    fn insp_project_dir(&self) -> Option<&std::path::PathBuf> {
        self.project_dir.as_ref()
    }

    fn insp_project_path(&self) -> Option<&std::path::PathBuf> {
        self.project_path.as_ref()
    }

    fn insp_proxy_assets(&self) -> &BTreeSet<AssetId> {
        &self.proxy_assets
    }

    fn insp_asset_cache_status(
        &self,
        asset_id: &AssetId,
    ) -> crate::panes::timeline::media::AssetCacheStatus {
        self.timeline_media.asset_cache_status(asset_id)
    }

    fn insp_transport(&self) -> &Arc<kerframe_session::playback::transport::Transport> {
        &self.transport
    }

    fn insp_selected_clip_count(&self) -> usize {
        self.selected_clips.len()
    }

    fn insp_primary_selected_clip(&self) -> Option<ClipId> {
        App::primary_selected_clip(self)
    }

    fn insp_apply_transaction(&mut self, tx: Transaction) -> Result<ApplyOutcome, CoreError> {
        App::apply_transaction(self, tx)
    }

    fn insp_apply_gesture_transaction(
        &mut self,
        tx: Transaction,
    ) -> Result<ApplyOutcome, CoreError> {
        App::apply_gesture_transaction(self, tx)
    }

    fn insp_end_undo_coalescing_series(&mut self) {
        self.engine.end_undo_coalescing_series();
    }

    fn insp_record_action_error(&mut self, message: String) {
        App::record_action_error(self, message);
    }

    fn insp_tab<'a>(&'a self, label: &'a str, active: bool, msg: Message) -> Element<'a, Message> {
        App::tab(self, label, active, msg)
    }

    fn insp_panel_header<'a>(
        &'a self,
        kind: PanelKind,
        tabs: Element<'a, Message>,
    ) -> Element<'a, Message> {
        App::panel_header(self, kind, tabs)
    }

    fn insp_compact_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        App::compact_button(self, label, active, msg)
    }

    fn insp_owned_compact_button<'a>(
        &'a self,
        label: String,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        App::owned_compact_button(self, label, active, msg)
    }

    fn insp_control_button<'a>(
        &'a self,
        label: &'a str,
        variant: kerframe_design::widgets::controls::ButtonVariant,
        size: kerframe_design::widgets::controls::ButtonSize,
        enabled: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        App::control_button(self, label, variant, size, enabled, msg)
    }

    fn insp_segment_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        App::segment_button(self, label, active, msg)
    }

    fn insp_segment_button_enabled<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        enabled: bool,
        msg: Message,
        tip: impl Into<String>,
    ) -> Element<'a, Message> {
        App::segment_button_enabled(self, label, active, enabled, msg, tip)
    }

    fn insp_bypass_fx_button<'a>(&'a self, active: bool, enabled: bool) -> Element<'a, Message> {
        App::bypass_fx_button(self, active, enabled)
    }
}
