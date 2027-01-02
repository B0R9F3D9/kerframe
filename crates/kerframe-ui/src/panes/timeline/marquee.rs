//! Marquee (box) selection state and hit computation for the timeline canvas.

use std::collections::BTreeSet;

use iced::Point;
use kerframe_core::{ClipId, Project, TimeUs, TrackId};

use crate::panes::timeline::{TimelineGeometry, TimelineViewport};

#[derive(Clone, Copy, Debug)]
pub(crate) struct MarqueeDrag {
    pub origin: Point,
    pub current: Point,
    pub additive: bool,
}

impl MarqueeDrag {
    pub(crate) fn rect_bounds(self) -> (f32, f32, f32, f32) {
        (
            self.origin.x.min(self.current.x),
            self.origin.y.min(self.current.y),
            self.origin.x.max(self.current.x),
            self.origin.y.max(self.current.y),
        )
    }

    pub(crate) fn exceeded_threshold(self, ui_scale: f32) -> bool {
        let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
            ui_scale
        } else {
            1.0
        };
        let threshold = 3.0 * scale;
        let (x0, y0, x1, y1) = self.rect_bounds();
        x1 - x0 > threshold || y1 - y0 > threshold
    }
}

/// Returns clip IDs intersecting the box in canvas-local coordinates. The vertical range
/// covers whole track rows; the horizontal range is converted to timeline time.
pub(crate) fn clips_in_marquee(
    project: &Project,
    viewport: &TimelineViewport,
    ui_scale: f32,
    locked_tracks: &BTreeSet<TrackId>,
    origin: Point,
    current: Point,
) -> Vec<ClipId> {
    let x0 = origin.x.min(current.x);
    let x1 = origin.x.max(current.x);
    let y0 = origin.y.min(current.y);
    let y1 = origin.y.max(current.y);
    if x1 <= x0 || y1 <= y0 {
        return Vec::new();
    }
    let geometry = TimelineGeometry::new(viewport, ui_scale);
    if y1 <= geometry.ruler_height {
        return Vec::new();
    }
    let top_y = y0.max(geometry.ruler_height);
    let start_us: TimeUs = viewport.x_to_time(x0.clamp(0.0, viewport.width.max(1.0)));
    let end_us: TimeUs = viewport.x_to_time(x1.clamp(0.0, viewport.width.max(1.0)));
    if end_us <= start_us {
        return Vec::new();
    }
    let mut selected = Vec::new();
    for (track_index, track) in project.timeline.tracks.iter().enumerate() {
        if track.locked || locked_tracks.contains(&track.id) {
            continue;
        }
        let top = geometry.track_top(track_index);
        let height = geometry.track_height_at(track_index);
        let bottom = top + height;
        if bottom <= top_y || top >= y1 {
            continue;
        }
        let (clip_top, clip_bottom) = geometry.clip_vertical_range_from_top(top, track_index);
        if clip_bottom <= top_y || clip_top >= y1 {
            continue;
        }
        let first = track
            .clips
            .partition_point(|clip| clip.timeline_end() <= start_us);
        for clip in track.clips.iter().skip(first) {
            if clip.timeline_start >= end_us {
                break;
            }
            if clip.timeline_end() > start_us {
                selected.push(clip.id.clone());
            }
        }
    }
    selected
}
