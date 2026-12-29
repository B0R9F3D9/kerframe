use iced::Rectangle;
use kerframe_core::{AssetStatus, Clip, Project, TimeUs, TrackKind};

use super::MAX_FILMSTRIP_SLOTS_PER_CLIP;
use crate::timeline_geometry::{TimelineGeometry, TimelineViewport, visible_clips};

pub(super) fn resolve_keyframe_pts(keyframes: &[TimeUs], target: TimeUs) -> Option<TimeUs> {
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

pub(super) struct VisibleClip<'a> {
    pub(super) track_kind: TrackKind,
    pub(super) clip: &'a Clip,
    pub(super) asset_kind: kerframe_core::AssetKind,
    pub(super) content_rect: Rectangle,
    pub(super) clip_visible_start_us: TimeUs,
    pub(super) clip_visible_end_us: TimeUs,
}

pub(super) fn visible_timeline_clips<'a>(
    project: &'a Project,
    viewport: &TimelineViewport,
    geometry: &TimelineGeometry,
    canvas_height: f32,
    ui_scale: f32,
    border_width: f32,
) -> Vec<VisibleClip<'a>> {
    let width = viewport.width;
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    let border_width = if border_width.is_finite() && border_width > 0.0 {
        border_width
    } else {
        1.0
    };
    let border_pad = (border_width * scale).max(0.0);
    let mut out = Vec::new();
    for (track_index, track) in project.timeline.tracks.iter().enumerate() {
        let track_top = geometry.track_top(track_index);
        if track_top >= canvas_height {
            continue;
        }
        let (clip_top, clip_bottom) = geometry.clip_vertical_range(track_index);
        let (content_top, content_bottom) = geometry.clip_content_range(track_index);
        if clip_bottom <= 0.0 || clip_top >= canvas_height {
            continue;
        }
        let visible = visible_clips(track, viewport.start_us, viewport.end_us);
        for clip in visible {
            let Some(asset_id) = clip.asset_id() else {
                continue;
            };
            let Some(asset) = project.assets.get(asset_id) else {
                continue;
            };
            if asset.status != AssetStatus::Online {
                continue;
            }
            let x0 = viewport.time_to_x(clip.timeline_start);
            let x1 = viewport.time_to_x(clip.timeline_end());
            let visible_x0 = x0.max(0.0);
            let visible_x1 = x1.min(width);
            if visible_x1 <= visible_x0 {
                continue;
            }
            let clip_visible_start = clip.timeline_start.max(viewport.start_us);
            let clip_visible_end = clip.timeline_end().min(viewport.end_us);
            if clip_visible_end <= clip_visible_start {
                continue;
            }
            let content_rect = Rectangle {
                x: visible_x0 + border_pad,
                y: content_top + border_pad,
                width: (visible_x1 - visible_x0 - border_pad * 2.0).max(0.0),
                height: (content_bottom - content_top - border_pad * 2.0).max(0.0),
            };
            if content_rect.width <= 0.0 || content_rect.height <= 0.0 {
                continue;
            }
            out.push(VisibleClip {
                track_kind: track.kind,
                clip: clip.as_ref(),
                asset_kind: asset.kind,
                content_rect,
                clip_visible_start_us: clip_visible_start,
                clip_visible_end_us: clip_visible_end,
            });
        }
    }
    out
}

pub(super) fn clip_source_range(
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

#[derive(Clone, Copy, Debug)]
pub(super) struct FilmstripSlotPlan {
    pub(super) timeline_start_us: TimeUs,
    pub(super) timeline_end_us: TimeUs,
    pub(super) target_source_pts_us: TimeUs,
}

pub(super) fn filmstrip_slot_plans(
    clip: &Clip,
    visible_start_us: TimeUs,
    visible_end_us: TimeUs,
    viewport: &TimelineViewport,
    content_rect: Rectangle,
    ui_scale: f32,
    is_still_image: bool,
) -> Vec<FilmstripSlotPlan> {
    if visible_end_us <= visible_start_us
        || viewport.end_us <= viewport.start_us
        || viewport.width <= 0.0
        || content_rect.height <= 0.0
    {
        return Vec::new();
    }
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    let tile_px = (content_rect.height * (160.0 / 90.0)).clamp(24.0 * scale, 240.0 * scale);
    let slot_duration_us = ((viewport.span_us() as f64) * f64::from(tile_px)
        / f64::from(viewport.width))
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
