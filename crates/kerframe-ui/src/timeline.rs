//! Two-layer timeline `Canvas`: cached static geometry and lightweight playhead overlay.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use iced::mouse::ScrollDelta;
use iced::widget::canvas;
use iced::{Point, Rectangle, Size, Theme};
use kerframe_core::{
    Clip, ClipId, Project, ProjectSnapshot, Rational, TimeUs, Track, TrackId, TrackKind, round_i128,
};
use thiserror::Error;

use crate::fonts;
use crate::theme::ThemeTokens;

pub const RULER_HEIGHT: f32 = 22.0;
pub const DEFAULT_TRACK_HEIGHT: f32 = 56.0;
pub const MIN_VIEW_SPAN_US: TimeUs = 100_000;
pub const DEFAULT_TIMELINE_SPAN_US: TimeUs = 10_000_000;
pub const ZOOM_BUTTON_FACTOR: f64 = 1.5;
const CLIP_VERTICAL_INSET: f32 = 4.0;
const WHEEL_LINE_ZOOM_BASE: f64 = 1.25;
const WHEEL_PIXEL_ZOOM_SENSITIVITY: f64 = 0.005;
const WHEEL_LINE_SCROLL_PX: f32 = 60.0;
const WHEEL_ZOOM_MIN_FACTOR: f64 = 0.25;
const WHEEL_ZOOM_MAX_FACTOR: f64 = 4.0;
const REDRAW_INTERVAL: Duration = Duration::from_millis(8);

/// Returns the latest clip end on the timeline, or zero for an empty project.
#[must_use]
pub fn timeline_end_us(project: &Project) -> TimeUs {
    project
        .timeline
        .tracks
        .iter()
        .filter_map(|track| track.clips.last())
        .map(|clip| clip.timeline_end())
        .max()
        .unwrap_or(0)
}

/// Visible timeline extent: the real clip end, padded to the default ten-second canvas.
#[must_use]
pub fn timeline_bound_us(project: &Project) -> TimeUs {
    timeline_end_us(project).max(DEFAULT_TIMELINE_SPAN_US)
}

/// Message type accepted by the timeline canvas for click/drag scrubbing, Razor cuts and
/// viewport navigation.
pub trait TimelineSeekMessage: Sized {
    fn seek(time_us: TimeUs) -> Self;

    fn timeline_wheel(_delta: ScrollDelta, _x: f32, _width: f32) -> Option<Self> {
        None
    }

    fn split_clip(_clip_id: ClipId, _at_us: TimeUs) -> Option<Self> {
        None
    }
}

impl TimelineSeekMessage for () {
    fn seek(_time_us: TimeUs) {}
}

/// Maps a pointer x-coordinate inside `bounds_width` to a clamped timeline timestamp.
#[must_use]
pub fn scrub_time_us(viewport: TimelineViewport, bounds_width: f32, x: f32) -> TimeUs {
    let width = bounds_width.max(1.0);
    viewport
        .with_width(width)
        .x_to_time(x.clamp(0.0, width))
        .clamp(viewport.start_us, viewport.end_us)
}

fn round_time_f64(value: f64) -> TimeUs {
    value.round() as TimeUs
}

/// Width-independent session viewport state: absolute start and visible span in microseconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimelineView {
    pub start_us: TimeUs,
    pub span_us: TimeUs,
}

impl TimelineView {
    /// Full timeline view anchored at zero.
    #[must_use]
    pub fn fit(bound_end_us: TimeUs) -> Self {
        let bound = bound_end_us.max(1);
        Self {
            start_us: 0,
            span_us: bound,
        }
        .normalize(bound)
    }

    #[must_use]
    pub fn end_us(self) -> TimeUs {
        self.start_us.saturating_add(self.span_us)
    }

    /// Clamps the view to `[0, bound_end_us]` with at least the minimum span.
    #[must_use]
    pub fn normalize(self, bound_end_us: TimeUs) -> Self {
        let bound = bound_end_us.max(1);
        let min_span = MIN_VIEW_SPAN_US.min(bound);
        let span = self.span_us.clamp(min_span, bound);
        let max_start = bound.saturating_sub(span);
        let start = self.start_us.clamp(0, max_start);
        Self {
            start_us: start,
            span_us: span,
        }
    }

    /// Zooms by `factor` (>1 zooms in) keeping the time at `anchor_ratio` fixed when possible.
    #[must_use]
    pub fn zoom_at_ratio(self, anchor_ratio: f64, factor: f64, bound_end_us: TimeUs) -> Self {
        let view = self.normalize(bound_end_us);
        if !factor.is_finite() || factor <= 0.0 {
            return view;
        }
        let bound = bound_end_us.max(1);
        let min_span = MIN_VIEW_SPAN_US.min(bound);
        let target_span = round_time_f64(view.span_us as f64 / factor).clamp(min_span, bound);
        let ratio = if anchor_ratio.is_finite() {
            anchor_ratio.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let anchor_offset = round_time_f64(view.span_us as f64 * ratio);
        let anchor_time = view.start_us.saturating_add(anchor_offset);
        let next_offset = round_time_f64(target_span as f64 * ratio);
        let start = anchor_time.saturating_sub(next_offset);
        Self {
            start_us: start,
            span_us: target_span,
        }
        .normalize(bound_end_us)
    }

    /// Zooms around a horizontal canvas coordinate in pixels.
    #[must_use]
    pub fn zoom_at_x(self, x: f32, width: f32, factor: f64, bound_end_us: TimeUs) -> Self {
        if !x.is_finite() || !width.is_finite() || width <= 0.0 {
            return self.normalize(bound_end_us);
        }
        self.zoom_at_ratio(f64::from(x) / f64::from(width), factor, bound_end_us)
    }

    /// Zooms around the middle of the viewport; used by the compact +/- controls.
    #[must_use]
    pub fn zoom_center(self, factor: f64, bound_end_us: TimeUs) -> Self {
        self.zoom_at_ratio(0.5, factor, bound_end_us)
    }

    /// Pans by a signed time delta; positive shifts the viewport toward later time.
    #[must_use]
    pub fn pan_time(self, delta_us: TimeUs, bound_end_us: TimeUs) -> Self {
        let view = self.normalize(bound_end_us);
        Self {
            start_us: view.start_us.saturating_add(delta_us),
            span_us: view.span_us,
        }
        .normalize(bound_end_us)
    }

    /// Horizontal wheel/trackpad scrolling using the scrollable sign convention: positive
    /// `delta_x` content movement shifts the viewport toward earlier time.
    #[must_use]
    pub fn scroll_pixels(self, delta_x: f32, width: f32, bound_end_us: TimeUs) -> Self {
        let view = self.normalize(bound_end_us);
        if !delta_x.is_finite() || !width.is_finite() || width <= 0.0 || delta_x == 0.0 {
            return view;
        }
        let delta_us =
            round_time_f64(f64::from(delta_x) * (view.span_us as f64) / f64::from(width));
        view.pan_time(delta_us.saturating_neg(), bound_end_us)
    }

    /// Applies simultaneous horizontal scroll and cursor-anchored zoom for one wheel event.
    #[must_use]
    pub fn wheel(
        self,
        delta_x_px: f32,
        zoom_factor: f64,
        cursor_x: f32,
        width: f32,
        bound_end_us: TimeUs,
    ) -> Self {
        let view = self.normalize(bound_end_us);
        let zoomed = if (zoom_factor - 1.0).abs() > f64::EPSILON {
            view.zoom_at_x(cursor_x, width, zoom_factor, bound_end_us)
        } else {
            view
        };
        if delta_x_px == 0.0 {
            zoomed
        } else {
            zoomed.scroll_pixels(delta_x_px, width, bound_end_us)
        }
    }

    #[must_use]
    pub fn viewport(self, width: f32) -> TimelineViewport {
        self.viewport_with_track_height(width, DEFAULT_TRACK_HEIGHT)
    }

    #[must_use]
    pub fn viewport_with_track_height(self, width: f32, track_height: f32) -> TimelineViewport {
        let width = if width.is_finite() && width > 0.0 {
            width
        } else {
            1.0
        };
        let track_height = if track_height.is_finite() && track_height > 0.0 {
            track_height
        } else {
            DEFAULT_TRACK_HEIGHT
        };
        TimelineViewport {
            start_us: self.start_us,
            end_us: self.end_us(),
            width,
            track_height,
        }
    }
}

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
        let fraction = time_us.saturating_sub(self.start_us) as f64 / self.span_us() as f64;
        (fraction * f64::from(self.width)) as f32
    }

    #[must_use]
    pub fn x_to_time(self, x: f32) -> TimeUs {
        let fraction = f64::from(x) / f64::from(self.width);
        self.start_us
            .saturating_add(round_time_f64(fraction * self.span_us() as f64))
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

    fn view(self) -> TimelineView {
        TimelineView {
            start_us: self.start_us,
            span_us: self.span_us(),
        }
    }

    fn with_view(self, view: TimelineView) -> Self {
        Self {
            start_us: view.start_us,
            end_us: view.end_us(),
            ..self
        }
    }

    #[must_use]
    pub fn normalized(self, bound_end_us: TimeUs) -> Self {
        self.with_view(self.view().normalize(bound_end_us))
    }

    #[must_use]
    pub fn zoom_at_bounded(self, anchor_x: f32, factor: f64, bound_end_us: TimeUs) -> Self {
        self.with_view(
            self.view()
                .zoom_at_x(anchor_x, self.width, factor, bound_end_us),
        )
    }

    #[must_use]
    pub fn pan_bounded(self, delta_us: TimeUs, bound_end_us: TimeUs) -> Self {
        self.with_view(self.view().pan_time(delta_us, bound_end_us))
    }

    #[must_use]
    pub fn zoom_at(self, anchor_x: f32, factor: f64) -> Self {
        self.zoom_at_bounded(anchor_x, factor, TimeUs::MAX)
    }

    #[must_use]
    pub fn pan(self, delta_us: TimeUs) -> Self {
        let span_us = self.span_us();
        let start_us = self
            .start_us
            .saturating_add(delta_us)
            .clamp(0, TimeUs::MAX - span_us);
        self.with_view(TimelineView { start_us, span_us })
    }
}

