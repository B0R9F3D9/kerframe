//! Timeline fade handles, envelopes and drawing.

use super::{
    BOUNDARY_EPSILON_PX, Clip, ClipId, Cmd, Drag, FadeKind, Handle, Point, PreviewOverride,
    Project, PropertyChange, Size, TimeUs, TimelineMode, TimelineProgram, TimelineState,
    TimelineViewport, TrackKind, TrackLayout, TrimEdge, canvas, fonts, visible_clips,
};

pub(super) fn fade_duration(clip: &Clip, kind: FadeKind) -> TimeUs {
    match kind {
        FadeKind::VideoIn => clip.video_fade_in_us,
        FadeKind::VideoOut => clip.video_fade_out_us,
        FadeKind::AudioIn => clip.audio.fade_in_us,
        FadeKind::AudioOut => clip.audio.fade_out_us,
    }
}

pub(super) fn fade_edge(kind: FadeKind) -> TrimEdge {
    match kind {
        FadeKind::VideoIn | FadeKind::AudioIn => TrimEdge::Start,
        FadeKind::VideoOut | FadeKind::AudioOut => TrimEdge::End,
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FadeEnvelope {
    pub(super) clip_start_x: f32,
    pub(super) clip_end_x: f32,
    pub(super) clip_width: f32,
    pub(super) fade_in_us: TimeUs,
    pub(super) fade_out_us: TimeUs,
    pub(super) in_x: f32,
    pub(super) out_x: f32,
}

pub(super) fn fade_envelope(
    view: &TimelineViewport,
    clip: &Clip,
    track_kind: TrackKind,
    active: Option<(FadeKind, TimeUs)>,
) -> FadeEnvelope {
    let audio = track_kind == TrackKind::Audio;
    let mut fade_in_us = if audio {
        clip.audio.fade_in_us
    } else {
        clip.video_fade_in_us
    };
    let mut fade_out_us = if audio {
        clip.audio.fade_out_us
    } else {
        clip.video_fade_out_us
    };
    if let Some((kind, value)) = active {
        match kind {
            FadeKind::VideoIn | FadeKind::AudioIn => fade_in_us = value,
            FadeKind::VideoOut | FadeKind::AudioOut => fade_out_us = value,
        }
    }
    let duration = clip.duration.max(0);
    let fade_in_us = fade_in_us.clamp(0, duration);
    let fade_out_us = fade_out_us.clamp(0, duration);
    // Unclamped projection keeps handles of partially scrolled-out clips outside the
    // viewport instead of collapsing them onto the viewport edge.
    let span = view.span_us().max(1) as f64;
    let project_x = |time_us: TimeUs| {
        ((time_us as f64 - view.start_us as f64) / span * f64::from(view.width)) as f32
    };
    let clip_start_x = project_x(clip.timeline_start);
    let clip_end_x = project_x(clip.timeline_end());
    let clip_width = (clip_end_x - clip_start_x).max(0.0);
    let fraction = |fade_us: TimeUs| {
        if duration > 0 {
            (fade_us as f64 / duration as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    };
    let in_span = clip_width * fraction(fade_in_us);
    let out_span = clip_width * fraction(fade_out_us);
    FadeEnvelope {
        clip_start_x,
        clip_end_x,
        clip_width,
        fade_in_us,
        fade_out_us,
        in_x: clip_start_x + in_span,
        out_x: clip_end_x - out_span,
    }
}

pub(super) fn draw_fade_wedge(
    frame: &mut canvas::Frame,
    color: iced::Color,
    tip_x: f32,
    top: f32,
    base_x: f32,
    bottom: f32,
    stroke_width: f32,
) {
    let path = canvas::Path::new(|builder| {
        builder.move_to(Point::new(base_x, bottom));
        builder.line_to(Point::new(tip_x, top));
        builder.line_to(Point::new(base_x, top));
        builder.close();
    });
    frame.fill(&path, color.scale_alpha(0.16));
    let line = canvas::Path::line(Point::new(base_x, bottom), Point::new(tip_x, top));
    frame.stroke(
        &line,
        canvas::Stroke::default()
            .with_color(color.scale_alpha(0.8))
            .with_width(stroke_width),
    );
}

impl TimelineProgram<'_> {
    pub(super) fn fade_motion(
        d: &Drag,
        id: &ClipId,
        kind: FadeKind,
        v: &TimelineViewport,
        p: Point,
        project: &Project,
    ) -> (Option<Cmd>, Option<PreviewOverride>, Option<TimeUs>) {
        let origin_value = d.fade_origin_us.unwrap_or(0);
        let origin_time = v.x_to_time(d.origin.x);
        let pointer_time = v.x_to_time(p.x);
        let delta = pointer_time.saturating_sub(origin_time);
        let Some((track, _, c)) = project.find_clip(id) else {
            return (None, None, None);
        };
        let max_duration = c.duration.max(0);
        let clip_start_x = v.time_to_x(c.timeline_start);
        let clip_end_x = v.time_to_x(c.timeline_end());
        let duration = match kind {
            FadeKind::VideoIn | FadeKind::AudioIn => {
                if p.x <= clip_start_x + BOUNDARY_EPSILON_PX || pointer_time <= c.timeline_start {
                    0
                } else {
                    origin_value.saturating_add(delta)
                }
            }
            FadeKind::VideoOut | FadeKind::AudioOut => {
                if p.x >= clip_end_x - BOUNDARY_EPSILON_PX || pointer_time >= c.timeline_end() {
                    0
                } else {
                    origin_value.saturating_sub(delta)
                }
            }
        }
        .clamp(0, max_duration);
        let edge = fade_edge(kind);
        let preview =
            matches!(kind, FadeKind::VideoIn | FadeKind::VideoOut).then(|| PreviewOverride {
                video_fade: Some((edge, duration)),
                group: Vec::new(),
                trim: None,
                clip_id: id.clone(),
                source_start: c.timeline_start,
                target_track_id: track.id.clone(),
                timeline_start: c.timeline_start,
                position: None,
                scale: None,
                rotation: None,
                crop: None,
                fit: None,
            });
        let current = fade_duration(c, kind);
        let command = (duration != current).then_some(Cmd::SetProperty {
            change: match kind {
                FadeKind::VideoIn | FadeKind::VideoOut => PropertyChange::VideoFade {
                    clip_id: id.clone(),
                    edge,
                    duration_us: duration,
                },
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
        });
        (command, preview, Some(duration))
    }

    pub(super) fn draw_fade_handles(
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
                let active = state.handle.as_ref().and_then(|drag| match &drag.handle {
                    Handle::Fade(id, kind) if id == &clip.id => {
                        drag.fade_value_us.map(|value| (*kind, value))
                    }
                    _ => None,
                });
                let envelope = fade_envelope(v, clip, track.kind, active);
                let clip_width = envelope.clip_width;
                let size = (5. * scale).min(clip_width * 0.15);
                let fade_in = envelope.fade_in_us;
                let fade_out = envelope.fade_out_us;
                let clip_start_x = envelope.clip_start_x.clamp(0.0, frame.width());
                let clip_end_x = envelope.clip_end_x.clamp(0.0, frame.width());
                let in_x = envelope.in_x.clamp(0.0, frame.width());
                let out_x = envelope.out_x.clamp(0.0, frame.width());
                let stroke_width = self.tokens.metrics.border_width * g.scale;
                if fade_in > 0 && clip_width > 0.0 {
                    draw_fade_wedge(
                        frame,
                        fade_color,
                        in_x,
                        top,
                        clip_start_x,
                        clip_bottom,
                        stroke_width,
                    );
                }
                if fade_out > 0 && clip_width > 0.0 {
                    draw_fade_wedge(
                        frame,
                        fade_color,
                        out_x,
                        top,
                        clip_end_x,
                        clip_bottom,
                        stroke_width,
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
                if size > 0.0 {
                    for handle_x in [envelope.in_x, envelope.out_x] {
                        if handle_x >= 0.0 && handle_x <= frame.width() {
                            let x =
                                (handle_x - size * 0.5).clamp(0.0, (frame.width() - size).max(0.0));
                            frame.fill_rectangle(Point::new(x, top), Size::new(size, size), color);
                        }
                    }
                }
            }
        }
        self.draw_fade_badge(frame, state);
    }

    pub(super) fn draw_fade_badge(&self, frame: &mut canvas::Frame, state: &TimelineState) {
        let scale = self.tokens.ui_scale;
        let n = &self.tokens.nle;
        let fade_color = n.keyframe_diamond.to_iced();
        let Some(drag) = state.handle.as_ref() else {
            return;
        };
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
        let Some(text_value) = fade_label else {
            return;
        };
        let box_size = Size::new(92. * scale, 18. * scale);
        let x = (drag.point.x + 6. * scale).clamp(0.0, (frame.width() - box_size.width).max(0.0));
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
