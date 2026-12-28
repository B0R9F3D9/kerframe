//! Property inspector: tabs, drag-to-scrub controls and audio/color/effect editing.

mod model;
mod scrub;
mod tabs;
#[cfg(test)]
mod tests;

pub use model::{
    AudioEffectKind, AudioEffectTarget, HexColorTarget, InspectorEffectKind, InspectorField,
};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use iced::Task;
use iced::widget::{column, container, scrollable, text};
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
use crate::app::{App, Message};
use crate::preview_control::PreviewController;
use crate::{app::PanelKind, fonts, style};
const MAX_UI_AUDIO_EFFECTS: usize = 16;

/// App capabilities used by inspector views and handlers. Keeping the trait free
/// of `App` in its signatures keeps the inspector independent of the app shell.
pub(crate) trait InspectorHost {
    fn insp_tokens(&self) -> &crate::theme::ThemeTokens;
    fn insp_snapshot(&self) -> &Arc<ProjectSnapshot>;
    fn insp_inspector(&self) -> &State;
    fn insp_inspector_mut(&mut self) -> &mut State;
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
    ) -> crate::timeline_media::AssetCacheStatus;
    fn insp_transport(&self) -> &Arc<crate::transport::Transport>;
    fn insp_selected_clip_count(&self) -> usize;
    fn insp_primary_selected_clip(&self) -> Option<ClipId>;
    fn insp_apply_transaction(&mut self, tx: Transaction) -> Result<ApplyOutcome, CoreError>;
    fn insp_apply_gesture_transaction(
        &mut self,
        tx: Transaction,
    ) -> Result<ApplyOutcome, CoreError>;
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
        active: bool,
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

impl InspectorHost for App {
    fn insp_tokens(&self) -> &crate::theme::ThemeTokens {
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
    ) -> crate::timeline_media::AssetCacheStatus {
        self.timeline_media.asset_cache_status(asset_id)
    }

