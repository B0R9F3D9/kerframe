//! Timeline canvas decoration drawing shared by the program and overlay passes.

use super::TimelineMode;
use kerframe_design::icons::Icon;
use std::collections::BTreeSet;

use iced::mouse::ScrollDelta;
use iced::widget::canvas;
use iced::{Point, Rectangle, Size};
use kerframe_core::{
    AssetId, Clip, ClipId, LinkGroupId, MarkerColor, Project, TimeRemap, TimeUs, Track, TrackKind,
};

use super::move_drag;
use super::move_drag::{ClipDrag, ClipMoveCandidate};
use super::{
    WHEEL_LINE_SCROLL_PX, WHEEL_LINE_ZOOM_BASE, WHEEL_PIXEL_ZOOM_SENSITIVITY,
    WHEEL_ZOOM_MAX_FACTOR, WHEEL_ZOOM_MIN_FACTOR,
};
use crate::panes::timeline::geometry::{TimelineGeometry, TimelineViewport};
use kerframe_design::fonts;
use kerframe_design::theme::{HexColor, PaletteColor, ThemeTokens};

// Canvas text wraps vertically with no height limit. Reserve a single line of
// Geist Mono, including padding, even when a split leaves a very short clip.
pub(crate) fn timeline_label(text: &str, width: f32, scale: f32) -> Option<String> {
    let mut remaining = width / scale - 8.0;
    let mut label = String::new();
    for ch in text.chars() {
        let advance = if ch.is_ascii() { 7.0 } else { 12.0 };
        if remaining < advance || ch.is_control() {
            if label.chars().count() < 2 {
                return None;
            }
            label.pop();
            label.push('…');
            break;
        }
        remaining -= advance;
        label.push(ch);
    }
    (!label.is_empty()).then_some(label)
}

pub(crate) fn agent_outline(frame: &mut canvas::Frame, rect: Rectangle, tokens: &ThemeTokens) {
    // iced_wgpu applies line dashes to paths only.
    let outline = canvas::Path::rectangle(
        Point::new(rect.x + 0.5, rect.y + 0.5),
        Size::new((rect.width - 1.0).max(0.0), (rect.height - 1.0).max(0.0)),
    );
    frame.stroke(
        &outline,
        canvas::Stroke {
            line_dash: canvas::LineDash {
                segments: &[4.0, 3.0],
                offset: 0,
            },
            ..canvas::Stroke::default()
                .with_width(1.0)
                .with_color(tokens.nle.agent_highlight.to_iced())
        },
    );
}

pub(crate) fn draw_clip_frame(
    frame: &mut canvas::Frame,
    rect: Rectangle,
    tokens: &ThemeTokens,
    track: &Track,
    clip: &Clip,
    selected: &BTreeSet<ClipId>,
    selected_link_groups: &BTreeSet<LinkGroupId>,
) {
    if track.hidden || track.locked {
        let dim = if track.locked && track.hidden {
            0.62
        } else if track.locked {
            0.48
        } else {
            0.34
        };
        frame.fill_rectangle(
            rect.position(),
            rect.size(),
            tokens.ui.bg_base.to_iced().scale_alpha(dim),
        );
    }
    let is_selected = selected.contains(&clip.id);
    let border_color = if is_selected {
        tokens.nle.selection_ring.to_iced()
    } else if clip
        .link_group
        .as_ref()
        .is_some_and(|group| selected_link_groups.contains(group))
    {
        tokens.nle.linked_ring.to_iced()
    } else if track.locked {
        tokens.ui.text_muted.to_iced()
    } else if clip.is_text() {
        tokens.nle.clip_text_border.to_iced()
    } else if track.kind == TrackKind::Audio {
        tokens.nle.clip_audio_border.to_iced()
    } else {
        tokens.nle.clip_video_border.to_iced()
    };
    frame.stroke_rectangle(
        rect.position(),
        rect.size(),
        canvas::Stroke::default()
            .with_color(border_color)
            .with_width(if is_selected {
                2.0 * tokens.metrics.border_width
            } else {
                tokens.metrics.border_width
            }),
    );
}

