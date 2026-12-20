use super::*;
use kerframe_core::{Animated, EditCommand as Cmd, PropertyChange, TrimEdge};
use kerframe_render::PreviewOverride;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FadeKind {
    VideoIn,
    VideoOut,
    AudioIn,
    AudioOut,
}

pub(super) enum Handle {
    Range(bool),
    Trim(ClipId, TrimEdge),
    Volume(ClipId, f32, f32),
    Fade(ClipId, FadeKind),
}

pub(super) struct Drag {
    pub token: ActiveInteractiveEdit,
    pub handle: Handle,
    pub command: Option<Cmd>,
    pub point: Point,
    pub origin: Point,
    fade_origin_us: Option<TimeUs>,
    fade_value_us: Option<TimeUs>,
}

pub(super) fn volume_y(clip: &Clip, top: f32, bottom: f32) -> f32 {
    let volume = clip.audio.volume.sample(0).max(0.0);
    let db = if volume > 0.0 {
        20.0 * volume.log10()
    } else {
        -60.0
    };
    top + (bottom - top) * (24. - db.clamp(-60., 24.)) / 84.
}

fn static_volume(clip: &Clip) -> Option<f32> {
    match &clip.audio.volume {
        Animated::Static(value) => Some(*value),
        Animated::Keyframed(_) => None,
    }
}

fn volume_db(value: f32) -> f64 {
    if value <= 0.0 {
        f64::NEG_INFINITY
    } else {
        20.0 * f64::from(value).log10()
    }
}

fn volume_db_label(value: f32) -> String {
    match volume_db(value) {
        db if db.is_finite() => {
            let rounded = (db * 10.0).round() / 10.0;
            if rounded == 0.0 {
                "0.0 dB".to_owned()
            } else {
                format!("{db:+.1} dB")
            }
        }
        _ => "-\u{221e} dB".to_owned(),
    }
}

fn fade_duration(clip: &Clip, kind: FadeKind) -> TimeUs {
    match kind {
        FadeKind::VideoIn => clip.video_fade_in_us,
        FadeKind::VideoOut => clip.video_fade_out_us,
        FadeKind::AudioIn => clip.audio.fade_in_us,
        FadeKind::AudioOut => clip.audio.fade_out_us,
    }
}

fn fade_edge(kind: FadeKind) -> TrimEdge {
    match kind {
        FadeKind::VideoIn | FadeKind::AudioIn => TrimEdge::Start,
        FadeKind::VideoOut | FadeKind::AudioOut => TrimEdge::End,
    }
}