    fn insp_transport(&self) -> &Arc<crate::transport::Transport> {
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
        active: bool,
        enabled: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        App::control_button(self, label, active, enabled, msg)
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

/// Session-only inspector UI state. Never enters `Project`, `Undo/Redo` or `revision`.
#[derive(Default)]
pub(crate) struct State {
    text: BTreeMap<String, String>,
    editing: Option<String>,
    collapsed: BTreeSet<String>,
}

impl State {
    fn draft(&self, key: &str) -> Option<&str> {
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

    pub(in crate::app) fn text_input_active(&self) -> bool {
        self.editing.is_some()
    }
    pub(in crate::app) fn cancel_active_input(&mut self) -> bool {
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

    fn is_editing(&self, key: &str) -> bool {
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
fn field_input_id(field: &InspectorField) -> iced::widget::Id {
    iced::widget::Id::from(format!("inspector-field:{}", field.key()))
}

#[must_use]
fn hex_input_id(target: &HexColorTarget) -> iced::widget::Id {
    iced::widget::Id::from(format!("inspector-hex:{}", target.key()))
}

#[must_use]
fn text_content_key(clip_id: &ClipId) -> String {
    format!("inspector-text:{clip_id}")
}

fn handle_inspector_begin_text(
    host: &mut impl InspectorHost,
    field: &InspectorField,
) -> Task<Message> {
    let key = field.key();
    let value = field
        .read(host.insp_snapshot().project())
        .map_or_else(String::new, |value| format_field_value(field, value));
    host.insp_inspector_mut().begin_edit(key, value);
    iced::widget::operation::focus(field_input_id(field))
}
fn handle_inspector_text(host: &mut impl InspectorHost, field: &InspectorField, text: String) {
    host.insp_inspector_mut().set_draft(field.key(), text);
}
fn handle_inspector_submit_text(
    host: &mut impl InspectorHost,
    field: &InspectorField,
) -> Task<Message> {
    let key = field.key();
    let draft = host
        .insp_inspector_mut()
        .draft(&key)
        .map(str::to_owned)
        .or_else(|| {
            field
                .read(host.insp_snapshot().project())
                .map(|value| format_field_value(field, value))
        })
        .unwrap_or_default();
    let Some(value) = parse_field_text(&draft) else {
        host.insp_record_action_error(format!("Invalid number for {}: {draft}", field.label()));
        return Task::none();
    };
    handle_inspector_commit(host, field, value, false);
    Task::none()
}
fn handle_inspector_cancel_text(host: &mut impl InspectorHost, field: &InspectorField) {
    host.insp_inspector_mut().cancel_edit(&field.key());
}
fn handle_inspector_commit(
    host: &mut impl InspectorHost,
    field: &InspectorField,
    value: f32,
    gesture: bool,
) {
    let Some(command) = field.command(host.insp_snapshot().project(), value) else {
        clear_inspector_live_preview(host, field);
        host.insp_preview_controller().cancel_interactions(true);
        host.insp_inspector_mut().finish_edit(&field.key());
        return;
    };
    let transaction = Transaction::new(field.label(), EditSource::Human, vec![command]);
    let result = if gesture {
        host.insp_apply_gesture_transaction(transaction)
    } else {
        host.insp_apply_transaction(transaction)
    };
    clear_inspector_live_preview(host, field);
    if result.is_ok() {
        host.insp_inspector_mut().finish_edit(&field.key());
    } else {
        host.insp_inspector_mut().finish_edit(&field.key());
        host.insp_preview_controller().cancel_interactions(true);
    }
}
fn clear_inspector_live_preview(host: &impl InspectorHost, field: &InspectorField) {
    if let Some(clip_id) = field.clip_id().filter(|_| field.is_live_volume()) {
        host.insp_preview_controller()
            .clear_clip_volume_preview(clip_id);
    }
    if field.is_live_track_gain() {
        host.insp_preview_controller().clear_track_gain_preview();
    }
}
fn handle_inspector_command(
    host: &mut impl InspectorHost,
    label: &'static str,
    commands: Vec<EditCommand>,
) -> Task<Message> {
    if commands.is_empty() {
        return Task::none();
    }
    let _ = host.insp_apply_transaction(Transaction::new(label, EditSource::Human, commands));
    Task::none()
}
fn add_color_grade_effect(host: &mut impl InspectorHost, clip_id: ClipId) -> Task<Message> {
    let Some((_, _, clip)) = host.insp_snapshot().project().find_clip(&clip_id) else {
        return Task::none();
    };
    if clip
        .effects
        .iter()
        .any(|effect| matches!(effect.kind, EffectKind::ColorGrade { .. }))
    {
        return Task::none();
    }
    let effect = Effect {
        id: host.insp_engine().fresh_effect_id("color_grade"),
        kind: inspector_effect_kind(InspectorEffectKind::ColorGrade),
        enabled: true,
        mask: None,
    };
    handle_inspector_command(
        host,
        "Add Color Grade",
        vec![EditCommand::AddEffect {
            clip_id,
            effect,
            index: None,
        }],
    )
}
fn add_inspector_effect(
    host: &mut impl InspectorHost,
    clip_id: ClipId,
    kind: InspectorEffectKind,
) -> Task<Message> {
    let effect = Effect {
        id: host.insp_engine().fresh_effect_id("effect"),
        kind: inspector_effect_kind(kind),
        enabled: true,
        mask: None,
    };
    handle_inspector_command(
        host,
        "Add effect",
        vec![EditCommand::AddEffect {
            clip_id,
            effect,
            index: None,
        }],
    )
}
fn reset_inspector_effect(
    host: &mut impl InspectorHost,
    clip_id: &ClipId,
    effect_id: &EffectId,
) -> Task<Message> {
    let Some((_, _, clip)) = host.insp_snapshot().project().find_clip(clip_id) else {
        return Task::none();
    };
    let Some(effect) = clip.effects.iter().find(|effect| &effect.id == effect_id) else {
        return Task::none();
    };
    let commands = reset_effect_commands(clip, effect);
    handle_inspector_command(host, "Reset effect", commands)
}
fn reset_color_grade(
    host: &mut impl InspectorHost,
    clip_id: &ClipId,
    effect_id: &EffectId,
) -> Task<Message> {
    let Some((_, _, clip)) = host.insp_snapshot().project().find_clip(clip_id) else {
        return Task::none();
    };
    let Some(effect) = clip.effects.iter().find(|effect| &effect.id == effect_id) else {
        return Task::none();
    };
    let commands = reset_effect_commands(clip, effect);
    handle_inspector_command(host, "Reset Color Grade", commands)
}
fn reorder_inspector_effect(
    host: &mut impl InspectorHost,
    clip_id: ClipId,
    effect_id: EffectId,
    direction: i32,
) -> Task<Message> {
    let Some((_, _, clip)) = host.insp_snapshot().project().find_clip(&clip_id) else {
        return Task::none();
    };
    let Some(index) = clip
        .effects
        .iter()
        .position(|effect| effect.id == effect_id)
    else {
        return Task::none();
    };
    let Some(effect) = clip.effects.get(index) else {
        return Task::none();
    };
    let stage = effect_stage(&effect.kind);
    let target = if direction < 0 {
        clip.effects[..index]
            .iter()
            .rposition(|other| effect_stage(&other.kind) == stage)
    } else {
        clip.effects
            .iter()
            .enumerate()
            .skip(index + 1)
            .find(|(_, other)| effect_stage(&other.kind) == stage)
            .map(|(other_index, _)| other_index)
    };
    let Some(new_index) = target else {
        return Task::none();
    };
    handle_inspector_command(
        host,
        "Reorder effect",
        vec![EditCommand::ReorderEffect {
            clip_id,
            effect_id,
            new_index,
        }],
    )
}
fn remove_inspector_effect(
    host: &mut impl InspectorHost,
    clip_id: ClipId,
    effect_id: EffectId,
) -> Task<Message> {
    handle_inspector_command(
        host,
        "Remove effect",
        vec![EditCommand::RemoveEffect { clip_id, effect_id }],
    )
}
fn add_inspector_audio_effect(
    host: &mut impl InspectorHost,
    target: AudioEffectTarget,
    kind: AudioEffectKind,
) -> Task<Message> {
    let effect = audio_effect_default(kind);
    match target {
        AudioEffectTarget::Clip(clip_id) => {
            let Some((_, _, clip)) = host.insp_snapshot().project().find_clip(&clip_id) else {
                return Task::none();
            };
            if clip.audio.effects.len() >= MAX_UI_AUDIO_EFFECTS {
                return Task::none();
            }
            let mut effects = clip.audio.effects.clone();
            effects.push(effect);
            handle_inspector_command(
                host,
                "Add clip audio effect",
                vec![EditCommand::SetProperty {
                    change: PropertyChange::ClipAudioEffects {
                        clip_id,
                        value: effects,
                    },
                }],
            )
        }
        AudioEffectTarget::Track(track_id) => {
            let Some((_, track)) = host.insp_snapshot().project().find_track(&track_id) else {
                return Task::none();
            };
            if track.audio_effects.len() >= MAX_UI_AUDIO_EFFECTS {
                return Task::none();
            }
            let mut effects = track.audio_effects.clone();
            effects.push(effect);
            handle_inspector_command(
                host,
                "Add track audio effect",
                vec![EditCommand::SetProperty {
                    change: PropertyChange::TrackAudioEffects {
                        track_id,
                        value: effects,
                    },
                }],
            )
        }
    }
}
fn remove_inspector_audio_effect(
    host: &mut impl InspectorHost,
    target: AudioEffectTarget,
    index: usize,
) -> Task<Message> {
    match target {
        AudioEffectTarget::Clip(clip_id) => {
            let Some((_, _, clip)) = host.insp_snapshot().project().find_clip(&clip_id) else {
                return Task::none();
            };
            let mut effects = clip.audio.effects.clone();
            if index >= effects.len() {
                return Task::none();
            }
            effects.remove(index);
            handle_inspector_command(
                host,
                "Remove clip audio effect",
                vec![EditCommand::SetProperty {
                    change: PropertyChange::ClipAudioEffects {
                        clip_id,
                        value: effects,
                    },
                }],
            )
        }
        AudioEffectTarget::Track(track_id) => {
            let Some((_, track)) = host.insp_snapshot().project().find_track(&track_id) else {
                return Task::none();
            };
            let mut effects = track.audio_effects.clone();
            if index >= effects.len() {
                return Task::none();
            }
            effects.remove(index);
            handle_inspector_command(
                host,
                "Remove track audio effect",
                vec![EditCommand::SetProperty {
                    change: PropertyChange::TrackAudioEffects {
                        track_id,
                        value: effects,
                    },
                }],
            )
        }
    }
}
fn set_inspector_ducking(
    host: &mut impl InspectorHost,
    track_id: TrackId,
    source_track_id: Option<TrackId>,
) -> Task<Message> {
    let value = match source_track_id {
        Some(source) => {
            let Some(value) = set_ducking(host.insp_snapshot().project(), &track_id, Some(source))
            else {
                return Task::none();
            };
            Some(value)
        }
        None => None,
    };
    handle_inspector_command(
        host,
        "Track ducking",
        vec![EditCommand::SetProperty {
            change: PropertyChange::TrackDucking { track_id, value },
        }],
    )
}
fn set_true_peak_enabled(host: &mut impl InspectorHost, enabled: bool) -> Task<Message> {
    let project = host.insp_snapshot().project();
    let value = kerframe_core::AudioMaster {
        gain_db: project.audio_master.gain_db,
        true_peak_dbtp: if enabled {
            project.audio_master.true_peak_dbtp.or(Some(-1.0))
        } else {
            None
        },
    };
    handle_inspector_command(
        host,
        "True peak limiter",
        vec![EditCommand::SetProperty {
            change: PropertyChange::AudioMaster { value },
        }],
    )
}
fn set_clip_freeze_frame(host: &mut impl InspectorHost, clip_id: ClipId) -> Task<Message> {
    let Some((_, _, clip)) = host.insp_snapshot().project().find_clip(&clip_id) else {
        return Task::none();
    };
    let value = match &clip.time_remap {
        TimeRemap::FreezeFrame { .. } => TimeRemap::Constant {
            speed: 1.0,
            reverse: false,
        },
        TimeRemap::Constant { .. } => {
            let local = host
                .insp_transport()
                .playhead_us()
                .saturating_sub(clip.timeline_start)
                .clamp(0, clip.duration);
            let source_time_us = clip
                .source_time_at(local)
                .unwrap_or(clip.source_in)
                .clamp(0, clip.source_in.saturating_add(clip.duration));
            TimeRemap::FreezeFrame { source_time_us }
        }
        TimeRemap::SpeedCurve { .. } => TimeRemap::FreezeFrame {
            source_time_us: clip.source_in,
        },
    };
    handle_inspector_command(
        host,
        "Freeze frame",
        vec![EditCommand::SetProperty {
            change: PropertyChange::TimeRemap { clip_id, value },
        }],
    )
}
fn toggle_clip_reverse(host: &mut impl InspectorHost, clip_id: ClipId) -> Task<Message> {
    let Some((_, _, clip)) = host.insp_snapshot().project().find_clip(&clip_id) else {
        return Task::none();
    };
    let value = match &clip.time_remap {
        TimeRemap::Constant { speed, reverse } => TimeRemap::Constant {
            speed: *speed,
            reverse: !reverse,
        },
        TimeRemap::SpeedCurve { curve, reverse } => TimeRemap::SpeedCurve {
            curve: curve.clone(),
            reverse: !reverse,
        },
        TimeRemap::FreezeFrame { .. } => return Task::none(),
    };
    handle_inspector_command(
        host,
        "Reverse clip",
        vec![EditCommand::SetProperty {
            change: PropertyChange::TimeRemap { clip_id, value },
        }],
    )
}
fn handle_inspector_hex_input(
    host: &mut impl InspectorHost,
    target: &HexColorTarget,
    text: String,
) {
    host.insp_inspector_mut().set_draft(target.key(), text);
}
fn handle_inspector_hex_submit(
    host: &mut impl InspectorHost,
    target: &HexColorTarget,
) -> Task<Message> {
    let key = target.key();
    let draft = host
        .insp_inspector_mut()
        .draft(&key)
        .unwrap_or_default()
        .to_owned();
    let current = hex_color_for(host.insp_snapshot().project(), target);
    let parsed = parse_hex_rgba(&draft).or(current);
    let Some(color) = parsed else {
        host.insp_record_action_error("Invalid hex color".to_owned());
        return Task::none();
    };
    let command = match target {
        HexColorTarget::Border(clip_id) => Some(EditCommand::SetProperty {
            change: PropertyChange::LayerBorderColor {
                clip_id: clip_id.clone(),
                value: color,
            },
        }),
        HexColorTarget::Text(clip_id) => {
            text_color_command(host.insp_snapshot().project(), clip_id, color)
        }
        HexColorTarget::EffectKey { clip_id, effect_id } => Some(EditCommand::SetProperty {
            change: PropertyChange::EffectKeyColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                value: color,
            },
        }),
    };
    host.insp_inspector_mut().clear_draft(&key);
    match command {
        Some(command) => handle_inspector_command(host, "Color", vec![command]),
        None => Task::none(),
    }
}
fn handle_inspector_text_content_input(
    host: &mut impl InspectorHost,
    clip_id: &ClipId,
    text: String,
) {
    host.insp_inspector_mut()
        .set_draft(text_content_key(clip_id), text);
}
fn handle_inspector_text_content_submit(
    host: &mut impl InspectorHost,
    clip_id: &ClipId,
) -> Task<Message> {
    let key = text_content_key(clip_id);
    let Some(text) = host.insp_inspector_mut().draft(&key).map(str::to_owned) else {
        return Task::none();
    };
    host.insp_inspector_mut().clear_draft(&key);
    let Some(command) = text_content_command(host.insp_snapshot().project(), clip_id, text) else {
        return Task::none();
    };
    handle_inspector_command(host, "Edit text", vec![command])
}
fn toggle_inspector_section(host: &mut impl InspectorHost, id: String) {
    host.insp_inspector_mut().toggle(id);
}

pub(super) fn inspector_selection_header(host: &impl InspectorHost) -> Element<'_, Message> {
    let s = host.insp_tokens().ui_scale;
    let project = host.insp_snapshot().project();
    let Some(clip_id) = host.insp_primary_selected_clip() else {
        return text("No clip selected")
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST)
            .color(host.insp_tokens().ui.text_muted.to_iced())
            .into();
    };
    let Some((track, _, clip)) = project.find_clip(&clip_id) else {
        return text("Clip not found")
            .size(style::FONT_HUD * s)
            .color(host.insp_tokens().ui.text_muted.to_iced())
            .into();
    };
    let label = match &clip.content {
        ClipContent::Media { asset_id } => project
            .find_asset(asset_id)
            .map(|asset| {
                std::path::Path::new(&asset.relative_path)
                    .file_name()
                    .or_else(|| std::path::Path::new(&asset.fallback_absolute_path).file_name())
                    .map_or_else(
                        || asset_id.to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    )
            })
            .unwrap_or_else(|| asset_id.to_string()),
        ClipContent::Text(data) => {
            let snippet: String = data.text.chars().take(24).collect();
            if data.text.chars().count() > 24 {
                format!("{snippet}…")
            } else if snippet.is_empty() {
                "Text clip".to_owned()
            } else {
                snippet
            }
        }
        ClipContent::Adjustment => "Adjustment".to_owned(),
        ClipContent::Compound { compound_id } => {
            format!("Compound {compound_id}")
        }
    };
    let track_index = project
        .timeline
        .tracks
        .iter()
        .filter(|candidate| candidate.kind == track.kind)
        .position(|candidate| candidate.id == track.id)
        .map_or(0, |index| index + 1);
    let prefix = match track.kind {
        kerframe_core::TrackKind::Video => "V",
        kerframe_core::TrackKind::Audio => "A",
        kerframe_core::TrackKind::OverlayText => "T",
    };
    let multi = host.insp_selected_clip_count();
    let badge = if multi > 1 {
        format!("{multi} selected · editing primary")
    } else {
        String::new()
    };
    let mut row = iced::widget::row![
        container(
            text(label)
                .size(style::FONT_CONTROL * s)
                .font(fonts::GEIST)
                .wrapping(text::Wrapping::None)
                .color(host.insp_tokens().ui.text_primary.to_iced())
        )
        .width(Fill)
        .clip(true),
        text(format!("{prefix}{track_index}"))
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST_MONO)
            .color(host.insp_tokens().ui.text_secondary.to_iced()),
    ]
    .spacing(6. * s)
    .align_y(Alignment::Center)
    .height(Length::Fixed(18. * s));
    if !badge.is_empty() {
        row = row.push(
            iced::widget::tooltip(
                text(format!("{multi} sel"))
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST_MONO)
                    .color(host.insp_tokens().ui.warning.to_iced()),
                text(badge).size(style::FONT_HUD * s),
                iced::widget::tooltip::Position::Bottom,
            )
            .style(move |_| style::tooltip_box(host.insp_tokens())),
        );
    }
    row.into()
}

pub(crate) fn reset_inspector_editing(host: &mut impl InspectorHost) {
    host.insp_inspector_mut().clear_editing();
}
pub(super) fn inspector_panel<'a>(
    host: &'a impl InspectorHost,
    layout: &UiLayout,
) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let tabs: [(&str, InspectorTab); 5] = [
        ("Video", InspectorTab::Video),
        ("Color", InspectorTab::Color),
        ("Audio", InspectorTab::Audio),
        ("Effects", InspectorTab::Effects),
        ("Info", InspectorTab::FileInfo),
    ];
    let mut tab_row = iced::widget::row![]
        .spacing(2.0 * s)
        .align_y(Alignment::Center);
    for (label, tab) in tabs {
        tab_row = tab_row.push(host.insp_tab(
            label,
            layout.active_inspector_tab == tab,
            Message::SetInspectorTab(tab),
        ));
    }
    let header = host.insp_panel_header(PanelKind::Inspector, tab_row.into());
    let detail: Element<'a, Message> = match layout.active_inspector_tab {
        InspectorTab::Video => tabs::video::inspector_video_tab(host),
        InspectorTab::Color => tabs::color::inspector_color_tab(host),
        InspectorTab::Audio => tabs::audio::inspector_audio_tab(host),
        InspectorTab::Effects => tabs::effects::inspector_effects_tab(host),
        InspectorTab::FileInfo => tabs::file_info::inspector_file_info_tab(host),
    };
    let body = scrollable(
        container(detail)
            .padding(iced::Padding::from(8. * s).right(12. * s))
            .width(Fill),
    )
    .direction(scrollable::Direction::Vertical(
        scrollable::Scrollbar::new()
            .width(5. * s)
            .scroller_width(5. * s)
            .margin(2. * s),
    ))
    .width(Fill)
    .height(Fill)
    .style(|theme, status| {
        let t = host.insp_tokens();
        let mut bar = style::thin_scrollbar(t, theme, status);
        let alpha = match status {
            scrollable::Status::Dragged { .. } => 0.85,
            scrollable::Status::Hovered { .. } => 0.55,
            _ => 0.15,
        };
        bar.vertical_rail.scroller.background =
            t.ui.text_secondary.to_iced().scale_alpha(alpha).into();
        bar
    });
    container(
        column![
            header,
            container(inspector_selection_header(host))
                .padding([4. * s, 8. * s])
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(host.insp_tokens().ui.bg_panel.to_iced().into()),
                    ..Default::default()
                }),
            container(iced::widget::Space::new())
                .width(Fill)
                .height(host.insp_tokens().metrics.border_width)
                .style(|_| container::Style {
                    background: Some(host.insp_tokens().ui.border_subtle.to_iced().into()),
                    ..Default::default()
                }),
            container(body)
                .padding(iced::Padding::default().top(4. * s))
                .height(Fill)
        ]
        .height(Fill),
    )
    .width(Fill)
    .height(Fill)
    .clip(true)
    .style(|_| style::panel_container(host.insp_tokens()))
    .into()
}
pub(super) fn handle_inspector_message(
    host: &mut impl InspectorHost,
    message: Message,
) -> Task<Message> {
    match message {
        Message::InspectorCommit {
            field,
            value,
            gesture,
        } => {
            handle_inspector_commit(host, &field, value, gesture);
            Task::none()
        }
        Message::InspectorBeginText(field) => handle_inspector_begin_text(host, &field),
        Message::InspectorText { field, text } => {
            handle_inspector_text(host, &field, text);
            Task::none()
        }
        Message::InspectorSubmitText(field) => handle_inspector_submit_text(host, &field),
        Message::InspectorCancelText(field) => {
            handle_inspector_cancel_text(host, &field);
            Task::none()
        }
        Message::InspectorCommand { label, command } => {
            handle_inspector_command(host, label, vec![*command])
        }
        Message::InspectorAddColorGrade(clip_id) => add_color_grade_effect(host, clip_id),
        Message::InspectorColorReset { clip_id, effect_id } => {
            reset_color_grade(host, &clip_id, &effect_id)
        }
        Message::InspectorAddEffect { clip_id, kind } => add_inspector_effect(host, clip_id, kind),
        Message::InspectorReorderEffect {
            clip_id,
            effect_id,
            direction,
        } => reorder_inspector_effect(host, clip_id, effect_id, direction),
        Message::InspectorResetEffect { clip_id, effect_id } => {
            reset_inspector_effect(host, &clip_id, &effect_id)
        }
        Message::InspectorRemoveEffect { clip_id, effect_id } => {
            remove_inspector_effect(host, clip_id, effect_id)
        }
        Message::InspectorAddAudioEffect { target, kind } => {
            add_inspector_audio_effect(host, target, kind)
        }
        Message::InspectorRemoveAudioEffect { target, index } => {
            remove_inspector_audio_effect(host, target, index)
        }
        Message::InspectorDucking {
            track_id,
            source_track_id,
        } => set_inspector_ducking(host, track_id, source_track_id),
        Message::InspectorTruePeakEnabled(enabled) => set_true_peak_enabled(host, enabled),
        Message::InspectorFreezeFrame(clip_id) => set_clip_freeze_frame(host, clip_id),
        Message::InspectorTimeRemapReverse(clip_id) => toggle_clip_reverse(host, clip_id),
        Message::InspectorToggleSection(id) => {
            toggle_inspector_section(host, id);
            Task::none()
        }
        Message::InspectorHexInput { target, text } => {
            handle_inspector_hex_input(host, &target, text);
            Task::none()
        }
        Message::InspectorHexSubmit(target) => handle_inspector_hex_submit(host, &target),
        Message::InspectorTextContentInput { clip_id, text } => {
            handle_inspector_text_content_input(host, &clip_id, text);
            Task::none()
        }
        Message::InspectorTextContentSubmit(clip_id) => {
            handle_inspector_text_content_submit(host, &clip_id)
        }
        Message::InspectorReveal(path) => Task::perform(
            async move {
                tokio::task::spawn_blocking(move || crate::app::panels::reveal(&path))
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())
            },
            Message::Revealed,
        ),
        _ => Task::none(),
    }
}

