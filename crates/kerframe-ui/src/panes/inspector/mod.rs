//! Property inspector: tabs, drag-to-scrub controls and audio/color/effect editing.

mod fields;
mod update;
mod view;

pub(crate) use fields::*;
pub(crate) use update::*;
pub(crate) use view::*;

mod color_picker;
mod model;
pub(crate) mod scrub;
mod tabs;

pub(crate) use color_picker::{
    ColorPickerEvent, ColorPickerState, color_picker_overlay, handle_color_picker_message,
    pre_update,
};
pub use model::{
    AudioEffectKind, AudioEffectTarget, HexColorTarget, InspectorEffectKind, InspectorField,
};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use iced::Task;
use iced::widget::{container, scrollable, text};
use iced::{Alignment, Element, Fill, Length};
use kerframe_core::{
    Animated, ApplyOutcome, AssetId, AudioChannelMode, AudioEffect, AudioTimeStretch, BlendMode,
    Clip, ClipContent, ClipId, ColorMatrix, ColorMetadata, ColorPrimaries, ColorRange, CoreError,
    Ducking, EditCommand, EditSource, Effect, EffectId, EffectKind, EffectParam, Project,
    ProjectEngine, ProjectSnapshot, PropertyChange, Rgba, TextClipData, TimeRemap, Track, TrackId,
    Transaction, TransferFunction,
};

use crate::InspectorTab;
use crate::UiLayout;
use crate::protocol::Message;
use crate::protocol::PanelKind;
use kerframe_design::{fonts, style};
use kerframe_session::playback::preview_control::PreviewController;
const MAX_UI_AUDIO_EFFECTS: usize = 16;

/// App capabilities used by inspector views and handlers. Keeping the trait free
/// of `App` in its signatures keeps the inspector independent of the app shell.
pub(crate) trait InspectorHost {
    fn insp_tokens(&self) -> &kerframe_design::theme::ThemeTokens;
    fn insp_snapshot(&self) -> &Arc<ProjectSnapshot>;
    fn insp_inspector(&self) -> &State;
    fn insp_inspector_mut(&mut self) -> &mut State;
    fn insp_color_picker(&self) -> &ColorPickerState;
    fn insp_color_picker_mut(&mut self) -> &mut ColorPickerState;
    fn insp_close_palette(&mut self);
    fn insp_prepare_color_picker_open(&mut self);
    fn insp_effective_layout(&self, size: iced::Size) -> UiLayout;
    fn insp_pointer_position(&self) -> Option<iced::Point>;
    fn insp_preview_controller(&self) -> &Arc<PreviewController>;
    fn insp_engine(&self) -> &ProjectEngine;
    fn insp_layout(&self) -> &UiLayout;
    fn insp_viewport_display(&self) -> &crate::ViewportDisplayOptions;
    fn insp_asset_selection(&self) -> Option<&AssetId>;
    fn insp_project_dir(&self) -> Option<&std::path::PathBuf>;
    fn insp_project_path(&self) -> Option<&std::path::PathBuf>;
    fn insp_proxy_assets(&self) -> &BTreeSet<AssetId>;
    fn insp_asset_cache_status(
        &self,
        asset_id: &AssetId,
    ) -> crate::panes::timeline::media::AssetCacheStatus;
    fn insp_transport(&self) -> &Arc<kerframe_session::playback::transport::Transport>;
    fn insp_selected_clip_count(&self) -> usize;
    fn insp_primary_selected_clip(&self) -> Option<ClipId>;
    fn insp_apply_transaction(&mut self, tx: Transaction) -> Result<ApplyOutcome, CoreError>;
    fn insp_apply_gesture_transaction(
        &mut self,
        tx: Transaction,
    ) -> Result<ApplyOutcome, CoreError>;
    fn insp_end_undo_coalescing_series(&mut self);
    fn insp_record_action_error(&mut self, message: String);
    fn insp_tab<'a>(&'a self, label: &'a str, active: bool, msg: Message) -> Element<'a, Message>;
    fn insp_panel_header<'a>(
        &'a self,
        kind: PanelKind,
        tabs: Element<'a, Message>,
    ) -> Element<'a, Message>;
    fn insp_compact_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message>;
    fn insp_owned_compact_button<'a>(
        &'a self,
        label: String,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message>;
    fn insp_control_button<'a>(
        &'a self,
        label: &'a str,
        variant: kerframe_design::widgets::controls::ButtonVariant,
        size: kerframe_design::widgets::controls::ButtonSize,
        enabled: bool,
        msg: Message,
    ) -> Element<'a, Message>;
    fn insp_segment_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message>;
    fn insp_segment_button_enabled<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        enabled: bool,
        msg: Message,
        tip: impl Into<String>,
    ) -> Element<'a, Message>;
    fn insp_bypass_fx_button<'a>(&'a self, active: bool, enabled: bool) -> Element<'a, Message>;
}

/// Session-only inspector UI state. Never enters `Project`, `Undo/Redo` or `revision`.
#[derive(Default)]
pub(crate) struct State {
    text: BTreeMap<String, String>,
    editing: Option<String>,
    collapsed: BTreeSet<String>,
}

impl State {
    pub(crate) fn draft(&self, key: &str) -> Option<&str> {
        self.text.get(key).map(String::as_str)
    }

    fn set_draft(&mut self, key: String, value: String) {
        self.text.insert(key, value);
    }

    fn clear_draft(&mut self, key: &str) {
        self.text.remove(key);
    }

    fn begin_edit(&mut self, key: String, value: String) {
        self.text.entry(key.clone()).or_insert(value);
        self.editing = Some(key);
    }

    fn finish_edit(&mut self, key: &str) {
        self.text.remove(key);
        if self.editing.as_deref() == Some(key) {
            self.editing = None;
        }
    }

    fn cancel_edit(&mut self, key: &str) {
        self.text.remove(key);
        if self.editing.as_deref() == Some(key) {
            self.editing = None;
        }
    }

    pub(crate) fn text_input_active(&self) -> bool {
        self.editing.is_some()
    }
    pub(crate) fn cancel_active_input(&mut self) -> bool {
        if let Some(key) = self.editing.take() {
            self.text.remove(&key);
            true
        } else {
            false
        }
    }

    fn clear_editing(&mut self) {
        self.editing = None;
    }

    pub(crate) fn is_editing(&self, key: &str) -> bool {
        self.editing.as_deref() == Some(key)
    }

    fn collapsed(&self, id: &str) -> bool {
        self.collapsed.contains(id)
    }

    fn toggle(&mut self, id: String) {
        if !self.collapsed.remove(&id) {
            self.collapsed.insert(id);
        }
    }
}

#[must_use]
pub(crate) fn field_input_id(field: &InspectorField) -> iced::widget::Id {
    iced::widget::Id::from(format!("inspector-field:{}", field.key()))
}

#[must_use]
fn text_content_key(clip_id: &ClipId) -> String {
    format!("inspector-text:{clip_id}")
}
