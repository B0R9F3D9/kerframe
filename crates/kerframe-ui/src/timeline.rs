//! Two-layer timeline `Canvas`: cached static geometry and lightweight playhead overlay.

use std::sync::Arc;

use iced::widget::canvas;
use iced::{Point, Rectangle, Size, Theme};
use kerframe_core::{ClipId, ProjectSnapshot, TimeUs, Track, TrackKind};
use thiserror::Error;

use crate::fonts;
use crate::theme::ThemeTokens;

const RULER_HEIGHT: f32 = 22.0;
const DEFAULT_TRACK_HEIGHT: f32 = 56.0;
const MIN_VIEW_SPAN_US: TimeUs = 100_000;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum TimelineError {
    #[error("timeline viewport requires 0 <= start < end and width > 0")]
    InvalidViewport,
}

/// Horizontal time viewport in microseconds plus pixel geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineViewport {
    pub start_us: TimeUs,
    pub end_us: TimeUs,
    pub width: f32,
    pub track_height: f32,
}

impl TimelineViewport {
    pub fn new(start_us: TimeUs, end_us: TimeUs, width: f32) -> Result<Self, TimelineError> {
        if start_us < 0 || start_us >= end_us || !width.is_finite() || width <= 0.0 {
            return Err(TimelineError::InvalidViewport);
        }
        Ok(Self {
            start_us,
            end_us,
            width,
            track_height: DEFAULT_TRACK_HEIGHT,
        })
    }

    #[must_use]
    pub fn span_us(self) -> TimeUs {
        self.end_us - self.start_us
    }

    #[must_use]
    pub fn time_to_x(self, time_us: TimeUs) -> f32 {
        let fraction = (time_us - self.start_us) as f64 / self.span_us() as f64;
        (fraction * f64::from(self.width)) as f32
    }

    #[must_use]
    pub fn x_to_time(self, x: f32) -> TimeUs {
        let fraction = f64::from(x) / f64::from(self.width);
        self.start_us + (fraction * self.span_us() as f64).round() as TimeUs
    }

    #[must_use]
    pub fn with_width(self, width: f32) -> Self {
        Self {
            width: if width.is_finite() && width > 0.0 {
                width
            } else {
                self.width
            },
            ..self
        }
    }

    /// Zooms around a fixed screen x-coordinate while clamping time to `>= 0` and span.
    pub fn zoom_at(self, anchor_x: f32, factor: f64) -> Self {
        if !factor.is_finite() || factor <= 0.0 {
            return self;
        }
        let anchor_time = self.x_to_time(anchor_x);
        let span = ((self.span_us() as f64 / factor).round() as TimeUs).max(MIN_VIEW_SPAN_US);
        let ratio = f64::from(anchor_x) / f64::from(self.width);
        let start = anchor_time - (span as f64 * ratio).round() as TimeUs;
        let start = start.max(0);
        Self {
            start_us: start,
            end_us: start + span,
            ..self
        }
    }