fn linear_to_db(volume: f32) -> f32 {
    if !volume.is_finite() || volume <= 0.0 {
        return -96.0;
    }
    (20.0 * volume.log10()).clamp(-96.0, 24.0)
}

fn db_to_linear(db: f32) -> f32 {
    if db <= -96.0 {
        return 0.0;
    }
    10_f32.powf(db / 20.0).clamp(0.0, 16.0)
}

fn micro_fade_us(ms: f32) -> i64 {
    if ms < 2.5 {
        0
    } else {
        ((ms.clamp(5.0, 20.0)) * 1000.0).round() as i64
    }
}

fn rgba_channel_mut(color: &mut Rgba, channel: usize) -> Option<&mut f32> {
    match channel {
        0 => Some(&mut color.r),
        1 => Some(&mut color.g),
        2 => Some(&mut color.b),
        3 => Some(&mut color.a),
        _ => None,
    }
}

fn update_clip(project: &mut Project, clip_id: &ClipId, apply: impl FnOnce(&mut Clip)) -> bool {
    let Some((track, clip_index, _)) = project.find_clip(clip_id) else {
        return false;
    };
    let Some(track_index) = project
        .timeline
        .tracks
        .iter()
        .position(|candidate| candidate.id == track.id)
    else {
        return false;
    };
    let Some(track) = project.track_mut(track_index) else {
        return false;
    };
    let Some(slot) = track.clips.get_mut(clip_index) else {
        return false;
    };
    apply(Arc::make_mut(slot));
    true
}

