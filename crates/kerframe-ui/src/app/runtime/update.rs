//! Central message coordinator for the application.

use crate::LeftTab;
use crate::app::Action;
use crate::app::App;
use crate::app::DestructiveIntent;
use crate::app::MAX_COLOR_SPACE_ATTEMPTS;
use crate::app::Message;
use crate::app::PanelKind;
use crate::app::TimelineClipboard;
use crate::app::browser;
use crate::app::headers;
use crate::app::model::toast::ToastLifetime;
use crate::app::panels;
use crate::macos;
use crate::player::overlay::{GizmoEdit, GizmoEditValue};
use crate::settings_modal::SettingsMessage;
use crate::timeline::TimelineTool;
use crate::timeline::ZOOM_BUTTON_FACTOR;
use crate::timeline::timeline_bound_us;
use crate::timeline::timeline_end_us;
use iced::Task;
use iced::keyboard::{
    Event, Key, Modifiers,
    key::{Code, Named, Physical},
};
use kerframe_audio::ShuttleRate;
use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, ClipId, EditCommand, EditSource, Interpolation,
    Keyframe, Marker, Project, PropertyChange, RippleScope, TimeUs, Track, TrackKind, Transaction,
};
use kerframe_render::PreviewScale;
use std::collections::BTreeMap;
use std::collections::BTreeSet;

fn keyframe_commands(
    clip_id: &ClipId,
    property: AnimatedProperty,
    existing_interpolation: Option<Interpolation>,
    local_time: TimeUs,
    value: AnimatedValue,
) -> Vec<EditCommand> {
    let interpolation = existing_interpolation.unwrap_or(Interpolation::Linear);
    let mut commands = Vec::new();
    if existing_interpolation.is_some() {
        commands.push(EditCommand::RemoveKeyframe {
            clip_id: clip_id.clone(),
            property: property.clone(),
            time_us: local_time,
        });
    }
    commands.push(EditCommand::AddKeyframe {
        clip_id: clip_id.clone(),
        property,
        keyframe: Keyframe::new(local_time, value, interpolation),
    });
    commands
}

/// A consumed shortcut with no action suppresses a displaced built-in binding.
pub(super) fn custom_shortcut(
    chord: &str,
    vegas: bool,
    bindings: &BTreeMap<String, String>,
) -> Option<Option<Message>> {
    let mut displaced = false;
    for &(id, _, standard, alternate) in crate::settings_modal::tabs::keymaps::KEYMAP_ACTIONS {
        let default = if vegas { alternate } else { standard };
        let effective = bindings.get(id).map_or(default, String::as_str);
        if !effective.eq_ignore_ascii_case(chord) {
            displaced |= standard.eq_ignore_ascii_case(chord);
            continue;
        }
        return Some(Some(match id {
            "command_palette" => Message::Palette(crate::app::command_palette::Event::Toggle),
            "add_video_track" => Message::AddTrack(TrackKind::Video),
            "add_audio_track" => Message::AddTrack(TrackKind::Audio),
            "add_text_track" => Message::AddTrack(TrackKind::OverlayText),
            "export_still" => Message::Action(Action::ExportStill),
            "razor" if vegas => Message::SplitSelected,
            "razor" => Message::SetTimelineTool(TimelineTool::Razor),
            "move" => Message::SetTimelineTool(TimelineTool::Move),
            "add_marker" => Message::Action(Action::AddMarker),
            "insert" | "overwrite" => Message::Browser(browser::Event::Place(id == "insert")),
            "delete" => Message::Action(Action::Delete),
            "ripple_delete" => Message::Action(Action::RippleDelete),
            "copy" => Message::Action(Action::Copy),
            "cut" => Message::Action(Action::Cut),
            "paste" => Message::Action(Action::Paste),
            "undo" => Message::Undo,
            "redo" => Message::Redo,
            "save" => Message::RequestSave,
            "export" => Message::Action(Action::Export),
            _ => return None,
        }));
    }
    displaced.then_some(None)
}

pub(crate) fn shortcut(event: iced::Event) -> Option<Message> {
    const NONE: Modifiers = Modifiers::empty();
    const CMD: Modifiers = Modifiers::COMMAND;
    const ALT: Modifiers = Modifiers::ALT;
    const SHIFT: Modifiers = Modifiers::SHIFT;
    const CMD_SHIFT: Modifiers = Modifiers::COMMAND.union(Modifiers::SHIFT);

    let iced::Event::Keyboard(Event::KeyPressed {
        key,
        physical_key,
        modifiers,
        repeat: false,
        ..
    }) = event
    else {
        return None;
    };

    match (key, modifiers) {
        (Key::Named(Named::Escape), NONE) => return Some(Message::Action(Action::Close)),
        (Key::Named(Named::Delete | Named::Backspace), SHIFT) => {
            return Some(Message::Action(Action::RippleDelete));
        }
        (Key::Named(Named::Delete | Named::Backspace), NONE) => {
            return Some(Message::Action(Action::Delete));
        }
        _ => {}
    }

    let Physical::Code(code) = physical_key else {
        return None;
    };

    #[cfg(target_os = "macos")]
    let modifiers = if modifiers.contains(Modifiers::CTRL) && !modifiers.contains(CMD) {
        (modifiers - Modifiers::CTRL) | CMD
    } else {
        modifiers
    };
    let msg = match (code, modifiers) {
        (Code::Enter, NONE) => Message::Browser(browser::Event::OpenSelection),
        (Code::Space, NONE) => Message::TogglePlayback,
        (Code::KeyC, NONE) => Message::SetTimelineTool(TimelineTool::Razor),
        (Code::KeyV, NONE) => Message::SetTimelineTool(TimelineTool::Move),
        (Code::KeyC, CMD) => Message::Action(Action::Copy),
        (Code::KeyX, CMD) => Message::Action(Action::Cut),
        (Code::KeyV, CMD) => Message::Action(Action::Paste),
        (Code::KeyX, ALT) => Message::Action(Action::Clear),
        (Code::KeyA, NONE) => Message::Action(Action::Forward),
        (Code::KeyD, NONE) => Message::Action(Action::Toggle),
        (Code::KeyL, CMD) => Message::Action(Action::ToggleLinkGroup),
        (Code::KeyI, NONE) => Message::Action(Action::In),
        (Code::KeyO, NONE) => Message::Action(Action::Out),
        (Code::KeyS, CMD) => Message::RequestSave,
        (Code::KeyS, CMD_SHIFT) => Message::RequestSaveAs,
        (Code::KeyO, CMD) => Message::OpenProject,
        (Code::KeyN, CMD) => Message::NewProject,
        (Code::KeyZ, CMD) => Message::Undo,
        (Code::KeyZ, CMD_SHIFT) => Message::Redo,
        (Code::Comma, CMD) => Message::Settings(SettingsMessage::Open),
        (Code::Digit1, CMD) => Message::SetPreviewScale(PreviewScale::Full),
        (Code::Digit2, CMD) => Message::SetPreviewScale(PreviewScale::Half),
        (Code::Digit3, CMD) => Message::SetPreviewScale(PreviewScale::Quarter),
        (Code::Digit4, CMD) => Message::SetPreviewScale(PreviewScale::Eighth),
        (Code::KeyJ, NONE) => Message::ShuttleReverse,
        (Code::KeyK, NONE) => Message::ShuttleStop,
        (Code::KeyL, NONE) => Message::ShuttleForward,
        (Code::KeyM, NONE) => Message::Action(Action::AddMarker),
        (Code::KeyM, SHIFT) => Message::Action(Action::NextMarker),
        (Code::KeyM, CMD_SHIFT) => Message::Action(Action::PreviousMarker),
        (Code::Digit1, SHIFT) => Message::TogglePanel(PanelKind::Left),
        (Code::Digit2, SHIFT) => Message::TogglePanel(PanelKind::Inspector),
        (Code::Digit3, SHIFT) => Message::TogglePanel(PanelKind::Timeline),
        _ => return None,
    };

    Some(msg)
}