    /// Pans by a signed microsecond delta, clamping the start to timeline zero.
    pub fn pan(self, delta_us: TimeUs) -> Self {
        let start = (self.start_us + delta_us).max(0);
        Self {
            start_us: start,
            end_us: start + self.span_us(),
            ..self
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimelineMarker {
    pub time_us: TimeUs,
    pub label: String,
}

/// Returns the contiguous slice of clips intersecting `[start_us, end_us)` using binary
/// search over the sorted non-overlapping clip list.
#[must_use]
pub fn visible_clips(
    track: &Track,
    start_us: TimeUs,
    end_us: TimeUs,
) -> &[Arc<kerframe_core::Clip>] {
    if start_us >= end_us {
        return &[];
    }
    let first = track
        .clips
        .partition_point(|clip| clip.timeline_end() <= start_us);
    let last = track
        .clips
        .partition_point(|clip| clip.timeline_start < end_us);
    if first >= last {
        return &[];
    }
    &track.clips[first..last]
}

/// Snaps a candidate time to clip edges, marker times or frame boundaries within `threshold_us`.
#[must_use]
pub fn snap_time_us(
    project: &kerframe_core::Project,
    markers: &[TimelineMarker],
    candidate_us: TimeUs,
    threshold_us: TimeUs,
) -> TimeUs {
    let mut best = candidate_us;
    let mut best_distance = threshold_us.saturating_add(1);
    let mut consider = |time: TimeUs| {
        let distance = (time - candidate_us).abs();
        if distance <= threshold_us && distance < best_distance {
            best = time;
            best_distance = distance;
        }
    };
    let fps = project.canvas.fps;
    let frame = fps.us_to_frame_floor(candidate_us);
    consider(fps.frame_to_us_round(frame));
    consider(fps.frame_to_us_round(frame.saturating_add(1)));
    for marker in markers {
        consider(marker.time_us);
    }
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            consider(clip.timeline_start);
            consider(clip.timeline_end());
        }
    }
    best
}

/// Formats microseconds as `HH:MM:SS.mmm`.
#[must_use]
pub fn format_timecode_us(time_us: TimeUs) -> String {
    let millis = time_us.max(0) / 1_000;
    let hours = millis / 3_600_000;
    let minutes = millis / 60_000 % 60;
    let seconds = millis / 1_000 % 60;
    let millis = millis % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

pub struct TimelineProgram<'a> {
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    viewport: TimelineViewport,
    selected: Option<ClipId>,
    markers: Vec<TimelineMarker>,
    playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
    is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
    cache: &'a canvas::Cache,
}

impl<'a> TimelineProgram<'a> {
    #[must_use]
    pub fn new(
        snapshot: Arc<ProjectSnapshot>,
        tokens: ThemeTokens,
        viewport: TimelineViewport,
        playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
        is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
        cache: &'a canvas::Cache,
    ) -> Self {
        Self {
            snapshot,
            tokens,
            viewport,
            selected: None,
            markers: Vec::new(),
            playhead,
            is_playing,
            cache,
        }
    }

    pub fn set_selection(&mut self, selection: Option<ClipId>) {
        self.selected = selection;
        self.cache.clear();
    }

    pub fn set_markers(&mut self, markers: Vec<TimelineMarker>) {
        self.markers = markers;
        self.cache.clear();
    }

    pub fn update_view(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
        tokens: ThemeTokens,
        viewport: TimelineViewport,
    ) {
        let changed = self.snapshot.revision() != snapshot.revision()
            || self.tokens != tokens
            || self.viewport != viewport;
        self.snapshot = snapshot;
        self.tokens = tokens;
        self.viewport = viewport;
        if changed {
            self.cache.clear();
        }
    }

    /// Clears cached static geometry after a theme/project/viewport change.
    pub fn invalidate_cache(&self) {
        self.cache.clear();
    }