fn update_track(project: &mut Project, track_id: &TrackId, apply: impl FnOnce(&mut Track)) -> bool {
    let Some((track_index, _)) = project.find_track(track_id) else {
        return false;
    };
    let Some(track) = project.track_mut(track_index) else {
        return false;
    };
    apply(track);
    true
}

fn effect_param_range(param: EffectParam) -> (f32, f32) {
    match param {
        EffectParam::Radius | EffectParam::Blur => (0.0, 256.0),
        EffectParam::OffsetX | EffectParam::OffsetY => (-1024.0, 1024.0),
        EffectParam::Opacity
        | EffectParam::Similarity
        | EffectParam::Smoothness
        | EffectParam::Spill => (0.0, 1.0),
        EffectParam::Exposure => (-10.0, 10.0),
        EffectParam::Contrast | EffectParam::Saturation => (0.0, 4.0),
        EffectParam::Temperature | EffectParam::Tint => (-1.0, 1.0),
        EffectParam::Lift => (-1.0, 1.0),
        EffectParam::Gamma => (0.1, 4.0),
        EffectParam::Gain => (0.0, 4.0),
    }
}

fn set_audio_effect_param(effect: &mut AudioEffect, param: usize, value: f32) -> Option<()> {
    match effect {
        AudioEffect::Eq3Band {
            low_db,
            mid_db,
            high_db,
        } => match param {
            0 => *low_db = value,
            1 => *mid_db = value,
            2 => *high_db = value,
            _ => return None,
        },
        AudioEffect::Compressor {
            threshold_db,
            ratio,
            attack_ms,
            release_ms,
        } => match param {
            0 => *threshold_db = value,
            1 => *ratio = value,
            2 => *attack_ms = value,
            3 => *release_ms = value,
            _ => return None,
        },
        AudioEffect::NoiseGate {
            threshold_db,
            reduction_db,
            attack_ms,
            release_ms,
        } => match param {
            0 => *threshold_db = value,
            1 => *reduction_db = value,
            2 => *attack_ms = value,
            3 => *release_ms = value,
            _ => return None,
        },
        AudioEffect::PeakLimiter {
            ceiling_dbfs,
            release_ms,
            ..
        } => match param {
            0 => *ceiling_dbfs = value,
            1 => *release_ms = value,
            _ => return None,
        },
    }
    Some(())
}