pub(crate) fn draw_overlap_hatch(frame: &mut canvas::Frame, rect: Rectangle, tokens: &ThemeTokens) {
    if !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return;
    }
    let color = tokens.ui.warning.to_iced();
    frame.fill_rectangle(rect.position(), rect.size(), color.scale_alpha(0.18));
    frame.stroke_rectangle(
        rect.position(),
        rect.size(),
        canvas::Stroke::default()
            .with_color(color)
            .with_width(tokens.metrics.border_width),
    );
    let spacing = (7.0 * tokens.ui_scale.max(0.25)).max(3.0);
    let height = rect.height;
    let mut start_x = rect.x - height;
    let end_x = rect.x + rect.width;
    while start_x < end_x {
        let t0 = (rect.x - start_x).max(0.0);
        let t1 = (end_x - start_x).min(height);
        if t1 > t0 {
            let line = canvas::Path::line(
                Point::new(start_x + t0, rect.y + height - t0),
                Point::new(start_x + t1, rect.y + height - t1),
            );
            frame.stroke(
                &line,
                canvas::Stroke::default()
                    .with_color(color.scale_alpha(0.8))
                    .with_width(tokens.metrics.border_width),
            );
        }
        start_x += spacing;
    }
}

pub(crate) fn draw_move_overlay(
    frame: &mut canvas::Frame,
    size: Size,
    viewport: &TimelineViewport,
    tokens: &ThemeTokens,
    project: &Project,
    drag: &ClipDrag,
    candidate: &ClipMoveCandidate,
    selected: &BTreeSet<ClipId>,
) {
    let geometry = TimelineGeometry::new(viewport, tokens.ui_scale);
    let scale = geometry.scale;
    if candidate.new_track_kind.is_some() {
        draw_new_track_overlay(frame, size, viewport, tokens, project, drag, candidate);
        return;
    }
    let target_index = candidate
        .target_track_index
        .unwrap_or(drag.source_track_index);
    let offset = target_index as i64 - drag.source_track_index as i64;
    let delta = candidate.timeline_start.saturating_sub(drag.source_start);
    let mut placements = move_placements(project, drag, selected, offset, delta);
    if placements.is_empty() {
        let track_kind = project
            .timeline
            .tracks
            .get(target_index)
            .map_or(drag.source_track_kind, |track| track.kind);
        placements.push((
            drag.clip_id.clone(),
            drag.clip_is_text,
            drag.duration,
            track_kind,
            target_index,
            candidate.timeline_start,
        ));
    }
    let overwrite = candidate.validity == move_drag::ClipMoveValidity::Overwrite;
    let moved_selected: BTreeSet<ClipId> =
        if !drag.is_duplicate() && selected.contains(&drag.clip_id) && selected.len() > 1 {
            selected.clone()
        } else {
            BTreeSet::from([drag.clip_id.clone()])
        };
    for (clip_id, clip_is_text, duration, track_kind, lane_index, start_us) in placements {
        let (clip_top, clip_bottom) = geometry.clip_vertical_range(lane_index);
        let start_us = start_us.max(0);
        let end_us = start_us.saturating_add(duration);
        let x0 = viewport.time_to_x(start_us);
        let x1 = viewport.time_to_x(end_us);
        let visible_x0 = x0.max(0.0);
        let visible_x1 = x1.min(size.width);
        if visible_x1 <= visible_x0 {
            continue;
        }
        let rect = Rectangle {
            x: visible_x0,
            y: clip_top,
            width: visible_x1 - visible_x0,
            height: (clip_bottom - clip_top).max(0.0),
        };
        let (fill, border) =
            move_drag::ghost_colors(tokens, clip_is_text, track_kind, candidate.is_valid());
        draw_ghost_rect(frame, rect, (fill, border), tokens);
        if overwrite && let Some(lane) = project.timeline.tracks.get(lane_index) {
            for existing in &lane.clips {
                if moved_selected.contains(&existing.id) {
                    continue;
                }
                let overlap_start = start_us.max(existing.timeline_start);
                let overlap_end = end_us.min(existing.timeline_end());
                if overlap_end <= overlap_start {
                    continue;
                }
                let overlap_x0 = viewport.time_to_x(overlap_start).max(0.0);
                let overlap_x1 = viewport.time_to_x(overlap_end).min(size.width);
                if overlap_x1 > overlap_x0 {
                    let (lane_top, lane_bottom) = geometry.clip_vertical_range(lane_index);
                    draw_overlap_hatch(
                        frame,
                        Rectangle {
                            x: overlap_x0,
                            y: lane_top,
                            width: overlap_x1 - overlap_x0,
                            height: (lane_bottom - lane_top).max(0.0),
                        },
                        tokens,
                    );
                }
            }
        }
        if let Some(label) = timeline_label(clip_id.as_str(), rect.width, scale) {
            let mut text = canvas::Text::from(label);
            text.position = Point::new(rect.x + 4.0 * scale, rect.y + 4.0 * scale);
            text.color = tokens.ui.text_primary.to_iced();
            draw_mono_label(frame, text, scale);
        }
    }
    if let Some(snap) = candidate.snap {
        draw_snap_guide(frame, size, viewport, tokens, scale, snap.time_us);
    }
}

