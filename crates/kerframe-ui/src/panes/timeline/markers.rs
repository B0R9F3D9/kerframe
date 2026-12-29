//! Timeline snapping helpers for clip edges, marker times and frame boundaries.

use kerframe_core::{ClipId, Marker, MarkerId, Project, TimeUs};

/// Snaps a candidate time to clip edges, marker times or frame boundaries within `threshold_us`.
#[must_use]
pub fn snap_time_us(
    project: &Project,
    markers: &[Marker],
    candidate_us: TimeUs,
    threshold_us: TimeUs,
) -> TimeUs {
    snap_time_us_with_context(project, markers, None, None, candidate_us, threshold_us)
}

/// Snapping variant for timeline gestures: includes the playhead and frame grid, and can
/// exclude the clip being trimmed so it never snaps to its own stale boundaries.
#[must_use]
pub fn snap_time_us_with_context(
    project: &Project,
    markers: &[Marker],
    playhead_us: Option<TimeUs>,
    exclude_clip: Option<&ClipId>,
    candidate_us: TimeUs,
    threshold_us: TimeUs,
) -> TimeUs {
    snap_time_us_filtered(
        project,
        markers,
        playhead_us,
        exclude_clip,
        None,
        candidate_us,
        threshold_us,
    )
}

pub(crate) fn snap_marker_time(
    project: &Project,
    marker_id: &MarkerId,
    playhead_us: Option<TimeUs>,
    candidate_us: TimeUs,
    threshold_us: TimeUs,
) -> TimeUs {
    snap_time_us_filtered(
        project,
        &project.timeline.markers,
        playhead_us,
        None,
        Some(marker_id),
        candidate_us,
        threshold_us,
    )
}

fn snap_time_us_filtered(
    project: &Project,
    markers: &[Marker],
    playhead_us: Option<TimeUs>,
    exclude_clip: Option<&ClipId>,
    exclude_marker: Option<&MarkerId>,
    candidate_us: TimeUs,
    threshold_us: TimeUs,
) -> TimeUs {
    let mut best = candidate_us;
    let mut best_distance = threshold_us.saturating_add(1);
    let mut consider = |time: TimeUs| {
        let distance = (time - candidate_us).abs();
        if distance <= threshold_us && distance < best_distance {
            best = time;
            best_distance = distance;
        }
    };
    let fps = project.canvas.fps;
    let frame = fps.us_to_rounded_frame_floor(candidate_us.max(0));
    consider(fps.frame_to_us_round(frame));
    if frame < i64::MAX {
        consider(fps.frame_to_us_round(frame.saturating_add(1)));
    }
    if let Some(playhead) = playhead_us {
        consider(playhead);
    }
    for marker in markers {
        if exclude_marker == Some(&marker.id) {
            continue;
        }
        consider(marker.time_us);
    }
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            if exclude_clip == Some(&clip.id) {
                continue;
            }
            consider(clip.timeline_start);
            consider(clip.timeline_end());
        }
    }
    best
}