#[must_use]
fn audio_effect_name(effect: &AudioEffect) -> &'static str {
    match effect {
        AudioEffect::Eq3Band { .. } => "3-Band EQ",
        AudioEffect::Compressor { .. } => "Compressor",
        AudioEffect::NoiseGate { .. } => "Noise Gate",
        AudioEffect::PeakLimiter { .. } => "Peak Limiter",
    }
}

#[must_use]
fn audio_effect_default(kind: AudioEffectKind) -> AudioEffect {
    match kind {
        AudioEffectKind::Eq3Band => AudioEffect::Eq3Band {
            low_db: 0.0,
            mid_db: 0.0,
            high_db: 0.0,
        },
        AudioEffectKind::Compressor => AudioEffect::Compressor {
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 10.0,
            release_ms: 100.0,
        },
        AudioEffectKind::NoiseGate => AudioEffect::NoiseGate {
            threshold_db: -40.0,
            reduction_db: 20.0,
            attack_ms: 5.0,
            release_ms: 100.0,
        },
        AudioEffectKind::PeakLimiter => AudioEffect::PeakLimiter {
            ceiling_dbfs: -1.0,
            release_ms: 50.0,
            lookahead_ms: 0,
        },
    }
}

#[must_use]
fn audio_effect_kind_label(kind: AudioEffectKind) -> &'static str {
    match kind {
        AudioEffectKind::Eq3Band => "EQ",
        AudioEffectKind::Compressor => "Compressor",
        AudioEffectKind::NoiseGate => "Noise Gate",
        AudioEffectKind::PeakLimiter => "Limiter",
    }
}