fn draw_new_track_overlay(
    frame: &mut canvas::Frame,
    size: Size,
    viewport: &TimelineViewport,
    tokens: &ThemeTokens,
    project: &Project,
    drag: &ClipDrag,
    candidate: &ClipMoveCandidate,
) {
    let Some(kind) = candidate.new_track_kind else {
        return;
    };
    let geometry = TimelineGeometry::new(viewport, tokens.ui_scale);
    let scale = geometry.scale;
    let tracks = &project.timeline.tracks;
    let (min_top, max_bottom) = if tracks.is_empty() {
        (geometry.ruler_height, geometry.ruler_height)
    } else {
        let mut top = f32::INFINITY;
        let mut bottom = f32::NEG_INFINITY;
        for index in 0..tracks.len() {
            top = top.min(geometry.track_top(index));
            bottom = bottom.max(geometry.track_top(index) + geometry.track_height_at(index));
        }
        (top, bottom)
    };
    let row_top = if kind == TrackKind::Audio {
        max_bottom
    } else {
        min_top
    };
    let row_height = geometry.track_height;
    frame.fill_rectangle(
        Point::new(0.0, row_top),
        Size::new(size.width, row_height),
        tokens.ui.bg_hover.to_iced().scale_alpha(0.55),
    );
    frame.stroke_rectangle(
        Point::new(0.0, row_top),
        Size::new(size.width, row_height),
        canvas::Stroke::default()
            .with_color(tokens.nle.selection_ring.to_iced())
            .with_width(tokens.metrics.border_width),
    );
    let prefix = match kind {
        TrackKind::Video => "V",
        TrackKind::Audio => "A",
        TrackKind::OverlayText => "T",
    };
    let next_number = tracks.iter().filter(|track| track.kind == kind).count() + 1;
    Icon::Plus.draw(
        frame,
        Point::new(8. * scale, row_top + 5. * scale),
        12. * scale,
        tokens.ui.text_primary.to_iced(),
    );
    let mut row_label = canvas::Text::from(format!("{prefix}{next_number}"));
    row_label.position = Point::new(22.0 * scale, row_top + 4.0 * scale);
    row_label.color = tokens.ui.text_primary.to_iced();
    draw_mono_label(frame, row_label, scale);
    let clip_top = row_top + geometry.clip_inset;
    let clip_bottom = row_top + row_height - geometry.clip_inset;
    let start_us = candidate.timeline_start.max(0);
    let end_us = start_us.saturating_add(drag.duration);
    let visible_x0 = viewport.time_to_x(start_us).max(0.0);
    let visible_x1 = viewport.time_to_x(end_us).min(size.width);
    if visible_x1 > visible_x0 && clip_bottom > clip_top {
        let rect = Rectangle {
            x: visible_x0,
            y: clip_top,
            width: visible_x1 - visible_x0,
            height: clip_bottom - clip_top,
        };
        let (fill, border) = move_drag::ghost_colors(tokens, drag.clip_is_text, kind, true);
        draw_ghost_rect(frame, rect, (fill, border), tokens);
        if let Some(label) = timeline_label(drag.clip_id.as_str(), rect.width, scale) {
            let mut text = canvas::Text::from(label);
            text.position = Point::new(rect.x + 4.0 * scale, rect.y + 4.0 * scale);
            text.color = tokens.ui.text_primary.to_iced();
            draw_mono_label(frame, text, scale);
        }
    }
}

type MovePlacement = (ClipId, bool, TimeUs, TrackKind, usize, TimeUs);

fn move_placements(
    project: &Project,
    drag: &ClipDrag,
    selected: &BTreeSet<ClipId>,
    offset: i64,
    delta: TimeUs,
) -> Vec<MovePlacement> {
    let mut placements = Vec::new();
    if selected.contains(&drag.clip_id) && selected.len() > 1 {
        for id in selected {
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
            let Ok(lane_index) = usize::try_from(source_index as i64 + offset) else {
                continue;
            };
            let Some(lane) = project.timeline.tracks.get(lane_index) else {
                continue;
            };
            let Some(start_us) = clip.timeline_start.checked_add(delta) else {
                continue;
            };
            placements.push((
                clip.id.clone(),
                clip.is_text(),
                clip.duration,
                lane.kind,
                lane_index,
                start_us,
            ));
        }
    }
    placements
}