pub(crate) fn next_shuttle_rate(current: ShuttleRate, playing: bool, forward: bool) -> ShuttleRate {
    let rate = |numerator| ShuttleRate::new(numerator, 1).unwrap_or(ShuttleRate::PAUSED);
    if !playing || current.numerator() == 0 {
        return if forward {
            ShuttleRate::NORMAL
        } else {
            rate(-1)
        };
    }
    if forward {
        if current.numerator() < 0 {
            return ShuttleRate::NORMAL;
        }
        match (current.numerator(), current.denominator()) {
            (1, 1) => rate(2),
            (2, 1) => rate(4),
            (4, 1) => rate(8),
            _ => rate(8),
        }
    } else {
        if current.numerator() > 0 {
            return rate(-1);
        }
        match (-current.numerator(), current.denominator()) {
            (1, 1) => rate(-2),
            (2, 1) => rate(-4),
            (4, 1) => rate(-8),
            _ => rate(-8),
        }
    }
}

fn next_marker_name(project: &Project) -> String {
    let mut number = project.timeline.markers.len() + 1;
    loop {
        let candidate = format!("Marker {number}");
        if !project
            .timeline
            .markers
            .iter()
            .any(|marker| marker.name == candidate)
        {
            return candidate;
        }
        number += 1;
    }
}

fn marker_command_is_noop(project: &Project, command: &EditCommand) -> bool {
    match command {
        EditCommand::MoveMarker { marker_id, time_us } => project
            .find_marker(marker_id)
            .is_some_and(|(_, marker)| marker.time_us == *time_us),
        EditCommand::SetMarkerLabel { marker_id, name } => project
            .find_marker(marker_id)
            .is_some_and(|(_, marker)| marker.name == *name),
        EditCommand::SetMarkerColor { marker_id, color } => project
            .find_marker(marker_id)
            .is_some_and(|(_, marker)| marker.color == *color),
        _ => false,
    }
}

fn edit_command_label(command: &EditCommand) -> &'static str {
    match command {
        EditCommand::AddMarker { .. } => "Add marker",
        EditCommand::RemoveMarker { .. } => "Remove marker",
        EditCommand::MoveMarker { .. } => "Move marker",
        EditCommand::SetMarkerLabel { .. } => "Rename marker",
        EditCommand::SetMarkerColor { .. } => "Marker color",
        EditCommand::TrimClip { .. } => "Trim clip",
        EditCommand::RippleTrimClip { .. } | EditCommand::RippleTrimClips { .. } => "Ripple trim",
        EditCommand::RippleDelete { .. }
        | EditCommand::RippleDeleteClips { .. }
        | EditCommand::RippleDeleteGap { .. } => "Ripple delete",
        _ => "Timeline edit",
    }
}

