use crate::panes::timeline::TimelineMode;
use crate::panes::timeline::TimelineProgram;
use crate::panes::timeline::TimelineState;
use crate::panes::timeline::TimelineTool;
use crate::panes::timeline::geometry::TimelineViewport;
use crate::panes::timeline::geometry::TrackLayout;
use crate::panes::timeline::geometry::visible_clips;
use crate::panes::timeline::move_drag;
use crate::panes::timeline::snap_marker_time;
use crate::panes::timeline::snap_time_us_with_context;
use iced::widget::canvas;
use iced::{Point, Rectangle, Size};
use kerframe_core::{Animated, EditCommand as Cmd, PropertyChange, RippleScope, TrimEdge};
use kerframe_core::{Clip, ClipId, MarkerId, Project, TimeUs, TrackKind};
use kerframe_design::fonts;
use kerframe_render::PreviewOverride;
use kerframe_session::playback::preview_control::ActiveInteractiveEdit;
use kerframe_session::playback::preview_control::InteractiveEditKind;

mod fades;
mod trim;
mod volume;
mod work_area;

use fades::{fade_duration, fade_envelope};
#[cfg(test)]
use volume::volume_db_label;
use volume::{static_volume, volume_y};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FadeKind {
    VideoIn,
    VideoOut,
    AudioIn,
    AudioOut,
}

#[derive(Clone)]
pub(crate) enum Handle {
    Range(bool),
    Marker(MarkerId),
    Trim(ClipId, TrimEdge),
    Volume(ClipId, f32, f32),
    Fade(ClipId, FadeKind),
}

pub(crate) struct Drag {
    pub token: ActiveInteractiveEdit,
    pub handle: Handle,
    pub command: Option<Cmd>,
    pub extra_commands: Vec<Cmd>,
    pub point: Point,
    pub origin: Point,
    pub ripple: bool,
    pub independent: bool,
    activated: bool,
    fade_origin_us: Option<TimeUs>,
    fade_value_us: Option<TimeUs>,
    pub(crate) marker_origin_us: Option<TimeUs>,
}

const BOUNDARY_EPSILON_PX: f32 = 0.5;