#[must_use]
fn inspector_effect_kind(kind: InspectorEffectKind) -> EffectKind {
    match kind {
        InspectorEffectKind::ColorGrade => EffectKind::color_grade(),
        InspectorEffectKind::ChromaKey => EffectKind::ChromaKey {
            key_color: Rgba::new(0.0, 1.0, 0.0, 1.0),
            similarity: Animated::Static(0.1),
            smoothness: Animated::Static(0.1),
            spill: Animated::Static(0.5),
        },
        InspectorEffectKind::DualKawaseBlur => EffectKind::DualKawaseBlur {
            radius: Animated::Static(3.0),
        },
        InspectorEffectKind::DropShadow => EffectKind::DropShadow {
            offset_x: Animated::Static(4.0),
            offset_y: Animated::Static(4.0),
            blur: Animated::Static(8.0),
            opacity: Animated::Static(0.5),
        },
    }
}

#[must_use]
fn inspector_effect_kind_label(kind: InspectorEffectKind) -> &'static str {
    match kind {
        InspectorEffectKind::ColorGrade => "Color Grade",
        InspectorEffectKind::ChromaKey => "Chroma Key",
        InspectorEffectKind::DualKawaseBlur => "Blur",
        InspectorEffectKind::DropShadow => "Drop Shadow",
    }
}

#[must_use]
fn effect_stage(kind: &EffectKind) -> u8 {
    match kind {
        EffectKind::ColorGrade { .. } | EffectKind::ChromaKey { .. } => 0,
        EffectKind::DualKawaseBlur { .. } | EffectKind::DropShadow { .. } => 1,
    }
}