fn draw_snap_guide(
    frame: &mut canvas::Frame,
    size: Size,
    viewport: &TimelineViewport,
    tokens: &ThemeTokens,
    scale: f32,
    time_us: TimeUs,
) {
    let guide_x = viewport.time_to_x(time_us);
    if !(0.0..=size.width).contains(&guide_x) {
        return;
    }
    let guide_width = tokens.metrics.border_width * scale;
    frame.fill_rectangle(
        Point::new(guide_x - guide_width * 0.5, 0.0),
        Size::new(guide_width, size.height),
        tokens.nle.snap_guide.to_iced(),
    );
}

pub(crate) fn marker_color(tokens: &ThemeTokens, color: Option<MarkerColor>) -> HexColor {
    let palette = match color {
        Some(MarkerColor::Blue) => PaletteColor::Blue,
        Some(MarkerColor::Teal) => PaletteColor::Teal,
        Some(MarkerColor::Green) => PaletteColor::Green,
        Some(MarkerColor::Yellow) => PaletteColor::Yellow,
        Some(MarkerColor::Orange) => PaletteColor::Orange,
        Some(MarkerColor::Purple) => PaletteColor::Purple,
        Some(MarkerColor::Red) => PaletteColor::Red,
        Some(MarkerColor::Gray) => PaletteColor::Gray,
        None => return tokens.nle.keyframe_diamond,
    };
    tokens.nle.marker_color(palette)
}

pub(crate) fn marker_flag_geometry(tokens: &ThemeTokens) -> (f32, f32, f32) {
    let scale = tokens.ui_scale.max(0.25);
    (2.0 * scale, 7.0 * scale, 10.0 * scale)
}

pub(crate) fn draw_markers(
    frame: &mut canvas::Frame,
    viewport: &TimelineViewport,
    tokens: &ThemeTokens,
    project: &Project,
    mode: TimelineMode,
    ruler_height: f32,
    size: Size,
) {
    let markers = &project.timeline.markers;
    if markers.is_empty() {
        return;
    }
    let show_ruler = mode != TimelineMode::TracksOnly;
    let scale = tokens.ui_scale.max(0.25);
    let width = tokens.metrics.border_width.max(0.5);
    let (ruler_top, flag_width, flag_height) = marker_flag_geometry(tokens);
    let top = if show_ruler { ruler_top } else { 0.0 };
    let first = markers.partition_point(|marker| marker.time_us < viewport.start_us);
    for (offset, marker) in markers[first..].iter().enumerate() {
        if marker.time_us > viewport.end_us {
            break;
        }
        let x = viewport.time_to_x(marker.time_us);
        if x < -flag_width || x > size.width {
            continue;
        }
        let color = marker_color(tokens, marker.color);
        frame.fill_rectangle(
            Point::new(x, top),
            Size::new(width, (size.height - top).max(0.0)),
            color.to_iced().scale_alpha(0.75),
        );
        if show_ruler {
            let path = marker_flag(x, top, flag_width, flag_height);
            frame.fill(&path, color.to_iced());
        }
        if show_ruler && !marker.name.trim().is_empty() && ruler_height > 0.0 {
            let label_left = x + flag_width + 3.0 * scale;
            let next_x = markers
                .iter()
                .skip(first + offset + 1)
                .map(|next| viewport.time_to_x(next.time_us))
                .find(|candidate| *candidate > x + 0.01);
            let right_limit = next_x.map_or(size.width, |next| next - 3.0 * scale);
            let available = (right_limit.min(size.width) - label_left).max(0.0);
            if available > 8.0 * scale
                && let Some(text) =
                    timeline_label(&marker.name, available.min(140.0 * scale), scale)
            {
                let box_width = badge_background_width(&text, available + 4.0 * scale, scale);
                frame.fill_rectangle(
                    Point::new(label_left, top),
                    Size::new(box_width, flag_height + 2.0 * scale),
                    tokens.nle.badge_bg.to_iced().scale_alpha(0.9),
                );
                let mut label = canvas::Text::from(text);
                label.position = Point::new(label_left + 2.0 * scale, top + 1.0 * scale);
                label.color = tokens.ui.text_primary.to_iced();
                label.size = (10.0 * scale).into();
                label.font = fonts::GEIST_MONO;
                frame.fill_text(label);
            }
        }
    }
}

