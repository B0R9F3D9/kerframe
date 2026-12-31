//! Inspector edit dispatch and message handling.

use super::color_picker::handle_inspector_hex_submit;
use super::{
    AudioEffectKind, AudioEffectTarget, ClipId, EditCommand, EditSource, Effect, EffectId,
    EffectKind, HexColorTarget, InspectorEffectKind, InspectorField, InspectorHost,
    MAX_UI_AUDIO_EFFECTS, Message, PropertyChange, Task, TimeRemap, TrackId, Transaction,
    audio_effect_default, effect_stage, field_input_id, format_field_value,
    handle_color_picker_message, handle_inspector_command, inspector_effect_kind, parse_field_text,
    reset_effect_commands, set_ducking, text_content_command, text_content_key,
};

pub(crate) fn handle_inspector_begin_text(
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

pub(crate) fn handle_inspector_text(
    host: &mut impl InspectorHost,
    field: &InspectorField,
    text: String,
) {
    host.insp_inspector_mut().set_draft(field.key(), text);
}

pub(crate) fn handle_inspector_submit_text(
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

pub(crate) fn handle_inspector_cancel_text(host: &mut impl InspectorHost, field: &InspectorField) {
    host.insp_inspector_mut().cancel_edit(&field.key());
}

pub(crate) fn handle_inspector_commit(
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

pub(crate) fn clear_inspector_live_preview(host: &impl InspectorHost, field: &InspectorField) {
    if let Some(clip_id) = field.clip_id().filter(|_| field.is_live_volume()) {
        host.insp_preview_controller()
            .clear_clip_volume_preview(clip_id);
    }
    if field.is_live_track_gain() {
        host.insp_preview_controller().clear_track_gain_preview();
    }
}

pub(crate) fn add_color_grade_effect(
    host: &mut impl InspectorHost,
    clip_id: ClipId,
) -> Task<Message> {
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

pub(crate) fn add_inspector_effect(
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

pub(crate) fn reset_inspector_effect(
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

pub(crate) fn reset_color_grade(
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

pub(crate) fn reorder_inspector_effect(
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

pub(crate) fn remove_inspector_effect(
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

pub(crate) fn add_inspector_audio_effect(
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

pub(crate) fn remove_inspector_audio_effect(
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

pub(crate) fn set_inspector_ducking(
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

pub(crate) fn set_true_peak_enabled(host: &mut impl InspectorHost, enabled: bool) -> Task<Message> {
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

pub(crate) fn set_clip_freeze_frame(
    host: &mut impl InspectorHost,
    clip_id: ClipId,
) -> Task<Message> {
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

pub(crate) fn toggle_clip_reverse(host: &mut impl InspectorHost, clip_id: ClipId) -> Task<Message> {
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

pub(crate) fn handle_inspector_hex_input(
    host: &mut impl InspectorHost,
    target: &HexColorTarget,
    text: String,
) {
    host.insp_inspector_mut().set_draft(target.key(), text);
}

pub(crate) fn handle_inspector_text_content_input(
    host: &mut impl InspectorHost,
    clip_id: &ClipId,
    text: String,
) {
    host.insp_inspector_mut()
        .set_draft(text_content_key(clip_id), text);
}

pub(crate) fn handle_inspector_text_content_submit(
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

pub(crate) fn toggle_inspector_section(host: &mut impl InspectorHost, id: String) {
    host.insp_inspector_mut().toggle(id);
}

pub(crate) fn handle_inspector_message(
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
        Message::InspectorNormalizePeak(id) => normalize_peak(host, id),
        Message::InspectorPeakReady {
            identity,
            revision,
            result,
        } => finish_peak(host, identity, revision, result),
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
                tokio::task::spawn_blocking(move || crate::boot::platform::reveal(&path))
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())
            },
            Message::Revealed,
        ),
        Message::ColorPicker(event) => handle_color_picker_message(host, event),
        _ => Task::none(),
    }
}

fn normalize_peak(host: &impl InspectorHost, id: ClipId) -> Task<Message> {
    let snapshot = std::sync::Arc::clone(host.insp_snapshot());
    let (identity, revision) = (snapshot.identity(), snapshot.revision());
    let dir = host.insp_project_dir().cloned();

    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                kerframe_session::control::audio::normalize_clip_peak(
                    snapshot.project(),
                    id,
                    dir.as_deref(),
                )
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
        },
        move |result| Message::InspectorPeakReady {
            identity,
            revision,
            result,
        },
    )
}

fn finish_peak(
    host: &mut impl InspectorHost,
    identity: u64,
    revision: u64,
    result: Result<Option<PropertyChange>, String>,
) -> Task<Message> {
    let current = host.insp_snapshot();
    if current.identity() != identity || current.revision() != revision {
        return Task::none();
    }

    match result {
        Ok(Some(change)) => handle_inspector_command(
            host,
            "Normalize Clip Peak",
            vec![EditCommand::SetProperty { change }],
        ),
        Ok(None) => Task::none(),
        Err(error) => {
            host.insp_record_action_error(error);
            Task::none()
        }
    }
}