fn reset_effect_commands(clip: &Clip, effect: &Effect) -> Vec<EditCommand> {
    let clip_id = clip.id.clone();
    let effect_id = effect.id.clone();
    fn push_scalar(
        commands: &mut Vec<EditCommand>,
        clip_id: &ClipId,
        effect_id: &EffectId,
        param: EffectParam,
        value: f32,
    ) {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::EffectParam {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param,
                value,
            },
        });
    }
    fn push_color(
        commands: &mut Vec<EditCommand>,
        clip_id: &ClipId,
        effect_id: &EffectId,
        param: EffectParam,
        value: [f32; 3],
    ) {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::EffectColorParam {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param,
                value,
            },
        });
    }
    let mut commands = Vec::new();
    match &effect.kind {
        EffectKind::DualKawaseBlur { .. } => {
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Radius,
                3.0,
            );
        }
        EffectKind::DropShadow { .. } => {
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::OffsetX,
                4.0,
            );
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::OffsetY,
                4.0,
            );
            push_scalar(&mut commands, &clip_id, &effect_id, EffectParam::Blur, 8.0);
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Opacity,
                0.5,
            );
        }
        EffectKind::ColorGrade { .. } => {
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Exposure,
                0.0,
            );
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Contrast,
                1.0,
            );
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Saturation,
                1.0,
            );
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Temperature,
                0.0,
            );
            push_scalar(&mut commands, &clip_id, &effect_id, EffectParam::Tint, 0.0);
            push_color(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Lift,
                [0.0; 3],
            );
            push_color(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Gamma,
                [1.0; 3],
            );
            push_color(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Gain,
                [1.0; 3],
            );
            commands.push(EditCommand::SetProperty {
                change: PropertyChange::EffectLutAssetId {
                    clip_id,
                    effect_id,
                    asset_id: None,
                },
            });
        }
        EffectKind::ChromaKey { .. } => {
            commands.push(EditCommand::SetProperty {
                change: PropertyChange::EffectKeyColor {
                    clip_id: clip_id.clone(),
                    effect_id: effect_id.clone(),
                    value: Rgba::new(0.0, 1.0, 0.0, 1.0),
                },
            });
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Similarity,
                0.1,
            );
            push_scalar(
                &mut commands,
                &clip_id,
                &effect_id,
                EffectParam::Smoothness,
                0.1,
            );
            push_scalar(&mut commands, &clip_id, &effect_id, EffectParam::Spill, 0.5);
        }
    }
    commands
}

fn parse_hex_rgba(text: &str) -> Option<Rgba> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |byte: &str| {
        u8::from_str_radix(byte, 16)
            .ok()
            .map(|v| f32::from(v) / 255.0)
    };
    let digits: Vec<char> = hex.chars().collect();
    let (r, g, b, a) = match digits.len() {
        3 | 4 => {
            let value = |index: usize| {
                digits[index]
                    .to_digit(16)
                    .map(|v| (v * 17) as u8)
                    .map(|v| f32::from(v) / 255.0)
            };
            (
                value(0)?,
                value(1)?,
                value(2)?,
                if digits.len() == 4 { value(3)? } else { 1.0 },
            )
        }
        6 | 8 => (
            channel(&hex[0..2])?,
            channel(&hex[2..4])?,
            channel(&hex[4..6])?,
            if digits.len() == 8 {
                channel(&hex[6..8])?
            } else {
                1.0
            },
        ),
        _ => return None,
    };
    Some(Rgba::new(r, g, b, a))
}

#[must_use]
fn format_hex_rgba(color: Rgba) -> String {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        channel(color.r),
        channel(color.g),
        channel(color.b),
        channel(color.a)
    )
}

fn hex_color_for(project: &Project, target: &HexColorTarget) -> Option<Rgba> {
    match target {
        HexColorTarget::Border(id) => Some(project.find_clip(id)?.2.layer_params.border_color),
        HexColorTarget::Text(id) => Some(project.find_clip(id)?.2.text()?.style.color),
        HexColorTarget::EffectKey { clip_id, effect_id } => {
            let clip = project.find_clip(clip_id)?.2;
            let effect = clip.effects.iter().find(|effect| &effect.id == effect_id)?;
            match &effect.kind {
                EffectKind::ChromaKey { key_color, .. } => Some(*key_color),
                _ => None,
            }
        }
    }
}

/// Replaces only the color in a text clip, preserving text and other style fields.
fn text_color_command(project: &Project, id: &ClipId, color: Rgba) -> Option<EditCommand> {
    let mut data = project.find_clip(id)?.2.text()?.clone();
    data.style.color = color;
    Some(EditCommand::SetProperty {
        change: PropertyChange::TextClip {
            clip_id: id.clone(),
            value: data,
        },
    })
}

/// Replaces only the text content in a text clip.
fn text_content_command(project: &Project, id: &ClipId, text: String) -> Option<EditCommand> {
    let mut data = project.find_clip(id)?.2.text()?.clone();
    data.text = text;
    Some(EditCommand::SetProperty {
        change: PropertyChange::TextClip {
            clip_id: id.clone(),
            value: data,
        },
    })
}

/// Updates one boolean/choice field of a text clip without discarding the rest.
fn text_style_command(
    project: &Project,
    id: &ClipId,
    update: impl FnOnce(&mut kerframe_core::TextStyle),
) -> Option<EditCommand> {
    let mut data = project.find_clip(id)?.2.text()?.clone();
    update(&mut data.style);
    Some(EditCommand::SetProperty {
        change: PropertyChange::TextClip {
            clip_id: id.clone(),
            value: data,
        },
    })
}