impl App {
    pub(crate) fn action(&mut self, action: Action) {
        let project = self.snapshot.project();
        let now = self.transport.playhead_us();
        let selected = || {
            project
                .timeline
                .tracks
                .iter()
                .enumerate()
                .flat_map(|(i, t)| t.clips.iter().map(move |c| (i, t.kind, c)))
                .filter(|(_, _, c)| self.selected_clips.contains(&c.id))
        };
        let mut replacement = None;
        let mut next_selection = None;
        let mut commands = Vec::new();
        let label = match action {
            Action::Close => {
                self.rename = None;
                self.rename_focus = None;
                self.export = None;
                self.menu = None;
                self.gap_menu = None;
                self.panel_menu = None;
                self.media_menu = None;
                self.marker_menu = None;
                self.marker_rename = None;
                self.browser.set_options_closed();
                self.close_top_menu();
                self.project_settings = None;
                self.bin_rename = None;
                if self.show_welcome {
                    self.show_welcome = false;
                }
                if self.unsaved_prompt.is_some() {
                    self.unsaved_prompt = None;
                }
                return;
            }
            Action::CopyAttributes => {
                self.copy_clip_attributes();
                return;
            }
            Action::PasteAttributes => {
                self.paste_clip_attributes();
                return;
            }
            Action::Export => {
                self.export = Some(kerframe_core::ExportConfig {
                    range: project.timeline.work_area,
                    ..Default::default()
                });
                return;
            }
            Action::ExportStill => return,
            Action::Whole => {
                if let Some(c) = &mut self.export {
                    c.range = None;
                }
                return;
            }
            Action::Forward => {
                self.selected_clips = project
                    .timeline
                    .tracks
                    .iter()
                    .flat_map(|t| &t.clips)
                    .filter(|c| c.timeline_start >= now)
                    .map(|c| c.id.clone())
                    .collect();
                self.clear_timeline_caches();
                return;
            }
            Action::In | Action::Out | Action::Clear => {
                let (a, b) = project
                    .timeline
                    .work_area
                    .unwrap_or((0, timeline_end_us(project)));
                let range = match action {
                    Action::In => Some((
                        now,
                        b.max(now.saturating_add(project.canvas.fps.frame_to_us_round(1).max(1))),
                    )),
                    Action::Out if now > 0 => Some((if a < now { a } else { 0 }, now)),
                    Action::Out => return,
                    _ => None,
                };
                if project.timeline.work_area == range {
                    return;
                }
                commands.push(EditCommand::SetWorkArea { range });
                "Work area"
            }
            Action::AddMarker => {
                let marker = Marker {
                    id: self.engine.fresh_marker_id("marker"),
                    time_us: now,
                    name: next_marker_name(project),
                    color: None,
                };
                commands.push(EditCommand::AddMarker { marker });
                "Add marker"
            }
            Action::NextMarker => {
                let end_us = self.transport.end_us();
                if let Some(marker) = project
                    .timeline
                    .markers
                    .iter()
                    .find(|marker| marker.time_us > now && marker.time_us <= end_us)
                {
                    let time_us = marker.time_us;
                    self.reset_scrub();
                    self.preview_controller.programmatic_seek(time_us);
                    self.browser.wake_cards_workers();
                }
                return;
            }
            Action::PreviousMarker => {
                let end_us = self.transport.end_us();
                if let Some(marker) = project
                    .timeline
                    .markers
                    .iter()
                    .rev()
                    .find(|marker| marker.time_us < now && marker.time_us <= end_us)
                {
                    let time_us = marker.time_us;
                    self.reset_scrub();
                    self.preview_controller.programmatic_seek(time_us);
                    self.browser.wake_cards_workers();
                }
                return;
            }
            Action::Copy | Action::Cut => {
                let Some(anchor_us) = selected().map(|(_, _, c)| c.timeline_start).min() else {
                    return;
                };
                let buffer = TimelineClipboard {
                    anchor_us,
                    clips: selected().map(|(i, k, c)| (i, k, (**c).clone())).collect(),
                };
                if action == Action::Copy {
                    self.clipboard = buffer;
                    return;
                }
                commands.extend(selected().map(|(_, _, c)| EditCommand::RemoveClip {
                    clip_id: c.id.clone(),
                }));
                replacement = Some(buffer);
                "Cut"
            }
            Action::Delete => {
                commands.extend(selected().map(|(_, _, c)| EditCommand::RemoveClip {
                    clip_id: c.id.clone(),
                }));
                "Delete"
            }
            Action::RippleDelete => {
                let selected_ids: Vec<_> = selected().map(|(_, _, c)| c.id.clone()).collect();
                if selected_ids.is_empty() {
                    return;
                }
                let mut target_set: BTreeSet<ClipId> = selected_ids.iter().cloned().collect();
                if self.link_selection {
                    for id in &selected_ids {
                        if let Some((_, _, clip)) = project.find_clip(id)
                            && let Some(group) = &clip.link_group
                        {
                            for track in &project.timeline.tracks {
                                if track.locked || self.is_track_locked(&track.id) {
                                    continue;
                                }
                                for other in &track.clips {
                                    if other.link_group.as_ref() == Some(group) {
                                        target_set.insert(other.id.clone());
                                    }
                                }
                            }
                        }
                    }
                }
                let targets: Vec<ClipId> = project
                    .timeline
                    .tracks
                    .iter()
                    .flat_map(|track| &track.clips)
                    .filter(|clip| target_set.contains(&clip.id))
                    .map(|clip| clip.id.clone())
                    .collect();
                let Some(first) = targets
                    .first()
                    .and_then(|id| project.find_clip(id))
                    .map(|(_, _, clip)| clip)
                else {
                    return;
                };
                let same_interval = targets.iter().all(|id| {
                    project.find_clip(id).is_some_and(|(_, _, clip)| {
                        clip.timeline_start == first.timeline_start
                            && clip.timeline_end() == first.timeline_end()
                    })
                });
                if same_interval {
                    commands.push(EditCommand::RippleDeleteClips {
                        clip_ids: targets,
                        ripple_scope: RippleScope::AllUnlockedTracks,
                    });
                } else {
                    for clip_id in targets.iter().skip(1) {
                        commands.push(EditCommand::RemoveClip {
                            clip_id: clip_id.clone(),
                        });
                    }
                    commands.push(EditCommand::RippleDelete {
                        clip_id: targets[0].clone(),
                        ripple_scope: RippleScope::AllUnlockedTracks,
                    });
                }
                "Ripple delete"
            }
            Action::Link => {
                let clip_ids: Vec<_> = self.selected_clips.iter().cloned().collect();
                if clip_ids.len() < 2 {
                    self.record_action_warning("Link requires at least two selected clips".into());
                    return;
                }
                commands.push(EditCommand::LinkClips {
                    clip_ids,
                    link_group: None,
                });
                "Link clips"
            }
            Action::Unlink => {
                let clip_ids: Vec<_> = self.selected_clips.iter().cloned().collect();
                if clip_ids.is_empty() {
                    return;
                }
                commands.push(EditCommand::UnlinkClips { clip_ids });
                "Unlink clips"
            }
            Action::ToggleLinkGroup => {
                let clip_ids: Vec<_> = self.selected_clips.iter().cloned().collect();
                if clip_ids.is_empty() {
                    return;
                }
                let first_group = clip_ids
                    .first()
                    .and_then(|id| project.find_clip(id))
                    .and_then(|(_, _, clip)| clip.link_group.clone());
                let all_linked = first_group.is_some()
                    && (clip_ids.len() == 1
                        || clip_ids.iter().all(|id| {
                            project
                                .find_clip(id)
                                .is_some_and(|(_, _, clip)| clip.link_group == first_group)
                        }));
                if all_linked {
                    commands.push(EditCommand::UnlinkClips { clip_ids });
                    "Unlink clips"
                } else if clip_ids.len() >= 2 {
                    commands.push(EditCommand::LinkClips {
                        clip_ids,
                        link_group: None,
                    });
                    "Link clips"
                } else {
                    return;
                }
            }
            Action::Toggle => {
                commands.extend(selected().map(|(_, _, c)| EditCommand::SetProperty {
                    change: PropertyChange::ClipEnabled {
                        clip_id: c.id.clone(),
                        enabled: !c.enabled,
                    },
                }));
                "Enable / disable"
            }
            Action::Paste => {
                let mut ids = BTreeSet::new();
                let mut groups: BTreeMap<kerframe_core::LinkGroupId, kerframe_core::LinkGroupId> =
                    BTreeMap::new();
                let mut source_group_counts: BTreeMap<kerframe_core::LinkGroupId, usize> =
                    BTreeMap::new();
                for (_, _, source) in &self.clipboard.clips {
                    if let Some(group) = &source.link_group {
                        *source_group_counts.entry(group.clone()).or_default() += 1;
                    }
                }
                for (n, (index, kind, source)) in self.clipboard.clips.iter().enumerate() {
                    let Some(t) = project
                        .timeline
                        .tracks
                        .get(*index)
                        .filter(|t| t.kind == *kind)
                    else {
                        self.record_action_error("Paste needs matching tracks".into());
                        return;
                    };
                    let mut c = source.clone();
                    let Some(start) =
                        now.checked_add(source.timeline_start - self.clipboard.anchor_us)
                    else {
                        self.record_action_error("Paste exceeds timeline".into());
                        return;
                    };
                    c.timeline_start = start;
                    c.id = self.engine.fresh_clip_id(&format!("paste_{n}"));
                    ids.insert(c.id.clone());
                    for (j, e) in c.effects.iter_mut().enumerate() {
                        e.id = self
                            .engine
                            .fresh_effect_id(&format!("{}_fx_{j}", c.id.as_str()));
                    }
                    c.audio.crossfade_out = None;
                    c.link_group = source.link_group.as_ref().and_then(|g| {
                        if source_group_counts.get(g).copied().unwrap_or(0) < 2 {
                            return None;
                        }
                        if let Some(existing) = groups.get(g) {
                            return Some(existing.clone());
                        }
                        let fresh = self.engine.fresh_link_group_id(&format!("paste_{n}_link"));
                        groups.insert(g.clone(), fresh.clone());
                        Some(fresh)
                    });
                    commands.push(EditCommand::OverwriteClip {
                        track_id: t.id.clone(),
                        clip: Box::new(c),
                    });
                }
                next_selection = Some(ids);
                "Paste"
            }
        };
        let deleted = if action == Action::Delete {
            commands
                .iter()
                .filter(|c| matches!(c, EditCommand::RemoveClip { .. }))
                .count()
        } else {
            0
        };
        if !commands.is_empty()
            && self
                .apply_transaction(Transaction::new(label, EditSource::Human, commands))
                .is_ok()
        {
            if deleted > 1 {
                self.notify_bulk_delete(deleted);
            }
            if let Some(b) = replacement {
                self.clipboard = b;
            }
            if let Some(ids) = next_selection {
                self.selected_clips = ids;
            }
        }
    }
}

impl App {
    fn commit_gizmo_edit(&mut self, edit: &GizmoEdit) -> bool {
        if edit.snapshot_id != self.snapshot.identity() || edit.revision != self.snapshot.revision()
        {
            return false;
        }
        let project = self.snapshot.project();
        let Some((track, _, clip)) = project.find_clip(&edit.clip_id) else {
            return false;
        };
        if track.locked {
            return false;
        }
        let global_time = clip
            .timeline_start
            .saturating_add(edit.local_time_us)
            .max(0);
        let snapped_global = crate::player::overlay::canonical_playhead_us(project, global_time);
        let local_time = (snapped_global - clip.timeline_start).clamp(0, clip.duration);
        let clip_id = edit.clip_id.clone();
        let (commands, label) = match &edit.value {
            GizmoEditValue::Crop(value) => (
                vec![EditCommand::SetProperty {
                    change: PropertyChange::Crop {
                        clip_id,
                        value: *value,
                    },
                }],
                "Crop clip",
            ),
            GizmoEditValue::Position(value) => {
                let animation = &clip.transform.position;
                if animation.sample(local_time) == *value && !animation.is_keyframed() {
                    return false;
                }
                let commands = match animation {
                    Animated::Static(_) => vec![EditCommand::SetProperty {
                        change: PropertyChange::TransformPosition {
                            clip_id,
                            value: *value,
                        },
                    }],
                    Animated::Keyframed(keyframes) => {
                        let existing = keyframes
                            .iter()
                            .find(|key| key.time_us == local_time)
                            .map(|key| key.interpolation);
                        keyframe_commands(
                            &clip_id,
                            AnimatedProperty::TransformPosition,
                            existing,
                            local_time,
                            AnimatedValue::Vec2(*value),
                        )
                    }
                };
                (commands, "Move clip")
            }
            GizmoEditValue::Scale(value) => {
                let animation = &clip.transform.scale;
                if !animation.is_keyframed() && animation.sample(local_time) == *value {
                    return false;
                }
                let commands = match animation {
                    Animated::Static(_) => vec![EditCommand::SetProperty {
                        change: PropertyChange::TransformScale {
                            clip_id,
                            value: *value,
                        },
                    }],
                    Animated::Keyframed(keyframes) => {
                        let existing = keyframes
                            .iter()
                            .find(|key| key.time_us == local_time)
                            .map(|key| key.interpolation);
                        keyframe_commands(
                            &clip_id,
                            AnimatedProperty::TransformScale,
                            existing,
                            local_time,
                            AnimatedValue::Float(*value),
                        )
                    }
                };
                (commands, "Scale clip")
            }
            GizmoEditValue::Rotation(value) => {
                let animation = &clip.transform.rotation;
                if !animation.is_keyframed() && animation.sample(local_time) == *value {
                    return false;
                }
                let commands = match animation {
                    Animated::Static(_) => vec![EditCommand::SetProperty {
                        change: PropertyChange::TransformRotation {
                            clip_id,
                            value: *value,
                        },
                    }],
                    Animated::Keyframed(keyframes) => {
                        let existing = keyframes
                            .iter()
                            .find(|key| key.time_us == local_time)
                            .map(|key| key.interpolation);
                        keyframe_commands(
                            &clip_id,
                            AnimatedProperty::TransformRotation,
                            existing,
                            local_time,
                            AnimatedValue::Float(*value),
                        )
                    }
                };
                (commands, "Rotate clip")
            }
        };
        if commands.is_empty() {
            return false;
        }
        self.apply_gesture_transaction(Transaction::new(label, EditSource::Human, commands))
            .is_ok()
    }

