//! Timeline marker commands (`AddMarker`, `RemoveMarker`, `MoveMarker`, `SetMarkerLabel`,
//! `SetMarkerColor`).

use crate::error::CoreError;
use crate::ids::MarkerId;
use crate::model::{Marker, MarkerColor, Project};
use crate::time::TimeUs;

fn validated_marker(marker: &Marker) -> Result<(), CoreError> {
    if marker.id.as_str().trim().is_empty() {
        return Err(CoreError::validation("marker id must not be empty"));
    }
    if marker.time_us < 0 {
        return Err(CoreError::validation("marker time_us must be non-negative"));
    }
    Ok(())
}

fn locate_marker(project: &Project, marker_id: &MarkerId) -> Result<usize, CoreError> {
    project
        .timeline
        .markers
        .iter()
        .position(|marker| &marker.id == marker_id)
        .ok_or_else(|| CoreError::UnknownMarker(marker_id.clone()))
}

fn insert_sorted(project: &mut Project, marker: Marker) {
    let index = project
        .timeline
        .markers
        .partition_point(|existing| existing.time_us <= marker.time_us);
    project.timeline.markers.insert(index, marker);
}

pub(super) fn apply_add_marker(project: &mut Project, marker: &Marker) -> Result<(), CoreError> {
    validated_marker(marker)?;
    if project.marker_id_exists(&marker.id) {
        return Err(CoreError::DuplicateId {
            kind: "marker",
            id: marker.id.to_string(),
        });
    }
    insert_sorted(project, marker.clone());
    Ok(())
}

pub(super) fn apply_remove_marker(
    project: &mut Project,
    marker_id: &MarkerId,
) -> Result<(), CoreError> {
    let index = locate_marker(project, marker_id)?;
    project.timeline.markers.remove(index);
    Ok(())
}

pub(super) fn apply_move_marker(
    project: &mut Project,
    marker_id: &MarkerId,
    time_us: TimeUs,
) -> Result<(), CoreError> {
    if time_us < 0 {
        return Err(CoreError::validation("marker time_us must be non-negative"));
    }
    let index = locate_marker(project, marker_id)?;
    if project.timeline.markers[index].time_us == time_us {
        return Ok(());
    }
    let mut marker = project.timeline.markers.remove(index);
    marker.time_us = time_us;
    insert_sorted(project, marker);
    Ok(())
}

pub(super) fn apply_set_marker_label(
    project: &mut Project,
    marker_id: &MarkerId,
    name: &str,
) -> Result<(), CoreError> {
    let index = locate_marker(project, marker_id)?;
    project.timeline.markers[index].name = name.to_owned();
    Ok(())
}

pub(super) fn apply_set_marker_color(
    project: &mut Project,
    marker_id: &MarkerId,
    color: Option<MarkerColor>,
) -> Result<(), CoreError> {
    let index = locate_marker(project, marker_id)?;
    project.timeline.markers[index].color = color;
    Ok(())
}
