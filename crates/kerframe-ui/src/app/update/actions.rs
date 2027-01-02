//! Edit action planning and gizmo commits.

use crate::modals::export::update;
use crate::panes::viewport::overlay::canonical_playhead_us;
use crate::protocol::GizmoEditValue;
use kerframe_core::{Animated, AnimatedProperty, AnimatedValue, Interpolation, Keyframe, TimeUs};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::app::Action;
use crate::app::App;
use crate::app::TimelineClipboard;
use crate::panes::timeline::timeline_end_us;
use crate::panes::viewport::overlay::GizmoEdit;
use kerframe_core::{
    Clip, ClipId, EditCommand, EditSource, Marker, Project, PropertyChange, RippleScope, TrackKind,
    Transaction,
};

impl App {
    pub(crate) fn next_marker_name(project: &Project) -> String {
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
    fn gizmo_edit_commands(
        clip: &Clip,
        clip_id: &ClipId,
        local_time: TimeUs,
        value: &GizmoEditValue,
    ) -> Option<(Vec<EditCommand>, &'static str)> {
        let commands = match value {
            GizmoEditValue::Crop(value) => (
                vec![EditCommand::SetProperty {
                    change: PropertyChange::Crop {
                        clip_id: clip_id.clone(),
                        value: *value,
                    },
                }],
                "Crop clip",
            ),
            GizmoEditValue::Position(value) => {
                let animation = &clip.transform.position;
                if animation.sample(local_time) == *value && !animation.is_keyframed() {
                    return None;
                }
                let commands = match animation {
                    Animated::Static(_) => vec![EditCommand::SetProperty {
                        change: PropertyChange::TransformPosition {
                            clip_id: clip_id.clone(),
                            value: *value,
                        },
                    }],
                    Animated::Keyframed(keyframes) => {
                        let existing = keyframes
                            .iter()
                            .find(|key| key.time_us == local_time)
                            .map(|key| key.interpolation);
                        Self::keyframe_commands(
                            clip_id,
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
                    return None;
                }
                let commands = match animation {
                    Animated::Static(_) => vec![EditCommand::SetProperty {
                        change: PropertyChange::TransformScale {
                            clip_id: clip_id.clone(),
                            value: *value,
                        },
                    }],
                    Animated::Keyframed(keyframes) => {
                        let existing = keyframes
                            .iter()
                            .find(|key| key.time_us == local_time)
                            .map(|key| key.interpolation);
                        Self::keyframe_commands(
                            clip_id,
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
                    return None;
                }
                let commands = match animation {
                    Animated::Static(_) => vec![EditCommand::SetProperty {
                        change: PropertyChange::TransformRotation {
                            clip_id: clip_id.clone(),
                            value: *value,
                        },
                    }],
                    Animated::Keyframed(keyframes) => {
                        let existing = keyframes
                            .iter()
                            .find(|key| key.time_us == local_time)
                            .map(|key| key.interpolation);
                        Self::keyframe_commands(
                            clip_id,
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
        Some(commands)
    }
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
    pub(crate) fn action(&mut self, action: Action) {
        let Some(plan) = self.resolve_action(action) else {
            return;
        };
        if plan.commands.is_empty() {
            return;
        }
        let deleted = if action == Action::Delete {
            plan.commands
                .iter()
                .filter(|command| matches!(command, EditCommand::RemoveClip { .. }))
                .count()
        } else {
            0
        };
        if self
            .apply_transaction(Transaction::new(
                plan.label,
                EditSource::Human,
                plan.commands,
            ))
            .is_ok()
        {
            if deleted > 1 {
                self.notify_bulk_delete(deleted);
            }
            if let Some(buffer) = plan.replacement {
                self.clipboard = buffer;
            }
            if let Some(ids) = plan.next_selection {
                self.selected_clips = ids;
            }
        }
    }

    fn resolve_action(&mut self, action: Action) -> Option<ActionPlan> {
        match action {
            Action::Close
            | Action::Export
            | Action::ExportStill
            | Action::Whole
            | Action::CopyAttributes
            | Action::PasteAttributes
            | Action::Forward => {
                self.perform_direct_action(action);
                None
            }
            Action::In
            | Action::Out
            | Action::Clear
            | Action::AddMarker
            | Action::NextMarker
            | Action::PreviousMarker => self.plan_range_action(action),
            Action::Copy | Action::Cut | Action::Paste | Action::Delete | Action::RippleDelete => {
                self.plan_clipboard_action(action)
            }
            Action::Link | Action::Unlink | Action::ToggleLinkGroup | Action::Toggle => {
                self.plan_link_action(action)
            }
        }
    }

    fn perform_direct_action(&mut self, action: Action) {
        match action {
            Action::Close => {
                self.rename = None;
                self.rename_focus = None;
                self.export_modal = None;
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
            }
            Action::CopyAttributes => {
                self.copy_clip_attributes();
            }
            Action::PasteAttributes => {
                self.paste_clip_attributes();
            }
            Action::Export => {
                self.open_export_modal_state();
            }
            Action::ExportStill => {}
            Action::Whole => {
                if let Some(state) = &mut self.export_modal {
                    update(
                        state,
                        crate::modals::export::ExportModalMessage::RangeWhole,
                        self.snapshot.project(),
                        &self.encoders,
                    );
                }
            }
            Action::Forward => {
                let now = self.transport.playhead_us();
                self.selected_clips = self
                    .snapshot
                    .project()
                    .timeline
                    .tracks
                    .iter()
                    .flat_map(|track| &track.clips)
                    .filter(|clip| clip.timeline_start >= now)
                    .map(|clip| clip.id.clone())
                    .collect();
                self.clear_timeline_caches();
            }
            _ => {}
        }
    }

    fn plan_range_action(&mut self, action: Action) -> Option<ActionPlan> {
        let project = self.snapshot.project();
        let now = self.transport.playhead_us();
        match action {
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
                    Action::Out => return None,
                    _ => None,
                };
                if project.timeline.work_area == range {
                    return None;
                }
                Some(ActionPlan::commands(
                    "Work area",
                    vec![EditCommand::SetWorkArea { range }],
                ))
            }
            Action::AddMarker => {
                let marker = Marker {
                    id: self.engine.fresh_marker_id("marker"),
                    time_us: now,
                    name: Self::next_marker_name(project),
                    color: None,
                };
                Some(ActionPlan::commands(
                    "Add marker",
                    vec![EditCommand::AddMarker { marker }],
                ))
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
                None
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
                None
            }
            _ => None,
        }
    }

    fn plan_clipboard_action(&mut self, action: Action) -> Option<ActionPlan> {
        match action {
            Action::Copy | Action::Cut => self.plan_copy_or_cut(action),
            Action::Paste => self.plan_paste(),
            Action::Delete => {
                let project = self.snapshot.project();
                let commands = self
                    .selected_project_clips(project)
                    .into_iter()
                    .map(|(_, _, clip)| EditCommand::RemoveClip {
                        clip_id: clip.id.clone(),
                    })
                    .collect();
                Some(ActionPlan::commands("Delete", commands))
            }
            Action::RippleDelete => self.plan_ripple_delete(),
            _ => None,
        }
    }

    fn plan_copy_or_cut(&mut self, action: Action) -> Option<ActionPlan> {
        let project = self.snapshot.project();
        let selected = self.selected_project_clips(project);
        let anchor_us = selected
            .iter()
            .map(|(_, _, clip)| clip.timeline_start)
            .min()?;
        let buffer = TimelineClipboard {
            anchor_us,
            clips: selected
                .iter()
                .map(|(index, kind, clip)| (*index, *kind, (***clip).clone()))
                .collect(),
        };
        if action == Action::Copy {
            self.clipboard = buffer;
            return None;
        }
        let commands = selected
            .iter()
            .map(|(_, _, clip)| EditCommand::RemoveClip {
                clip_id: clip.id.clone(),
            })
            .collect();
        Some(ActionPlan {
            label: "Cut",
            commands,
            replacement: Some(buffer),
            next_selection: None,
        })
    }

    fn plan_paste(&mut self) -> Option<ActionPlan> {
        let project = self.snapshot.project();
        let now = self.transport.playhead_us();
        let mut ids = BTreeSet::new();
        let mut groups: BTreeMap<kerframe_core::LinkGroupId, kerframe_core::LinkGroupId> =
            BTreeMap::new();
        let mut source_group_counts: BTreeMap<kerframe_core::LinkGroupId, usize> = BTreeMap::new();
        for (_, _, source) in &self.clipboard.clips {
            if let Some(group) = &source.link_group {
                *source_group_counts.entry(group.clone()).or_default() += 1;
            }
        }
        let mut commands = Vec::new();
        for (n, (index, kind, source)) in self.clipboard.clips.iter().enumerate() {
            let Some(track) = project
                .timeline
                .tracks
                .get(*index)
                .filter(|track| track.kind == *kind)
            else {
                self.record_action_error("Paste needs matching tracks".into());
                return None;
            };
            let mut clip = source.clone();
            let Some(start) = now.checked_add(source.timeline_start - self.clipboard.anchor_us)
            else {
                self.record_action_error("Paste exceeds timeline".into());
                return None;
            };
            clip.timeline_start = start;
            clip.id = self.engine.fresh_clip_id(&format!("paste_{n}"));
            ids.insert(clip.id.clone());
            for (j, effect) in clip.effects.iter_mut().enumerate() {
                effect.id = self
                    .engine
                    .fresh_effect_id(&format!("{}_fx_{j}", clip.id.as_str()));
            }
            clip.audio.crossfade_out = None;
            clip.link_group = source.link_group.as_ref().and_then(|group| {
                if source_group_counts.get(group).copied().unwrap_or(0) < 2 {
                    return None;
                }
                if let Some(existing) = groups.get(group) {
                    return Some(existing.clone());
                }
                let fresh = self.engine.fresh_link_group_id(&format!("paste_{n}_link"));
                groups.insert(group.clone(), fresh.clone());
                Some(fresh)
            });
            commands.push(EditCommand::OverwriteClip {
                track_id: track.id.clone(),
                clip: Box::new(clip),
            });
        }
        Some(ActionPlan {
            label: "Paste",
            commands,
            replacement: None,
            next_selection: Some(ids),
        })
    }

    fn plan_ripple_delete(&mut self) -> Option<ActionPlan> {
        let project = self.snapshot.project();
        let selected_ids: Vec<_> = self
            .selected_project_clips(project)
            .into_iter()
            .map(|(_, _, clip)| clip.id.clone())
            .collect();
        if selected_ids.is_empty() {
            return None;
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
        let first = targets
            .first()
            .and_then(|id| project.find_clip(id))
            .map(|(_, _, clip)| clip)?;
        let same_interval = targets.iter().all(|id| {
            project.find_clip(id).is_some_and(|(_, _, clip)| {
                clip.timeline_start == first.timeline_start
                    && clip.timeline_end() == first.timeline_end()
            })
        });
        let mut commands = Vec::new();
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
        Some(ActionPlan::commands("Ripple delete", commands))
    }

    fn plan_link_action(&mut self, action: Action) -> Option<ActionPlan> {
        match action {
            Action::Link => {
                let clip_ids: Vec<_> = self.selected_clips.iter().cloned().collect();
                if clip_ids.len() < 2 {
                    self.record_action_warning("Link requires at least two selected clips".into());
                    return None;
                }
                Some(ActionPlan::commands(
                    "Link clips",
                    vec![EditCommand::LinkClips {
                        clip_ids,
                        link_group: None,
                    }],
                ))
            }
            Action::Unlink => {
                let clip_ids: Vec<_> = self.selected_clips.iter().cloned().collect();
                if clip_ids.is_empty() {
                    return None;
                }
                Some(ActionPlan::commands(
                    "Unlink clips",
                    vec![EditCommand::UnlinkClips { clip_ids }],
                ))
            }
            Action::ToggleLinkGroup => self.plan_toggle_link_group(),
            Action::Toggle => {
                let project = self.snapshot.project();
                let commands = self
                    .selected_project_clips(project)
                    .into_iter()
                    .map(|(_, _, clip)| EditCommand::SetProperty {
                        change: PropertyChange::ClipEnabled {
                            clip_id: clip.id.clone(),
                            enabled: !clip.enabled,
                        },
                    })
                    .collect();
                Some(ActionPlan::commands("Enable / disable", commands))
            }
            _ => None,
        }
    }

    fn plan_toggle_link_group(&mut self) -> Option<ActionPlan> {
        let project = self.snapshot.project();
        let clip_ids: Vec<_> = self.selected_clips.iter().cloned().collect();
        if clip_ids.is_empty() {
            return None;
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
            Some(ActionPlan::commands(
                "Unlink clips",
                vec![EditCommand::UnlinkClips { clip_ids }],
            ))
        } else if clip_ids.len() >= 2 {
            Some(ActionPlan::commands(
                "Link clips",
                vec![EditCommand::LinkClips {
                    clip_ids,
                    link_group: None,
                }],
            ))
        } else {
            None
        }
    }

    fn selected_project_clips<'a>(
        &self,
        project: &'a Project,
    ) -> Vec<(usize, TrackKind, &'a Arc<Clip>)> {
        project
            .timeline
            .tracks
            .iter()
            .enumerate()
            .flat_map(|(index, track)| {
                track
                    .clips
                    .iter()
                    .map(move |clip| (index, track.kind, clip))
            })
            .filter(|(_, _, clip)| self.selected_clips.contains(&clip.id))
            .collect()
    }

    pub(crate) fn commit_gizmo_edit(&mut self, edit: &GizmoEdit) -> bool {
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
        let snapped_global = canonical_playhead_us(project, global_time);
        let local_time = (snapped_global - clip.timeline_start).clamp(0, clip.duration);
        let clip_id = edit.clip_id.clone();
        let Some((commands, label)) =
            Self::gizmo_edit_commands(clip, &clip_id, local_time, &edit.value)
        else {
            return false;
        };
        if commands.is_empty() {
            return false;
        }
        self.apply_gesture_transaction(Transaction::new(label, EditSource::Human, commands))
            .is_ok()
    }
}

struct ActionPlan {
    label: &'static str,
    commands: Vec<EditCommand>,
    replacement: Option<TimelineClipboard>,
    next_selection: Option<BTreeSet<ClipId>>,
}

impl ActionPlan {
    fn commands(label: &'static str, commands: Vec<EditCommand>) -> Self {
        Self {
            label,
            commands,
            replacement: None,
            next_selection: None,
        }
    }
}