#[must_use]
fn text_clip_data(clip: &Clip) -> Option<&TextClipData> {
    clip.text()
}

#[must_use]
fn audio_channel_mode_from_label(label: &str) -> AudioChannelMode {
    match label {
        "Mono Mix" => AudioChannelMode::MonoMix,
        "Left Only" => AudioChannelMode::LeftOnly,
        "Right Only" => AudioChannelMode::RightOnly,
        _ => AudioChannelMode::Stereo,
    }
}

#[must_use]
fn audio_stretch_label(stretch: AudioTimeStretch) -> &'static str {
    match stretch {
        AudioTimeStretch::Varispeed => "Varispeed",
        AudioTimeStretch::PitchPreserved => "Pitch Preserved",
    }
}

#[must_use]
fn pitch_preserved_compatible(remap: &TimeRemap) -> bool {
    matches!(remap, TimeRemap::Constant { speed, reverse: false } if (0.125..=8.0).contains(speed))
}

#[must_use]
fn ducking_source_label(name: &str) -> String {
    format!("Sidechain: {name}")
}

#[must_use]
fn ducking_would_cycle(project: &Project, target: &TrackId, source: &TrackId) -> bool {
    if source == target {
        return true;
    }
    let mut current = source.clone();
    for _ in 0..project.timeline.tracks.len() {
        if &current == target {
            return true;
        }
        let Some(next) = project
            .find_track(&current)
            .and_then(|(_, track)| track.ducking.as_ref())
            .map(|ducking| ducking.source_track_id.clone())
        else {
            return false;
        };
        current = next;
    }
    true
}

fn set_ducking(
    project: &Project,
    track_id: &TrackId,
    source_track_id: Option<TrackId>,
) -> Option<Ducking> {
    let track = project.find_track(track_id)?.1;
    match source_track_id {
        Some(source_track_id) => {
            if ducking_would_cycle(project, track_id, &source_track_id) {
                return None;
            }
            let existing = track.ducking.clone();
            Some(Ducking {
                source_track_id,
                threshold_db: existing.as_ref().map_or(-20.0, |d| d.threshold_db),
                ratio: existing.as_ref().map_or(4.0, |d| d.ratio),
                attack_ms: existing.as_ref().map_or(10.0, |d| d.attack_ms),
                release_ms: existing.as_ref().map_or(200.0, |d| d.release_ms),
            })
        }
        None => None,
    }
}

#[must_use]
fn format_field_value(field: &InspectorField, value: f32) -> String {
    let decimals = field.decimals();
    let mut formatted = format!("{:.*}", decimals + 1, value);
    if formatted.ends_with('0') {
        formatted.pop();
        if decimals == 0 {
            formatted.pop();
        }
    }
    formatted
}

#[must_use]
fn parse_field_text(text: &str) -> Option<f32> {
    let trimmed = text.trim().replace(',', ".");
    let value = trimmed.parse::<f32>().ok()?;
    value.is_finite().then_some(value)
}

fn blend_label(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "Normal",
        BlendMode::Add => "Add",
        BlendMode::Screen => "Screen",
        BlendMode::Multiply => "Multiply",
    }
}

fn blend_from_label(label: &str) -> BlendMode {
    match label {
        "Add" => BlendMode::Add,
        "Screen" => BlendMode::Screen,
        "Multiply" => BlendMode::Multiply,
        _ => BlendMode::Normal,
    }
}

fn time_remap_label(remap: &TimeRemap) -> String {
    match remap {
        TimeRemap::Constant { speed, reverse } => {
            format!("{speed:.2}×{}", if *reverse { " (reverse)" } else { "" })
        }
        TimeRemap::SpeedCurve { .. } => "Speed curve".to_owned(),
        TimeRemap::FreezeFrame { source_time_us } => {
            format!("Freeze @ {:.3} s", *source_time_us as f64 / 1e6)
        }
    }
}

fn clip_type_label(clip: &Clip) -> &'static str {
    match &clip.content {
        ClipContent::Media { .. } => "Media",
        ClipContent::Text(_) => "Text",
        ClipContent::Adjustment => "Adjustment",
        ClipContent::Compound { .. } => "Compound",
    }
}

fn color_primaries(color: ColorMetadata) -> &'static str {
    match color.primaries {
        ColorPrimaries::Bt709 => "BT.709",
        ColorPrimaries::Bt601 => "BT.601",
        ColorPrimaries::Bt2020 => "BT.2020",
        ColorPrimaries::DisplayP3 => "Display P3",
        ColorPrimaries::Unknown => "Unknown",
    }
}

fn transfer_function(color: ColorMetadata) -> &'static str {
    match color.transfer {
        TransferFunction::Bt709 => "BT.709",
        TransferFunction::Srgb => "sRGB",
        TransferFunction::Smpte2084 => "PQ (HDR10)",
        TransferFunction::Hlg => "HLG",
        TransferFunction::Unknown => "Unknown",
    }
}

fn color_matrix(color: ColorMetadata) -> &'static str {
    match color.matrix {
        ColorMatrix::Bt709 => "BT.709",
        ColorMatrix::Bt601 => "BT.601",
        ColorMatrix::Bt2020 => "BT.2020",
        ColorMatrix::Unknown => "Unknown",
    }
}

fn color_range(color: ColorMetadata) -> &'static str {
    match color.range {
        ColorRange::Full => "Full",
        ColorRange::Limited => "Limited",
        ColorRange::Unknown => "Unknown",
    }
}

fn selected_label_channel(mode: AudioChannelMode) -> &'static str {
    match mode {
        AudioChannelMode::Stereo => "Stereo",
        AudioChannelMode::MonoMix => "Mono Mix",
        AudioChannelMode::LeftOnly => "Left Only",
        AudioChannelMode::RightOnly => "Right Only",
    }
}