    fn draw_static(&self, frame: &mut canvas::Frame, viewport: TimelineViewport) {
        let size = frame.size();
        let tokens = &self.tokens;
        let background = tokens.ui.bg_base.to_iced();
        frame.fill_rectangle(Point::ORIGIN, size, background);

        let project = self.snapshot.project();
        let ruler_color = tokens.nle.ruler_tick.to_iced();
        frame.fill_rectangle(
            Point::ORIGIN,
            Size::new(size.width, RULER_HEIGHT),
            tokens.ui.bg_panel.to_iced(),
        );
        let tick_step = (viewport.span_us() / 10).max(1);
        let mut tick = viewport.start_us.saturating_add(tick_step - 1) / tick_step * tick_step;
        while tick <= viewport.end_us {
            let x = viewport.time_to_x(tick);
            frame.fill_rectangle(
                Point::new(x, RULER_HEIGHT - 8.0),
                Size::new(1.0, 8.0),
                ruler_color,
            );
            let mut label = canvas::Text::from(format_timecode_us(tick));
            label.position = Point::new(x + 4.0, 4.0);
            label.color = tokens.nle.ruler_text.to_iced();
            label.size = 11.0.into();
            label.font = fonts::GEIST_MONO;
            label.max_width = 140.0;
            frame.fill_text(label);
            let Some(next) = tick.checked_add(tick_step) else {
                break;
            };
            tick = next;
        }

        let mut y = RULER_HEIGHT;
        for (track_index, track) in project.timeline.tracks.iter().enumerate() {
            let height = viewport.track_height;
            frame.fill_rectangle(
                Point::new(0.0, y),
                Size::new(size.width, 1.0),
                tokens.ui.border_subtle.to_iced(),
            );
            let track_tint = if track.mute {
                tokens.ui.bg_surface.to_iced()
            } else if track_index % 2 == 0 {
                tokens.ui.bg_base.to_iced()
            } else {
                tokens.ui.bg_panel.to_iced()
            };
            frame.fill_rectangle(
                Point::new(0.0, y + 1.0),
                Size::new(size.width, height - 1.0),
                track_tint,
            );
            let mut track_label = canvas::Text::from(track.name.clone());
            track_label.position = Point::new(6.0, y + 4.0);
            track_label.color = tokens.ui.text_muted.to_iced();
            track_label.size = 11.0.into();
            track_label.font = fonts::GEIST_MONO;
            frame.fill_text(track_label);
            let visible = visible_clips(track, viewport.start_us, viewport.end_us);
            for clip in visible {
                let x0 = viewport.time_to_x(clip.timeline_start);
                let x1 = viewport.time_to_x(clip.timeline_end());
                let visible_x0 = x0.max(0.0);
                let visible_x1 = x1.min(size.width);
                let rect_width = (visible_x1 - visible_x0).max(0.0);
                if rect_width <= 0.0 {
                    continue;
                }
                let is_text = clip.text.is_some();
                let (fill_hex, border_hex) = if is_text {
                    (&tokens.nle.clip_text_bg, &tokens.nle.clip_text_border)
                } else if track.kind == TrackKind::Audio {
                    (&tokens.nle.clip_audio_bg, &tokens.nle.clip_audio_border)
                } else {
                    (&tokens.nle.clip_video_bg, &tokens.nle.clip_video_border)
                };
                let rect = Rectangle {
                    x: visible_x0,
                    y: y + 4.0,
                    width: rect_width,
                    height: height - 8.0,
                };
                let fill = if clip.enabled {
                    fill_hex.to_iced()
                } else {
                    fill_hex.to_iced().scale_alpha(0.4)
                };
                frame.fill_rectangle(rect.position(), rect.size(), fill);
                let border_color = if self.selected.as_ref() == Some(&clip.id) {
                    tokens.nle.selection_ring.to_iced()
                } else {
                    border_hex.to_iced()
                };
                frame.stroke_rectangle(
                    rect.position(),
                    rect.size(),
                    canvas::Stroke::default()
                        .with_color(border_color)
                        .with_width(if self.selected.as_ref() == Some(&clip.id) {
                            2.0
                        } else {
                            1.0
                        }),
                );
                let mut label = canvas::Text::from(clip.id.as_str().to_owned());
                label.position = Point::new(rect.x + 4.0, rect.y + 4.0);
                label.color = tokens.ui.text_primary.to_iced();
                label.size = 11.0.into();
                label.font = fonts::GEIST_MONO;
                label.max_width = rect.width.max(1.0);
                frame.fill_text(label);
            }
            y += height;
        }

        for marker in &self.markers {
            let x = viewport.time_to_x(marker.time_us);
            if x < 0.0 || x > size.width {
                continue;
            }
            frame.fill_rectangle(
                Point::new(x, RULER_HEIGHT),
                Size::new(1.0, size.height - RULER_HEIGHT),
                tokens.nle.keyframe_diamond.to_iced().scale_alpha(0.7),
            );
        }
    }
}

#[derive(Default)]
pub struct TimelineState {
    last_playhead_us: Option<TimeUs>,
}

impl<Message> canvas::Program<Message> for TimelineProgram<'_> {
    type State = TimelineState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        _bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if matches!(
            event,
            canvas::Event::Window(iced::window::Event::RedrawRequested(_))
        ) {
            let playhead = (self.playhead)();
            let changed = state.last_playhead_us != Some(playhead);
            if changed {
                state.last_playhead_us = Some(playhead);
            }
            if (self.is_playing)() || changed {
                return Some(canvas::Action::request_redraw());
            }
        }
        None
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let viewport = self.viewport.with_width(bounds.width.max(1.0));
        let static_geometry = self.cache.draw(renderer, bounds.size(), |frame| {
            self.draw_static(frame, viewport)
        });
        let mut overlay = canvas::Frame::new(renderer, bounds.size());
        let playhead_x = viewport.time_to_x((self.playhead)());
        if (0.0..=bounds.width).contains(&playhead_x) {
            overlay.fill_rectangle(
                Point::new(playhead_x - 0.5, 0.0),
                Size::new(1.0, bounds.height),
                self.tokens.nle.playhead.to_iced(),
            );
        }
        vec![static_geometry, overlay.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use iced::widget::canvas;
    use kerframe_core::{Clip, ClipId, Project, TimeUs, Track, TrackId, TrackKind};

    use super::{
        TimelineMarker, TimelineProgram, TimelineViewport, format_timecode_us, snap_time_us,
        visible_clips,
    };
    use crate::theme::{ThemeOverrides, ThemeRegistry};

    fn track_with_clips(count: usize) -> Track {
        let mut track = Track::new(TrackId::from("t"), TrackKind::Video, "Video");
        for index in 0..count {
            let start = index as TimeUs * 1_000_000;
            let clip = Clip::new_media(
                ClipId::from(format!("clip-{index}")),
                kerframe_core::AssetId::from("a"),
                start,
                0,
                500_000,
            );
            track.clips.push(Arc::new(clip));
        }
        track
    }

    #[test]
    fn visible_clips_uses_partition_point_and_returns_only_intersections() {
        let track = track_with_clips(1_000);
        let visible = visible_clips(&track, 100_250_000, 101_500_000);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].id, ClipId::from("clip-100"));
        assert_eq!(visible[1].id, ClipId::from("clip-101"));
        assert!(visible_clips(&track, 10_000, 10_000).is_empty());
        assert!(visible_clips(&track, 1_000_000_000, 1_000_100_000).is_empty());
    }

    #[test]
    fn viewport_zoom_and_pan_preserve_anchor_and_clamp_zero()
    -> Result<(), Box<dyn std::error::Error>> {
        let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
        assert_eq!(viewport.time_to_x(5_000_000), 500.0);
        assert_eq!(viewport.x_to_time(500.0), 5_000_000);
        let zoomed = viewport.zoom_at(250.0, 2.0);
        assert_eq!(zoomed.span_us(), 5_000_000);
        assert_eq!(zoomed.x_to_time(250.0), viewport.x_to_time(250.0));
        assert_eq!(zoomed.pan(-9_000_000).start_us, 0);
        assert_eq!(zoomed.pan(1_000_000).start_us, zoomed.start_us + 1_000_000);
        assert!(TimelineViewport::new(10, 10, 100.0).is_err());
        Ok(())
    }

    #[test]
    fn viewport_and_snap_keep_precision_on_long_timelines_and_ntsc()
    -> Result<(), Box<dyn std::error::Error>> {
        let viewport = TimelineViewport::new(10_000_000_000, 10_010_000_000, 1_000.0)?;
        let time = 10_005_000_123;
        assert!((viewport.x_to_time(viewport.time_to_x(time)) - time).abs() <= 5);
        let mut project = Project::new(kerframe_core::CanvasSettings {
            fps: kerframe_core::Rational::new(30_000, 1_001),
            ..kerframe_core::CanvasSettings::default()
        });
        project.timeline.tracks.push(Arc::new(track_with_clips(1)));
        let boundary = project.canvas.fps.frame_to_us_round(30_000);
        assert_eq!(snap_time_us(&project, &[], boundary + 800, 2_000), boundary);
        Ok(())
    }

    #[test]
    fn snapping_and_timecode_and_program_cache_clear() -> Result<(), Box<dyn std::error::Error>> {
        let track = track_with_clips(2);
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        project.timeline.tracks.push(Arc::new(track));
        let markers = vec![TimelineMarker {
            time_us: 250_000,
            label: "marker".to_owned(),
        }];
        assert_eq!(snap_time_us(&project, &markers, 505_000, 10_000), 500_000);
        assert_eq!(snap_time_us(&project, &markers, 245_000, 10_000), 250_000);
        assert_eq!(format_timecode_us(3_723_004_000), "01:02:03.004");
        let registry = ThemeRegistry::builtin();
        let tokens =
            registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let cache = canvas::Cache::new();
        let mut program = TimelineProgram::new(
            Arc::new(kerframe_core::ProjectSnapshot::new(1, project)),
            tokens.clone(),
            viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        program.set_selection(Some(ClipId::from("clip-0")));
        program.set_markers(markers);
        program.update_view(
            Arc::new(kerframe_core::ProjectSnapshot::new(
                1,
                Project::new(kerframe_core::CanvasSettings::default()),
            )),
            tokens,
            viewport,
        );
        program.invalidate_cache();
        Ok(())
    }
}
