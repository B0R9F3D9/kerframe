//! Timeline volume handles and drawing.

use super::{
    Animated, Clip, ClipId, Cmd, Handle, Point, Project, PropertyChange, Size, TimelineMode,
    TimelineProgram, TimelineState, TimelineViewport, TrackKind, TrackLayout, canvas, fonts,
    visible_clips,
};

pub(crate) fn volume_y(clip: &Clip, top: f32, bottom: f32) -> f32 {
    let volume = clip.audio.volume.sample(0).max(0.0);
    let db = if volume > 0.0 {
        20.0 * volume.log10()
    } else {
        -60.0
    };
    top + (bottom - top) * (24. - db.clamp(-60., 24.)) / 84.
}

pub(super) fn static_volume(clip: &Clip) -> Option<f32> {
    match &clip.audio.volume {
        Animated::Static(value) => Some(*value),
        Animated::Keyframed(_) => None,
    }
}

pub(super) fn volume_db(value: f32) -> f64 {
    if value <= 0.0 {
        f64::NEG_INFINITY
    } else {
        20.0 * f64::from(value).log10()
    }
}

pub(super) fn volume_db_label(value: f32) -> String {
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
    pub(super) fn volume_motion(
        controller: &kerframe_session::playback::preview_control::PreviewController,
        project: &Project,
        id: &ClipId,
        top: f32,
        bottom: f32,
        p: Point,
    ) -> Option<Cmd> {
        let db = 24. - 84. * ((p.y - top) / (bottom - top).max(1e-3)).clamp(0., 1.);
        let value = if db <= -60. {
            0.
        } else {
            10_f32.powf(db / 20.)
        };
        controller.preview_clip_volume(id, value);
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

    pub(super) fn draw_volume_badge(
        &self,
        frame: &mut canvas::Frame,
        g: &TrackLayout,
        state: &TimelineState,
        value: f32,
    ) {
        let n = &self.tokens.nle;
        let Some(d) = &state.handle else {
            return;
        };
        let text = volume_db_label(value);
        let box_size = Size::new(64. * g.scale, 18. * g.scale);
        let x = (d.point.x + 6. * g.scale).clamp(0.0, (frame.width() - box_size.width).max(0.0));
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

    pub(crate) fn draw_volume_lines(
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
