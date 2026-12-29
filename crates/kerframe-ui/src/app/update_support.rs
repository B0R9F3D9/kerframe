//! Pure helpers shared by app coordinators.

use crate::app::{Action, TimelineClipboard};
use crate::modals::export::{ExportBridge, ExportModalMessage};
use crate::modals::settings::SettingsMessage;
use crate::panes::browser;
use crate::panes::timeline::TimelineTool;
use crate::protocol::{GizmoEditValue, Message, PanelKind};
use iced::futures::Stream;
use iced::keyboard::{
    Event, Key, Modifiers,
    key::{Code, Named, Physical},
};
use iced::{Subscription, Task};
use kerframe_audio::ShuttleRate;
use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, Asset, AssetId, AssetKind, AssetStatus, Clip,
    ClipId, EditCommand, ExportStatus, Interpolation, Keyframe, LinkGroupId, Project,
    PropertyChange, RippleScope, TimeUs, TrackId, TrackKind,
};
use kerframe_render::PreviewScale;
use kerframe_session::importing as import_contract;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(crate) fn keyframe_commands(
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

pub(crate) fn marker_command_is_noop(project: &Project, command: &EditCommand) -> bool {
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

pub(crate) fn edit_command_label(command: &EditCommand) -> &'static str {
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

/// A consumed shortcut with no action suppresses a displaced built-in binding.
pub(crate) fn custom_shortcut(
    chord: &str,
    vegas: bool,
    bindings: &BTreeMap<String, String>,
) -> Option<Option<Message>> {
    let mut displaced = false;

    for &(id, _, standard, alternate) in crate::modals::settings::tabs::keymaps::KEYMAP_ACTIONS {
        let default = if vegas { alternate } else { standard };
        let effective = bindings.get(id).map_or(default, String::as_str);

        if !effective.eq_ignore_ascii_case(chord) {
            displaced |= standard.eq_ignore_ascii_case(chord);
            continue;
        }
        return Some(Some(match id {
            "telemetry_drawer" => Message::ToggleTelemetry,
            "command_palette" => Message::Palette(crate::modals::command_palette::Event::Toggle),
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

#[derive(Clone)]
struct ExportStatusSubscriptionKey(Arc<tokio::sync::Mutex<Option<StatusReceiver>>>);

impl std::hash::Hash for ExportStatusSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

type StatusReceiver = tokio::sync::mpsc::UnboundedReceiver<ExportStatus>;

type StatusStream = std::pin::Pin<Box<dyn Stream<Item = ExportStatus> + Send + 'static>>;

fn status_stream(key: &ExportStatusSubscriptionKey) -> StatusStream {
    let slot = Arc::clone(&key.0);
    Box::pin(iced::futures::stream::unfold(slot, |slot| async move {
        let mut guard = slot.lock().await;
        let receiver = guard.as_mut()?;
        let outcome = receiver.recv().await;
        drop(guard);
        match outcome {
            Some(status) => Some((status, slot)),
            None => {
                slot.lock().await.take();
                None
            }
        }
    }))
}

pub(crate) fn export_status_subscription(bridge: &ExportBridge) -> Subscription<Message> {
    Subscription::run_with(
        ExportStatusSubscriptionKey(Arc::clone(&bridge.status_rx)),
        status_stream,
    )
    .map(Message::ExportStatus)
}

pub(crate) fn load_templates_task() -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(crate::export_presets::load_export_templates)
                .await
                .unwrap_or_default()
        },
        |templates| Message::ExportModal(ExportModalMessage::TemplatesLoaded(templates)),
    )
}

pub(crate) struct ActionPlan {
    pub(crate) label: &'static str,
    pub(crate) commands: Vec<EditCommand>,
    pub(crate) replacement: Option<TimelineClipboard>,
    pub(crate) next_selection: Option<BTreeSet<ClipId>>,
}

impl ActionPlan {
    pub(crate) fn commands(label: &'static str, commands: Vec<EditCommand>) -> Self {
        Self {
            label,
            commands,
            replacement: None,
            next_selection: None,
        }
    }
}

pub(crate) fn gizmo_edit_commands(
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
                    keyframe_commands(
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
                    keyframe_commands(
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
                    keyframe_commands(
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

pub(crate) fn collect_media_stats(
    project: &Project,
    dir: Option<&std::path::Path>,
) -> BTreeMap<AssetId, (u64, i64)> {
    project
        .assets
        .values()
        .filter_map(|asset| {
            let path = browser::list::asset_path(asset, dir);
            let metadata = std::fs::metadata(path).ok()?;
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |time| time.as_secs() as i64);
            Some((asset.id.clone(), (metadata.len(), mtime)))
        })
        .collect()
}

pub(crate) fn prepared_asset(p: import_contract::PreparedImport, id: AssetId) -> Option<Asset> {
    if let import_contract::PreparedImport::Media {
        kind,
        metadata,
        relative_path,
        fallback_absolute_path,
        ..
    } = p
    {
        Some(Asset {
            id,
            kind,
            metadata,
            relative_path,
            fallback_absolute_path,
            status: AssetStatus::Online,
        })
    } else {
        None
    }
}

pub(crate) fn ripple_affected_tracks(
    project: &Project,
    target: &TrackId,
    start: TimeUs,
    scope: RippleScope,
) -> BTreeSet<TrackId> {
    let mut affected = BTreeSet::new();
    affected.insert(target.clone());
    match scope {
        RippleScope::TrackOnly => {}
        RippleScope::AllUnlockedTracks => {
            for track in &project.timeline.tracks {
                if !track.locked {
                    affected.insert(track.id.clone());
                }
            }
        }
        RippleScope::LinkedTracks => {
            let target_groups: BTreeSet<LinkGroupId> = project
                .timeline
                .tracks
                .iter()
                .find(|track| &track.id == target)
                .into_iter()
                .flat_map(|track| &track.clips)
                .filter(|clip| clip.timeline_end() > start)
                .filter_map(|clip| clip.link_group.clone())
                .collect();
            if !target_groups.is_empty() {
                for track in &project.timeline.tracks {
                    if &track.id == target || track.locked {
                        continue;
                    }
                    if track.clips.iter().any(|clip| {
                        clip.link_group
                            .as_ref()
                            .is_some_and(|group| target_groups.contains(group))
                            && (clip.timeline_end() > start || clip.timeline_start >= start)
                    }) {
                        affected.insert(track.id.clone());
                    }
                }
            }
        }
    }
    affected
}

pub(crate) struct SourcePlacementPlan {
    pub(crate) asset: Asset,
    pub(crate) start: TimeUs,
    pub(crate) duration: TimeUs,
    pub(crate) source_in: TimeUs,
    pub(crate) scope: RippleScope,
    pub(crate) insert: bool,
    pub(crate) commands: Vec<EditCommand>,
    pub(crate) audio_streams: Vec<u32>,
    pub(crate) link_group: Option<LinkGroupId>,
    pub(crate) first_insert: bool,
    pub(crate) ripple_affected: Option<BTreeSet<TrackId>>,
    pub(crate) used_track_ids: Vec<TrackId>,
}

impl SourcePlacementPlan {
    pub(crate) fn clip_command(
        &mut self,
        project: &Project,
        track_id: TrackId,
        clip: Clip,
    ) -> EditCommand {
        if !self.insert {
            return EditCommand::OverwriteClip {
                track_id,
                clip: Box::new(clip),
            };
        }
        if self.first_insert {
            self.first_insert = false;
            self.ripple_affected = Some(ripple_affected_tracks(
                project, &track_id, self.start, self.scope,
            ));
            return EditCommand::InsertClip {
                track_id,
                clip: Box::new(clip),
                ripple_scope: self.scope,
            };
        }
        let already_rippled = self
            .ripple_affected
            .as_ref()
            .is_some_and(|set| set.contains(&track_id));
        if self.scope == RippleScope::AllUnlockedTracks
            || (self.scope == RippleScope::LinkedTracks && already_rippled)
        {
            EditCommand::OverwriteClip {
                track_id,
                clip: Box::new(clip),
            }
        } else {
            EditCommand::InsertClip {
                track_id,
                clip: Box::new(clip),
                ripple_scope: RippleScope::TrackOnly,
            }
        }
    }
}

pub(crate) fn placement_audio_streams(asset: &Asset) -> Vec<u32> {
    if !matches!(asset.kind, AssetKind::Video | AssetKind::Audio) {
        return Vec::new();
    }
    if asset.metadata.audio_streams.is_empty() {
        return if asset.kind == AssetKind::Audio {
            vec![0]
        } else {
            Vec::new()
        };
    }
    asset
        .metadata
        .audio_streams
        .iter()
        .map(|stream| stream.stream_index)
        .collect()
}

pub(crate) fn ripple_gap_target(
    tracks: &[Arc<kerframe_core::Track>],
    now: i64,
) -> Option<&kerframe_core::Track> {
    tracks
        .iter()
        .filter(|track| !track.locked)
        .find(|target| {
            let next_index = target.clips.partition_point(|c| c.timeline_start < now);
            let previous = next_index.checked_sub(1).and_then(|i| target.clips.get(i));
            if previous.is_some_and(|clip| clip.timeline_end() > now) {
                return false;
            }
            let Some(next) = target.clips.get(next_index) else {
                return false;
            };
            let gap_start = previous.map_or(0, |clip| clip.timeline_end().max(0));
            let gap_end = next.timeline_start;
            if now < gap_start || now >= gap_end || gap_end <= gap_start {
                return false;
            }
            let gap = gap_end - gap_start;
            tracks.iter().filter(|track| !track.locked).all(|track| {
                let mut previous_end = None;
                track.clips.iter().all(|clip| {
                    let start = if clip.timeline_start >= gap_end {
                        clip.timeline_start - gap
                    } else {
                        clip.timeline_start
                    };
                    let valid = start >= 0 && previous_end.is_none_or(|end| start >= end);
                    previous_end = Some(start + clip.duration);
                    valid
                })
            })
        })
        .map(Arc::as_ref)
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
