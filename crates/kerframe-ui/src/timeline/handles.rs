use super::*;
use kerframe_core::{Animated, EditCommand as Cmd, PropertyChange, TrimEdge};
use kerframe_render::PreviewOverride;

pub(super) enum Handle {
    Range(bool),
    Trim(ClipId, TrimEdge),
    Volume(ClipId, f32, f32),
}

pub(super) struct Drag {
    pub token: ActiveInteractiveEdit,
    pub handle: Handle,
    pub command: Option<Cmd>,
    pub point: Point,
    pub origin: Point,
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

impl TimelineProgram<'_> {
    pub(super) fn handle_at(&self, bounds: Rectangle, p: Point) -> Option<Handle> {
        let view = self.viewport_for_bounds(bounds);
        let g = TrackLayout::new(view, self.tokens.ui_scale);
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
        let i = move_drag::exact_track_index(p.y, g, project.timeline.tracks.len())?;
        let t = &project.timeline.tracks[i];
        let (top, bottom) = g.clip_vertical_range(i);
        if t.locked || !(top..=bottom).contains(&p.y) {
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
        };
        let token = self.preview_controller.as_ref()?.begin_interactive_edit(
            kind,
            self.snapshot.identity(),
            self.snapshot.revision(),
        );
        Some(Drag {
            token,
            handle: h,
            command: None,
            point: p,
            origin: p,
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
        if p.distance(d.origin) > 1. {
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
            };
        }
        if matches!(d.handle, Handle::Trim(..)) {
            controller.move_preview(d.token, preview);
        }
    }

    pub(super) fn draw_handles(
        &self,
        frame: &mut canvas::Frame,
        v: TimelineViewport,
        state: &TimelineState,
    ) {
        let g = TrackLayout::new(v, self.tokens.ui_scale);
        let n = &self.tokens.nle;
        let command = state.handle.as_ref().and_then(|d| d.command.as_ref());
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
        let g = TrackLayout::new(v, self.tokens.ui_scale);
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
