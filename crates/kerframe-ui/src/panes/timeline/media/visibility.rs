use iced::Rectangle;
use kerframe_core::{AssetStatus, Clip, Project, TimeUs, TrackKind};
use kerframe_session::timeline_media::{
    FilmstripSlotPlan, filmstrip_slot_plans as session_filmstrip_slot_plans,
};

use crate::panes::timeline::geometry::{TimelineGeometry, TimelineViewport, visible_clips};

pub(crate) struct VisibleClip<'a> {
    pub(crate) track_kind: TrackKind,
    pub(crate) clip: &'a Clip,
    pub(crate) asset_kind: kerframe_core::AssetKind,
    pub(crate) content_rect: Rectangle,
    pub(crate) clip_visible_start_us: TimeUs,
    pub(crate) clip_visible_end_us: TimeUs,
}

pub(crate) fn visible_timeline_clips<'a>(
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
        let (clip_top, clip_bottom) = geometry.clip_vertical_range_from_top(track_top, track_index);
        let (content_top, content_bottom) = (clip_top + geometry.clip_header_height(), clip_bottom);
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

pub(crate) fn filmstrip_slot_plans(
    clip: &Clip,
    visible_start_us: TimeUs,
    visible_end_us: TimeUs,
    viewport: &TimelineViewport,
    content_rect: Rectangle,
    ui_scale: f32,
    is_still_image: bool,
) -> Vec<FilmstripSlotPlan> {
    session_filmstrip_slot_plans(
        clip,
        visible_start_us,
        visible_end_us,
        viewport.start_us,
        viewport.end_us,
        viewport.width,
        content_rect.height,
        ui_scale,
        is_still_image,
    )
}