pub(crate) fn clip_badge_text(
    project: &Project,
    clip: &Clip,
    proxy_assets: &BTreeSet<AssetId>,
) -> String {
    let mut badges: Vec<String> = Vec::new();
    if !clip.effects.is_empty() || !clip.audio.effects.is_empty() {
        badges.push("fx".to_owned());
    }
    if let Some(group) = &clip.link_group {
        let participants = project
            .timeline
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .filter(|other| other.link_group.as_ref() == Some(group))
            .count();
        if participants >= 2 {
            badges.push("link".to_owned());
        }
    }
    match &clip.time_remap {
        TimeRemap::Constant { speed, reverse } if *speed != 1.0 || *reverse => {
            badges.push(format!("speed {speed:.1}x"));
        }
        TimeRemap::SpeedCurve { .. } => badges.push("speed".to_owned()),
        TimeRemap::FreezeFrame { .. } => badges.push("freeze".to_owned()),
        _ => {}
    }
    if let Some(id) = clip.asset_id() {
        if proxy_assets.contains(id) {
            badges.push("proxy".to_owned());
        }
        if project
            .assets
            .get(id)
            .is_some_and(|asset| asset.status == kerframe_core::AssetStatus::MissingMedia)
        {
            badges.push("offline".to_owned());
        }
    }
    if !clip.enabled {
        badges.push("off".to_owned());
    }
    badges.join(" ")
}

pub(crate) fn badge_background_width(label: &str, rect_width: f32, scale: f32) -> f32 {
    (label.chars().count() as f32 * 6.2 * scale + 4.0 * scale)
        .min((rect_width - 4.0 * scale).max(0.0))
}

pub(crate) fn wheel_parameters(delta: ScrollDelta) -> (f32, f64) {
    match delta {
        ScrollDelta::Lines { x, y } => {
            let dx = if x.is_finite() {
                x * WHEEL_LINE_SCROLL_PX
            } else {
                0.0
            };
            let zoom = if y.is_finite() {
                WHEEL_LINE_ZOOM_BASE
                    .powf(f64::from(y))
                    .clamp(WHEEL_ZOOM_MIN_FACTOR, WHEEL_ZOOM_MAX_FACTOR)
            } else {
                1.0
            };
            (dx, zoom)
        }
        ScrollDelta::Pixels { x, y } => {
            let x = if x.is_finite() { x } else { 0.0 };
            let y = if y.is_finite() { y } else { 0.0 };
            // Trackpads report small cross-axis deltas even for a straight swipe.
            if x.abs() > y.abs() {
                (x, 1.0)
            } else {
                let zoom = (f64::from(y) * WHEEL_PIXEL_ZOOM_SENSITIVITY)
                    .exp()
                    .clamp(WHEEL_ZOOM_MIN_FACTOR, WHEEL_ZOOM_MAX_FACTOR);
                (0.0, zoom)
            }
        }
    }
}

pub(crate) fn ruler_step_us(viewport: &TimelineViewport, scale: f32) -> TimeUs {
    const STEPS_MS: &[TimeUs] = &[
        1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1_000, 2_000, 2_500, 5_000, 10_000, 15_000,
        30_000, 60_000, 120_000, 300_000, 600_000, 900_000, 1_800_000,
    ];
    const HOUR: TimeUs = 3_600_000_000;

    let min_spacing = 96.0 * scale.max(1.0);
    let minimum = (viewport.span_us() as f64 * f64::from(min_spacing) / f64::from(viewport.width))
        .ceil() as TimeUs;
    STEPS_MS
        .iter()
        .map(|ms| ms * 1_000)
        .find(|&step| step >= minimum)
        .unwrap_or_else(|| (minimum.saturating_add(HOUR - 1) / HOUR) * HOUR)
}

pub(super) fn marker_flag(x: f32, top: f32, width: f32, height: f32) -> canvas::Path {
    canvas::Path::new(|builder| {
        builder.move_to(Point::new(x, top));
        builder.line_to(Point::new(x + width, top));
        builder.line_to(Point::new(x, top + height));
        builder.close();
    })
}

pub(super) fn draw_mono_label(frame: &mut canvas::Frame, mut label: canvas::Text, scale: f32) {
    label.size = (11. * scale).into();
    label.font = fonts::GEIST_MONO;
    frame.fill_text(label);
}

fn draw_ghost_rect(
    frame: &mut canvas::Frame,
    rect: Rectangle,
    (fill, border): (iced::Color, iced::Color),
    tokens: &ThemeTokens,
) {
    frame.fill_rectangle(rect.position(), rect.size(), fill);
    frame.stroke_rectangle(
        rect.position(),
        rect.size(),
        canvas::Stroke::default()
            .with_color(border)
            .with_width(2. * tokens.metrics.border_width),
    );
}
