//! Pure helper functions for edit actions, marker labels and J/K/L shuttle stepping.

use kerframe_audio::ShuttleRate;
use kerframe_core::{
    AnimatedProperty, AnimatedValue, ClipId, EditCommand, Interpolation, Keyframe, Project, TimeUs,
};

pub(in crate::app) fn keyframe_commands(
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

pub(in crate::app) fn next_marker_name(project: &Project) -> String {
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

pub(in crate::app) fn marker_command_is_noop(project: &Project, command: &EditCommand) -> bool {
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

pub(in crate::app) fn edit_command_label(command: &EditCommand) -> &'static str {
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
