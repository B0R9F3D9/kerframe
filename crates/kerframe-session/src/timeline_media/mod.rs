//! Pure timeline media planning helpers shared by the GUI timeline scheduler.
//!
//! GPU atlas ownership, `iced_wgpu` primitive construction and UI job telemetry remain in
//! `kerframe-ui`; this module contains the pixel/geometry-independent clip source math.

use kerframe_core::{Clip, TimeUs};

const MAX_FILMSTRIP_SLOTS_PER_CLIP: usize = 64;

/// Resolves the preceding keyframe timestamp for a target source timestamp.
#[must_use]
pub fn resolve_keyframe_pts(keyframes: &[TimeUs], target: TimeUs) -> Option<TimeUs> {
    if keyframes.is_empty() {
        return None;
    }
    let index = keyframes.partition_point(|&pts| pts <= target);
    Some(if index == 0 {
        keyframes[0]
    } else {
        keyframes[index - 1]
    })
}

/// Maps the visible timeline interval of a clip to its source interval.
#[must_use]
pub fn clip_source_range(
    clip: &Clip,
    visible_start_us: TimeUs,
    visible_end_us: TimeUs,
) -> Option<(TimeUs, TimeUs)> {
    if visible_end_us <= visible_start_us || clip.duration <= 0 {
        return None;
    }
    let local_start = visible_start_us.saturating_sub(clip.timeline_start).max(0);
    let local_end = visible_end_us.saturating_sub(clip.timeline_start).max(0);
    let first = clip.source_time_at(local_start)?.max(0);
    let second = clip.source_time_at(local_end)?.max(0);
    let (start, end) = (first.min(second), first.max(second));
    (end > start).then_some((start, end))
}

/// One filmstrip tile slot planned for a visible clip.
#[derive(Clone, Copy, Debug)]
pub struct FilmstripSlotPlan {
    pub timeline_start_us: TimeUs,
    pub timeline_end_us: TimeUs,
    pub target_source_pts_us: TimeUs,
}

/// Plans filmstrip slots for a visible clip without depending on UI pixel rectangles or viewport types.
#[must_use]
pub fn filmstrip_slot_plans(
    clip: &Clip,
    visible_start_us: TimeUs,
    visible_end_us: TimeUs,
    viewport_start_us: TimeUs,
    viewport_end_us: TimeUs,
    viewport_width: f32,
    content_height: f32,
    ui_scale: f32,
    is_still_image: bool,
) -> Vec<FilmstripSlotPlan> {
    if visible_end_us <= visible_start_us
        || viewport_end_us <= viewport_start_us
        || viewport_width <= 0.0
        || content_height <= 0.0
    {
        return Vec::new();
    }
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    let tile_px = (content_height * (160.0 / 90.0)).clamp(24.0 * scale, 240.0 * scale);
    let span_us = viewport_end_us.saturating_sub(viewport_start_us);
    let slot_duration_us = ((span_us as f64) * f64::from(tile_px) / f64::from(viewport_width))
        .round()
        .max(1.0) as TimeUs;
    if slot_duration_us <= 0 {
        return Vec::new();
    }
    let clip_start = clip.timeline_start;
    let offset = visible_start_us.saturating_sub(clip_start).max(0);
    let slot_index = offset / slot_duration_us;
    let mut slot_start = clip_start.saturating_add(slot_index.saturating_mul(slot_duration_us));
    let mut plans = Vec::new();
    while slot_start < visible_end_us && plans.len() < MAX_FILMSTRIP_SLOTS_PER_CLIP {
        let slot_end = slot_start.saturating_add(slot_duration_us);
        if slot_end <= slot_start {
            break;
        }
        let local = slot_start.saturating_sub(clip_start).max(0);
        let target_source_pts_us = if is_still_image {
            0
        } else {
            clip.source_time_at(local).unwrap_or(clip.source_in).max(0)
        };
        plans.push(FilmstripSlotPlan {
            timeline_start_us: slot_start,
            timeline_end_us: slot_end,
            target_source_pts_us,
        });
        let next = slot_start.saturating_add(slot_duration_us);
        if next <= slot_start {
            break;
        }
        slot_start = next;
    }
    plans
}
