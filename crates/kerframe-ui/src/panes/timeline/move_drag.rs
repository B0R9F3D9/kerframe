//! Single-clip move drag state, snapping, validation and ghost colors.

use std::collections::BTreeSet;

use iced::{Color, Point};
use kerframe_core::{
    Animated, AssetKind, Clip, ClipContent, ClipId, EffectKind, Project, TimeUs, Track, TrackId,
    TrackKind,
};
use kerframe_render::PreviewOverride;

use crate::panes::timeline::{TimelineGeometry, TimelineViewport};
use kerframe_core::Marker;
use kerframe_design::theme::ThemeTokens;
use kerframe_session::playback::preview_control::ActiveInteractiveEdit;

pub(crate) const MOVE_DRAG_THRESHOLD_PX: f32 = 4.0;
pub(crate) const SNAP_RADIUS_PX: f32 = 8.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MoveSnapEdge {
    Start,
    End,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClipMoveSnap {
    pub(crate) time_us: TimeUs,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClipMoveValidity {
    Valid,
    /// Drop is allowed and overwrites the covered portions of clips already on the target track.
    Overwrite,
    /// Drop above the top visual track or below the bottom audio track creates a new track.
    NewTrack,
    NoTrack,
    Locked,
    Incompatible,
    /// Only duplicate/selection operations that cannot overwrite use this invalid overlap state.
    Overlap,
}

impl ClipMoveValidity {
    pub(crate) fn is_valid(self) -> bool {
        matches!(self, Self::Valid | Self::Overwrite | Self::NewTrack)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClipMoveCandidate {
    pub(crate) target_track_index: Option<usize>,
    pub(crate) target_track_id: Option<TrackId>,
    pub(crate) new_track_kind: Option<TrackKind>,
    pub(crate) timeline_start: TimeUs,
    pub(crate) snap: Option<ClipMoveSnap>,
    pub(crate) validity: ClipMoveValidity,
}

impl ClipMoveCandidate {
    pub(crate) fn is_valid(&self) -> bool {
        self.validity.is_valid()
            && (self.new_track_kind.is_some()
                || (self.target_track_index.is_some() && self.target_track_id.is_some()))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ClipDrag {
    pub(crate) base_revision: u64,
    pub(crate) base_identity: u64,
    pub(crate) edit: Option<ActiveInteractiveEdit>,
    pub(crate) duplicate: bool,
    pub(crate) independent: bool,
    pub(crate) group_ids: BTreeSet<ClipId>,
    pub(crate) clip_id: ClipId,
    pub(crate) source_track_id: TrackId,
    pub(crate) source_track_index: usize,
    pub(crate) source_track_kind: TrackKind,
    pub(crate) source_start: TimeUs,
    pub(crate) duration: TimeUs,
    pub(crate) grab_offset_us: TimeUs,
    pub(crate) press_x: f32,
    pub(crate) press_y: f32,
    pub(crate) clip_is_text: bool,
    pub(crate) last_position: Point,
    pub(crate) candidate: Option<ClipMoveCandidate>,
}

impl ClipDrag {
    pub(crate) fn is_duplicate(&self) -> bool {
        self.duplicate
            || self.edit.is_some_and(|e| {
                e.kind == kerframe_session::playback::preview_control::InteractiveEditKind::DuplicateClips
            })
    }
    pub(crate) fn is_stale(&self, revision: u64, identity: u64) -> bool {
        self.base_revision != revision || self.base_identity != identity
    }

    pub(crate) fn exceeds_threshold(&self, rel_x: f32, rel_y: f32, ui_scale: f32) -> bool {
        let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
            ui_scale
        } else {
            1.0
        };
        let threshold = MOVE_DRAG_THRESHOLD_PX * scale;
        let dx = rel_x - self.press_x;
        let dy = rel_y - self.press_y;
        dx * dx + dy * dy > threshold * threshold
    }
}

fn raw_track_index(rel_y: f32, geometry: &TimelineGeometry) -> Option<usize> {
    if !rel_y.is_finite()
        || !geometry.ruler_height.is_finite()
        || !geometry.track_height.is_finite()
        || geometry.track_height <= 0.0
        || rel_y < geometry.ruler_height
    {
        return None;
    }
    Some(geometry.track_index_at_y(rel_y))
}

fn display_vertical_bounds(project: &Project, geometry: &TimelineGeometry) -> Option<(f32, f32)> {
    let tracks = &project.timeline.tracks;
    if tracks.is_empty() {
        return None;
    }
    let mut top = f32::INFINITY;
    let mut bottom = f32::NEG_INFINITY;
    for index in 0..tracks.len() {
        let track_top = geometry.track_top(index);
        let track_height = geometry.track_height_at(index);
        if !track_top.is_finite() || !track_height.is_finite() {
            continue;
        }
        top = top.min(track_top);
        bottom = bottom.max(track_top + track_height);
    }
    (top.is_finite() && bottom.is_finite()).then_some((top, bottom))
}

pub(crate) fn exact_track_index(
    rel_y: f32,
    geometry: &TimelineGeometry,
    track_count: usize,
) -> Option<usize> {
    let index = raw_track_index(rel_y, geometry)?;
    (index < track_count).then_some(index)
}

pub(crate) fn locate_drag_clip<'a>(
    project: &'a Project,
    drag: &ClipDrag,
) -> Option<(&'a Track, &'a Clip)> {
    let track = project.timeline.tracks.get(drag.source_track_index)?;
    if track.id != drag.source_track_id {
        return None;
    }
    let index = track
        .clips
        .partition_point(|clip| clip.timeline_start < drag.source_start);
    let clip = track.clips.get(index)?;
    (clip.id == drag.clip_id && clip.timeline_start == drag.source_start)
        .then_some((track, clip.as_ref()))
}

pub(crate) fn compute_clip_move(
    project: &Project,
    viewport: &TimelineViewport,
    ui_scale: f32,
    locked_tracks: &BTreeSet<TrackId>,
    markers: &[Marker],
    playhead_us: TimeUs,
    drag: &ClipDrag,
    source_clip: &Clip,
    selected: &BTreeSet<ClipId>,
    pointer_x: f32,
    pointer_y: f32,
) -> ClipMoveCandidate {
    let geometry = TimelineGeometry::new(viewport, ui_scale);
    let width = if viewport.width.is_finite() && viewport.width > 0.0 {
        viewport.width
    } else {
        1.0
    };
    let pointer_time = viewport.x_to_time(pointer_x.clamp(0.0, width)).max(0);
    let max_start = TimeUs::MAX.saturating_sub(drag.duration.max(0));
    let raw = i128::from(pointer_time) - i128::from(drag.grab_offset_us);
    let proposed = raw.clamp(0, i128::from(max_start)) as TimeUs;
    let tracks = &project.timeline.tracks;
    let is_group_move = !drag.is_duplicate() && !drag.independent && drag.group_ids.len() > 1;
    let source_locked = project
        .find_track(&drag.source_track_id)
        .is_some_and(|(_, track)| track.locked);
    if let Some(candidate) = new_track_candidate(
        project,
        &geometry,
        drag,
        source_clip,
        pointer_y,
        proposed,
        locked_tracks,
    ) {
        return candidate;
    }
    let Some((target_track_index, target_track)) = raw_track_index(pointer_y, &geometry)
        .and_then(|index| tracks.get(index).map(|track| (index, track)))
    else {
        return ClipMoveCandidate {
            target_track_index: None,
            target_track_id: None,
            new_track_kind: None,
            timeline_start: proposed,
            snap: None,
            validity: ClipMoveValidity::NoTrack,
        };
    };
    let empty = ClipId::from("");
    let skip = if drag.is_duplicate() {
        &empty
    } else {
        &drag.clip_id
    };
    let mut validity = base_move_validity(
        project,
        source_clip,
        drag,
        target_track,
        locked_tracks,
        source_locked,
    );
    let unchanged = target_track.id == drag.source_track_id && proposed == drag.source_start;
    let (timeline_start, snap) =
        if viewport.track_heights.snap_enabled() && validity.is_valid() && !unchanged {
            snap_clip_move_start(
                project,
                target_track,
                markers,
                playhead_us,
                skip,
                raw,
                drag.duration,
                SNAP_RADIUS_PX,
                viewport,
                geometry.scale,
            )
        } else {
            (proposed, None)
        };
    if validity.is_valid()
        && !is_group_move
        && overlaps_track(target_track, skip, timeline_start, drag.duration)
    {
        validity = if drag.is_duplicate() {
            ClipMoveValidity::Overlap
        } else {
            ClipMoveValidity::Overwrite
        };
    }
    validity = resolve_move_validity(
        project,
        locked_tracks,
        drag,
        selected,
        target_track_index,
        timeline_start,
        validity,
    );
    ClipMoveCandidate {
        target_track_index: Some(target_track_index),
        target_track_id: Some(target_track.id.clone()),
        new_track_kind: None,
        timeline_start,
        snap,
        validity,
    }
}

fn resolve_move_validity(
    project: &Project,
    locked_tracks: &BTreeSet<TrackId>,
    drag: &ClipDrag,
    selected: &BTreeSet<ClipId>,
    target_track_index: usize,
    timeline_start: TimeUs,
    validity: ClipMoveValidity,
) -> ClipMoveValidity {
    if !validity.is_valid() {
        return validity;
    }
    let offset = target_track_index as i64 - drag.source_track_index as i64;
    let delta = timeline_start - drag.source_start;
    if drag.is_duplicate() && selected.contains(&drag.clip_id) {
        validate_duplicate_selection(
            project,
            locked_tracks,
            selected,
            &drag.clip_id,
            delta,
            offset,
            target_track_index,
            timeline_start,
        )
    } else if !drag.is_duplicate() && !drag.independent && drag.group_ids.len() > 1 {
        validate_group_move(project, locked_tracks, &drag.group_ids, delta, offset)
    } else {
        validity
    }
}

fn new_track_candidate(
    project: &Project,
    geometry: &TimelineGeometry,
    drag: &ClipDrag,
    source_clip: &Clip,
    pointer_y: f32,
    proposed: TimeUs,
    locked_tracks: &BTreeSet<TrackId>,
) -> Option<ClipMoveCandidate> {
    let is_group_move = !drag.is_duplicate() && !drag.independent && drag.group_ids.len() > 1;
    let source_locked = project
        .find_track(&drag.source_track_id)
        .is_some_and(|(_, track)| track.locked);
    if drag.is_duplicate()
        || is_group_move
        || source_locked
        || locked_tracks.contains(&drag.source_track_id)
    {
        return None;
    }
    let (top, bottom) = display_vertical_bounds(project, geometry)?;
    let new_track_kind = if drag.source_track_kind == TrackKind::Audio {
        (pointer_y.is_finite()
            && pointer_y >= bottom
            && clip_compatible_with_track(project, source_clip, TrackKind::Audio))
        .then_some(TrackKind::Audio)
    } else if pointer_y.is_finite()
        && pointer_y < top
        && clip_compatible_with_track(project, source_clip, drag.source_track_kind)
    {
        Some(drag.source_track_kind)
    } else {
        None
    };
    if let Some(kind) = new_track_kind {
        return Some(ClipMoveCandidate {
            target_track_index: None,
            target_track_id: None,
            new_track_kind: Some(kind),
            timeline_start: proposed,
            snap: None,
            validity: ClipMoveValidity::NewTrack,
        });
    }
    None
}

fn base_move_validity(
    project: &Project,
    source_clip: &Clip,
    drag: &ClipDrag,
    target_track: &Track,
    locked_tracks: &BTreeSet<TrackId>,
    source_locked: bool,
) -> ClipMoveValidity {
    if locked_tracks.contains(&target_track.id)
        || target_track.locked
        || (!drag.is_duplicate()
            && (locked_tracks.contains(&drag.source_track_id) || source_locked))
    {
        ClipMoveValidity::Locked
    } else if (drag.is_duplicate() && target_track.kind != drag.source_track_kind)
        || !clip_compatible_with_track(project, source_clip, target_track.kind)
    {
        ClipMoveValidity::Incompatible
    } else {
        ClipMoveValidity::Valid
    }
}

pub(crate) fn clip_compatible_with_track(
    project: &Project,
    clip: &Clip,
    track_kind: TrackKind,
) -> bool {
    match &clip.content {
        ClipContent::Text(_) => track_kind == TrackKind::OverlayText,
        ClipContent::Adjustment => {
            matches!(track_kind, TrackKind::Video | TrackKind::OverlayText)
        }
        ClipContent::Compound { .. } => {
            matches!(track_kind, TrackKind::Video | TrackKind::Audio)
        }
        ClipContent::Media { asset_id } => {
            let Some(asset) = project.assets.get(asset_id) else {
                return false;
            };
            match track_kind {
                TrackKind::Video => asset.kind.is_visual(),
                TrackKind::Audio => {
                    matches!(asset.kind, AssetKind::Video | AssetKind::Audio)
                        && asset.metadata.has_audio_stream(clip.audio.stream_index)
                }
                TrackKind::OverlayText => false,
            }
        }
    }
}

fn validate_duplicate_selection(
    project: &Project,
    locked_tracks: &BTreeSet<TrackId>,
    selected: &BTreeSet<ClipId>,
    primary_id: &ClipId,
    delta: TimeUs,
    offset: i64,
    primary_target_index: usize,
    primary_timeline_start: TimeUs,
) -> ClipMoveValidity {
    let mut copies: Vec<(usize, TimeUs, TimeUs)> = vec![(
        primary_target_index,
        primary_timeline_start,
        primary_timeline_start.saturating_add(
            project
                .find_clip(primary_id)
                .map_or(0, |(_, _, clip)| clip.duration),
        ),
    )];
    let mut locked = false;
    let mut incompatible = false;
    let mut overlap = false;
    for id in selected {
        if id == primary_id {
            continue;
        }
        let Some((source_track, _, clip)) = project.find_clip(id) else {
            incompatible = true;
            continue;
        };
        let Some(source_index) = project
            .timeline
            .tracks
            .iter()
            .position(|track| track.id == source_track.id)
        else {
            incompatible = true;
            continue;
        };
        let Some(target_index) = usize::try_from(source_index as i64 + offset).ok() else {
            incompatible = true;
            continue;
        };
        let Some(target_track) = project.timeline.tracks.get(target_index) else {
            incompatible = true;
            continue;
        };
        if target_track.kind != source_track.kind
            || !clip_compatible_with_track(project, clip, target_track.kind)
        {
            incompatible = true;
            continue;
        }
        if locked_tracks.contains(&target_track.id) {
            locked = true;
            continue;
        }
        let Some(new_start) = clip.timeline_start.checked_add(delta).filter(|s| *s >= 0) else {
            incompatible = true;
            continue;
        };
        let Some(new_end) = new_start.checked_add(clip.duration) else {
            incompatible = true;
            continue;
        };
        if overlaps_track(target_track, &ClipId::from(""), new_start, clip.duration) {
            overlap = true;
            continue;
        }
        if copies.iter().any(|&(target, start, end)| {
            target == target_index && new_start < end && new_end > start
        }) {
            overlap = true;
            continue;
        }
        copies.push((target_index, new_start, new_end));
    }
    if locked {
        ClipMoveValidity::Locked
    } else if incompatible {
        ClipMoveValidity::Incompatible
    } else if overlap {
        ClipMoveValidity::Overlap
    } else {
        ClipMoveValidity::Valid
    }
}

fn validate_group_move(
    project: &Project,
    locked_tracks: &BTreeSet<TrackId>,
    selected: &BTreeSet<ClipId>,
    delta: TimeUs,
    offset: i64,
) -> ClipMoveValidity {
    let mut moved: Vec<(usize, TimeUs, TimeUs)> = Vec::new();
    for id in selected {
        let Some((source_track, _, clip)) = project.find_clip(id) else {
            return ClipMoveValidity::Incompatible;
        };
        let Some(source_index) = project
            .timeline
            .tracks
            .iter()
            .position(|track| track.id == source_track.id)
        else {
            return ClipMoveValidity::Incompatible;
        };
        if source_track.locked || locked_tracks.contains(&source_track.id) {
            return ClipMoveValidity::Locked;
        }
        let Ok(target_index) = usize::try_from(source_index as i64 + offset) else {
            return ClipMoveValidity::Incompatible;
        };
        let Some(target_track) = project.timeline.tracks.get(target_index) else {
            return ClipMoveValidity::Incompatible;
        };
        if locked_tracks.contains(&target_track.id) || target_track.locked {
            return ClipMoveValidity::Locked;
        }
        if !clip_compatible_with_track(project, clip, target_track.kind) {
            return ClipMoveValidity::Incompatible;
        }
        let Some(new_start) = clip
            .timeline_start
            .checked_add(delta)
            .filter(|start| *start >= 0)
        else {
            return ClipMoveValidity::Incompatible;
        };
        let Some(new_end) = new_start.checked_add(clip.duration) else {
            return ClipMoveValidity::Incompatible;
        };
        moved.push((target_index, new_start, new_end));
    }
    let mut overwrites = false;
    for (index, &(target_index, new_start, new_end)) in moved.iter().enumerate() {
        let Some(target_track) = project.timeline.tracks.get(target_index) else {
            return ClipMoveValidity::Incompatible;
        };
        for clip in &target_track.clips {
            if selected.contains(&clip.id) {
                continue;
            }
            if clip.timeline_start < new_end && clip.timeline_end() > new_start {
                overwrites = true;
            }
        }
        for &(other_target, other_start, other_end) in moved.iter().skip(index + 1) {
            if other_target == target_index && new_start < other_end && new_end > other_start {
                return ClipMoveValidity::Incompatible;
            }
        }
    }
    if overwrites {
        ClipMoveValidity::Overwrite
    } else {
        ClipMoveValidity::Valid
    }
}

fn overlaps_track(track: &Track, clip_id: &ClipId, start: TimeUs, duration: TimeUs) -> bool {
    if duration <= 0 || start < 0 || start.checked_add(duration).is_none() {
        return true;
    }
    let end = start + duration;
    let first = track
        .clips
        .partition_point(|clip| clip.timeline_end() <= start);
    for clip in track.clips.iter().skip(first) {
        if clip.timeline_start >= end {
            break;
        }
        if &clip.id != clip_id {
            return true;
        }
    }
    false
}

fn pixel_radius_us(viewport: &TimelineViewport, radius_px: f32, ui_scale: f32) -> TimeUs {
    let span = viewport.span_us();
    if span <= 0
        || !viewport.width.is_finite()
        || viewport.width <= 0.0
        || !radius_px.is_finite()
        || radius_px <= 0.0
    {
        return 0;
    }
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    let value =
        (span as f64 * f64::from(radius_px) * f64::from(scale) / f64::from(viewport.width)).round();
    if !value.is_finite() || value <= 0.0 {
        0
    } else if value >= TimeUs::MAX as f64 {
        TimeUs::MAX
    } else {
        value as TimeUs
    }
}

#[derive(Clone, Copy, Debug)]
struct SnapChoice {
    distance: i128,
    edge: MoveSnapEdge,
    time_us: TimeUs,
    new_start: TimeUs,
}

fn edge_rank(edge: MoveSnapEdge) -> u8 {
    match edge {
        MoveSnapEdge::Start => 0,
        MoveSnapEdge::End => 1,
    }
}

fn snap_is_better(candidate: &SnapChoice, current: Option<&SnapChoice>) -> bool {
    current.is_none_or(|current| {
        let candidate_key = (
            candidate.distance,
            edge_rank(candidate.edge),
            candidate.time_us,
            candidate.new_start,
        );
        let current_key = (
            current.distance,
            edge_rank(current.edge),
            current.time_us,
            current.new_start,
        );
        candidate_key < current_key
    })
}

/// Only legal placements compete for the closest snap. For short clips both edges
/// can be within the radius of the same cut, on opposite sides of its neighbor.
pub(crate) fn snap_clip_move_start(
    project: &Project,
    target_track: &Track,
    markers: &[Marker],
    playhead_us: TimeUs,
    dragged_clip_id: &ClipId,
    proposed_start: i128,
    duration: TimeUs,
    radius_px: f32,
    viewport: &TimelineViewport,
    ui_scale: f32,
) -> (TimeUs, Option<ClipMoveSnap>) {
    let max_start = TimeUs::MAX - duration.max(0);
    let raw_start = proposed_start.clamp(0, i128::from(max_start)) as TimeUs;
    if duration <= 0 || proposed_start <= 0 || proposed_start > i128::from(max_start) {
        return (raw_start, None);
    }
    let raw_end = raw_start + duration;
    let threshold = pixel_radius_us(viewport, radius_px, ui_scale);
    let mut best = None;
    let mut consider = |target: TimeUs| {
        for (edge, offset) in [(MoveSnapEdge::Start, 0), (MoveSnapEdge::End, duration)] {
            let new_start = i128::from(target) - i128::from(offset);
            let distance = (new_start - proposed_start).abs();
            if distance > i128::from(threshold) || !(0..=i128::from(max_start)).contains(&new_start)
            {
                continue;
            }
            let choice = SnapChoice {
                distance,
                edge,
                time_us: target,
                new_start: new_start as TimeUs,
            };
            if snap_is_better(&choice, best.as_ref())
                && !overlaps_track(target_track, dragged_clip_id, choice.new_start, duration)
            {
                best = Some(choice);
            }
        }
    };
    consider(0);
    let start_low = raw_start.saturating_sub(threshold);
    let start_high = raw_start.saturating_add(threshold);
    let end_low = raw_end.saturating_sub(threshold);
    let end_high = raw_end.saturating_add(threshold);
    // Only the thin pixel-radius windows around both clip edges are scanned so dragging a
    // long clip never walks clips across its whole duration.
    if start_high >= end_low {
        visit_snap_targets(
            project,
            markers,
            playhead_us,
            dragged_clip_id,
            start_low,
            end_high,
            &mut consider,
        );
    } else {
        visit_snap_targets(
            project,
            markers,
            playhead_us,
            dragged_clip_id,
            start_low,
            start_high,
            &mut consider,
        );
        visit_snap_targets(
            project,
            markers,
            playhead_us,
            dragged_clip_id,
            end_low,
            end_high,
            &mut consider,
        );
    }
    match best {
        Some(choice) => (
            choice.new_start,
            Some(ClipMoveSnap {
                time_us: choice.time_us,
            }),
        ),
        None => (raw_start, None),
    }
}

fn visit_snap_targets(
    project: &Project,
    markers: &[Marker],
    playhead_us: TimeUs,
    dragged_clip_id: &ClipId,
    low: TimeUs,
    high: TimeUs,
    consider: &mut impl FnMut(TimeUs),
) {
    if (low..=high).contains(&playhead_us) {
        consider(playhead_us);
    }
    let first = markers.partition_point(|marker| marker.time_us < low);
    for marker in markers[first..]
        .iter()
        .take_while(|marker| marker.time_us <= high)
    {
        consider(marker.time_us);
    }
    for track in &project.timeline.tracks {
        collect_track_snap_targets(track, dragged_clip_id, low, high, consider);
    }
}

fn collect_track_snap_targets(
    track: &Track,
    dragged_clip_id: &ClipId,
    low: TimeUs,
    high: TimeUs,
    consider: &mut impl FnMut(TimeUs),
) {
    let first = track
        .clips
        .partition_point(|clip| clip.timeline_start < low);
    let scan_start = first.saturating_sub(1);
    for clip in track.clips.iter().skip(scan_start) {
        if clip.timeline_start > high {
            break;
        }
        let clip_end = clip.timeline_end();
        if clip_end < low || &clip.id == dragged_clip_id {
            continue;
        }
        if (low..=high).contains(&clip.timeline_start) {
            consider(clip.timeline_start);
        }
        if (low..=high).contains(&clip_end) {
            consider(clip_end);
        }
        let local_low = low.saturating_sub(clip.timeline_start).max(0);
        let local_high = high.saturating_sub(clip.timeline_start).min(clip.duration);
        if local_low > local_high {
            continue;
        }
        let base = clip.timeline_start;
        let mut visit = |local_time_us: TimeUs| consider(base.saturating_add(local_time_us));
        visit_clip_keyframes(clip, local_low, local_high, &mut visit);
    }
}

fn visit_keyframes_in_range<T>(
    animated: &Animated<T>,
    low: TimeUs,
    high: TimeUs,
    visit: &mut impl FnMut(TimeUs),
) {
    if let Animated::Keyframed(keyframes) = animated {
        let start = keyframes.partition_point(|keyframe| keyframe.time_us < low);
        for keyframe in keyframes.iter().skip(start) {
            if keyframe.time_us > high {
                break;
            }
            visit(keyframe.time_us);
        }
    }
}

fn visit_clip_keyframes(clip: &Clip, low: TimeUs, high: TimeUs, visit: &mut impl FnMut(TimeUs)) {
    visit_keyframes_in_range(&clip.transform.position, low, high, visit);
    visit_keyframes_in_range(&clip.transform.scale, low, high, visit);
    visit_keyframes_in_range(&clip.transform.rotation, low, high, visit);
    visit_keyframes_in_range(&clip.transform.opacity, low, high, visit);
    visit_keyframes_in_range(&clip.layer_params.corner_radius, low, high, visit);
    visit_keyframes_in_range(&clip.layer_params.border_width, low, high, visit);
    visit_keyframes_in_range(&clip.audio.volume, low, high, visit);
    for effect in &clip.effects {
        visit_effect_keyframes(&effect.kind, low, high, visit);
    }
}

fn visit_effect_keyframes(
    kind: &EffectKind,
    low: TimeUs,
    high: TimeUs,
    visit: &mut impl FnMut(TimeUs),
) {
    match kind {
        EffectKind::Vignette {
            amount,
            midpoint,
            feather,
        } => {
            for value in [amount, midpoint, feather] {
                visit_keyframes_in_range(value, low, high, visit);
            }
        }
        EffectKind::DualKawaseBlur { radius } => {
            visit_keyframes_in_range(radius, low, high, visit);
        }
        EffectKind::DropShadow {
            offset_x,
            offset_y,
            blur,
            opacity,
        } => {
            visit_keyframes_in_range(offset_x, low, high, visit);
            visit_keyframes_in_range(offset_y, low, high, visit);
            visit_keyframes_in_range(blur, low, high, visit);
            visit_keyframes_in_range(opacity, low, high, visit);
        }
        EffectKind::ColorGrade {
            exposure,
            contrast,
            saturation,
            temperature,
            tint,
            lift,
            gamma,
            gain,
            ..
        } => {
            visit_keyframes_in_range(exposure, low, high, visit);
            visit_keyframes_in_range(contrast, low, high, visit);
            visit_keyframes_in_range(saturation, low, high, visit);
            visit_keyframes_in_range(temperature, low, high, visit);
            visit_keyframes_in_range(tint, low, high, visit);
            visit_keyframes_in_range(lift, low, high, visit);
            visit_keyframes_in_range(gamma, low, high, visit);
            visit_keyframes_in_range(gain, low, high, visit);
        }
        EffectKind::ChromaKey {
            similarity,
            smoothness,
            spill,
            ..
        } => {
            visit_keyframes_in_range(similarity, low, high, visit);
            visit_keyframes_in_range(smoothness, low, high, visit);
            visit_keyframes_in_range(spill, low, high, visit);
        }
    }
}

pub(crate) fn preview_override_for(
    drag: &ClipDrag,
    candidate: &ClipMoveCandidate,
    project: &Project,
) -> Option<PreviewOverride> {
    if drag.is_duplicate() || !candidate.is_valid() {
        return None;
    }
    let target_track_id = candidate.target_track_id.as_ref()?;
    let target_track_index = candidate.target_track_index?;
    let offset = target_track_index as i64 - drag.source_track_index as i64;
    let delta = candidate.timeline_start.saturating_sub(drag.source_start);
    let mut group = Vec::new();
    let group_active = !drag.independent && drag.group_ids.len() > 1;
    let mut group_changed = false;
    if group_active {
        for id in &drag.group_ids {
            if id == &drag.clip_id {
                continue;
            }
            let Some((source_track, _, clip)) = project.find_clip(id) else {
                continue;
            };
            let Some(source_index) = project
                .timeline
                .tracks
                .iter()
                .position(|track| track.id == source_track.id)
            else {
                continue;
            };
            let Ok(target_index) = usize::try_from(source_index as i64 + offset) else {
                continue;
            };
            let Some(lane) = project.timeline.tracks.get(target_index) else {
                continue;
            };
            let Some(timeline_start) = clip.timeline_start.checked_add(delta) else {
                continue;
            };
            if lane.id != source_track.id || timeline_start != clip.timeline_start {
                group_changed = true;
            }
            group.push(PreviewOverride {
                trim: None,
                clip_id: id.clone(),
                source_start: clip.timeline_start,
                target_track_id: lane.id.clone(),
                timeline_start,
                video_fade: None,
                group: Vec::new(),
                position: None,
                scale: None,
                rotation: None,
                crop: None,
                fit: None,
            });
        }
    }
    let primary_changed =
        target_track_id != &drag.source_track_id || candidate.timeline_start != drag.source_start;
    (primary_changed || group_changed).then(|| PreviewOverride {
        trim: None,
        clip_id: drag.clip_id.clone(),
        source_start: drag.source_start,
        target_track_id: target_track_id.clone(),
        timeline_start: candidate.timeline_start,
        video_fade: None,
        group,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    })
}

pub(crate) fn ghost_colors(
    tokens: &ThemeTokens,
    clip_is_text: bool,
    track_kind: TrackKind,
    valid: bool,
) -> (Color, Color) {
    if !valid {
        return (
            tokens.ui.danger.to_iced().scale_alpha(0.18),
            tokens.ui.danger.to_iced(),
        );
    }
    let fill = if clip_is_text {
        tokens.nle.clip_text_bg.to_iced()
    } else if track_kind == TrackKind::Audio {
        tokens.nle.clip_audio_bg.to_iced()
    } else {
        tokens.nle.clip_video_bg.to_iced()
    };
    (fill.scale_alpha(0.55), tokens.nle.selection_ring.to_iced())
}