/// UI scale-aware timeline geometry shared by drawing and hit testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineGeometry {
    pub scale: f32,
    pub ruler_height: f32,
    pub track_height: f32,
    pub clip_inset: f32,
}

impl TimelineGeometry {
    #[must_use]
    pub fn new(viewport: TimelineViewport, ui_scale: f32) -> Self {
        let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
            ui_scale
        } else {
            1.0
        };
        let base_track_height = if viewport.track_height.is_finite() && viewport.track_height > 0.0
        {
            viewport.track_height
        } else {
            DEFAULT_TRACK_HEIGHT
        };
        Self {
            scale,
            ruler_height: RULER_HEIGHT * scale,
            track_height: base_track_height * scale,
            clip_inset: CLIP_VERTICAL_INSET * scale,
        }
    }

    #[must_use]
    pub fn track_top(self, track_index: usize) -> f32 {
        self.ruler_height + track_index as f32 * self.track_height
    }

    #[must_use]
    pub fn clip_vertical_range(self, track_index: usize) -> (f32, f32) {
        let top = self.track_top(track_index);
        (
            top + self.clip_inset,
            top + self.track_height - self.clip_inset,
        )
    }
}

/// Result of hit testing one pointer position against the timeline canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimelineHit<'a> {
    Outside,
    Ruler,
    Clip { clip: &'a Clip, time_us: TimeUs },
    LockedTrack { track_id: &'a TrackId },
    Empty,
}

/// Computes the nearest rounded frame boundary of the project in absolute time.
#[must_use]
pub fn nearest_frame_boundary_us(fps: Rational, time_us: TimeUs) -> TimeUs {
    if !fps.is_valid() {
        return time_us.max(0);
    }
    let time_us = time_us.max(0);
    let approx = round_i128(
        i128::from(time_us) * i128::from(fps.num),
        i128::from(fps.den) * 1_000_000,
    )
    .clamp(0, i128::from(i64::MAX)) as i64;
    let mut best_boundary = fps.frame_to_us_round(approx).max(0);
    let mut best_distance = (i128::from(best_boundary) - i128::from(time_us)).abs();
    for candidate in [approx.saturating_sub(1), approx.saturating_add(1)] {
        if candidate < 0 {
            continue;
        }
        let boundary = fps.frame_to_us_round(candidate).max(0);
        let distance = (i128::from(boundary) - i128::from(time_us)).abs();
        if distance < best_distance {
            best_boundary = boundary;
            best_distance = distance;
        }
    }
    best_boundary
}

/// Hit-tests a canvas-relative pointer position against ruler, tracks and visible clip parts.
/// Clip edges, seams, vertical clip gaps and empty space are strict no-hit regions.
#[must_use]
pub fn hit_test_timeline<'a>(
    project: &'a Project,
    viewport: TimelineViewport,
    ui_scale: f32,
    x: f32,
    y: f32,
    bounds_height: f32,
    locked_tracks: &BTreeSet<TrackId>,
) -> TimelineHit<'a> {
    let width = viewport.width;
    if !width.is_finite()
        || width <= 0.0
        || !x.is_finite()
        || !y.is_finite()
        || !bounds_height.is_finite()
        || bounds_height <= 0.0
        || x < 0.0
        || y < 0.0
        || x >= width
        || y >= bounds_height
    {
        return TimelineHit::Outside;
    }
    let geometry = TimelineGeometry::new(viewport, ui_scale);
    if y < geometry.ruler_height {
        return TimelineHit::Ruler;
    }
    let content_y = y - geometry.ruler_height;
    if !geometry.track_height.is_finite() || geometry.track_height <= 0.0 {
        return TimelineHit::Empty;
    }
    let track_index = (content_y / geometry.track_height).floor() as usize;
    let Some(track) = project.timeline.tracks.get(track_index) else {
        return TimelineHit::Empty;
    };
    if locked_tracks.contains(&track.id) {
        return TimelineHit::LockedTrack {
            track_id: &track.id,
        };
    }
    let (clip_top, clip_bottom) = geometry.clip_vertical_range(track_index);
    if y <= clip_top || y >= clip_bottom {
        return TimelineHit::Empty;
    }
    let raw_time = viewport.x_to_time(x);
    let index = track
        .clips
        .partition_point(|clip| clip.timeline_end() <= raw_time);
    let Some(clip) = track.clips.get(index) else {
        return TimelineHit::Empty;
    };
    let x_start = viewport.time_to_x(clip.timeline_start);
    let x_end = viewport.time_to_x(clip.timeline_end());
    if x <= x_start || x >= x_end {
        return TimelineHit::Empty;
    }
    if raw_time <= clip.timeline_start || raw_time >= clip.timeline_end() {
        return TimelineHit::Empty;
    }
    TimelineHit::Clip {
        clip,
        time_us: raw_time,
    }
}

impl<'a> TimelineHit<'a> {
    fn split_target(self, fps: Rational) -> Option<(&'a ClipId, TimeUs)> {
        let Self::Clip { clip, time_us } = self else {
            return None;
        };
        let at_us = nearest_frame_boundary_us(fps, time_us);
        (at_us > clip.timeline_start && at_us < clip.timeline_end()).then_some((&clip.id, at_us))
    }
}