impl TimelineProgram<'_> {
    pub(crate) fn handle_at(&self, bounds: Rectangle, p: Point) -> Option<Handle> {
        let view = self.viewport_for_bounds(bounds);
        let g = TrackLayout::new(&view, self.tokens.ui_scale);
        let project = self.snapshot.project();
        let r = 6. * g.scale;
        if self.mode != TimelineMode::TracksOnly && p.y < g.ruler_height {
            if let Some(marker) = self.marker_at(&view, p) {
                return Some(Handle::Marker(marker.id.clone()));
            }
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
        let clip_height = (clip_bottom - clip_top).max(0.0);
        let envelope = fade_envelope(&view, c, t.kind, None);
        let fade_size = (9. * g.scale).min(envelope.clip_width * 0.2);
        let fade_height = (9. * g.scale).min(clip_height * 0.4);
        let fade_top = clip_top + 1. * g.scale;
        if fade_size > 0.0 && p.y >= fade_top && p.y <= fade_top + fade_height {
            let in_visible = envelope.in_x >= 0.0 && envelope.in_x <= view.width;
            let out_visible = envelope.out_x >= 0.0 && envelope.out_x <= view.width;
            let d_in = (p.x - envelope.in_x).abs();
            let d_out = (p.x - envelope.out_x).abs();
            let in_hit = in_visible && d_in <= fade_size;
            let out_hit = out_visible && d_out <= fade_size;
            let selected = if in_hit && out_hit {
                if (envelope.in_x - envelope.out_x).abs() <= f32::EPSILON {
                    Some(p.x <= envelope.in_x)
                } else {
                    Some(d_in <= d_out)
                }
            } else if in_hit {
                Some(true)
            } else if out_hit {
                Some(false)
            } else {
                None
            };
            if let Some(is_in) = selected {
                let audio = t.kind == TrackKind::Audio;
                return Some(Handle::Fade(
                    c.id.clone(),
                    match (is_in, audio) {
                        (true, true) => FadeKind::AudioIn,
                        (true, false) => FadeKind::VideoIn,
                        (false, true) => FadeKind::AudioOut,
                        (false, false) => FadeKind::VideoOut,
                    },
                ));
            }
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

    pub(crate) fn begin_handle(&self, h: Handle, p: Point) -> Option<Drag> {
        let kind = match h {
            Handle::Range(_) => InteractiveEditKind::WorkAreaDrag,
            Handle::Marker(_) => InteractiveEditKind::MarkerDrag,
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
        let marker_origin_us = match &h {
            Handle::Marker(id) => self
                .snapshot
                .project()
                .find_marker(id)
                .map(|(_, marker)| marker.time_us),
            _ => None,
        };
        Some(Drag {
            token,
            handle: h,
            command: None,
            extra_commands: Vec::new(),
            point: p,
            origin: p,
            ripple: false,
            independent: false,
            activated: false,
            fade_origin_us,
            fade_value_us: fade_origin_us,
            marker_origin_us,
        })
    }

    pub(crate) fn handle_motion(&self, d: &mut Drag, p: Point, bounds: Rectangle) {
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
        d.extra_commands.clear();
        let v = self.viewport_for_bounds(bounds);
        let project = self.snapshot.project();
        let mut preview = None;
        let threshold = ((v.span_us() as f64) * 6. / f64::from(v.width.max(1.0))) as i64;
        let playhead = (self.playhead)();
        let time = |exclude: Option<&ClipId>| {
            if !v.track_heights.snap_enabled() {
                return v.x_to_time(p.x).max(0);
            }
            snap_time_us_with_context(
                project,
                &project.timeline.markers,
                Some(playhead),
                exclude,
                v.x_to_time(p.x).max(0),
                threshold,
            )
        };
        let drag_threshold = if matches!(d.handle, Handle::Marker(_)) {
            move_drag::MOVE_DRAG_THRESHOLD_PX * self.tokens.ui_scale.max(0.25)
        } else {
            1.0
        };
        if d.activated
            || p.distance(d.origin) > drag_threshold
            || matches!(d.handle, Handle::Fade(..))
        {
            d.activated = true;
            let handle = d.handle.clone();
            d.command = match &handle {
                Handle::Marker(id) => self.marker_motion(d, id, project, &v, p),
                Handle::Range(left) => Self::range_motion(project, *left, time(None)),
                Handle::Trim(id, edge) => {
                    let boundary = time(Some(id));
                    let (command, trim_preview, extras) =
                        self.trim_motion(project, id, *edge, boundary, d.independent, d.ripple);
                    if trim_preview.is_some() {
                        preview = trim_preview;
                    }
                    d.extra_commands = extras;
                    command
                }
                Handle::Volume(id, top, bottom) => {
                    Self::volume_motion(controller, project, id, *top, *bottom, p)
                }
                Handle::Fade(id, kind) => {
                    let (command, fade_preview, duration) =
                        Self::fade_motion(d, id, *kind, &v, p, project);
                    if duration.is_some() {
                        d.fade_value_us = duration;
                    }
                    if fade_preview.is_some() {
                        preview = fade_preview;
                    }
                    command
                }
            };
        }
        if matches!(d.handle, Handle::Trim(..) | Handle::Fade(..)) {
            controller.move_preview(d.token, preview);
        }
    }

    pub(crate) fn draw_handles(
        &self,
        frame: &mut canvas::Frame,
        v: &TimelineViewport,
        state: &TimelineState,
    ) {
        let g = TrackLayout::new(v, self.tokens.ui_scale);
        let n = &self.tokens.nle;
        let command = state.handle.as_ref().and_then(|d| d.command.as_ref());
        self.draw_fade_handles(frame, v, state);
        let range = match command {
            Some(Cmd::SetWorkArea { range }) => *range,
            _ => self.snapshot.project().timeline.work_area,
        };
        if g.ruler_height > 0.0
            && let Some((a, b)) = range
        {
            self.draw_work_area_strip(frame, v, &g, (a, b));
        }
        let extra_trim_ids: Vec<ClipId> = state
            .handle
            .as_ref()
            .map(|drag| {
                drag.extra_commands
                    .iter()
                    .filter_map(|command| match command {
                        Cmd::TrimClip { clip_id, .. } => Some(clip_id.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        match command {
            Some(Cmd::TrimClip {
                clip_id,
                edge,
                new_boundary,
            }) => {
                let mut trim_ids = vec![clip_id.clone()];
                trim_ids.extend(extra_trim_ids);
                self.draw_trim_overlay(
                    frame,
                    v,
                    &g,
                    n,
                    &trim_ids,
                    *edge,
                    *new_boundary,
                    false,
                    RippleScope::AllUnlockedTracks,
                )
            }
            Some(Cmd::RippleTrimClip {
                clip_id,
                edge,
                new_boundary,
                ripple_scope,
                ..
            }) => self.draw_trim_overlay(
                frame,
                v,
                &g,
                n,
                std::slice::from_ref(clip_id),
                *edge,
                *new_boundary,
                true,
                *ripple_scope,
            ),
            Some(Cmd::RippleTrimClips {
                clip_ids,
                edge,
                new_boundary,
                ripple_scope,
                ..
            }) => self.draw_trim_overlay(
                frame,
                v,
                &g,
                n,
                clip_ids,
                *edge,
                *new_boundary,
                true,
                *ripple_scope,
            ),
            Some(Cmd::SetProperty {
                change: PropertyChange::AudioVolume { value, .. },
            }) => {
                self.draw_volume_badge(frame, &g, state, *value);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FadeKind, TimelineViewport, fade_envelope, volume_db_label};
    use kerframe_core::{Clip, ClipId, TextClipData, TrackKind};

    #[test]
    fn volume_tooltip_rounds_signed_zero_to_zero_db() {
        assert_eq!(volume_db_label(0.999), "0.0 dB");
        assert_eq!(volume_db_label(1.0), "0.0 dB");
        assert_eq!(volume_db_label(2.0), "+6.0 dB");
        assert_eq!(volume_db_label(0.5), "-6.0 dB");
        assert_eq!(volume_db_label(0.0), "-\u{221e} dB");
    }

    #[test]
    fn fade_envelope_geometry_tracks_zoom_active_values_clamps_and_audio_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut clip = Clip::new_text(
            ClipId::from("clip"),
            TextClipData::plain("title"),
            1_000_000,
            2_000_000,
        );
        clip.video_fade_in_us = 500_000;
        clip.video_fade_out_us = 400_000;
        clip.audio.fade_in_us = 300_000;
        clip.audio.fade_out_us = 250_000;

        let view = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
        let video = fade_envelope(&view, &clip, TrackKind::OverlayText, None);
        assert!((video.in_x - view.time_to_x(1_500_000)).abs() < 1e-4);
        assert!((video.out_x - view.time_to_x(2_600_000)).abs() < 1e-4);
        let active = fade_envelope(
            &view,
            &clip,
            TrackKind::OverlayText,
            Some((FadeKind::VideoIn, 1_000_000)),
        );
        assert_eq!(active.fade_in_us, 1_000_000);
        assert_eq!(active.fade_out_us, 400_000);
        assert!((active.in_x - view.time_to_x(2_000_000)).abs() < 1e-4);
        assert!((active.out_x - video.out_x).abs() < 1e-4);
        let clamped = fade_envelope(
            &view,
            &clip,
            TrackKind::OverlayText,
            Some((FadeKind::VideoOut, 5_000_000)),
        );
        assert_eq!(clamped.fade_out_us, clip.duration);
        assert!((clamped.out_x - clamped.clip_start_x).abs() < 1e-4);

        // Audio handles use AudioParams fades, including active audio drags.
        let audio = fade_envelope(&view, &clip, TrackKind::Audio, None);
        assert!((audio.in_x - view.time_to_x(1_300_000)).abs() < 1e-4);
        assert!((audio.out_x - view.time_to_x(2_750_000)).abs() < 1e-4);
        let audio_active = fade_envelope(
            &view,
            &clip,
            TrackKind::Audio,
            Some((FadeKind::AudioOut, 0)),
        );
        assert!((audio_active.out_x - audio.clip_end_x).abs() < 1e-4);
        assert!((audio_active.in_x - audio.in_x).abs() < 1e-4);

        // Zoom/scroll changes the x mapping without changing the envelope timestamps.
        let zoomed = TimelineViewport::new(1_200_000, 3_000_000, 800.0)?;
        let zoomed_video = fade_envelope(&zoomed, &clip, TrackKind::OverlayText, None);
        assert!((zoomed_video.in_x - zoomed.time_to_x(1_500_000)).abs() < 1e-4);
        assert!((zoomed_video.out_x - zoomed.time_to_x(2_600_000)).abs() < 1e-4);
        assert_ne!(zoomed_video.in_x, video.in_x);
        Ok(())
    }
}