    /// Opens the modal Settings window and starts background discovery tasks.
    pub fn open_settings(&mut self) -> Task<Message> {
        self.update(Message::Settings(SettingsMessage::Open))
    }

    pub(crate) fn update(&mut self, message: Message) -> Task<Message> {
        let was_hidden = self.toast_hidden();
        if matches!(
            message,
            Message::Settings(SettingsMessage::Open)
                | Message::OpenProjectSettings
                | Message::CloseRequested
        ) {
            self.palette.close();
        }
        let task = self.handle_message(message);
        if was_hidden != self.toast_hidden() {
            self.handle_toast_visibility(was_hidden);
        }
        #[cfg(target_os = "macos")]
        macos::set_dirty(self.is_project_dirty());
        task
    }

    fn handle_message(&mut self, message: Message) -> Task<Message> {
        if matches!(message, Message::Action(Action::Close))
            && !self.toast_hidden()
            && self.inspector.cancel_active_input()
        {
            return Task::none();
        }
        if matches!(message, Message::Action(Action::Close))
            && self.selected_clips.is_empty()
            && !self.toast_hidden()
            && !self.edit_input_blocked()
            && self.active_menu.is_none()
            && self.menu.is_none()
            && self.panel_menu.is_none()
            && self.media_menu.is_none()
            && self.gap_menu.is_none()
            && self.marker_menu.is_none()
            && self.bin_rename.is_none()
            && !self.browser.options_open()
            && self
                .notice
                .as_ref()
                .is_some_and(|t| matches!(t.lifetime, ToastLifetime::Persistent))
        {
            self.dismiss_toast(self.notice_id);
            return Task::none();
        }
        if self.settings_modal.is_some() && !matches!(message, Message::Settings(_)) {
            if matches!(message, Message::Action(Action::Close)) {
                return self.handle_settings_message(SettingsMessage::Close);
            }
            let background_event = matches!(
                &message,
                Message::Browser(_)
                    | Message::TransportEvent(_)
                    | Message::TransportStatus
                    | Message::PreviewInitialized
                    | Message::PlaybackInitialized
                    | Message::TimelineMediaReady
                    | Message::DismissToast(_)
                    | Message::ToastHover(..)
                    | Message::ToastAction(_)
                    | Message::SummaryCopied
                    | Message::Revealed(_)
                    | Message::DismissActionError
                    | Message::Frame
                    | Message::ColorSpaceChecked { .. }
                    | Message::WindowOpened(_)
                    | Message::WindowResized(_)
                    | Message::WindowScaleFactor(_)
                    | Message::SystemFontsScan
                    | Message::SystemFontsLoaded
                    | Message::DeviceLost(_)
                    | Message::DiagnosticsFinished(_)
                    | Message::CloseRequested
            );
            if !background_event {
                return Task::none();
            }
        }
        if !matches!(
            message,
            Message::Browser(..)
                | Message::TransportEvent(_)
                | Message::TransportStatus
                | Message::PreviewInitialized
                | Message::PlaybackInitialized
                | Message::TimelineMediaReady
                | Message::DismissToast(_)
                | Message::ToastHover(..)
                | Message::ToastAction(_)
                | Message::SummaryCopied
                | Message::Revealed(_)
                | Message::DismissActionError
                | Message::Frame
                | Message::ColorSpaceChecked { .. }
                | Message::WindowOpened(_)
                | Message::WindowResized(_)
                | Message::WindowScaleFactor(_)
                | Message::SystemFontsScan
                | Message::SystemFontsLoaded
                | Message::TopMenuCursor(_)
                | Message::SubmenuGraceElapsed { .. }
        ) {
            self.browser.set_options_closed();
        }
        if matches!(message, Message::Action(Action::Close))
            && self
                .active_interactive_edit()
                .is_some_and(|edit| edit.kind == crate::preview_control::InteractiveEditKind::Gizmo)
        {
            self.preview_controller.cancel_interactions(true);
            return Task::none();
        }
        if matches!(message, Message::Action(Action::Close)) && self.active_menu.is_some() {
            self.dismiss_top_menu();
            return Task::none();
        }
        if self.active_menu.is_some()
            && matches!(
                message,
                Message::NewProject
                    | Message::OpenProject
                    | Message::RequestSave
                    | Message::RequestSaveAs
                    | Message::OpenLogs
                    | Message::ExportDiagnostics
                    | Message::OpenProjectSettings
                    | Message::OpenRecent(_)
                    | Message::Action(_)
                    | Message::Undo
                    | Message::Redo
                    | Message::TogglePanel(_)
                    | Message::SetPreviewScale(_)
                    | Message::ResetLayout
            )
        {
            self.close_top_menu();
        }
        if matches!(
            message,
            Message::Select(_)
                | Message::SelectToggle(_)
                | Message::SelectRange(_)
                | Message::SelectMany(..)
                | Message::SetInspectorTab(_)
        ) {
            super::inspector::reset_inspector_editing(self);
        }
        if matches!(
            message,
            Message::Action(_)
                | Message::Edit(..)
                | Message::MoveClips(..)
                | Message::MoveClipToNewTrack { .. }
                | Message::AddTrack(_)
                | Message::SplitClip { .. }
                | Message::SplitClipSingle { .. }
                | Message::Property(_)
                | Message::AddMarkerAt(_)
                | Message::MarkerMenu(..)
                | Message::SetMarkerColor(..)
        ) {
            self.menu = None;
            self.gap_menu = None;
            self.marker_menu = None;
        }
        let was_renaming = self.rename_active();
        let keep_rename = match &message {
            Message::Rename(..) | Message::RenameFocus { .. } => true,
            Message::Property(change) => matches!(**change, PropertyChange::TrackName { .. }),
            Message::Undo | Message::Redo => true,
            Message::Menu(..)
            | Message::GapMenu(..)
            | Message::BeginRename(_)
            | Message::Edit(..)
            | Message::MoveClips(..)
            | Message::MoveClipToNewTrack { .. }
            | Message::Select(_)
            | Message::SelectToggle(_)
            | Message::SelectRange(_)
            | Message::SelectMany(..)
            | Message::AddTrack(_)
            | Message::SplitClip { .. }
            | Message::SplitClipSingle { .. }
            | Message::MoveClip { .. } => false,
            _ => true,
        };
        if !keep_rename {
            self.clear_rename_state();
        }
        match message {
            Message::Palette(event) => self.palette_event(event, Self::handle_message),
            Message::Settings(settings_message) => self.handle_settings_message(settings_message),
            Message::Browser(event) => self.browser_event(event),
            Message::Action(a) => {
                if a == Action::Close {
                    self.browser.clear_drag();
                }
                if matches!(a, Action::In | Action::Out)
                    && self
                        .browser
                        .mark_active_source_in_out(a, self.transport.playhead_us())
                {
                    return Task::none();
                }
                if a == Action::ExportStill {
                    self.clear_rename_state();
                    return self.export_still_frame();
                }
                if a == Action::Close {
                    self.clear_rename_state();
                    self.action(a);
                    if was_renaming {
                        return iced::advanced::widget::operate(
                            iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                        );
                    }
                } else if !self.edit_input_blocked() {
                    self.action(a);
                }
                Task::none()
            }
            Message::Menu(point, c, t, time) => {
                self.clear_rename_state();
                self.gap_menu = None;
                self.marker_menu = None;
                if let Some(id) = &c
                    && !self.selected_clips.contains(id)
                {
                    self.selected_clips = BTreeSet::from([id.clone()]);
                    self.selection_anchor = Some(id.clone());
                    self.clear_timeline_caches();
                } else if let Some(id) = &c {
                    self.selection_anchor = Some(id.clone());
                }
                self.menu = Some((point, c, t, time));
                if was_renaming {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::GapMenu(point, track, time) => {
                self.clear_rename_state();
                self.menu = None;
                self.marker_menu = None;
                self.gap_menu = Some((point, track, time));
                if was_renaming {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::AddMarkerAt(time_us) => {
                self.menu = None;
                self.gap_menu = None;
                self.marker_menu = None;
                let marker = Marker {
                    id: self.engine.fresh_marker_id("marker"),
                    time_us: time_us.max(0),
                    name: next_marker_name(self.snapshot.project()),
                    color: None,
                };
                let _ = self.apply_transaction(Transaction::new(
                    "Add marker",
                    EditSource::Human,
                    vec![EditCommand::AddMarker { marker }],
                ));
                Task::none()
            }
            Message::MarkerMenu(point, marker_id) => {
                let had_rename_focus = was_renaming || self.marker_rename.is_some();
                self.clear_rename_state();
                self.marker_rename = None;
                self.menu = None;
                self.gap_menu = None;
                self.media_menu = None;
                self.panel_menu = None;
                self.close_top_menu();
                self.marker_menu = Some((point, marker_id));
                if had_rename_focus {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::BeginRenameMarker(marker_id) => {
                self.marker_menu = None;
                self.marker_rename = self
                    .snapshot
                    .project()
                    .find_marker(&marker_id)
                    .map(|(_, marker)| (marker_id, marker.name.clone()));
                self.menu = None;
                if self.marker_rename.is_some() {
                    let id = iced::widget::Id::from("marker-rename");
                    return Task::batch([
                        iced::widget::operation::focus(id.clone()),
                        iced::widget::operation::select_all(id),
                    ]);
                }
                Task::none()
            }
            Message::MarkerRenameInput(value) => {
                if let Some((_, current)) = self.marker_rename.as_mut() {
                    *current = value;
                }
                Task::none()
            }
            Message::CommitMarkerRename => {
                if let Some((marker_id, name)) = self.marker_rename.take() {
                    let unchanged = self
                        .snapshot
                        .project()
                        .find_marker(&marker_id)
                        .is_some_and(|(_, marker)| marker.name == name);
                    if !unchanged {
                        let _ = self.apply_transaction(Transaction::new(
                            "Rename marker",
                            EditSource::Human,
                            vec![EditCommand::SetMarkerLabel { marker_id, name }],
                        ));
                    }
                }
                Task::none()
            }
            Message::CancelMarkerRename => {
                self.marker_rename = None;
                Task::none()
            }
            Message::SetMarkerColor(marker_id, color) => {
                self.marker_menu = None;
                let unchanged = self
                    .snapshot
                    .project()
                    .find_marker(&marker_id)
                    .is_some_and(|(_, marker)| marker.color == color);
                if !unchanged {
                    let _ = self.apply_transaction(Transaction::new(
                        "Marker color",
                        EditSource::Human,
                        vec![EditCommand::SetMarkerColor { marker_id, color }],
                    ));
                }
                Task::none()
            }
            Message::ShuttleForward | Message::ShuttleReverse => {
                if self.edit_input_blocked() || self.browser.active_source_is_still() {
                    return Task::none();
                }
                let forward = matches!(message, Message::ShuttleForward);
                self.reset_scrub();
                let rate = next_shuttle_rate(
                    self.transport.playback_rate(),
                    self.transport.is_playing(),
                    forward,
                );
                self.preview_controller.shuttle(rate);
                self.browser.wake_cards_workers();
                Task::none()
            }
            Message::ShuttleStop => {
                if self.edit_input_blocked() {
                    return Task::none();
                }
                self.reset_scrub();
                self.preview_controller.shuttle(ShuttleRate::PAUSED);
                if !self.transport.is_playing() {
                    self.browser
                        .sync_active_source_to_playhead(self.transport.playhead_us());
                }
                Task::none()
            }

            Message::Select(id) => {
                self.select_single(id);
                Task::none()
            }
            Message::SelectToggle(id) => {
                self.toggle_clip_selection(id);
                Task::none()
            }
            Message::SelectRange(id) => {
                self.select_clip_range(id);
                Task::none()
            }
            Message::SelectMany(ids, additive) => {
                self.select_box(ids, additive);
                Task::none()
            }
            Message::Edit(i, r, c) => {
                if self.snapshot.identity() == i
                    && self.snapshot.revision() == r
                    && !marker_command_is_noop(self.snapshot.project(), &c)
                {
                    let label = edit_command_label(&c);
                    let _ = self.apply_gesture_transaction(Transaction::new(
                        label,
                        EditSource::Human,
                        vec![*c],
                    ));
                }
                Task::none()
            }
            Message::MoveClips(snapshot_id, revision, commands) => {
                if snapshot_id == self.snapshot.identity()
                    && revision == self.snapshot.revision()
                    && !commands.is_empty()
                {
                    let label = if commands
                        .iter()
                        .all(|command| matches!(command, EditCommand::TrimClip { .. }))
                    {
                        "Trim clip"
                    } else if commands.iter().all(|command| {
                        matches!(
                            command,
                            EditCommand::RippleTrimClip { .. }
                                | EditCommand::RippleTrimClips { .. }
                        )
                    }) {
                        "Ripple trim"
                    } else {
                        "Move clips"
                    };
                    if self
                        .apply_gesture_transaction(Transaction::new(
                            label,
                            EditSource::Human,
                            commands,
                        ))
                        .is_err()
                    {
                        self.preview_controller.cancel_interactions(true);
                    }
                }
                Task::none()
            }
            Message::SetTrackHeight { track_id, height } => {
                let _ = self.set_track_height(track_id, height);
                Task::none()
            }
            Message::ToggleLoop => {
                self.transport.toggle_loop();
                Task::none()
            }
            Message::Rename(id, name) => {
                self.rename = Some((id, name));
                Task::none()
            }
            Message::RenameFocus { track_id, focused } => {
                if focused {
                    let Some((_, track)) = self.snapshot.project().find_track(&track_id) else {
                        return Task::none();
                    };
                    if self.rename.as_ref().is_none_or(|(id, _)| id != &track_id) {
                        self.rename = Some((track_id.clone(), track.name.clone()));
                    }
                    self.rename_focus = Some(track_id);
                } else if self.rename_focus.as_ref() == Some(&track_id)
                    || self.rename.as_ref().is_some_and(|(id, _)| id == &track_id)
                {
                    self.clear_rename_state();
                }
                Task::none()
            }
            Message::BeginRename(track_id) => {
                let Some((_, track)) = self.snapshot.project().find_track(&track_id) else {
                    return Task::none();
                };
                let name = track.name.clone();
                let input_id = headers::track_name_input_id(&track_id);
                self.rename = Some((track_id.clone(), name));
                self.rename_focus = Some(track_id);
                self.menu = None;
                Task::batch([
                    iced::widget::operation::focus(input_id.clone()),
                    iced::widget::operation::select_all(input_id),
                ])
            }
            Message::CommitTrackGain { track_id, gain_db } => {
                let result = self.apply_gesture_transaction(Transaction::new(
                    "Track gain",
                    EditSource::Human,
                    vec![EditCommand::SetProperty {
                        change: PropertyChange::TrackGain { track_id, gain_db },
                    }],
                ));
                if result.is_err() {
                    self.transport.clear_track_gain_preview();
                }
                Task::none()
            }
            Message::Property(change) => {
                let is_track_name = matches!(*change, PropertyChange::TrackName { .. });
                let result = self.apply_transaction(Transaction::new(
                    "Track settings",
                    EditSource::Human,
                    vec![EditCommand::SetProperty { change: *change }],
                ));
                if is_track_name && result.is_ok() {
                    self.clear_rename_state();
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::AddTrack(kind) => {
                let (base, name) = match kind {
                    TrackKind::Video => ("track_video", "Video"),
                    TrackKind::Audio => ("track_audio", "Audio"),
                    TrackKind::OverlayText => ("track_text", "Text"),
                };
                let track = Track::new(self.engine.fresh_track_id(base), kind, name);
                let _ = self.apply_transaction(Transaction::new(
                    "Add track",
                    EditSource::Human,
                    vec![EditCommand::AddTrack { track }],
                ));
                Task::none()
            }

            Message::WindowOpened(window) => {
                let since_start_ms = crate::gpu_runtime::since_start_ms();
                let metrics = iced::window::size(window).then(move |size| {
                    iced::window::scale_factor(window).map(move |scale_factor| {
                        tracing::info!(
                            since_start_ms,
                            width = size.width,
                            height = size.height,
                            scale_factor,
                            "window_opened"
                        );
                        Message::WindowScaleFactor(scale_factor)
                    })
                });
                self.window = Some(window);
                self.color_space_attempts = 0;
                if !cfg!(target_os = "macos") {
                    self.srgb_configured = true;
                    return metrics;
                }
                self.srgb_configured = false;
                self.color_space_attempts = 1;
                Task::batch([
                    metrics,
                    macos::configure_window_task(window)
                        .map(move |applied| Message::ColorSpaceChecked { window, applied }),
                ])
            }
            Message::Frame => {
                if !cfg!(target_os = "macos") || self.srgb_configured {
                    return Task::none();
                }
                if self.color_space_attempts >= MAX_COLOR_SPACE_ATTEMPTS {
                    return Task::none();
                }
                self.color_space_attempts = self.color_space_attempts.saturating_add(1);
                match self.window {
                    Some(window) => macos::configure_window_task(window)
                        .map(move |applied| Message::ColorSpaceChecked { window, applied }),
                    None => Task::none(),
                }
            }
            Message::ColorSpaceChecked { window, applied } => {
                if self.window == Some(window) && applied {
                    self.srgb_configured = true;
                } else if self.window == Some(window)
                    && self.color_space_attempts >= MAX_COLOR_SPACE_ATTEMPTS
                {
                    tracing::warn!(
                        "could not configure CAMetalLayer sRGB before first-present budget"
                    );
                }
                Task::none()
            }
            Message::TogglePlayback | Message::StepFrame(_)
                if self.browser.active_source_is_still() =>
            {
                Task::none()
            }
            Message::TogglePlayback => {
                if self.active_interactive_edit().is_some_and(|edit| {
                    edit.kind == crate::preview_control::InteractiveEditKind::Gizmo
                }) && !self.transport.is_playing()
                {
                    self.preview_controller.cancel_interactions(true);
                }
                self.reset_scrub();
                self.preview_controller.toggle_playback();
                self.browser.wake_cards_workers();
                if !self.transport.is_playing() {
                    self.browser
                        .sync_active_source_to_playhead(self.transport.playhead_us());
                }
                Task::none()
            }
            Message::DeviceLost(info) => {
                if self.device_lost_handled {
                    return Task::none();
                }
                self.device_lost_handled = true;
                self.device_lost_monitor.acknowledge(&info);
                tracing::error!(
                    reason = %info.reason,
                    message = %info.message,
                    "UI GPU device lost; requesting recovery dump and controlled restart"
                );
                self.preview = None;
                self.preview_controller.set_backend(None);
                self.preview_error = Some(format!("GPU device lost: {}", info.message));
                if let Some(handler) = self.device_lost_handler.take() {
                    handler(&info);
                }
                iced::exit()
            }
            Message::Seek(time_us) => {
                self.preview_controller.programmatic_seek(time_us);
                Task::none()
            }
            Message::StepFrame(delta) => {
                if self.browser.active_source_exists() {
                    return self.browser_event(browser::Event::StepSource(delta));
                }
                self.reset_scrub();
                self.transport.pause();
                let current_us = self.transport.playhead_us();
                let fps = self.snapshot.project().canvas.fps;
                let current_frame = fps.us_to_rounded_frame_floor(current_us);
                let target_frame = current_frame.saturating_add(delta).max(0);
                let target_us = fps.frame_to_us_round(target_frame);
                self.transport.seek(target_us);
                self.submit_preview_request();
                Task::none()
            }
            Message::SetPreviewScale(scale) => {
                if self.preview_scale != scale || self.preview_controller.is_interactive_scrub() {
                    self.reset_scrub();
                    self.preview_scale = scale;
                    self.preview_controller.set_preview_scale(scale);
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::TransportEvent(event) => {
                let ended = matches!(event.event, kerframe_audio::PlaybackEvent::EndOfInput);
                let refresh = self.transport.apply_transport_event(event);
                if refresh
                    && ended
                    && !self.transport.is_playing()
                    && let Some(pos) = self.browser.park_active_source_at_last_frame()
                {
                    self.transport.seek(pos);
                    self.browser.wake_cards_workers();
                }
                if refresh {
                    self.reset_scrub();
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::TransportStatus => Task::none(),
            Message::PreviewInitialized => {
                self.install_preview_result();
                Task::none()
            }
            Message::PlaybackInitialized => {
                self.install_playback_result();
                Task::none()
            }
            Message::Undo => {
                if !self.rename_active() {
                    self.clear_rename_state();
                    let _ = self.undo();
                }
                Task::none()
            }
            Message::Redo => {
                if !self.rename_active() {
                    self.clear_rename_state();
                    let _ = self.redo();
                }
                Task::none()
            }
            Message::SetTimelineTool(tool) => {
                self.set_timeline_tool(tool);
                Task::none()
            }
            Message::DismissToast(id) => {
                self.dismiss_toast(id);
                Task::none()
            }
            Message::ToastHover(id, h) => {
                self.update_toast_hover(id, h);
                Task::none()
            }
            Message::ToastAction(id) => self.run_toast_action(id),
            Message::SummaryCopied => {
                self.notify_copied();
                Task::none()
            }
            Message::Revealed(result) => {
                if let Err(err) = result {
                    self.record_action_error(err);
                }
                Task::none()
            }
            Message::DismissActionError => {
                self.dismiss_toast(self.notice_id);
                self.action_error = None;
                Task::none()
            }
            Message::TimelineZoomIn => {
                let _ = self.zoom_timeline(ZOOM_BUTTON_FACTOR);
                Task::none()
            }
            Message::TimelineZoomOut => {
                let _ = self.zoom_timeline(1.0 / ZOOM_BUTTON_FACTOR);
                Task::none()
            }
            Message::TimelineFit => {
                self.fit_timeline();
                Task::none()
            }
            Message::TimelineWheel { delta, x, width } => {
                let (dx, factor) = crate::timeline::wheel_parameters(delta);
                let bound = timeline_bound_us(self.snapshot.project());
                self.set_timeline_view(self.timeline_view.wheel(dx, factor, x, width, bound));
                Task::none()
            }
            Message::SplitClip { clip_id, at_us } => {
                let project = self.snapshot.project();
                let Some((track, _, clip)) = project.find_clip(&clip_id) else {
                    return Task::none();
                };
                if track.locked || self.is_track_locked(&track.id) {
                    return Task::none();
                }
                let mut commands = vec![EditCommand::SplitClip {
                    clip_id: clip_id.clone(),
                    at_us,
                }];
                if self.link_selection
                    && let Some(group) = clip.link_group.clone()
                {
                    for other_track in &project.timeline.tracks {
                        if other_track.locked || self.is_track_locked(&other_track.id) {
                            continue;
                        }
                        for other in &other_track.clips {
                            if other.id != clip_id
                                && other.link_group.as_ref() == Some(&group)
                                && other.timeline_start < at_us
                                && at_us < other.timeline_end()
                            {
                                commands.push(EditCommand::SplitClip {
                                    clip_id: other.id.clone(),
                                    at_us,
                                });
                            }
                        }
                    }
                }
                let transaction = Transaction::new("Razor split", EditSource::Human, commands);
                let _ = self.apply_transaction(transaction);
                Task::none()
            }
            Message::SplitClipSingle { clip_id, at_us } => {
                if let Some((track, _, _)) = self.snapshot.project().find_clip(&clip_id)
                    && self.is_track_locked(&track.id)
                {
                    return Task::none();
                }
                let transaction = Transaction::new(
                    "Razor split",
                    EditSource::Human,
                    vec![EditCommand::SplitClip { clip_id, at_us }],
                );
                let _ = self.apply_transaction(transaction);
                Task::none()
            }
            Message::MoveClip {
                snapshot_id,
                clip_id,
                target_track_id,
                timeline_start,
            } => {
                if snapshot_id == self.snapshot.identity()
                    && self.timeline_tool == TimelineTool::Move
                {
                    self.reset_scrub();
                    self.commit_clip_move(clip_id, target_track_id, timeline_start);
                }
                Task::none()
            }
            Message::MoveClipToNewTrack {
                snapshot_id,
                revision,
                clip_id,
                kind,
                timeline_start,
            } => {
                if snapshot_id == self.snapshot.identity()
                    && revision == self.snapshot.revision()
                    && self.timeline_tool == TimelineTool::Move
                {
                    self.reset_scrub();
                    let source_track = self
                        .snapshot
                        .project()
                        .find_clip(&clip_id)
                        .map(|(track, _, _)| track.id.clone());
                    if let Some(source_track) = source_track
                        && !self.is_track_locked(&source_track)
                    {
                        let (base, name) = match kind {
                            TrackKind::Video => ("track_video", "Video"),
                            TrackKind::Audio => ("track_audio", "Audio"),
                            TrackKind::OverlayText => ("track_text", "Text"),
                        };
                        let track = Track::new(self.engine.fresh_track_id(base), kind, name);
                        let target_track_id = track.id.clone();
                        let transaction = Transaction::new(
                            "Move clip to new track",
                            EditSource::Human,
                            vec![
                                EditCommand::AddTrack { track },
                                EditCommand::MoveClip {
                                    clip_id,
                                    target_track_id,
                                    timeline_start,
                                },
                            ],
                        );
                        if self.apply_gesture_transaction(transaction).is_err() {
                            self.preview_controller.cancel_interactions(true);
                        }
                    } else {
                        self.preview_controller.cancel_interactions(true);
                    }
                }
                Task::none()
            }
            Message::TimelineBounds { width, height } => {
                self.timeline_bounds = (width, height);
                self.sync_timeline_media();
                Task::none()
            }
            Message::TimelineMediaReady => {
                if self.timeline_media.drain_ready_events() == Some(true) && self.notice.is_none() {
                    self.notify("Waveform ready".into(), None);
                }
                self.sync_timeline_media();
                Task::none()
            }
            Message::SetTheme(theme_id) => {
                let _ = self.set_theme(&theme_id);
                Task::none()
            }
            Message::SystemFontsScan => {
                if !self.system_fonts_scan_started {
                    self.system_fonts_scan_started = true;
                    self.system_fonts.start();
                }
                Task::none()
            }
            Message::SystemFontsLoaded => {
                if !self.system_fonts_reloaded {
                    self.system_fonts_reloaded = true;
                    self.clear_timeline_caches();
                    self.timeline_label_cache.clear();
                    *self.timeline_key.borrow_mut() = None;
                }
                Task::none()
            }
            Message::NewProject => self.request_destructive(DestructiveIntent::NewProject),
            Message::OpenProject => self.request_destructive(DestructiveIntent::Open),
            Message::OpenRecent(path) => {
                self.request_destructive(DestructiveIntent::OpenRecent(path))
            }
            Message::RequestSave => self.request_save(),
            Message::RequestSaveAs => self.request_save_as(),
            Message::OpenLogs | Message::ExportDiagnostics => {
                self.begin_diagnostics(matches!(message, Message::OpenLogs))
            }
            Message::DiagnosticsFinished(result) => {
                let status = match &result {
                    Ok(Some(path)) => format!("Diagnostic bundle saved: {}", path.display()),
                    Ok(None) => "Diagnostics action finished.".to_owned(),
                    Err(error) => format!("Diagnostics failed: {error}"),
                };
                match result {
                    Ok(Some(path)) => self.notify("Diagnostic bundle saved".to_owned(), Some(path)),
                    Ok(None) => {}
                    Err(error) => self.record_action_error(error),
                }
                if let Some(state) = self.settings_modal.as_mut() {
                    state.status = Some(status);
                }
                Task::none()
            }
            Message::OpenProjectSettings => {
                self.open_project_settings();
                Task::none()
            }
            Message::ProjectSettingsInput(field, value) => {
                self.project_settings_input(field, value);
                Task::none()
            }
            Message::DismissWelcome => {
                self.show_welcome = false;
                Task::none()
            }
            Message::Fps(label) => {
                if let Some(d) = self.project_settings.as_mut() {
                    d.custom = label == "Custom";
                    if let Some((_, n, k)) = panels::FPS.iter().find(|v| v.0 == label) {
                        d.fps_num = n.to_string();
                        d.fps_den = k.to_string();
                    }
                }
                Task::none()
            }
            Message::ProjectSettingsAspect(preset) => {
                self.project_settings_aspect(preset);
                Task::none()
            }
            Message::ApplyProjectSettings => {
                self.apply_project_settings();
                Task::none()
            }
            Message::CancelProjectSettings => {
                self.project_settings = None;
                Task::none()
            }
            Message::UnsavedDecision(decision) => self.apply_unsaved_decision(decision),
            Message::SavePickFinished { token, path } => self.handle_save_pick(token, path),
            Message::OpenPickFinished { token, path } => self.handle_open_pick(token, path),
            Message::SaveFinished {
                token,
                path,
                project,
                result,
            } => self.handle_save_finished(token, path, project, result),
            Message::OpenFinished {
                token,
                path,
                result,
            } => self.handle_open_finished(token, path, result),
            Message::CloseRequested => self.request_destructive(DestructiveIntent::CloseWindow),
            Message::WindowResized(size) => {
                self.viewport_size = size;
                if let Some(state) = self.settings_modal.as_mut() {
                    state.fit_to_window(&self.tokens, self.viewport_size);
                }
                match self.window {
                    Some(window) => {
                        iced::window::scale_factor(window).map(Message::WindowScaleFactor)
                    }
                    None => Task::none(),
                }
            }
            Message::WindowScaleFactor(scale_factor) => {
                if scale_factor.is_finite() && scale_factor > 0.0 {
                    self.window_scale_factor = scale_factor;
                }
                Task::none()
            }
            Message::TogglePanel(kind) => {
                match kind {
                    PanelKind::Left => self.layout.left_collapsed = !self.layout.left_collapsed,
                    PanelKind::Inspector => {
                        self.layout.inspector_collapsed = !self.layout.inspector_collapsed;
                    }
                    PanelKind::Timeline => {
                        self.layout.timeline_collapsed = !self.layout.timeline_collapsed;
                    }
                }
                self.schedule_layout_save();
                Task::none()
            }
            Message::SplitterCommitted(kind, size) => {
                self.commit_splitter(kind, size);
                Task::none()
            }
            Message::SetLeftTab(tab) => {
                let mut refresh = Task::none();
                if self.layout.active_left_tab != tab {
                    self.browser.clear_drag();
                    self.layout.active_left_tab = tab;
                    self.schedule_layout_save();
                    if tab == LeftTab::Explorer && self.browser.has_dir() {
                        let path = self.browser.dir_path();
                        refresh = self.browser_event(browser::Event::Refresh(path));
                    }
                }
                refresh
            }
            Message::SetInspectorTab(tab) => {
                if self.layout.active_inspector_tab != tab {
                    self.layout.active_inspector_tab = tab;
                    self.schedule_layout_save();
                }
                Task::none()
            }
            Message::PanelMenu(point, kind) => {
                self.menu = None;
                self.gap_menu = None;
                self.close_top_menu();
                self.panel_menu = Some((point, kind));
                Task::none()
            }
            Message::TopMenu(menu) => {
                self.toggle_top_menu(menu);
                Task::none()
            }
            Message::TopMenuHover(menu) => {
                self.hover_top_menu(menu);
                Task::none()
            }
            Message::TopMenuCursor(point) => self.handle_top_menu_cursor(point),
            Message::SubmenuGraceElapsed { generation } => {
                self.handle_submenu_grace_elapsed(generation);
                Task::none()
            }
            Message::CloseTopMenu => {
                self.close_top_menu();
                Task::none()
            }
            Message::SplitSelected => {
                if let Some(clip_id) = self.primary_selected_clip() {
                    self.update(Message::SplitClip {
                        clip_id,
                        at_us: self.transport.playhead_us(),
                    })
                } else {
                    Task::none()
                }
            }
            Message::ToggleLink => {
                self.link_selection = !self.link_selection;
                Task::none()
            }
            Message::ToggleSafe => {
                if !self.browser.is_active() {
                    let next = self.viewport_display.safe_zones.next();
                    self.set_safe_zone_mode(next);
                }
                Task::none()
            }
            Message::SetSafeZoneMode(mode) => {
                if !self.browser.is_active() {
                    self.set_safe_zone_mode(mode);
                }
                Task::none()
            }
            Message::ToggleBypassAllFx => {
                if !self.browser.is_active() {
                    self.toggle_bypass_all_fx();
                }
                Task::none()
            }
            Message::SetClipFit(mode) => {
                if !self.browser.is_active() {
                    let _ = self.set_clip_fit(mode);
                }
                Task::none()
            }
            Message::CommitGizmoEdit(edit) => {
                let _ = self.commit_gizmo_edit(&edit);
                Task::none()
            }
            Message::ToggleZoom => {
                self.native_zoom = !self.native_zoom;
                Task::none()
            }
            Message::ToggleSnap => {
                self.snap_enabled = !self.snap_enabled;
                Task::none()
            }
            Message::OpenRecentMenu => {
                self.menu = None;
                self.gap_menu = None;
                self.panel_menu = None;
                self.open_recent_submenu_at(self.cursor_pos);
                Task::none()
            }
            Message::ResetLayout => {
                self.panel_menu = None;
                self.reset_layout();
                Task::none()
            }
            Message::FileDropped(path) => self.handle_file_dropped(path),
            Message::ImportCompleted {
                generation,
                path,
                destination,
                result,
            } => self.handle_import_finished(generation, &path, *result, &destination),
            #[cfg(test)]
            Message::ImportFinished {
                generation,
                path,
                result,
            } => self.handle_import_finished(
                generation,
                &path,
                result,
                &crate::app::import_contract::Destination::Timeline(
                    self.transport.playhead_us(),
                    None,
                ),
            ),
            Message::MatchFirstClip => self.accept_match_first_clip(),
            Message::DismissMatchBanner => self.dismiss_match_first_clip(),
            Message::SetMatchFirstClipPolicy(policy) => self.set_match_first_clip_policy(policy),
            Message::CreateBin => self.create_bin_action(None),
            Message::CreateChildBin(parent) => self.create_bin_action(Some(parent)),
            Message::BeginRenameBin(bin_id) => {
                self.bin_rename = self
                    .snapshot
                    .project()
                    .bins
                    .iter()
                    .find(|bin| bin.id == bin_id)
                    .map(|bin| (bin_id, bin.name.clone()));
                self.media_menu = None;
                Task::none()
            }
            Message::BinRenameInput(value) => {
                if let Some((_, current)) = self.bin_rename.as_mut() {
                    *current = value;
                }
                Task::none()
            }
            Message::CommitBinRename => {
                self.commit_bin_rename();
                Task::none()
            }
            Message::CancelBinRename => {
                self.bin_rename = None;
                Task::none()
            }
            Message::RemoveBin(bin_id) => {
                self.remove_bin_action(bin_id);
                Task::none()
            }
            Message::MoveAssetToBin(asset_id, bin_id) => {
                self.move_asset_to_bin_action(asset_id, bin_id);
                Task::none()
            }
            Message::SelectAsset(asset_id) => {
                self.asset_selection = Some(asset_id);
                Task::none()
            }
            Message::OpenAssetSource(asset_id) => {
                if let Some(asset) = self.snapshot.project().find_asset(&asset_id) {
                    self.open_source(asset.clone());
                }
                self.asset_selection = Some(asset_id);
                Task::none()
            }
            Message::SelectBin(bin_id) => {
                self.browser.toggle_selected_bin(bin_id);
                Task::none()
            }
            Message::MediaMenu(point, target) => {
                self.menu = None;
                self.gap_menu = None;
                self.panel_menu = None;
                self.close_top_menu();
                self.media_menu = Some((point, target));
                Task::none()
            }
            Message::RelinkMissingMedia => self.begin_relink_dialog(),
            Message::RelinkPickFinished { generation, path } => {
                self.handle_relink_pick(generation, path)
            }
            Message::RelinkPicked(path) => self.begin_relink_path(path),
            Message::RelinkFinished { generation, result } => {
                self.handle_relink_finished(generation, result)
            }
            Message::StillPickFinished { token, path } => self.handle_still_pick(token, path),
            Message::StillExportFinished { path, result } => {
                self.handle_still_finished(&path, result)
            }
            message @ (Message::InspectorCommit { .. }
            | Message::InspectorBeginText(_)
            | Message::InspectorText { .. }
            | Message::InspectorSubmitText(_)
            | Message::InspectorCancelText(_)
            | Message::InspectorCommand { .. }
            | Message::InspectorAddColorGrade(_)
            | Message::InspectorColorReset { .. }
            | Message::InspectorAddEffect { .. }
            | Message::InspectorReorderEffect { .. }
            | Message::InspectorResetEffect { .. }
            | Message::InspectorRemoveEffect { .. }
            | Message::InspectorAddAudioEffect { .. }
            | Message::InspectorRemoveAudioEffect { .. }
            | Message::InspectorDucking { .. }
            | Message::InspectorTruePeakEnabled(_)
            | Message::InspectorFreezeFrame(_)
            | Message::InspectorTimeRemapReverse(_)
            | Message::InspectorToggleSection(_)
            | Message::InspectorHexInput { .. }
            | Message::InspectorHexSubmit(_)
            | Message::InspectorTextContentInput { .. }
            | Message::InspectorTextContentSubmit(_)
            | Message::InspectorReveal(_)) => {
                super::inspector::handle_inspector_message(self, message)
            }
        }
    }
}

#[test]
fn recorded_shortcut_replaces_the_default_and_vegas_splits() {
    let mut bindings = BTreeMap::new();
    bindings.insert("save".to_owned(), "Ctrl+Alt+S".to_owned());
    assert_eq!(
        custom_shortcut("Ctrl+Alt+S", false, &bindings),
        Some(Some(Message::RequestSave))
    );
    assert_eq!(custom_shortcut("Ctrl+S", false, &bindings), Some(None));
    assert_eq!(
        custom_shortcut("S", true, &bindings),
        Some(Some(Message::SplitSelected))
    );
    assert_eq!(custom_shortcut("Space", true, &bindings), None);
}

#[test]
fn palette_shortcut_follows_override_in_both_layouts() {
    let mut bindings = BTreeMap::new();
    let default = if cfg!(target_os = "macos") {
        "Super+Shift+P"
    } else {
        "Ctrl+Shift+P"
    };
    let toggle = Some(Some(Message::Palette(
        crate::app::command_palette::Event::Toggle,
    )));
    assert_eq!(custom_shortcut(default, false, &bindings), toggle);
    bindings.insert("command_palette".into(), "Alt+P".into());
    for vegas in [false, true] {
        assert_eq!(custom_shortcut(default, vegas, &bindings), Some(None));
        assert_eq!(custom_shortcut("Alt+P", vegas, &bindings), toggle);
    }
}
