//! Ripple command handlers: `RippleDeleteGap`, `RippleDelete`, `RippleDeleteClips`,
//! `RippleTrimClip` and `RippleTrimClips`.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::clip::repair_track_crossfades;
use super::{TrimEdge, writable_track};
use crate::error::CoreError;
use crate::ids::{ClipId, TrackId};
use crate::model::ripple::{RippleEdit, affected_tracks, linked_groups_for_target};
use crate::model::{Clip, Project, RippleScope};
use crate::time::TimeUs;

pub(super) fn apply_ripple_delete(
    project: &mut Project,
    clip_id: &ClipId,
    ripple_scope: RippleScope,
) -> Result<(), CoreError> {
    apply_ripple_delete_clips(project, std::slice::from_ref(clip_id), ripple_scope)
}

pub(super) fn apply_ripple_delete_clips(
    project: &mut Project,
    clip_ids: &[ClipId],
    ripple_scope: RippleScope,
) -> Result<(), CoreError> {
    if clip_ids.is_empty() {
        return Err(CoreError::validation(
            "RippleDeleteClips requires at least one clip",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut targets = Vec::with_capacity(clip_ids.len());
    for clip_id in clip_ids {
        if !seen.insert(clip_id) {
            return Err(CoreError::validation(format!(
                "duplicate clip id {clip_id} in ripple delete"
            )));
        }
        let (track_index, clip_index) = project.locate_clip(clip_id)?;
        let clip = project
            .timeline
            .tracks
            .get(track_index)
            .and_then(|track| track.clips.get(clip_index))
            .cloned()
            .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
        targets.push((track_index, clip));
    }
    let first = targets
        .first()
        .map(|(_, clip)| Arc::clone(clip))
        .ok_or_else(|| CoreError::validation("RippleDeleteClips requires at least one clip"))?;
    let start = first.timeline_start;
    let cutoff = first.timeline_end();
    for (_, clip) in &targets[1..] {
        if clip.timeline_start != start || clip.timeline_end() != cutoff {
            return Err(CoreError::validation(
                "RippleDeleteClips requires clips on the same timeline interval",
            ));
        }
    }
    let mut target_tracks = Vec::new();
    let mut linked_groups = BTreeSet::new();
    for (track_index, clip) in &targets {
        if !target_tracks.contains(track_index) {
            target_tracks.push(*track_index);
        }
        if let Some(track) = project.timeline.tracks.get(*track_index) {
            linked_groups.extend(linked_groups_for_target(
                track,
                clip.link_group.as_ref(),
                cutoff,
            ));
        }
    }
    let affected = affected_tracks(
        &project.timeline.tracks,
        &target_tracks,
        ripple_scope,
        &linked_groups,
    );
    let delta = first
        .duration
        .checked_neg()
        .ok_or_else(|| CoreError::validation("ripple delete duration overflows"))?;
    let removed: Vec<ClipId> = clip_ids.to_vec();
    let replacements: [(ClipId, Clip); 0] = [];
    let mut touched: BTreeSet<usize> = affected.iter().copied().collect();
    for (index, track) in project.timeline.tracks.iter().enumerate() {
        if track.clips.iter().any(|clip| removed.contains(&clip.id)) {
            touched.insert(index);
        }
    }
    let edit = RippleEdit {
        target_tracks: &target_tracks,
        scope: ripple_scope,
        cutoff,
        delta,
        removed: &removed,
        replacements: &replacements,
    };
    edit.validate(&project.timeline.tracks, &affected)?;
    edit.apply(&mut project.timeline.tracks, &affected)?;
    for index in touched {
        repair_track_crossfades(project, index);
        project.repair_track_transitions(index);
    }
    Ok(())
}

pub(super) fn apply_ripple_trim_clip(
    project: &mut Project,
    clip_id: &ClipId,
    edge: TrimEdge,
    new_boundary: TimeUs,
    ripple_scope: RippleScope,
) -> Result<(), CoreError> {
    apply_ripple_trim_clips(
        project,
        std::slice::from_ref(clip_id),
        edge,
        new_boundary,
        ripple_scope,
    )
}

pub(super) fn apply_ripple_trim_clips(
    project: &mut Project,
    clip_ids: &[ClipId],
    edge: TrimEdge,
    new_boundary: TimeUs,
    ripple_scope: RippleScope,
) -> Result<(), CoreError> {
    let plan = project.plan_ripple_trim(clip_ids, edge, new_boundary, ripple_scope)?;
    let removed: [ClipId; 0] = [];
    let edit = RippleEdit {
        target_tracks: &plan.target_tracks,
        scope: ripple_scope,
        cutoff: plan.cutoff,
        delta: plan.delta,
        removed: &removed,
        replacements: &plan.replacements,
    };
    edit.apply(&mut project.timeline.tracks, &plan.affected)?;
    for &index in &plan.affected {
        repair_track_crossfades(project, index);
        project.repair_track_transitions(index);
    }
    Ok(())
}

pub(super) fn apply_ripple_delete_gap(
    project: &mut Project,
    track_id: &TrackId,
    start_us: TimeUs,
    ripple_scope: RippleScope,
) -> Result<(), CoreError> {
    if start_us < 0 {
        return Err(CoreError::validation(
            "ripple delete gap start must be non-negative",
        ));
    }
    let track_index = writable_track(project, track_id)?;
    let track = project
        .timeline
        .tracks
        .get(track_index)
        .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
    // Locate the first clip starting at or after the requested point. A clip that strictly
    // contains `start_us` means the point is not inside a gap.
    let next_index = track
        .clips
        .partition_point(|clip| clip.timeline_start < start_us);
    if let Some(previous) = next_index.checked_sub(1).and_then(|i| track.clips.get(i))
        && previous.timeline_end() > start_us
    {
        return Err(CoreError::validation(format!(
            "ripple delete gap point {start_us} lies inside clip {}",
            previous.id
        )));
    }
    let next = track.clips.get(next_index).ok_or_else(|| {
        CoreError::validation("ripple delete gap requires a following clip to close the gap")
    })?;
    let gap_start = if next_index > 0 {
        track.clips[next_index - 1].timeline_end().max(0)
    } else {
        0
    };
    let gap_end = next.timeline_start;
    if start_us < gap_start || start_us >= gap_end || gap_end <= gap_start {
        return Err(CoreError::validation(
            "ripple delete gap requires 0 <= start < gap before a following clip",
        ));
    }
    let gap_len = gap_end - gap_start;
    let linked_groups = linked_groups_for_target(track, None, gap_end);
    let target_tracks = [track_index];
    let affected = affected_tracks(
        &project.timeline.tracks,
        &target_tracks,
        ripple_scope,
        &linked_groups,
    );
    let removed: [ClipId; 0] = [];
    let replacements: [(ClipId, Clip); 0] = [];
    let edit = RippleEdit {
        target_tracks: &target_tracks,
        scope: ripple_scope,
        cutoff: gap_end,
        delta: gap_len
            .checked_neg()
            .ok_or_else(|| CoreError::validation("ripple shift underflows"))?,
        removed: &removed,
        replacements: &replacements,
    };
    edit.validate(&project.timeline.tracks, &affected)?;
    edit.apply(&mut project.timeline.tracks, &affected)?;
    for &index in &affected {
        repair_track_crossfades(project, index);
        project.repair_track_transitions(index);
    }
    Ok(())
}