impl TimelineProgram<'_> {
    pub(super) fn handle_at(&self, bounds: Rectangle, p: Point) -> Option<Handle> {
        let view = self.viewport_for_bounds(bounds);
        let g = TrackLayout::new(&view, self.tokens.ui_scale);
        let project = self.snapshot.project();
        let r = 6. * g.scale;
        if p.y < g.ruler_height {
            let (a, b) = project.timeline.work_area?;
            let da = (view.time_to_x(a) - p.x).abs();
            let db = (view.time_to_x(b) - p.x).abs();
            return (da.min(db) <= r).then_some(Handle::Range(da <= db));
        }
        if self.tool == TimelineTool::Razor {
            return None;
        }
        let i = move_drag::exact_track_index(p.y, &g, project.timeline.tracks.len())?;
        let t = &project.timeline.tracks[i];
        let (top, bottom) = g.clip_vertical_range(i);
        if t.locked || self.locked_tracks.contains(&t.id) || !(top..=bottom).contains(&p.y) {
            return None;
        }
        let index = t
            .clips
            .partition_point(|c| view.time_to_x(c.timeline_end()) < p.x);
        let c = t.clips.get(index)?;
        let a = view.time_to_x(c.timeline_start);
        let b = view.time_to_x(c.timeline_end());
        if p.x < a || p.x > b {
            return None;
        }
        let (clip_top, clip_bottom) = g.clip_vertical_range(i);
        let clip_width = (b - a).max(0.0);
        let clip_height = (clip_bottom - clip_top).max(0.0);
        let fade_size = (9. * g.scale).min(clip_width * 0.2);
        let fade_height = (9. * g.scale).min(clip_height * 0.4);
        let fade_top = clip_top + 1. * g.scale;
        if fade_size > 0.0
            && p.y >= fade_top
            && p.y <= fade_top + fade_height
            && ((p.x - a).abs() <= fade_size || (p.x - b).abs() <= fade_size)
        {
            let audio = t.kind == TrackKind::Audio;
            return Some(Handle::Fade(
                c.id.clone(),
                if (p.x - a).abs() <= fade_size {
                    if audio {
                        FadeKind::AudioIn
                    } else {
                        FadeKind::VideoIn
                    }
                } else if audio {
                    FadeKind::AudioOut
                } else {
                    FadeKind::VideoOut
                },
            ));
        }
        let edge = r.min((b - a) * 0.25);
        if p.x - a <= edge || b - p.x <= edge {
            return Some(Handle::Trim(
                c.id.clone(),
                if p.x - a <= edge {
                    TrimEdge::Start
                } else {
                    TrimEdge::End
                },
            ));
        }
        let (content_top, content_bottom) = g.clip_content_range(i);
        if t.kind == TrackKind::Audio
            && static_volume(c).is_some()
            && (p.y - volume_y(c, content_top, content_bottom)).abs() <= 4. * g.scale
        {
            return Some(Handle::Volume(c.id.clone(), content_top, content_bottom));
        }
        None
    }

    pub(super) fn begin_handle(&self, h: Handle, p: Point) -> Option<Drag> {
        let kind = match h {
            Handle::Range(_) => InteractiveEditKind::WorkAreaDrag,
            Handle::Trim(..) => InteractiveEditKind::TrimClip,
            Handle::Volume(..) => InteractiveEditKind::VolumeDrag,
            Handle::Fade(..) => InteractiveEditKind::FadeDrag,
        };
        let token = self.preview_controller.as_ref()?.begin_interactive_edit(
            kind,
            self.snapshot.identity(),
            self.snapshot.revision(),
        );
        let fade_origin_us = match &h {
            Handle::Fade(id, fade_kind) => self
                .snapshot
                .project()
                .find_clip(id)
                .map(|(_, _, clip)| fade_duration(clip, *fade_kind)),
            _ => None,
        };
        Some(Drag {
            token,
            handle: h,
            command: None,
            point: p,
            origin: p,
            fade_origin_us,
            fade_value_us: fade_origin_us,
        })
    }

    pub(super) fn handle_motion(&self, d: &mut Drag, p: Point, bounds: Rectangle) {
        let Some(controller) = self.preview_controller.as_ref() else {
            return;
        };
        if !controller.is_edit_active(d.token) {
            return;
        }
        let p = Point::new(
            p.x.clamp(0.0, bounds.width.max(0.0)),
            p.y.clamp(0.0, bounds.height.max(0.0)),
        );
        d.point = p;
        d.command = None;
        let v = self.viewport_for_bounds(bounds);
        let project = self.snapshot.project();
        let mut preview = None;
        let threshold = ((v.span_us() as f64) * 6. / f64::from(v.width.max(1.0))) as i64;
        let playhead = (self.playhead)();
        let time = |exclude: Option<&ClipId>| {
            snap_time_us_with_context(
                project,
                &self.markers,
                Some(playhead),
                exclude,
                v.x_to_time(p.x).max(0),
                threshold,
            )
        };
        if p.distance(d.origin) > 1. || matches!(d.handle, Handle::Fade(..)) {
            d.command = match &d.handle {
                Handle::Range(left) => project.timeline.work_area.and_then(|(a, b)| {
                    let boundary = time(None);
                    let range = if *left {
                        (boundary.min(b.saturating_sub(1)), b)
                    } else {
                        (a, boundary.max(a.saturating_add(1)))
                    };
                    (range != (a, b)).then_some(Cmd::SetWorkArea { range: Some(range) })
                }),
                Handle::Trim(id, edge) => {
                    let boundary = time(Some(id));
                    project
                        .clamp_trim_boundary(id, *edge, boundary)
                        .ok()
                        .and_then(|(clamped, trimmed)| {
                            project.find_clip(id).and_then(|(t, _, c)| {
                                let original_boundary = if *edge == TrimEdge::Start {
                                    c.timeline_start
                                } else {
                                    c.timeline_end()
                                };
                                if clamped == original_boundary {
                                    return None;
                                }
                                preview = Some(PreviewOverride {
                                    video_fade: None,
                                    group: Vec::new(),
                                    clip_id: id.clone(),
                                    source_start: c.timeline_start,
                                    target_track_id: t.id.clone(),
                                    timeline_start: trimmed.timeline_start,
                                    trim: Some((*edge, clamped)),
                                });
                                Some(Cmd::TrimClip {
                                    clip_id: id.clone(),
                                    edge: *edge,
                                    new_boundary: clamped,
                                })
                            })
                        })
                }
                Handle::Volume(id, top, bottom) => {
                    let db = 24. - 84. * ((p.y - top) / (bottom - top).max(1e-3)).clamp(0., 1.);
                    let value = if db <= -60. {
                        0.
                    } else {
                        10_f32.powf(db / 20.)
                    };
                    project.find_clip(id).and_then(|(_, _, c)| {
                        let current = static_volume(c)?;
                        ((current - value).abs() > f32::EPSILON).then_some(Cmd::SetProperty {
                            change: PropertyChange::AudioVolume {
                                clip_id: id.clone(),
                                value,
                            },
                        })
                    })
                }
                Handle::Fade(id, kind) => {
                    let origin_value = d.fade_origin_us.unwrap_or(0);
                    let origin_time = v.x_to_time(d.origin.x);
                    let pointer_time = v.x_to_time(p.x);
                    let delta = pointer_time.saturating_sub(origin_time);
                    project.find_clip(id).and_then(|(track, _, c)| {
                        let max_duration = c.duration.max(0);
                        let duration = match kind {
                            FadeKind::VideoIn | FadeKind::AudioIn => {
                                origin_value.saturating_add(delta)
                            }
                            FadeKind::VideoOut | FadeKind::AudioOut => {
                                origin_value.saturating_sub(delta)
                            }
                        }
                        .clamp(0, max_duration);
                        d.fade_value_us = Some(duration);
                        let edge = fade_edge(*kind);
                        if matches!(kind, FadeKind::VideoIn | FadeKind::VideoOut) {
                            preview = Some(PreviewOverride {
                                video_fade: Some((edge, duration)),
                                group: Vec::new(),
                                trim: None,
                                clip_id: id.clone(),
                                source_start: c.timeline_start,
                                target_track_id: track.id.clone(),
                                timeline_start: c.timeline_start,
                            });
                        }
                        let current = fade_duration(c, *kind);
                        (duration != current).then_some(Cmd::SetProperty {
                            change: match kind {
                                FadeKind::VideoIn | FadeKind::VideoOut => {
                                    PropertyChange::VideoFade {
                                        clip_id: id.clone(),
                                        edge,
                                        duration_us: duration,
                                    }
                                }
                                FadeKind::AudioIn => PropertyChange::AudioFade {
                                    clip_id: id.clone(),
                                    fade_in_us: duration,
                                    fade_out_us: c.audio.fade_out_us,
                                },
                                FadeKind::AudioOut => PropertyChange::AudioFade {
                                    clip_id: id.clone(),
                                    fade_in_us: c.audio.fade_in_us,
                                    fade_out_us: duration,
                                },
                            },
                        })
                    })
                }
            };
        }
        if matches!(d.handle, Handle::Trim(..) | Handle::Fade(..)) {
            controller.move_preview(d.token, preview);
        }
    }

    fn draw_fade_handles(
        &self,
        frame: &mut canvas::Frame,
        v: &TimelineViewport,
        state: &TimelineState,
    ) {
        if self.mode == TimelineMode::RulerOnly {
            return;
        }
        let project = self.snapshot.project();
        let g = TrackLayout::new(v, self.tokens.ui_scale);
        let n = &self.tokens.nle;
        let scale = g.scale;
        let fade_color = n.keyframe_diamond.to_iced();
        for (track_index, track) in project.timeline.tracks.iter().enumerate() {
            let (clip_top, clip_bottom) = g.clip_vertical_range(track_index);
            if clip_bottom <= 0.0
                || clip_top >= frame.height()
                || track.locked
                || self.locked_tracks.contains(&track.id)
            {
                continue;
            }
            let top = clip_top + 1. * scale;
            for clip in visible_clips(track, v.start_us, v.end_us) {
                let a = v.time_to_x(clip.timeline_start);
                let b = v.time_to_x(clip.timeline_end());
                if b < 0.0 || a > frame.width() {
                    continue;
                }
                let clip_width = (b - a).max(0.0);
                let size = (5. * scale).min(clip_width * 0.15);
                // Draw the linear fade envelope of the existing (or actively previewed) fades.
                let active_fade = state.handle.as_ref().and_then(|drag| match &drag.handle {
                    Handle::Fade(id, kind) if id == &clip.id => drag.fade_value_us,
                    _ => None,
                });
                let (mut fade_in, mut fade_out) = match &state.handle {
                    Some(drag) if matches!(&drag.handle, Handle::Fade(id, _) if id == &clip.id) => {
                        match &drag.handle {
                            Handle::Fade(_, FadeKind::VideoIn | FadeKind::AudioIn) => (
                                active_fade.unwrap_or(clip.video_fade_in_us.min(clip.duration)),
                                if track.kind == TrackKind::Audio {
                                    clip.audio.fade_out_us
                                } else {
                                    clip.video_fade_out_us
                                },
                            ),
                            Handle::Fade(_, FadeKind::VideoOut | FadeKind::AudioOut) => (
                                if track.kind == TrackKind::Audio {
                                    clip.audio.fade_in_us
                                } else {
                                    clip.video_fade_in_us
                                },
                                active_fade.unwrap_or(clip.video_fade_out_us.min(clip.duration)),
                            ),
                            _ => (0, 0),
                        }
                    }
                    _ => {
                        if track.kind == TrackKind::Audio {
                            (clip.audio.fade_in_us, clip.audio.fade_out_us)
                        } else {
                            (clip.video_fade_in_us, clip.video_fade_out_us)
                        }
                    }
                };
                fade_in = fade_in.clamp(0, clip.duration);
                fade_out = fade_out.clamp(0, clip.duration);
                if fade_in > 0 && clip_width > 0.0 {
                    let span = clip_width * (fade_in as f32 / clip.duration.max(1) as f32);
                    let span = span.min(clip_width);
                    let path = canvas::Path::new(|builder| {
                        builder.move_to(Point::new(a, clip_bottom));
                        builder.line_to(Point::new(a + span, top));
                        builder.line_to(Point::new(a, top));
                        builder.close();
                    });
                    frame.fill(&path, fade_color.scale_alpha(0.16));
                    let line =
                        canvas::Path::line(Point::new(a, clip_bottom), Point::new(a + span, top));
                    frame.stroke(
                        &line,
                        canvas::Stroke::default()
                            .with_color(fade_color.scale_alpha(0.8))
                            .with_width(self.tokens.metrics.border_width * g.scale),
                    );
                }
                if fade_out > 0 && clip_width > 0.0 {
                    let span = clip_width * (fade_out as f32 / clip.duration.max(1) as f32);
                    let span = span.min(clip_width);
                    let path = canvas::Path::new(|builder| {
                        builder.move_to(Point::new(b - span, top));
                        builder.line_to(Point::new(b, clip_bottom));
                        builder.line_to(Point::new(b, top));
                        builder.close();
                    });
                    frame.fill(&path, fade_color.scale_alpha(0.16));
                    let line =
                        canvas::Path::line(Point::new(b - span, top), Point::new(b, clip_bottom));
                    frame.stroke(
                        &line,
                        canvas::Stroke::default()
                            .with_color(fade_color.scale_alpha(0.8))
                            .with_width(self.tokens.metrics.border_width * g.scale),
                    );
                }
                let color = if self.selected.contains(&clip.id)
                    || state
                        .handle
                        .as_ref()
                        .is_some_and(|d| matches!(&d.handle, Handle::Fade(id, _) if id == &clip.id))
                {
                    fade_color
                } else {
                    n.selection_ring.to_iced().scale_alpha(0.55)
                };
                if a >= 0.0 && size > 0.0 {
                    frame.fill_rectangle(Point::new(a, top), Size::new(size, size), color);
                }
                if b <= frame.width() && size > 0.0 {
                    frame.fill_rectangle(Point::new(b - size, top), Size::new(size, size), color);
                }
            }
        }
        if let Some(drag) = state.handle.as_ref() {
            let fade_label = match (&drag.handle, drag.command.as_ref(), drag.fade_value_us) {
                (Handle::Fade(_, _), _, Some(value)) => {
                    Some(format!("fade {:.0} ms", value as f64 / 1000.0))
                }
                _ => match drag.command.as_ref() {
                    Some(Cmd::SetProperty {
                        change: PropertyChange::VideoFade { duration_us, .. },
                    }) => Some(format!("fade {:.0} ms", *duration_us as f64 / 1000.0)),
                    _ => None,
                },
            };
            if let Some(text_value) = fade_label {
                let box_size = Size::new(92. * scale, 18. * scale);
                let x = (drag.point.x + 6. * scale)
                    .clamp(0.0, (frame.width() - box_size.width).max(0.0));
                let y = (drag.point.y - box_size.height - 4. * scale)
                    .clamp(0.0, (frame.height() - box_size.height).max(0.0));
                frame.fill_rectangle(Point::new(x, y), box_size, n.badge_bg.to_iced());
                let mut label = canvas::Text::from(text_value);
                label.position = Point::new(x + 4. * scale, y + 2. * scale);
                label.size = (11. * scale).into();
                label.font = fonts::GEIST_MONO;
                label.color = fade_color;
                frame.fill_text(label);
            }
        }
    }

    pub(super) fn draw_handles(
        &self,
        frame: &mut canvas::Frame,
        v: TimelineViewport,
        state: &TimelineState,
    ) {
        let g = TrackLayout::new(&v, self.tokens.ui_scale);
        let n = &self.tokens.nle;
        let command = state.handle.as_ref().and_then(|d| d.command.as_ref());
        self.draw_fade_handles(frame, &v, state);
        let range = match command {
            Some(Cmd::SetWorkArea { range }) => *range,
            _ => self.snapshot.project().timeline.work_area,
        };
        if let Some((a, b)) = range {
            let (x, y) = (v.time_to_x(a), v.time_to_x(b));
            frame.fill_rectangle(
                Point::new(x, 0.),
                Size::new(y - x, g.ruler_height),
                n.work_area_fill.to_iced(),
            );
            for p in [x, y] {
                frame.fill_rectangle(
                    Point::new(p - 2. * g.scale, 0.),
                    Size::new(4. * g.scale, g.ruler_height),
                    n.snap_guide.to_iced(),
                );
            }
        }
        match command {
            Some(Cmd::TrimClip {
                clip_id,
                edge,
                new_boundary,
            }) => {
                let project = self.snapshot.project();
                if let Some((track_index, clip)) = project
                    .timeline
                    .tracks
                    .iter()
                    .enumerate()
                    .find_map(|(index, track)| {
                        track
                            .clips
                            .iter()
                            .find(|clip| &clip.id == clip_id)
                            .map(|clip| (index, clip))
                    })
                {
                    let (start, end) = match edge {
                        TrimEdge::Start => (*new_boundary, clip.timeline_end()),
                        TrimEdge::End => (clip.timeline_start, *new_boundary),
                    };
                    let x0 = v.time_to_x(start).max(0.0);
                    let x1 = v.time_to_x(end).min(frame.width());
                    let (top, bottom) = g.clip_vertical_range(track_index);
                    if x1 > x0 {
                        let rect = Rectangle {
                            x: x0,
                            y: top.clamp(0.0, frame.height()),
                            width: x1 - x0,
                            height: (bottom - top).max(0.0),
                        };
                        frame.fill_rectangle(
                            rect.position(),
                            rect.size(),
                            n.selection_ring.to_iced().scale_alpha(0.16),
                        );
                        frame.stroke_rectangle(
                            rect.position(),
                            rect.size(),
                            canvas::Stroke::default()
                                .with_color(n.selection_ring.to_iced())
                                .with_width(2.0 * self.tokens.metrics.border_width),
                        );
                    }
                }
                frame.fill_rectangle(
                    Point::new(v.time_to_x(*new_boundary), 0.),
                    Size::new(2. * g.scale, frame.height()),
                    n.snap_guide.to_iced(),
                );
            }
            Some(Cmd::SetProperty {
                change: PropertyChange::AudioVolume { value, .. },
            }) => {
                if let Some(d) = &state.handle {
                    let text = volume_db_label(*value);
                    let box_size = Size::new(64. * g.scale, 18. * g.scale);
                    let x = (d.point.x + 6. * g.scale)
                        .clamp(0.0, (frame.width() - box_size.width).max(0.0));
                    let y = (d.point.y - box_size.height - 4. * g.scale)
                        .clamp(0.0, (frame.height() - box_size.height).max(0.0));
                    frame.fill_rectangle(Point::new(x, y), box_size, n.badge_bg.to_iced());
                    let mut label = canvas::Text::from(text);
                    label.position = Point::new(x + 4. * g.scale, y + 2. * g.scale);
                    label.size = (11. * g.scale).into();
                    label.font = fonts::GEIST_MONO;
                    label.color = n.clip_volume_line.to_iced();
                    frame.fill_text(label);
                }
            }
            _ => {}
        }
    }

    pub(super) fn draw_volume_lines(
        &self,
        frame: &mut canvas::Frame,
        v: TimelineViewport,
        state: &TimelineState,
    ) {
        if self.mode == TimelineMode::RulerOnly {
            return;
        }
        let project = self.snapshot.project();
        let g = TrackLayout::new(&v, self.tokens.ui_scale);
        let line = &self.tokens.nle.clip_volume_line;
        let active = state.handle.as_ref().and_then(|drag| match &drag.handle {
            Handle::Volume(id, top, bottom) if drag.command.is_some() => {
                Some((id, *top, *bottom, drag.point.y))
            }
            _ => None,
        });
        let width = frame.width();
        for (track_index, track) in project.timeline.tracks.iter().enumerate() {
            if track.kind != TrackKind::Audio {
                continue;
            }
            let (top, bottom) = g.clip_content_range(track_index);
            if bottom <= 0.0 || top >= frame.height() {
                continue;
            }
            for clip in visible_clips(track, v.start_us, v.end_us) {
                let x0 = v.time_to_x(clip.timeline_start).max(0.0);
                let x1 = v.time_to_x(clip.timeline_end()).min(width);
                if x1 <= x0 {
                    continue;
                }
                let y = active.filter(|(id, ..)| *id == &clip.id).map_or_else(
                    || volume_y(clip, top, bottom),
                    |(_, top, bottom, pointer_y)| pointer_y.clamp(top, bottom),
                );
                frame.fill_rectangle(
                    Point::new(x0, y),
                    Size::new(x1 - x0, 1.5 * g.scale),
                    line.to_iced(),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::volume_db_label;

    #[test]
    fn volume_tooltip_rounds_signed_zero_to_zero_db() {
        assert_eq!(volume_db_label(0.999), "0.0 dB");
        assert_eq!(volume_db_label(1.0), "0.0 dB");
        assert_eq!(volume_db_label(2.0), "+6.0 dB");
        assert_eq!(volume_db_label(0.5), "-6.0 dB");
        assert_eq!(volume_db_label(0.0), "-\u{221e} dB");
    }
}