/// Active timeline pointer tool.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TimelineTool {
    #[default]
    Scrub,
    Razor,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimelineMarker {
    pub time_us: TimeUs,
    pub label: String,
}

/// Returns the contiguous slice of clips intersecting `[start_us, end_us)` using binary
/// search over the sorted non-overlapping clip list.
#[must_use]
pub fn visible_clips(track: &Track, start_us: TimeUs, end_us: TimeUs) -> &[Arc<Clip>] {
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
    project: &Project,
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

fn ruler_step_us(viewport: TimelineViewport, scale: f32) -> TimeUs {
    let min_spacing = 96.0 * scale.max(1.0);
    let minimum = (viewport.span_us() as f64 * f64::from(min_spacing) / f64::from(viewport.width))
        .ceil() as TimeUs;
    const STEPS_MS: &[TimeUs] = &[
        1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1_000, 2_000, 2_500, 5_000, 10_000, 15_000,
        30_000, 60_000, 120_000, 300_000, 600_000, 900_000, 1_800_000,
    ];
    const HOUR: TimeUs = 3_600_000_000;
    STEPS_MS
        .iter()
        .map(|ms| ms * 1_000)
        .find(|&step| step >= minimum)
        .unwrap_or_else(|| (minimum.saturating_add(HOUR - 1) / HOUR) * HOUR)
}

// Canvas text wraps vertically with no height limit. Reserve a single line of
// Geist Mono, including padding, even when a split leaves a very short clip.
fn timeline_label(text: &str, width: f32, scale: f32) -> Option<String> {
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

pub struct TimelineProgram<'a> {
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    viewport: TimelineViewport,
    selected: Option<ClipId>,
    markers: Vec<TimelineMarker>,
    tool: TimelineTool,
    locked_tracks: BTreeSet<TrackId>,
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
            tool: TimelineTool::Scrub,
            locked_tracks: BTreeSet::new(),
            playhead,
            is_playing,
            cache,
        }
    }

    #[must_use]
    pub fn with_tool(mut self, tool: TimelineTool) -> Self {
        self.tool = tool;
        self
    }

    #[must_use]
    pub fn with_locked_tracks(mut self, locked_tracks: &BTreeSet<TrackId>) -> Self {
        self.locked_tracks.clone_from(locked_tracks);
        self
    }

    pub fn set_tool(&mut self, tool: TimelineTool) {
        self.tool = tool;
    }

    pub fn set_locked_tracks(&mut self, locked_tracks: &BTreeSet<TrackId>) {
        self.locked_tracks.clone_from(locked_tracks);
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
        let geometry = TimelineGeometry::new(viewport, tokens.metrics.ui_scale);
        let scale = geometry.scale;
        let ruler_height = geometry.ruler_height;
        let ruler_color = tokens.nle.ruler_tick.to_iced();
        frame.fill_rectangle(
            Point::ORIGIN,
            Size::new(size.width, ruler_height),
            tokens.ui.bg_panel.to_iced(),
        );
        let tick_step = ruler_step_us(viewport, scale);
        let mut tick = viewport
            .start_us
            .saturating_add((tick_step - viewport.start_us % tick_step) % tick_step);
        while tick <= viewport.end_us {
            let x = viewport.time_to_x(tick);
            frame.fill_rectangle(
                Point::new(x, ruler_height - 8.0 * scale),
                Size::new(1.0, 8.0 * scale),
                ruler_color,
            );
            if x + 88.0 * scale <= size.width {
                let mut label = canvas::Text::from(format_timecode_us(tick));
                label.position = Point::new(x + 4.0 * scale, 4.0 * scale);
                label.color = tokens.nle.ruler_text.to_iced();
                label.size = (11.0 * scale).into();
                label.font = fonts::GEIST_MONO;
                label.max_width = 84.0 * scale;
                frame.fill_text(label);
            }
            let Some(next) = tick.checked_add(tick_step) else {
                break;
            };
            tick = next;
        }

        let mut y = geometry.ruler_height;
        for (track_index, track) in project.timeline.tracks.iter().enumerate() {
            if y >= size.height {
                break;
            }
            let height = geometry.track_height;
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
                Size::new(size.width, (height - 1.0).max(0.0)),
                track_tint,
            );
            let visible = visible_clips(track, viewport.start_us, viewport.end_us);
            let gap = visible
                .first()
                .map_or(size.width, |clip| viewport.time_to_x(clip.timeline_start));
            if let Some(name) = timeline_label(&track.name, gap, scale) {
                let mut track_label = canvas::Text::from(name);
                track_label.position = Point::new(4.0 * scale, y + 4.0 * scale);
                track_label.color = tokens.ui.text_muted.to_iced();
                track_label.size = (11.0 * scale).into();
                track_label.font = fonts::GEIST_MONO;
                frame.fill_text(track_label);
            }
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
                let (clip_top, clip_bottom) = geometry.clip_vertical_range(track_index);
                let rect = Rectangle {
                    x: visible_x0,
                    y: clip_top,
                    width: rect_width,
                    height: (clip_bottom - clip_top).max(0.0),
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
                            2.0 * tokens.metrics.border_width
                        } else {
                            tokens.metrics.border_width
                        }),
                );
                let Some(name) = timeline_label(clip.id.as_str(), rect.width, scale) else {
                    continue;
                };
                let mut label = canvas::Text::from(name);
                label.position = Point::new(rect.x + 4.0 * scale, rect.y + 4.0 * scale);
                label.color = tokens.ui.text_primary.to_iced();
                label.size = (11.0 * scale).into();
                label.font = fonts::GEIST_MONO;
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
                Point::new(x, ruler_height),
                Size::new(1.0, (size.height - ruler_height).max(0.0)),
                tokens.nle.keyframe_diamond.to_iced().scale_alpha(0.7),
            );
        }
    }
}

#[derive(Default)]
pub struct TimelineState {
    last_playhead_us: Option<TimeUs>,
    scrubbing: bool,
}

impl<Message: TimelineSeekMessage> canvas::Program<Message> for TimelineProgram<'_> {
    type State = TimelineState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if let canvas::Event::Window(iced::window::Event::Unfocused) = event
            && state.scrubbing
        {
            state.scrubbing = false;
            return Some(canvas::Action::capture());
        }
        if let canvas::Event::Mouse(mouse_event) = event {
            match mouse_event {
                iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left) => {
                    if let Some(position) = cursor.position_over(bounds) {
                        let rel_x = position.x - bounds.x;
                        let rel_y = position.y - bounds.y;
                        let viewport = self.viewport.with_width(bounds.width.max(1.0));
                        if self.tool == TimelineTool::Razor {
                            let hit = hit_test_timeline(
                                self.snapshot.project(),
                                viewport,
                                self.tokens.metrics.ui_scale,
                                rel_x,
                                rel_y,
                                bounds.height,
                                &self.locked_tracks,
                            );
                            if matches!(hit, TimelineHit::Ruler) {
                                state.scrubbing = true;
                                let time = scrub_time_us(viewport, bounds.width, rel_x);
                                return Some(
                                    canvas::Action::publish(Message::seek(time)).and_capture(),
                                );
                            }
                            if let Some((clip_id, at_us)) =
                                hit.split_target(self.snapshot.project().canvas.fps)
                                && let Some(message) = Message::split_clip(clip_id.clone(), at_us)
                            {
                                return Some(canvas::Action::publish(message).and_capture());
                            }
                            return Some(canvas::Action::capture());
                        }
                        state.scrubbing = true;
                        let time = scrub_time_us(viewport, bounds.width, rel_x);
                        return Some(canvas::Action::publish(Message::seek(time)).and_capture());
                    }
                }
                iced::mouse::Event::CursorMoved { position } if state.scrubbing => {
                    let viewport = self.viewport.with_width(bounds.width.max(1.0));
                    let time = scrub_time_us(viewport, bounds.width, position.x - bounds.x);
                    return Some(canvas::Action::publish(Message::seek(time)).and_capture());
                }
                iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)
                    if state.scrubbing =>
                {
                    state.scrubbing = false;
                    if let Some(position) = cursor.land().position() {
                        let viewport = self.viewport.with_width(bounds.width.max(1.0));
                        let time = scrub_time_us(viewport, bounds.width, position.x - bounds.x);
                        return Some(canvas::Action::publish(Message::seek(time)).and_capture());
                    }
                    return Some(canvas::Action::capture());
                }
                iced::mouse::Event::WheelScrolled { delta } => {
                    if let Some(position) = cursor.position_over(bounds) {
                        // Iced can deliver several deltas before rebuilding this canvas.
                        if let Some(message) =
                            Message::timeline_wheel(*delta, position.x - bounds.x, bounds.width)
                        {
                            return Some(canvas::Action::publish(message).and_capture());
                        }
                        return Some(canvas::Action::capture());
                    }
                }
                _ => {}
            }
        }
        if matches!(
            event,
            canvas::Event::Window(iced::window::Event::RedrawRequested(_))
        ) {
            let playhead = (self.playhead)();
            if state.last_playhead_us != Some(playhead) {
                state.last_playhead_us = Some(playhead);
            }
            if (self.is_playing)() {
                return Some(canvas::Action::request_redraw_at(
                    iced::time::Instant::now() + REDRAW_INTERVAL,
                ));
            }
        }
        None
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> iced::mouse::Interaction {
        if state.scrubbing {
            return iced::mouse::Interaction::Grabbing;
        }
        let Some(position) = cursor.position_over(bounds) else {
            return iced::mouse::Interaction::None;
        };
        match self.tool {
            TimelineTool::Scrub => iced::mouse::Interaction::Grab,
            TimelineTool::Razor => {
                let viewport = self.viewport.with_width(bounds.width.max(1.0));
                match hit_test_timeline(
                    self.snapshot.project(),
                    viewport,
                    self.tokens.metrics.ui_scale,
                    position.x - bounds.x,
                    position.y - bounds.y,
                    bounds.height,
                    &self.locked_tracks,
                ) {
                    TimelineHit::Ruler => iced::mouse::Interaction::Grab,
                    hit @ TimelineHit::Clip { .. }
                        if hit
                            .split_target(self.snapshot.project().canvas.fps)
                            .is_some() =>
                    {
                        iced::mouse::Interaction::Crosshair
                    }
                    TimelineHit::Clip { .. }
                    | TimelineHit::LockedTrack { .. }
                    | TimelineHit::Empty => iced::mouse::Interaction::NotAllowed,
                    TimelineHit::Outside => iced::mouse::Interaction::None,
                }
            }
        }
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

/// Canvas-drawn transport timecode that only redraws itself via `RedrawRequested` without
/// rebuilding `App::view` on every playback frame.
pub struct TimecodeProgram {
    tokens: ThemeTokens,
    playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
    is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl TimecodeProgram {
    #[must_use]
    pub fn new(
        tokens: ThemeTokens,
        playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
        is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            tokens,
            playhead,
            is_playing,
        }
    }
}

#[derive(Default)]
pub struct TimecodeState {
    last_time_us: Option<TimeUs>,
}

impl<Message> canvas::Program<Message> for TimecodeProgram {
    type State = TimecodeState;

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
            let time = (self.playhead)();
            if state.last_time_us != Some(time) {
                state.last_time_us = Some(time);
            }
            if (self.is_playing)() {
                return Some(canvas::Action::request_redraw_at(
                    iced::time::Instant::now() + REDRAW_INTERVAL,
                ));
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
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        frame.fill_rectangle(
            Point::ORIGIN,
            bounds.size(),
            self.tokens.ui.bg_surface.to_iced(),
        );
        let scale = self.tokens.metrics.ui_scale;
        let pad_x = 6.0 * scale;
        let pad_y = 5.0 * scale;
        let mut label = canvas::Text::from(format_timecode_us((self.playhead)()));
        label.position = Point::new(pad_x, pad_y);
        label.color = self.tokens.ui.text_primary.to_iced();
        label.size = (12.0 * scale).into();
        label.font = fonts::GEIST_MONO;
        label.max_width = (bounds.width - pad_x * 2.0).max(1.0);
        frame.fill_text(label);
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use iced::widget::canvas::{self};
    use iced::{Point, Rectangle};
    use kerframe_core::{
        CanvasSettings, Clip, ClipId, Project, Rational, TextClipData, TimeUs, Track, TrackId,
        TrackKind,
    };

    use super::{
        DEFAULT_TIMELINE_SPAN_US, DEFAULT_TRACK_HEIGHT, MIN_VIEW_SPAN_US, TimecodeProgram,
        TimelineGeometry, TimelineHit, TimelineMarker, TimelineProgram, TimelineSeekMessage,
        TimelineTool, TimelineView, TimelineViewport, format_timecode_us, hit_test_timeline,
        nearest_frame_boundary_us, scrub_time_us, snap_time_us, timeline_bound_us, timeline_end_us,
        visible_clips,
    };
    use crate::theme::{ThemeOverrides, ThemeRegistry};

    #[test]
    fn trackpad_uses_only_the_dominant_axis_per_event() {
        use iced::mouse::ScrollDelta::{Lines, Pixels};
        let pixels = |x, y| super::wheel_parameters(Pixels { x, y });
        for sign in [-1.0, 1.0] {
            let delta = 80.0 * sign;
            assert_eq!(pixels(delta, -3.0), (delta, 1.0));
            let vertical = pixels(0.0, delta);
            assert_ne!(vertical.1, 1.0);
            assert_eq!(pixels(3.0, delta), vertical);
            assert_eq!(pixels(-delta, delta), vertical);
            assert_eq!(pixels(delta, f32::NAN), (delta, 1.0));
            assert_eq!(pixels(f32::INFINITY, delta), vertical);
        }
        assert_eq!(pixels(0.0, 0.0), (0.0, 1.0));
        let (dx, zoom) = super::wheel_parameters(Lines { x: 1.0, y: 1.0 });
        assert_ne!(dx, 0.0);
        assert!(zoom > 1.0);
    }

    #[test]
    fn short_clip_labels_fit_a_single_line() {
        assert_eq!(super::timeline_label("B1_split_5005000", 5.0, 1.0), None);
        assert_eq!(
            super::timeline_label("B1_split_5005000", 58.0, 2.0).as_deref(),
            Some("B1…")
        );
        assert_eq!(
            super::timeline_label("Track", 90.0, 1.0).as_deref(),
            Some("Track")
        );
        assert_eq!(
            super::timeline_label("abc\ndef", 90.0, 1.0).as_deref(),
            Some("ab…")
        );
    }

    #[test]
    fn ruler_labels_keep_spacing_across_resize_zoom_and_ui_scale()
    -> Result<(), super::TimelineError> {
        for (span, width, scale, step) in [
            (10_000_000, 320.0, 1.0, 5_000_000),
            (10_000_000, 478.0, 1.0, 2_500_000),
            (10_000_000, 800.0, 1.0, 2_000_000),
            (10_000_000, 1000.0, 1.0, 1_000_000),
            (10_000_000, 1000.0, 2.0, 2_000_000),
            (100_000, 1000.0, 1.0, 10_000),
            (3_600_000_000, 800.0, 1.0, 600_000_000),
        ] {
            let viewport = TimelineViewport::new(125_000, 125_000 + span, width)?;
            assert_eq!(super::ruler_step_us(viewport, scale), step);
            assert!(viewport.time_to_x(125_000 + step) >= 96.0 * scale);
        }
        Ok(())
    }

    #[derive(Clone, Debug, PartialEq)]
    struct TestSeek(Option<TimeUs>);

    impl TimelineSeekMessage for TestSeek {
        fn seek(time_us: TimeUs) -> Self {
            Self(Some(time_us))
        }
    }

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
    fn viewport_clamps_extreme_navigation_and_keeps_long_project_anchor()
    -> Result<(), super::TimelineError> {
        let edge = TimelineViewport::new(TimeUs::MAX - 10_000_000, TimeUs::MAX, 478.0)?;
        assert_eq!(edge.pan(1), edge);
        assert_eq!(edge.pan(TimeUs::MIN).start_us, 0);
        assert_eq!(edge.zoom_at(239.0, 0.5).end_us, TimeUs::MAX);
        assert_eq!(edge.zoom_at(0.0, 1e-310).span_us(), TimeUs::MAX);
        assert_eq!(edge.x_to_time(500.0), TimeUs::MAX);
        let long = TimelineViewport::new(0, 360_000_000_000, 1198.0)?;
        let zoomed = long.zoom_at(940.25, 4.0);
        assert!(long.x_to_time(940.25).abs_diff(zoomed.x_to_time(940.25)) <= 1);
        Ok(())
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
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30_000, 1_001),
            ..CanvasSettings::default()
        });
        project.timeline.tracks.push(Arc::new(track_with_clips(1)));
        let boundary = project.canvas.fps.frame_to_us_round(30_000);
        assert_eq!(snap_time_us(&project, &[], boundary + 800, 2_000), boundary);
        Ok(())
    }

    #[test]
    fn snapping_and_timecode_and_program_cache_clear() -> Result<(), Box<dyn std::error::Error>> {
        let track = track_with_clips(2);
        let mut project = Project::new(CanvasSettings::default());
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
                Project::new(CanvasSettings::default()),
            )),
            tokens,
            viewport,
        );
        program.invalidate_cache();
        Ok(())
    }
    #[test]
    fn timeline_end_uses_latest_clip_end_and_scrub_maps_clamped_x()
    -> Result<(), Box<dyn std::error::Error>> {
        let track = track_with_clips(3);
        let mut project = Project::new(CanvasSettings::default());
        project.timeline.tracks.push(Arc::new(track));
        assert_eq!(timeline_end_us(&project), 2_500_000);
        assert_eq!(timeline_end_us(&Project::new(CanvasSettings::default())), 0);
        let viewport = TimelineViewport::new(1_000_000, 3_000_000, 1_000.0)?;
        assert_eq!(scrub_time_us(viewport, 1_000.0, 500.0), 2_000_000);
        assert_eq!(scrub_time_us(viewport, 1_000.0, -50.0), 1_000_000);
        assert_eq!(scrub_time_us(viewport, 1_000.0, 5_000.0), 3_000_000);
        Ok(())
    }

    #[test]
    fn timeline_click_drag_release_emits_seek_messages_and_redraws_playhead()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let tokens =
            registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(
            1,
            Project::new(CanvasSettings::default()),
        ));
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let cache = canvas::Cache::new();
        let program = TimelineProgram::new(
            snapshot,
            tokens.clone(),
            viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        let mut state = Default::default();
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 240.0,
        };
        let update_timeline = |state: &mut super::TimelineState,
                               event: &canvas::Event,
                               cursor: iced::mouse::Cursor| {
            <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
                &program, state, event, bounds, cursor,
            )
        };
        let press =
            canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
        let action = update_timeline(
            &mut state,
            &press,
            iced::mouse::Cursor::Available(Point::new(400.0, 100.0)),
        )
        .ok_or("press action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, Some(TestSeek(Some(5_000_000))));
        assert_eq!(status, iced::event::Status::Captured);
        let drag = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(200.0, 100.0),
        });
        let action = update_timeline(
            &mut state,
            &drag,
            iced::mouse::Cursor::Available(Point::new(200.0, 100.0)),
        )
        .ok_or("drag action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, Some(TestSeek(Some(2_500_000))));
        assert_eq!(status, iced::event::Status::Captured);
        let release = canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left,
        ));
        let action = update_timeline(
            &mut state,
            &release,
            iced::mouse::Cursor::Available(Point::new(600.0, 100.0)),
        )
        .ok_or("release action")?;
        let (message, _, _) = action.into_inner();
        assert_eq!(message, Some(TestSeek(Some(7_500_000))));
        let moved = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(100.0, 100.0),
        });
        assert!(
            update_timeline(
                &mut state,
                &moved,
                iced::mouse::Cursor::Available(Point::new(100.0, 100.0)),
            )
            .is_none()
        );

        let timecode = TimecodeProgram::new(tokens, Arc::new(|| 500_000), Arc::new(|| false));
        let mut timecode_state = Default::default();
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        assert!(
            <TimecodeProgram as canvas::Program<TestSeek>>::update(
                &timecode,
                &mut timecode_state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Unavailable,
            )
            .is_none(),
            "paused timecode must not schedule self-sustaining redraws"
        );
        assert!(
            <TimecodeProgram as canvas::Program<TestSeek>>::update(
                &timecode,
                &mut timecode_state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Unavailable,
            )
            .is_none()
        );
        Ok(())
    }

    #[test]
    fn timeline_drag_uses_absolute_x_for_nonzero_origin_clamps_outside_y_and_releases_focus()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::TimelineState;
        let registry = ThemeRegistry::builtin();
        let tokens =
            registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(
            1,
            Project::new(CanvasSettings::default()),
        ));
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let cache = canvas::Cache::new();
        let playing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let playing_flag = Arc::clone(&playing);
        let program = TimelineProgram::new(
            snapshot,
            tokens,
            viewport,
            Arc::new(|| 0),
            Arc::new(move || playing_flag.load(std::sync::atomic::Ordering::Acquire)),
            &cache,
        );
        let bounds = Rectangle {
            x: 100.0,
            y: 50.0,
            width: 800.0,
            height: 200.0,
        };
        let mut state = TimelineState::default();
        let press =
            canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
        // Press outside bounds is ignored.
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
                &program,
                &mut state,
                &press,
                bounds,
                iced::mouse::Cursor::Available(Point::new(50.0, 150.0)),
            )
            .is_none()
        );
        // Press inside with non-zero origin maps absolute x - bounds.x.
        let action = <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
            &program,
            &mut state,
            &press,
            bounds,
            iced::mouse::Cursor::Available(Point::new(500.0, 150.0)),
        )
        .ok_or("inside press action")?;
        assert_eq!(action.into_inner().0, Some(TestSeek(Some(5_000_000))));
        // Drag far outside the widget vertically and to the left clamps to start.
        let drag_left = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(-400.0, 999.0),
        });
        let action = <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
            &program,
            &mut state,
            &drag_left,
            bounds,
            iced::mouse::Cursor::Available(Point::new(-400.0, 999.0)),
        )
        .ok_or("drag left action")?;
        assert_eq!(action.into_inner().0, Some(TestSeek(Some(0))));
        // Drag past the right edge, also outside vertical bounds, clamps to end.
        let drag_right = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(2_000.0, -100.0),
        });
        let action = <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
            &program,
            &mut state,
            &drag_right,
            bounds,
            iced::mouse::Cursor::Available(Point::new(2_000.0, -100.0)),
        )
        .ok_or("drag right action")?;
        assert_eq!(action.into_inner().0, Some(TestSeek(Some(10_000_000))));
        // Release outside bounds still uses absolute x - bounds.x and ends the drag.
        let release = canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left,
        ));
        let action = <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
            &program,
            &mut state,
            &release,
            bounds,
            iced::mouse::Cursor::Available(Point::new(500.0, 500.0)),
        )
        .ok_or("release action")?;
        assert_eq!(action.into_inner().0, Some(TestSeek(Some(5_000_000))));
        // Focus loss cancels an active drag capture.
        let _ = <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
            &program,
            &mut state,
            &press,
            bounds,
            iced::mouse::Cursor::Available(Point::new(500.0, 150.0)),
        );
        let unfocused = canvas::Event::Window(iced::window::Event::Unfocused);
        let action = <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
            &program,
            &mut state,
            &unfocused,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .ok_or("unfocus capture release action")?;
        assert_eq!(action.into_inner().2, iced::event::Status::Captured);
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
                &program,
                &mut state,
                &drag_left,
                bounds,
                iced::mouse::Cursor::Available(Point::new(-400.0, 999.0)),
            )
            .is_none(),
            "drag must stop after focus loss"
        );
        // Playback redraw is cadence-limited via request_redraw_at; paused redraw is not
        // self-sustaining.
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
                &program,
                &mut state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Unavailable,
            )
            .is_none()
        );
        playing.store(true, std::sync::atomic::Ordering::Release);
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestSeek>>::update(
                &program,
                &mut state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Unavailable,
            )
            .is_some()
        );
        Ok(())
    }

    fn text_clip(id: &str, start_us: TimeUs, duration_us: TimeUs) -> Arc<Clip> {
        Arc::new(Clip::new_text(
            ClipId::from(id),
            TextClipData::plain(id),
            start_us,
            duration_us,
        ))
    }

    fn text_track(id: &str, clips: &[(&str, TimeUs, TimeUs)]) -> Track {
        let mut track = Track::new(TrackId::from(id), TrackKind::OverlayText, id);
        for (clip_id, start_us, duration_us) in clips {
            track
                .clips
                .push(text_clip(clip_id, *start_us, *duration_us));
        }
        track
    }

    fn hit_project(fps: Rational) -> Project {
        let mut project = Project::new(CanvasSettings {
            fps,
            ..CanvasSettings::default()
        });
        project.push_track(text_track(
            "t1",
            &[
                ("a", 0, 1_000_000),
                ("b", 1_000_000, 2_000_000),
                ("d", 4_000_000, 1_000_000),
            ],
        ));
        project.push_track(text_track("t2", &[("second", 0, 2_000_000)]));
        project
    }

    #[test]
    fn timeline_view_normalizes_bounds_and_zooms_around_cursor()
    -> Result<(), Box<dyn std::error::Error>> {
        let bound = 10_000_000;
        let fitted = TimelineView::fit(bound);
        assert_eq!(
            fitted,
            TimelineView {
                start_us: 0,
                span_us: bound
            }
        );
        assert_eq!(
            TimelineView {
                start_us: -500_000,
                span_us: 1_000_000
            }
            .normalize(bound),
            TimelineView {
                start_us: 0,
                span_us: 1_000_000
            }
        );
        assert_eq!(
            TimelineView {
                start_us: 9_750_000,
                span_us: 1_000_000
            }
            .normalize(bound),
            TimelineView {
                start_us: 9_000_000,
                span_us: 1_000_000
            }
        );
        assert_eq!(
            TimelineView {
                start_us: 0,
                span_us: 1
            }
            .normalize(bound)
            .span_us,
            MIN_VIEW_SPAN_US
        );
        assert_eq!(
            TimelineView {
                start_us: 0,
                span_us: bound * 2
            }
            .normalize(bound),
            fitted
        );

        let zoomed = fitted.zoom_at_ratio(0.25, 2.0, bound);
        assert_eq!(
            zoomed,
            TimelineView {
                start_us: 1_250_000,
                span_us: 5_000_000
            }
        );
        let anchor_before = fitted.viewport(1_000.0).x_to_time(250.0);
        let anchor_after = zoomed.viewport(1_000.0).x_to_time(250.0);
        assert!((anchor_before - anchor_after).abs() <= 1);

        let center = fitted.zoom_center(2.0, bound);
        assert_eq!(
            center,
            TimelineView {
                start_us: 2_500_000,
                span_us: 5_000_000
            }
        );
        let minimum = fitted.zoom_center(1_000.0, bound);
        assert_eq!(minimum.span_us, MIN_VIEW_SPAN_US);
        assert!(minimum.start_us >= 0 && minimum.end_us() <= bound);
        assert_eq!(zoomed.zoom_center(0.5, bound), fitted);
        assert_eq!(fitted.zoom_center(0.5, bound), fitted);

        let mid = TimelineView {
            start_us: 2_000_000,
            span_us: 5_000_000,
        };
        assert_eq!(fitted.scroll_pixels(100.0, 1_000.0, bound), fitted);
        assert_eq!(mid.scroll_pixels(100.0, 1_000.0, bound).start_us, 1_500_000);
        assert_eq!(
            mid.scroll_pixels(-100.0, 1_000.0, bound).start_us,
            2_500_000
        );
        assert_eq!(mid.scroll_pixels(1_000_000.0, 1_000.0, bound).start_us, 0);
        assert_eq!(
            mid.scroll_pixels(-1_000_000.0, 1_000.0, bound).start_us,
            5_000_000
        );

        let wheel_anchor = mid.viewport(1_000.0).x_to_time(250.0);
        let wheeled = mid.wheel(0.0, 2.0, 250.0, 1_000.0, bound);
        assert_eq!(wheeled.span_us, 2_500_000);
        assert!((wheeled.viewport(1_000.0).x_to_time(250.0) - wheel_anchor).abs() <= 1);
        let combined = mid.wheel(-100.0, 2.0, 250.0, 1_000.0, bound);
        assert_eq!(combined.start_us, wheeled.start_us + 250_000);
        assert!(combined.end_us() <= bound);

        let viewport = TimelineViewport::new(9_000_000, 11_000_000, 1_000.0)?.normalized(bound);
        assert_eq!(
            (viewport.start_us, viewport.end_us),
            (8_000_000, 10_000_000)
        );
        assert_eq!(viewport.track_height, DEFAULT_TRACK_HEIGHT);
        let bounded_zoom = mid.viewport(1_000.0).zoom_at_bounded(250.0, 2.0, bound);
        assert!((bounded_zoom.x_to_time(250.0) - wheel_anchor).abs() <= 1);
        let bounded_pan = mid.viewport(1_000.0).pan_bounded(1_000_000, bound);
        assert_eq!(bounded_pan.start_us, 3_000_000);
        assert_eq!(
            viewport.track_height,
            TimelineGeometry::new(viewport, 1.0).track_height
        );

        assert_eq!(fitted.zoom_at_ratio(0.5, f64::NAN, bound), fitted);
        assert_eq!(fitted.zoom_at_ratio(0.5, 0.0, bound), fitted);
        assert_eq!(fitted.scroll_pixels(f32::NAN, 1_000.0, bound), fitted);
        assert_eq!(fitted.scroll_pixels(10.0, 0.0, bound), fitted);
        assert_eq!(
            TimelineView {
                start_us: i64::MAX,
                span_us: i64::MAX
            }
            .normalize(bound),
            fitted
        );
        Ok(())
    }

    #[test]
    fn nearest_frame_boundary_uses_ntsc_grid_and_absolute_time() {
        let ntsc = Rational::new(30_000, 1_001);
        assert_eq!(ntsc.frame_to_us_round(30), 1_001_000);
        assert_eq!(ntsc.frame_to_us_round(31), 1_034_367);
        assert_eq!(nearest_frame_boundary_us(ntsc, 1_001_000), 1_001_000);
        assert_eq!(nearest_frame_boundary_us(ntsc, 1_020_000), 1_034_367);
        assert_eq!(nearest_frame_boundary_us(ntsc, 1_017_000), 1_001_000);
        assert_eq!(nearest_frame_boundary_us(Rational::new(30, 1), 16_666), 0);
        assert_eq!(
            nearest_frame_boundary_us(Rational::new(30, 1), 16_667),
            33_333
        );
        assert_eq!(
            nearest_frame_boundary_us(Rational::new(30, 1), 100_001),
            100_000
        );
        assert_eq!(nearest_frame_boundary_us(ntsc, -100), 0);
    }

    #[test]
    fn hit_testing_handles_origin_scale_ruler_gaps_clips_and_locks()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = hit_project(Rational::new(30_000, 1_001));
        let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
        let locked = BTreeSet::new();
        let hit = |x: f32, y: f32, scale: f32| {
            hit_test_timeline(&project, viewport, scale, x, y, 300.0, &locked)
        };
        assert_eq!(
            hit(50.0, 50.0, 1.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("a"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 500_000,
            }
        );
        assert_eq!(
            hit(200.0, 50.0, 1.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("b"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 2_000_000,
            }
        );
        assert_eq!(
            hit(450.0, 50.0, 1.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("d"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 4_500_000,
            }
        );
        assert_eq!(hit(100.0, 50.0, 1.0), TimelineHit::Empty, "seam");
        assert_eq!(hit(350.0, 50.0, 1.0), TimelineHit::Empty, "gap");
        assert_eq!(hit(50.0, 10.0, 1.0), TimelineHit::Ruler);
        assert_eq!(hit(50.0, 22.0, 1.0), TimelineHit::Empty, "track top");
        assert_eq!(hit(50.0, 26.0, 1.0), TimelineHit::Empty, "clip top edge");
        assert_eq!(hit(50.0, 74.0, 1.0), TimelineHit::Empty, "clip bottom edge");
        assert_eq!(hit(50.0, 75.0, 1.0), TimelineHit::Empty, "clip gap");
        assert_eq!(
            hit(50.0, 128.0, 1.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("second"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 500_000,
            }
        );
        assert_eq!(hit(-1.0, 50.0, 1.0), TimelineHit::Outside);
        assert_eq!(hit(1_000.0, 50.0, 1.0), TimelineHit::Outside);
        assert_eq!(hit(50.0, 300.0, 1.0), TimelineHit::Outside);
        assert_eq!(hit(50.0, 150.0, 1.0), TimelineHit::Empty, "no third track");

        let scaled = TimelineGeometry::new(viewport, 2.0);
        assert_eq!(scaled.ruler_height, 44.0);
        assert_eq!(scaled.track_height, 112.0);
        assert_eq!(scaled.clip_vertical_range(0), (52.0, 148.0));
        assert_eq!(hit(50.0, 43.0, 2.0), TimelineHit::Ruler);
        assert_eq!(hit(50.0, 44.0, 2.0), TimelineHit::Empty);
        assert_eq!(hit(50.0, 45.0, 2.0), TimelineHit::Empty);
        assert_eq!(hit(50.0, 51.0, 2.0), TimelineHit::Empty);
        assert_eq!(
            hit(50.0, 60.0, 2.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("a"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 500_000,
            }
        );
        assert_eq!(hit(50.0, 148.0, 2.0), TimelineHit::Empty);
        assert_eq!(
            hit(50.0, 200.0, 2.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("second"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 500_000,
            }
        );

        let panned = TimelineViewport::new(2_000_000, 6_000_000, 400.0)?;
        let panned_hit = |x: f32| hit_test_timeline(&project, panned, 1.0, x, 50.0, 300.0, &locked);
        assert_eq!(
            panned_hit(0.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("b"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 2_000_000,
            }
        );
        assert_eq!(
            panned_hit(50.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("b"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 2_500_000,
            }
        );
        assert_eq!(panned_hit(200.0), TimelineHit::Empty, "visible clip edge");
        assert_eq!(
            panned_hit(250.0),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("d"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 4_500_000,
            }
        );

        let mut locked_tracks = BTreeSet::new();
        locked_tracks.insert(TrackId::from("t1"));
        assert_eq!(
            hit_test_timeline(&project, viewport, 1.0, 50.0, 50.0, 300.0, &locked_tracks),
            TimelineHit::LockedTrack {
                track_id: &TrackId::from("t1")
            }
        );
        assert_eq!(
            hit_test_timeline(&project, viewport, 1.0, 50.0, 10.0, 300.0, &locked_tracks),
            TimelineHit::Ruler
        );
        assert_eq!(
            hit_test_timeline(&project, viewport, 1.0, 50.0, 128.0, 300.0, &locked_tracks),
            TimelineHit::Clip {
                clip: project
                    .find_clip(&ClipId::from("second"))
                    .ok_or("missing test clip")?
                    .2,
                time_us: 500_000,
            }
        );
        assert_eq!(timeline_bound_us(&project), DEFAULT_TIMELINE_SPAN_US);
        Ok(())
    }

    fn razor_split_target(
        project: &Project,
        viewport: TimelineViewport,
        scale: f32,
        x: f32,
        y: f32,
        height: f32,
        locked: &BTreeSet<TrackId>,
    ) -> Option<(ClipId, TimeUs)> {
        hit_test_timeline(project, viewport, scale, x, y, height, locked)
            .split_target(project.canvas.fps)
            .map(|(id, at)| (id.clone(), at))
    }

    #[test]
    fn razor_split_target_rounds_absolutely_and_rejects_edges()
    -> Result<(), Box<dyn std::error::Error>> {
        let ntsc = Rational::new(30_000, 1_001);
        let mut project = Project::new(CanvasSettings {
            fps: ntsc,
            ..CanvasSettings::default()
        });
        project.push_track(text_track("t1", &[("a", 0, 1_001_000)]));
        project.push_track(text_track("t2", &[("offset", 500_000, 2_000_000)]));
        let viewport = TimelineViewport::new(0, 10_000_000, 10_000.0)?;
        let locked = BTreeSet::new();
        let target = |project: &Project, time_us: TimeUs, y: f32| {
            let x = viewport.time_to_x(time_us);
            razor_split_target(project, viewport, 1.0, x, y, 300.0, &locked)
        };
        assert_eq!(
            target(&project, 500_000, 50.0),
            Some((ClipId::from("a"), 500_500))
        );
        assert_eq!(
            target(&project, 520_000, 106.0),
            Some((ClipId::from("offset"), 533_867))
        );
        assert_eq!(target(&project, 1_001_000, 50.0), None, "clip end edge");
        assert_eq!(target(&project, 10_000, 10.0), None, "ruler");
        assert_eq!(target(&project, 3_000_000, 50.0), None, "empty space");

        let mut edge_project = Project::new(CanvasSettings {
            fps: ntsc,
            ..CanvasSettings::default()
        });
        edge_project.push_track(text_track("t1", &[("left", 1_001_000, 1_001_000)]));
        assert_eq!(target(&edge_project, 1_010_000, 50.0), None);
        assert_eq!(
            target(&edge_project, 1_020_000, 50.0),
            Some((ClipId::from("left"), 1_034_367))
        );
        assert_eq!(target(&edge_project, 1_995_000, 50.0), None);

        let mut seam_project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        seam_project.push_track(text_track(
            "t1",
            &[("left", 0, 1_000_000), ("right", 1_000_000, 1_000_000)],
        ));
        let exact_seam = viewport.time_to_x(1_000_000);
        assert_eq!(
            razor_split_target(
                &seam_project,
                viewport,
                1.0,
                exact_seam,
                50.0,
                300.0,
                &locked
            ),
            None
        );
        assert_eq!(target(&seam_project, 990_000, 50.0), None);
        assert_eq!(
            target(&seam_project, 980_000, 50.0),
            Some((ClipId::from("left"), 966_667))
        );

        let mut locked_tracks = BTreeSet::new();
        locked_tracks.insert(TrackId::from("t1"));
        assert_eq!(
            razor_split_target(
                &seam_project,
                viewport,
                1.0,
                viewport.time_to_x(500_000),
                50.0,
                300.0,
                &locked_tracks
            ),
            None
        );
        Ok(())
    }

    #[derive(Clone, Debug, PartialEq)]
    enum TestAction {
        Seek(TimeUs),
        Wheel {
            delta: iced::mouse::ScrollDelta,
            x: f32,
            width: f32,
        },
        Split {
            clip_id: ClipId,
            at_us: TimeUs,
        },
    }

    impl TimelineSeekMessage for TestAction {
        fn seek(time_us: TimeUs) -> Self {
            Self::Seek(time_us)
        }

        fn timeline_wheel(delta: iced::mouse::ScrollDelta, x: f32, width: f32) -> Option<Self> {
            Some(Self::Wheel { delta, x, width })
        }

        fn split_clip(clip_id: ClipId, at_us: TimeUs) -> Option<Self> {
            Some(Self::Split { clip_id, at_us })
        }
    }

    fn tokens_for_timeline() -> Result<crate::theme::ThemeTokens, Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        Ok(registry.resolve("shadcn-zinc", &ThemeOverrides::default())?)
    }

    #[test]
    fn timeline_program_razor_ruler_cursor_and_wheel_use_actual_bounds()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.push_track(text_track(
            "t1",
            &[("a", 0, 2_000_000), ("b", 2_000_000, 2_000_000)],
        ));
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, project));
        let tokens = tokens_for_timeline()?;
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let cache = canvas::Cache::new();
        let bounds = Rectangle {
            x: 40.0,
            y: 30.0,
            width: 800.0,
            height: 200.0,
        };
        let cursor = |x: f32, y: f32| iced::mouse::Cursor::Available(Point::new(x, y));
        let press =
            canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
        let release = canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left,
        ));

        assert_eq!(timeline_end_us(snapshot.project()), 4_000_000);
        let razor = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        )
        .with_tool(TimelineTool::Razor);
        let mut state = super::TimelineState::default();
        let inside_x = bounds.x + viewport.time_to_x(1_000_000);
        let inside_y = bounds.y + 50.0;
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &razor,
            &mut state,
            &press,
            bounds,
            cursor(inside_x, inside_y),
        )
        .ok_or("razor press action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(
            message,
            Some(TestAction::Split {
                clip_id: ClipId::from("a"),
                at_us: 1_000_000
            })
        );
        assert_eq!(status, iced::event::Status::Captured);
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
                &razor,
                &mut state,
                &release,
                bounds,
                cursor(inside_x, inside_y),
            )
            .is_none(),
            "release after razor split must not emit a second cut"
        );

        let ruler_y = bounds.y + 10.0;
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &razor,
            &mut state,
            &press,
            bounds,
            cursor(inside_x, ruler_y),
        )
        .ok_or("ruler press action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, Some(TestAction::Seek(1_000_000)));
        assert_eq!(status, iced::event::Status::Captured);
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &razor,
            &mut state,
            &release,
            bounds,
            cursor(bounds.x + 160.0, ruler_y),
        )
        .ok_or("ruler release action")?;
        assert_eq!(action.into_inner().0, Some(TestAction::Seek(2_000_000)));

        let seam_x = bounds.x + viewport.time_to_x(2_000_000);
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &razor,
            &mut state,
            &press,
            bounds,
            cursor(seam_x, inside_y),
        )
        .ok_or("seam press action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &razor,
            &mut state,
            &press,
            bounds,
            cursor(bounds.x + 480.0, inside_y),
        )
        .ok_or("empty press action")?;
        assert_eq!(action.into_inner().0, None);
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
                &razor,
                &mut state,
                &press,
                bounds,
                cursor(10.0, inside_y),
            )
            .is_none()
        );

        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &razor,
                &state,
                bounds,
                cursor(inside_x, inside_y),
            ),
            iced::mouse::Interaction::Crosshair
        );
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &razor,
                &state,
                bounds,
                cursor(seam_x, inside_y),
            ),
            iced::mouse::Interaction::NotAllowed
        );
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &razor,
                &state,
                bounds,
                cursor(inside_x, ruler_y),
            ),
            iced::mouse::Interaction::Grab
        );
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &razor,
                &state,
                bounds,
                cursor(10.0, inside_y),
            ),
            iced::mouse::Interaction::None
        );

        let scrub = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        let overlay = iced::mouse::Cursor::Levitating(Point::new(inside_x, inside_y));
        for program in [&scrub, &razor] {
            assert_eq!(
                <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                    program, &state, bounds, overlay,
                ),
                iced::mouse::Interaction::None
            );
        }
        let mut scrub_state = super::TimelineState::default();
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &scrub,
                &scrub_state,
                bounds,
                cursor(inside_x, inside_y),
            ),
            iced::mouse::Interaction::Grab
        );
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &scrub,
            &mut scrub_state,
            &press,
            bounds,
            cursor(inside_x, inside_y),
        )
        .ok_or("scrub press action")?;
        assert_eq!(action.into_inner().0, Some(TestAction::Seek(1_000_000)));
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &scrub,
                &scrub_state,
                bounds,
                cursor(inside_x, inside_y),
            ),
            iced::mouse::Interaction::Grabbing
        );

        let release_action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &scrub,
            &mut scrub_state,
            &release,
            bounds,
            overlay,
        )
        .ok_or("release over overlay")?;
        assert_eq!(
            release_action.into_inner().0,
            Some(TestAction::Seek(1_000_000))
        );
        assert!(!scrub_state.scrubbing);

        let wheel = canvas::Event::Mouse(iced::mouse::Event::WheelScrolled {
            delta: iced::mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
        });
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &scrub,
            &mut scrub_state,
            &wheel,
            bounds,
            cursor(bounds.x + 200.0, inside_y),
        )
        .ok_or("wheel zoom action")?;
        assert_eq!(
            action.into_inner().0,
            Some(TestAction::Wheel {
                delta: iced::mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
                x: 200.0,
                width: 800.0
            })
        );

        let panned_viewport = TimelineViewport::new(1_000_000, 5_000_000, 800.0)?;
        let panned = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens,
            panned_viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        let horizontal = canvas::Event::Mouse(iced::mouse::Event::WheelScrolled {
            delta: iced::mouse::ScrollDelta::Pixels { x: -80.0, y: 0.0 },
        });
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &panned,
            &mut scrub_state,
            &horizontal,
            bounds,
            cursor(bounds.x + 400.0, inside_y),
        )
        .ok_or("horizontal wheel action")?;
        assert_eq!(
            action.into_inner().0,
            Some(TestAction::Wheel {
                delta: iced::mouse::ScrollDelta::Pixels { x: -80.0, y: 0.0 },
                x: 400.0,
                width: 800.0
            })
        );
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
                &panned,
                &mut scrub_state,
                &horizontal,
                bounds,
                cursor(10.0, inside_y),
            )
            .is_none(),
            "wheel outside bounds must be ignored"
        );

        let locked_viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let mut locked_tracks = BTreeSet::new();
        locked_tracks.insert(TrackId::from("t1"));
        let locked_program = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens_for_timeline()?,
            locked_viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        )
        .with_tool(TimelineTool::Razor)
        .with_locked_tracks(&locked_tracks);
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &locked_program,
            &mut state,
            &press,
            bounds,
            cursor(inside_x, inside_y),
        )
        .ok_or("locked press action")?;
        assert_eq!(action.into_inner().0, None);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &locked_program,
                &state,
                bounds,
                cursor(inside_x, inside_y),
            ),
            iced::mouse::Interaction::NotAllowed
        );
        Ok(())
    }
}
