//! Two-layer timeline `Canvas`: cached static geometry and lightweight playhead overlay.

mod handles;
mod marquee;
mod move_drag;

use std::collections::BTreeSet;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use iced::advanced::graphics::geometry::Renderer as GeometryRenderer;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Renderer as _, Shell, renderer};
use iced::mouse::ScrollDelta;
use iced::widget::canvas;
use iced::{Element, Length, Point, Rectangle, Size, Theme, Vector};
use iced_wgpu::primitive::Renderer as PrimitiveRenderer;
use kerframe_core::{
    AssetId, Clip, ClipId, Project, ProjectSnapshot, Rational, TimeRemap, TimeUs, Track, TrackId,
    TrackKind, round_i128,
};
use thiserror::Error;

use crate::fonts;
use crate::preview_control::{ActiveInteractiveEdit, InteractiveEditKind, PreviewController};
use crate::theme::ThemeTokens;
use crate::timeline_media::{TimelineGpuFrame, TimelineMediaService};
use move_drag::{ClipDrag, ClipMoveCandidate};

pub const RULER_HEIGHT: f32 = 22.0;
pub const DEFAULT_TRACK_HEIGHT: f32 = 56.0;
pub const MIN_VIEW_SPAN_US: TimeUs = 100_000;
pub const DEFAULT_TIMELINE_SPAN_US: TimeUs = 10_000_000;
pub const ZOOM_BUTTON_FACTOR: f64 = 1.5;
const CLIP_VERTICAL_INSET: f32 = 4.0;
const CLIP_HEADER_HEIGHT: f32 = 14.0;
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

/// Timeline edits and viewport changes dispatched to the application.
pub trait TimelineMessage: Sized {
    fn menu(_p: Point, _clip: Option<ClipId>, _time: TimeUs) -> Option<Self> {
        None
    }
    fn edit(_identity: u64, _revision: u64, _command: kerframe_core::EditCommand) -> Option<Self> {
        None
    }
    fn select(_clip: Option<ClipId>) -> Option<Self> {
        None
    }

    fn select_toggle(_clip: ClipId) -> Option<Self> {
        None
    }

    fn select_range(_clip: ClipId) -> Option<Self> {
        None
    }

    fn box_select(_clips: Vec<ClipId>, _additive: bool) -> Option<Self> {
        None
    }

    fn empty_menu(_p: Point, _track: Option<TrackId>, _time: TimeUs) -> Option<Self> {
        None
    }

    fn move_clips(
        _snapshot_id: u64,
        _revision: u64,
        _commands: Vec<kerframe_core::EditCommand>,
    ) -> Option<Self> {
        None
    }

    fn timeline_wheel(_delta: ScrollDelta, _x: f32, _width: f32) -> Option<Self> {
        None
    }

    fn split_clip(_clip_id: ClipId, _at_us: TimeUs) -> Option<Self> {
        None
    }

    fn move_clip(
        _snapshot_id: u64,
        _clip_id: ClipId,
        _target_track_id: TrackId,
        _timeline_start: TimeUs,
    ) -> Option<Self> {
        None
    }

    fn move_clip_to_new_track(
        _snapshot_id: u64,
        _revision: u64,
        _clip_id: ClipId,
        _kind: TrackKind,
        _timeline_start: TimeUs,
    ) -> Option<Self> {
        None
    }

    fn timeline_bounds_changed(_width: f32, _height: f32) -> Option<Self> {
        None
    }
}

impl TimelineMessage for () {}

pub trait ViewportArg {
    fn viewport(&self) -> &TimelineViewport;
}

impl ViewportArg for TimelineViewport {
    fn viewport(&self) -> &TimelineViewport {
        self
    }
}

impl ViewportArg for &TimelineViewport {
    fn viewport(&self) -> &TimelineViewport {
        self
    }
}

impl ViewportArg for &&TimelineViewport {
    fn viewport(&self) -> &TimelineViewport {
        self
    }
}

/// Maps a pointer x-coordinate inside `bounds_width` to a clamped timeline timestamp.
#[must_use]
pub fn scrub_time_us(viewport: impl ViewportArg, bounds_width: f32, x: f32) -> TimeUs {
    let viewport = viewport.viewport();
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
            track_heights: SessionTrackHeights::default(),
            ruler_height: RULER_HEIGHT,
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum TimelineError {
    #[error("timeline viewport requires 0 <= start < end and width > 0")]
    InvalidViewport,
}

/// Session-only per-track base heights (logical pixels) shared behind an `Arc` so arbitrary
/// track counts are supported without a fixed inline ceiling.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionTrackHeights {
    heights: Arc<[f32]>,
    order: Arc<[usize]>,
    tops: Arc<[f32]>,
    audio_start: Option<usize>,
    snap_enabled: bool,
}

pub(crate) fn display_order(project: &Project) -> Vec<usize> {
    let tracks = &project.timeline.tracks;
    (0..tracks.len())
        .rev()
        .filter(|&i| tracks[i].kind != TrackKind::Audio)
        .chain((0..tracks.len()).filter(|&i| tracks[i].kind == TrackKind::Audio))
        .collect()
}

impl Default for SessionTrackHeights {
    fn default() -> Self {
        Self {
            heights: Arc::from([]),
            order: Arc::from([]),
            tops: Arc::from([]),
            audio_start: None,
            snap_enabled: true,
        }
    }
}

impl SessionTrackHeights {
    #[must_use]
    pub fn from_vec(heights: Vec<f32>, fallback: f32) -> Self {
        let values: Vec<f32> = heights
            .into_iter()
            .map(|height| {
                if height.is_finite() && height > 0.0 {
                    height
                } else {
                    fallback
                }
            })
            .collect();
        Self {
            heights: values.into(),
            ..Self::default()
        }
    }
    pub(crate) fn arrange(&mut self, project: &Project, snap: bool) {
        let order = display_order(project);
        self.audio_start = order
            .iter()
            .copied()
            .find(|&i| project.timeline.tracks[i].kind == TrackKind::Audio)
            .filter(|i| Some(i) != order.first());
        let mut tops = vec![0.; order.len()];
        let mut y = 0.;
        for &i in &order {
            tops[i] = y;
            y += self.heights[i];
        }
        self.tops = tops.into();
        self.order = order.into();
        self.snap_enabled = snap;
    }
    fn index(&self, row: usize) -> usize {
        self.order.get(row).copied().unwrap_or(row)
    }
    pub(crate) fn divider(&self, index: usize) -> bool {
        self.audio_start == Some(index)
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<f32> {
        self.heights.get(index).copied()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.heights.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.heights.is_empty()
    }
}

/// Horizontal time viewport in microseconds plus pixel geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineViewport {
    pub start_us: TimeUs,
    pub end_us: TimeUs,
    pub width: f32,
    pub track_height: f32,
    /// Optional per-track base heights in logical pixels; missing entries use `track_height`.
    pub track_heights: SessionTrackHeights,
    pub ruler_height: f32,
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
            track_heights: SessionTrackHeights::default(),
            ruler_height: RULER_HEIGHT,
        })
    }

    /// Installs session-only per-track base heights (logical pixels). Non-finite/non-positive
    /// entries fall back to the default track height.
    #[must_use]
    pub fn with_track_heights(&self, heights: Vec<f32>) -> Self {
        Self {
            track_heights: SessionTrackHeights::from_vec(heights, self.track_height),
            ..self.clone()
        }
    }

    /// Removes the ruler inset for a scrollable tracks-only surface.
    #[must_use]
    pub fn without_ruler(&self) -> Self {
        Self {
            ruler_height: 0.0,
            ..self.clone()
        }
    }

    #[must_use]
    pub fn span_us(&self) -> TimeUs {
        self.end_us - self.start_us
    }

    #[must_use]
    pub fn time_to_x(&self, time_us: TimeUs) -> f32 {
        let fraction = time_us.saturating_sub(self.start_us) as f64 / self.span_us() as f64;
        (fraction * f64::from(self.width)) as f32
    }

    #[must_use]
    pub fn x_to_time(&self, x: f32) -> TimeUs {
        let fraction = f64::from(x) / f64::from(self.width);
        self.start_us
            .saturating_add(round_time_f64(fraction * self.span_us() as f64))
    }

    #[must_use]
    pub fn with_width(&self, width: f32) -> Self {
        Self {
            width: if width.is_finite() && width > 0.0 {
                width
            } else {
                self.width
            },
            ..self.clone()
        }
    }

    fn view(&self) -> TimelineView {
        TimelineView {
            start_us: self.start_us,
            span_us: self.span_us(),
        }
    }

    fn with_view(&self, view: TimelineView) -> Self {
        Self {
            start_us: view.start_us,
            end_us: view.end_us(),
            ..self.clone()
        }
    }

    #[must_use]
    pub fn normalized(&self, bound_end_us: TimeUs) -> Self {
        self.with_view(self.view().normalize(bound_end_us))
    }

    #[must_use]
    pub fn zoom_at_bounded(&self, anchor_x: f32, factor: f64, bound_end_us: TimeUs) -> Self {
        self.with_view(
            self.view()
                .zoom_at_x(anchor_x, self.width, factor, bound_end_us),
        )
    }

    #[must_use]
    pub fn pan_bounded(&self, delta_us: TimeUs, bound_end_us: TimeUs) -> Self {
        self.with_view(self.view().pan_time(delta_us, bound_end_us))
    }

    #[must_use]
    pub fn zoom_at(&self, anchor_x: f32, factor: f64) -> Self {
        self.zoom_at_bounded(anchor_x, factor, TimeUs::MAX)
    }

    #[must_use]
    pub fn pan(&self, delta_us: TimeUs) -> Self {
        let span_us = self.span_us();
        let start_us = self
            .start_us
            .saturating_add(delta_us)
            .clamp(0, TimeUs::MAX - span_us);
        self.with_view(TimelineView { start_us, span_us })
    }
}

/// UI scale-aware timeline geometry shared by drawing and hit testing.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackLayout {
    pub scale: f32,
    pub ruler_height: f32,
    pub track_height: f32,
    pub track_heights: SessionTrackHeights,
    pub clip_inset: f32,
}

pub type TimelineGeometry = TrackLayout;
impl TrackLayout {
    #[must_use]
    pub fn new(viewport: impl ViewportArg, ui_scale: f32) -> Self {
        let viewport = viewport.viewport();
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
        let ruler_height = if viewport.ruler_height.is_finite() && viewport.ruler_height >= 0.0 {
            viewport.ruler_height
        } else {
            RULER_HEIGHT
        };
        Self {
            scale,
            ruler_height: ruler_height * scale,
            track_height: base_track_height * scale,
            track_heights: viewport.track_heights.clone(),
            clip_inset: CLIP_VERTICAL_INSET * scale,
        }
    }

    #[must_use]
    pub fn track_height_at(&self, track_index: usize) -> f32 {
        self.track_heights
            .get(track_index)
            .map(|height| height * self.scale)
            .unwrap_or(self.track_height)
    }

    #[must_use]
    pub fn track_top(&self, track_index: usize) -> f32 {
        if let Some(top) = self.track_heights.tops.get(track_index) {
            return self.ruler_height + top * self.scale;
        }
        let mut top = self.ruler_height;
        for row in 0..self.track_heights.len() {
            let index = self.track_heights.index(row);
            if index == track_index {
                return top;
            }
            top += self.track_height_at(index);
        }
        top += track_index.saturating_sub(self.track_heights.len()) as f32 * self.track_height;
        top
    }

    #[must_use]
    pub fn clip_vertical_range(&self, track_index: usize) -> (f32, f32) {
        let top = self.track_top(track_index);
        let height = self.track_height_at(track_index);
        (top + self.clip_inset, top + height - self.clip_inset)
    }

    #[must_use]
    pub fn track_index_at_y(&self, y: f32) -> usize {
        if !y.is_finite()
            || y < self.ruler_height
            || !self.track_height.is_finite()
            || self.track_height <= 0.0
        {
            return 0;
        }
        let mut top = self.ruler_height;
        let count = self.track_heights.len();
        for row in 0..count {
            let index = self.track_heights.index(row);
            let height = self.track_height_at(index);
            if !height.is_finite() || height <= 0.0 {
                continue;
            }
            if y < top + height {
                return index;
            }
            top += height;
        }
        let rest = y - top;
        if rest <= 0.0 {
            return count;
        }
        let height = self.track_height_at(count);
        if !height.is_finite() || height <= 0.0 {
            return count;
        }
        count + (rest / height).floor().max(0.0) as usize
    }

    #[must_use]
    pub fn clip_header_height(&self) -> f32 {
        CLIP_HEADER_HEIGHT * self.scale
    }

    /// Vertical range available to waveform/filmstrip/volume line below the clip title plate.
    #[must_use]
    pub fn clip_content_range(&self, track_index: usize) -> (f32, f32) {
        let (top, bottom) = self.clip_vertical_range(track_index);
        (top + self.clip_header_height(), bottom)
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
    viewport: impl ViewportArg,
    ui_scale: f32,
    x: f32,
    y: f32,
    bounds_height: f32,
    locked_tracks: &BTreeSet<TrackId>,
) -> TimelineHit<'a> {
    let viewport = viewport.viewport();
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
    if !geometry.track_height.is_finite() || geometry.track_height <= 0.0 {
        return TimelineHit::Empty;
    }
    let track_index = geometry.track_index_at_y(y);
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
    Razor,
    #[default]
    Move,
}

/// Rendering/interaction slice of a timeline surface.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TimelineMode {
    /// Ruler and tracks in one canvas (tests and standalone usage).
    #[default]
    Full,
    /// Fixed ruler strip: ruler, work area and the playhead only.
    RulerOnly,
    /// Vertically scrollable tracks: no ruler and no top ruler inset.
    TracksOnly,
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
    snap_time_us_with_context(project, markers, None, None, candidate_us, threshold_us)
}

/// Snapping variant for timeline gestures: includes the playhead and frame grid, and can
/// exclude the clip being trimmed so it never snaps to its own stale boundaries.
#[must_use]
pub fn snap_time_us_with_context(
    project: &Project,
    markers: &[TimelineMarker],
    playhead_us: Option<TimeUs>,
    exclude_clip: Option<&ClipId>,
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
    let frame = fps.us_to_rounded_frame_floor(candidate_us.max(0));
    consider(fps.frame_to_us_round(frame));
    if frame < i64::MAX {
        consider(fps.frame_to_us_round(frame.saturating_add(1)));
    }
    if let Some(playhead) = playhead_us {
        consider(playhead);
    }
    for marker in markers {
        consider(marker.time_us);
    }
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            if exclude_clip == Some(&clip.id) {
                continue;
            }
            consider(clip.timeline_start);
            consider(clip.timeline_end());
        }
    }
    best
}

fn clamp_point_to_bounds(position: Point, bounds: Rectangle) -> Point {
    Point::new(
        position.x.clamp(bounds.x, bounds.x + bounds.width.max(0.0)),
        position
            .y
            .clamp(bounds.y, bounds.y + bounds.height.max(0.0)),
    )
}

/// Clip-move drags keep an unclamped vertical coordinate so the pointer can leave the track
/// rows above the top visual track or below the bottom audio track to create a new track.
fn clip_drag_pointer(position: Point, bounds: Rectangle) -> Point {
    let x = position.x.clamp(bounds.x, bounds.x + bounds.width.max(0.0));
    let y = if position.y.is_finite() {
        position.y.clamp(
            bounds.y - 100_000.0,
            bounds.y + bounds.height.max(0.0) + 100_000.0,
        )
    } else {
        bounds.y
    };
    Point::new(x, y)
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

fn ruler_step_us(viewport: impl ViewportArg, scale: f32) -> TimeUs {
    let viewport = viewport.viewport();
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

fn clip_badge_text(project: &Project, clip: &Clip, proxy_assets: &BTreeSet<AssetId>) -> String {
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

fn badge_background_width(label: &str, rect_width: f32, scale: f32) -> f32 {
    (label.chars().count() as f32 * 6.2 * scale + 4.0 * scale)
        .min((rect_width - 4.0 * scale).max(0.0))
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
    selected: BTreeSet<ClipId>,
    markers: Vec<TimelineMarker>,
    tool: TimelineTool,
    locked_tracks: BTreeSet<TrackId>,
    proxy_assets: BTreeSet<AssetId>,
    emit_bounds: bool,
    mode: TimelineMode,
    playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
    is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
    needs_redraw: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    cache: &'a canvas::Cache,
    label_cache: Option<&'a canvas::Cache>,
    media: Option<Arc<TimelineMediaService>>,
    preview_controller: Option<Arc<PreviewController>>,
    show_clip_badges: bool,
}

impl<'a> TimelineProgram<'a> {
    #[must_use]
    pub fn new(
        snapshot: Arc<ProjectSnapshot>,
        tokens: ThemeTokens,
        viewport: impl ViewportArg,
        playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
        is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
        cache: &'a canvas::Cache,
    ) -> Self {
        let viewport = viewport.viewport().clone();
        Self {
            locked_tracks: snapshot
                .project()
                .timeline
                .tracks
                .iter()
                .filter(|t| t.locked)
                .map(|t| t.id.clone())
                .collect(),
            snapshot,
            tokens,
            viewport,
            selected: BTreeSet::new(),
            markers: Vec::new(),
            tool: TimelineTool::Move,
            proxy_assets: BTreeSet::new(),
            emit_bounds: true,
            mode: TimelineMode::Full,
            playhead,
            is_playing,
            needs_redraw: None,
            cache,
            label_cache: None,
            media: None,
            preview_controller: None,
            show_clip_badges: true,
        }
    }

    #[must_use]
    pub fn with_clip_badges(mut self, show: bool) -> Self {
        self.show_clip_badges = show;
        self
    }

    #[cfg(test)]
    pub(crate) fn shows_clip_badges(&self) -> bool {
        self.show_clip_badges
    }

    fn allows_clip_drag(&self, _drag: &ClipDrag) -> bool {
        self.tool == TimelineTool::Move
    }

    #[must_use]
    pub fn with_preview_controller(mut self, controller: Arc<PreviewController>) -> Self {
        self.preview_controller = Some(controller);
        self
    }

    #[must_use]
    pub fn with_redraw_needed(mut self, needs_redraw: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.needs_redraw = Some(needs_redraw);
        self
    }

    #[must_use]
    pub fn with_label_cache(mut self, cache: &'a canvas::Cache) -> Self {
        self.label_cache = Some(cache);
        self
    }

    #[must_use]
    pub fn with_media(mut self, media: Arc<TimelineMediaService>) -> Self {
        self.media = Some(media);
        self
    }

    #[must_use]
    pub fn with_tool(mut self, tool: TimelineTool) -> Self {
        self.tool = tool;
        self
    }

    #[must_use]
    pub fn with_selection(mut self, selection: &BTreeSet<ClipId>) -> Self {
        self.selected.clone_from(selection);
        self
    }
    #[must_use]
    pub fn with_proxy_assets(mut self, proxy_assets: &BTreeSet<AssetId>) -> Self {
        self.proxy_assets.clone_from(proxy_assets);
        self
    }
    #[must_use]
    pub fn without_bounds_message(mut self) -> Self {
        self.emit_bounds = false;
        self
    }
    #[must_use]
    pub fn with_mode(mut self, mode: TimelineMode) -> Self {
        self.mode = mode;
        self
    }
    #[cfg(test)]
    pub fn with_locked_tracks(mut self, locked_tracks: &BTreeSet<TrackId>) -> Self {
        self.locked_tracks.clone_from(locked_tracks);
        self
    }

    pub fn set_tool(&mut self, tool: TimelineTool) {
        self.tool = tool;
    }

    #[cfg(test)]
    pub fn set_locked_tracks(&mut self, locked_tracks: &BTreeSet<TrackId>) {
        self.locked_tracks.clone_from(locked_tracks);
    }

    pub fn set_selection(&mut self, selection: Option<ClipId>) {
        self.selected = selection.into_iter().collect();
        self.cache.clear();
    }

    pub fn set_markers(&mut self, mut markers: Vec<TimelineMarker>) {
        markers.sort_by_key(|marker| marker.time_us);
        self.markers = markers;
        self.cache.clear();
    }

    pub fn update_view(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
        tokens: ThemeTokens,
        viewport: impl ViewportArg,
    ) {
        let viewport = viewport.viewport().clone();
        let changed = self.snapshot.revision() != snapshot.revision()
            || self.snapshot.identity() != snapshot.identity()
            || self.tokens != tokens
            || self.viewport != viewport;
        self.locked_tracks = snapshot
            .project()
            .timeline
            .tracks
            .iter()
            .filter(|t| t.locked)
            .map(|t| t.id.clone())
            .collect();
        self.snapshot = snapshot;
        self.tokens = tokens;
        self.viewport = viewport;
        if changed {
            self.cache.clear();
            if let Some(label_cache) = self.label_cache {
                label_cache.clear();
            }
        }
    }

    /// Clears cached static geometry and labels after a theme/project/viewport change.
    pub fn invalidate_cache(&self) {
        self.cache.clear();
        if let Some(label_cache) = self.label_cache {
            label_cache.clear();
        }
    }

    pub(crate) fn draw_static_geometry(
        &self,
        renderer: &iced::Renderer,
        bounds: Rectangle,
    ) -> canvas::Geometry {
        let viewport = self.viewport_for_bounds(bounds);
        self.cache.draw(renderer, bounds.size(), |frame| {
            self.draw_static(frame, &viewport)
        })
    }

    pub(crate) fn draw_overlay_geometry(
        &self,
        state: &TimelineState,
        renderer: &iced::Renderer,
        bounds: Rectangle,
    ) -> canvas::Geometry {
        let viewport = self.viewport_for_bounds(bounds);
        let mut overlay = canvas::Frame::new(renderer, bounds.size());
        if let Some(drag) = &state.clip_drag
            && self.allows_clip_drag(drag)
            && !drag.is_stale(self.snapshot.revision(), self.snapshot.identity())
            && let Some(candidate) = &drag.candidate
        {
            draw_move_overlay(
                &mut overlay,
                bounds.size(),
                &viewport,
                &self.tokens,
                self.snapshot.project(),
                drag,
                candidate,
                &self.selected,
            );
        }
        self.draw_volume_lines(&mut overlay, viewport.clone(), state);
        self.draw_handles(&mut overlay, viewport.clone(), state);
        if let Some(marquee) = state.marquee
            && marquee.exceeded_threshold(self.tokens.ui_scale)
        {
            let (x0, y0, x1, y1) = marquee.rect_bounds();
            let rect_x = x0.clamp(0.0, bounds.width);
            let rect_y = y0.clamp(0.0, bounds.height);
            let rect_w = x1.clamp(0.0, bounds.width) - rect_x;
            let rect_h = y1.clamp(0.0, bounds.height) - rect_y;
            if rect_w > 0.0 && rect_h > 0.0 {
                overlay.fill_rectangle(
                    Point::new(rect_x, rect_y),
                    Size::new(rect_w, rect_h),
                    self.tokens.nle.selection_ring.to_iced().scale_alpha(0.12),
                );
                overlay.stroke_rectangle(
                    Point::new(rect_x, rect_y),
                    Size::new(rect_w, rect_h),
                    canvas::Stroke::default()
                        .with_color(self.tokens.nle.selection_ring.to_iced())
                        .with_width(self.tokens.metrics.border_width),
                );
            }
        }
        let playhead_x = viewport.time_to_x((self.playhead)());
        if (0.0..=bounds.width).contains(&playhead_x) {
            overlay.fill_rectangle(
                Point::new(playhead_x - 0.5, 0.0),
                Size::new(1.0, bounds.height),
                self.tokens.nle.playhead.to_iced(),
            );
        }
        overlay.into_geometry()
    }

    pub(crate) fn label_geometry(
        &self,
        renderer: &iced::Renderer,
        bounds: Rectangle,
    ) -> canvas::Geometry {
        let viewport = self.viewport_for_bounds(bounds);
        if let Some(cache) = self.label_cache {
            cache.draw(renderer, bounds.size(), |frame| {
                self.draw_clip_labels(frame, &viewport)
            })
        } else {
            let mut frame = canvas::Frame::new(renderer, bounds.size());
            self.draw_clip_labels(&mut frame, &viewport);
            frame.into_geometry()
        }
    }

    pub(crate) fn gpu_frame(&self, bounds: Rectangle) -> Option<Arc<TimelineGpuFrame>> {
        if self.mode == TimelineMode::RulerOnly {
            return None;
        }
        let media = self.media.as_ref()?;
        let viewport = self.viewport_for_bounds(bounds);
        Some(media.build_gpu_frame(
            &self.snapshot,
            &self.tokens,
            viewport,
            bounds.width,
            bounds.height,
        ))
    }

    fn draw_clip_labels(&self, frame: &mut canvas::Frame, viewport: &TimelineViewport) {
        if self.mode == TimelineMode::RulerOnly {
            return;
        }
        let size = frame.size();
        let tokens = &self.tokens;
        let project = self.snapshot.project();
        let geometry = TimelineGeometry::new(viewport, tokens.ui_scale);
        let scale = geometry.scale;
        for (track_index, track) in project.timeline.tracks.iter().enumerate() {
            let (clip_top, clip_bottom) = geometry.clip_vertical_range(track_index);
            if clip_bottom <= 0.0 || clip_top >= size.height {
                continue;
            }
            for clip in visible_clips(track, viewport.start_us, viewport.end_us) {
                let x0 = viewport.time_to_x(clip.timeline_start);
                let x1 = viewport.time_to_x(clip.timeline_end());
                let visible_x0 = x0.max(0.0);
                let visible_x1 = x1.min(size.width);
                let rect_width = (visible_x1 - visible_x0).max(0.0);
                if rect_width <= 0.0 {
                    continue;
                }
                let plate_height = geometry
                    .clip_header_height()
                    .min((clip_bottom - clip_top).max(0.0));
                frame.fill_rectangle(
                    Point::new(visible_x0, clip_top),
                    Size::new(rect_width, plate_height),
                    tokens.ui.bg_base.to_iced().scale_alpha(0.72),
                );
                if self.show_clip_badges {
                    let badge_text = clip_badge_text(project, clip, &self.proxy_assets);
                    let badge_area = (rect_width - 8.0 * scale).max(0.0);
                    let badge_height = 14.0 * scale;
                    let badge_y = (clip_bottom - badge_height - 4.0 * scale).max(clip_top);
                    if let Some(s) = timeline_label(&badge_text, badge_area, scale) {
                        let mut badge = canvas::Text::from(s);
                        let badge_x = visible_x0 + 4.0 * scale;
                        let badge_width = badge_background_width(&badge.content, rect_width, scale);
                        badge.position = Point::new(badge_x + 2.0 * scale, badge_y + 2.0 * scale);
                        badge.size = (10.0 * scale).into();
                        badge.color = tokens.ui.text_primary.to_iced();
                        badge.font = fonts::GEIST_MONO;
                        frame.fill_rectangle(
                            Point::new(badge_x, badge_y),
                            Size::new(badge_width, badge_height),
                            tokens.nle.badge_bg.to_iced(),
                        );
                        frame.fill_text(badge);
                    }
                }
                let Some(name) =
                    timeline_label(clip.id.as_str(), (rect_width - 8.0 * scale).max(0.0), scale)
                else {
                    continue;
                };
                let mut label = canvas::Text::from(name);
                label.position = Point::new(visible_x0 + 12.0 * scale, clip_top + 1.5 * scale);
                label.color = tokens.ui.text_primary.to_iced();
                label.size = (11.0 * scale).into();
                label.font = fonts::GEIST_MONO;
                frame.fill_text(label);
            }
        }
    }

    fn draw_static(&self, frame: &mut canvas::Frame, viewport: &TimelineViewport) {
        let size = frame.size();
        let tokens = &self.tokens;
        let background = tokens.ui.bg_base.to_iced();
        frame.fill_rectangle(Point::ORIGIN, size, background);

        let project = self.snapshot.project();
        let geometry = TimelineGeometry::new(viewport, tokens.ui_scale);
        let scale = geometry.scale;
        let ruler_height = geometry.ruler_height;
        let ruler_color = tokens.nle.ruler_tick.to_iced();
        if self.mode != TimelineMode::TracksOnly && ruler_height > 0.0 {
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
                    Point::new(x, ruler_height - 6.0 * scale),
                    Size::new(1.0, 6.0 * scale),
                    ruler_color,
                );
                if x + 88.0 * scale <= size.width {
                    let mut label = canvas::Text::from(format_timecode_us(tick));
                    label.position = Point::new(x + 4.0 * scale, 5.0 * scale);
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
        }
        if self.mode == TimelineMode::RulerOnly {
            return;
        }

        for (track_index, track) in project.timeline.tracks.iter().enumerate() {
            let y = geometry.track_top(track_index);
            if y >= size.height {
                continue;
            }
            let height = geometry.track_height_at(track_index);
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
            for clip in visible {
                let x0 = viewport.time_to_x(clip.timeline_start);
                let x1 = viewport.time_to_x(clip.timeline_end());
                let visible_x0 = x0.max(0.0);
                let visible_x1 = x1.min(size.width);
                let rect_width = (visible_x1 - visible_x0).max(0.0);
                if rect_width <= 0.0 {
                    continue;
                }
                let is_text = clip.is_text();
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
                let border_color = if self.selected.contains(&clip.id) {
                    tokens.nle.selection_ring.to_iced()
                } else if track.locked {
                    tokens.ui.text_muted.to_iced()
                } else {
                    border_hex.to_iced()
                };
                frame.stroke_rectangle(
                    rect.position(),
                    rect.size(),
                    canvas::Stroke::default()
                        .with_color(border_color)
                        .with_width(if self.selected.contains(&clip.id) {
                            2.0 * tokens.metrics.border_width
                        } else {
                            tokens.metrics.border_width
                        }),
                );
            }
            if geometry.track_heights.divider(track_index) {
                frame.fill_rectangle(
                    Point::new(0., y),
                    Size::new(size.width, 2. * scale),
                    tokens.ui.border_strong.to_iced(),
                );
            }
        }

        for marker in &self.markers {
            let x = viewport.time_to_x(marker.time_us);
            if x < 0.0 || x > size.width {
                continue;
            }
            let marker_top = if self.mode == TimelineMode::TracksOnly {
                0.0
            } else {
                ruler_height
            };
            frame.fill_rectangle(
                Point::new(x, marker_top),
                Size::new(1.0, (size.height - marker_top).max(0.0)),
                tokens.nle.keyframe_diamond.to_iced().scale_alpha(0.7),
            );
        }
    }
}

#[derive(Default)]
pub struct TimelineState {
    scroll_offset: Vector,
    handle: Option<handles::Drag>,
    alt: bool,
    ctrl: bool,
    shift: bool,
    marquee: Option<marquee::MarqueeDrag>,
    last_playhead_us: Option<TimeUs>,
    last_bounds: Option<(u32, u32)>,
    scrubbing: bool,
    resume_after_scrub: bool,
    scrub_dragged: bool,
    scrub_origin: Option<Point>,
    scrub_edit: Option<ActiveInteractiveEdit>,
    clip_drag: Option<ClipDrag>,
    pan: Option<(iced::mouse::Button, f32)>,
    space_down: bool,
    pending_cursor: Option<Point>,
}

impl TimelineState {
    /// Whether a pending or active clip drag gesture currently owns the pointer.
    #[must_use]
    pub fn has_clip_drag(&self) -> bool {
        self.clip_drag.is_some()
    }

    /// Whether a ruler/scrub pointer gesture is currently active.
    #[must_use]
    pub fn is_scrubbing(&self) -> bool {
        self.scrubbing
    }
}

fn invalid_move(program: &TimelineProgram<'_>, drag: &ClipDrag) -> bool {
    drag.is_stale(program.snapshot.revision(), program.snapshot.identity())
        || !program.allows_clip_drag(drag)
        || (!drag.is_duplicate() && program.locked_tracks.contains(&drag.source_track_id))
        || drag.edit.is_some_and(|token| {
            program
                .preview_controller
                .as_ref()
                .is_none_or(|c| !c.is_edit_active(token))
        })
}

fn cancel_move_drag(program: &TimelineProgram<'_>, drag: &ClipDrag, submit_base: bool) {
    if let (Some(controller), Some(edit)) = (&program.preview_controller, drag.edit) {
        controller.finish_move_edit(edit, submit_base);
    }
}

fn begin_scrub<Message: TimelineMessage>(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    viewport: &TimelineViewport,
    rel_x: f32,
    origin: Point,
) -> canvas::Action<Message> {
    let time = scrub_time_us(viewport, bounds.width, rel_x);
    state.scrubbing = true;
    state.resume_after_scrub = (program.is_playing)();
    state.scrub_dragged = false;
    state.scrub_origin = Some(origin);
    state.pending_cursor = None;
    if let Some(controller) = &program.preview_controller {
        let token = controller.begin_interactive_edit(
            InteractiveEditKind::Scrub,
            program.snapshot.identity(),
            program.snapshot.revision(),
        );
        state.scrub_edit = Some(token);
        controller.scrub_begin(token, time);
    } else {
        state.scrub_edit = None;
    }
    canvas::Action::request_redraw().and_capture()
}

fn handle_razor_press<Message: TimelineMessage>(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    viewport: &TimelineViewport,
    rel_x: f32,
    rel_y: f32,
) -> canvas::Action<Message> {
    let hit = hit_test_timeline(
        program.snapshot.project(),
        viewport,
        program.tokens.ui_scale,
        rel_x,
        rel_y,
        bounds.height,
        &program.locked_tracks,
    );
    if matches!(hit, TimelineHit::Ruler) {
        return begin_scrub(
            program,
            state,
            bounds,
            viewport,
            rel_x,
            Point::new(bounds.x + rel_x, bounds.y + rel_y),
        );
    }
    if let Some((clip_id, at_us)) = hit.split_target(program.snapshot.project().canvas.fps)
        && let Some(message) = Message::split_clip(clip_id.clone(), at_us)
    {
        return canvas::Action::publish(message).and_capture();
    }
    canvas::Action::capture()
}

fn handle_move_press<Message: TimelineMessage>(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    viewport: &TimelineViewport,
    rel_x: f32,
    rel_y: f32,
) -> canvas::Action<Message> {
    let project = program.snapshot.project();
    let empty_locked = BTreeSet::new();
    let locked = if state.alt {
        &empty_locked
    } else {
        &program.locked_tracks
    };
    let hit = hit_test_timeline(
        project,
        viewport,
        program.tokens.ui_scale,
        rel_x,
        rel_y,
        bounds.height,
        locked,
    );
    match hit {
        TimelineHit::Ruler => begin_scrub(
            program,
            state,
            bounds,
            viewport,
            rel_x,
            Point::new(bounds.x + rel_x, bounds.y + rel_y),
        ),
        TimelineHit::Clip { clip, time_us } => {
            let geometry = TimelineGeometry::new(viewport, program.tokens.ui_scale);
            let Some(track_index) =
                move_drag::exact_track_index(rel_y, &geometry, project.timeline.tracks.len())
            else {
                return canvas::Action::capture();
            };
            let Some(track) = project.timeline.tracks.get(track_index) else {
                return canvas::Action::capture();
            };
            if track.locked && !state.alt {
                return canvas::Action::capture();
            }
            let edit = program.preview_controller.as_ref().map(|controller| {
                controller.begin_interactive_edit(
                    if state.alt {
                        InteractiveEditKind::DuplicateClips
                    } else {
                        InteractiveEditKind::MoveClip
                    },
                    program.snapshot.identity(),
                    program.snapshot.revision(),
                )
            });
            state.clip_drag = Some(ClipDrag {
                base_revision: program.snapshot.revision(),
                base_identity: program.snapshot.identity(),
                edit,
                duplicate: state.alt,
                clip_id: clip.id.clone(),
                source_track_id: track.id.clone(),
                source_track_index: track_index,
                source_track_kind: track.kind,
                source_start: clip.timeline_start,
                duration: clip.duration,
                grab_offset_us: time_us
                    .saturating_sub(clip.timeline_start)
                    .clamp(0, clip.duration.max(0)),
                press_x: rel_x,
                press_y: rel_y,
                clip_is_text: clip.is_text(),
                last_position: Point::new(bounds.x + rel_x, bounds.y + rel_y),
                candidate: None,
            });
            canvas::Action::capture()
        }
        TimelineHit::Empty => {
            state.marquee = Some(marquee::MarqueeDrag {
                origin: Point::new(rel_x, rel_y),
                current: Point::new(rel_x, rel_y),
                additive: false,
            });
            canvas::Action::request_redraw().and_capture()
        }
        TimelineHit::LockedTrack { .. } | TimelineHit::Outside => canvas::Action::capture(),
    }
}

fn update_clip_drag_cursor(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    position: Point,
    bounds: Rectangle,
) {
    let Some(mut drag) = state.clip_drag.take() else {
        return;
    };
    let position = clip_drag_pointer(position, bounds);
    let rel_x = position.x - bounds.x;
    let rel_y = position.y - bounds.y;
    if drag.candidate.is_none() && !drag.exceeds_threshold(rel_x, rel_y, program.tokens.ui_scale) {
        state.clip_drag = Some(drag);
        return;
    }
    let project = program.snapshot.project();
    let Some((_, source_clip)) = move_drag::locate_drag_clip(project, &drag) else {
        cancel_move_drag(program, &drag, true);
        return;
    };
    let viewport = program.viewport_for_bounds(bounds);
    let candidate = move_drag::compute_clip_move(
        project,
        &viewport,
        program.tokens.ui_scale,
        &program.locked_tracks,
        &program.markers,
        (program.playhead)(),
        &drag,
        source_clip,
        &program.selected,
        rel_x,
        rel_y,
    );
    let changed = drag.candidate.as_ref() != Some(&candidate);
    let edit = drag.edit;
    drag.last_position = position;
    drag.candidate = Some(candidate);
    state.clip_drag = Some(drag);
    if changed
        && let (Some(controller), Some(token), Some(drag)) =
            (&program.preview_controller, edit, state.clip_drag.as_ref())
    {
        let preview = drag.candidate.as_ref().and_then(|candidate| {
            move_drag::preview_override_for(drag, candidate, project, &program.selected)
        });
        controller.move_preview(token, preview);
    }
}

fn take_bounds_message<Message: TimelineMessage>(
    state: &mut TimelineState,
    bounds: Rectangle,
) -> Option<Message> {
    let key = (bounds.width.to_bits(), bounds.height.to_bits());
    if bounds.width > 0.0 && bounds.height > 0.0 && state.last_bounds != Some(key) {
        state.last_bounds = Some(key);
        return Message::timeline_bounds_changed(bounds.width, bounds.height);
    }
    None
}

fn process_pending_cursor(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
) {
    let Some(position) = state.pending_cursor.take() else {
        return;
    };
    let position = clamp_point_to_bounds(position, bounds);
    let rel = Point::new(position.x - bounds.x, position.y - bounds.y);
    if let Some(d) = state.handle.as_mut() {
        program.handle_motion(d, rel, bounds);
        return;
    }
    if state.clip_drag.is_some() {
        update_clip_drag_cursor(program, state, position, bounds);
        return;
    }
    if let Some(marquee) = state.marquee.as_mut() {
        marquee.current = Point::new(position.x - bounds.x, position.y - bounds.y);
        return;
    }
    if state.scrubbing {
        let threshold = 3.0 * program.tokens.ui_scale;
        let exceeds = state.scrub_origin.is_none_or(|origin| {
            (position.x - origin.x).abs() > threshold || (position.y - origin.y).abs() > threshold
        });
        if !state.scrub_dragged && !exceeds {
            return;
        }
        state.scrub_dragged = true;
        let viewport = program.viewport_for_bounds(bounds);
        let time = scrub_time_us(&viewport, bounds.width, rel.x);
        if let (Some(controller), Some(token)) = (&program.preview_controller, state.scrub_edit) {
            controller.scrub_update(token, time);
        }
    }
}

fn finish_clip_drag_release<Message: TimelineMessage>(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    cursor: iced::mouse::Cursor,
    bounds: Rectangle,
) -> canvas::Action<Message> {
    let pending = state.pending_cursor.take();
    let Some(mut drag) = state.clip_drag.take() else {
        return canvas::Action::capture();
    };
    if invalid_move(program, &drag) {
        cancel_move_drag(program, &drag, true);
        return canvas::Action::request_redraw().and_capture();
    }
    let raw_position = match cursor {
        iced::mouse::Cursor::Unavailable => pending,
        _ => cursor.position().or(pending),
    };
    let Some(raw_position) = raw_position else {
        cancel_move_drag(program, &drag, true);
        return canvas::Action::request_redraw().and_capture();
    };
    let position = clip_drag_pointer(raw_position, bounds);
    if drag.candidate.is_none()
        && !drag.exceeds_threshold(
            position.x - bounds.x,
            position.y - bounds.y,
            program.tokens.ui_scale,
        )
    {
        cancel_move_drag(program, &drag, true);
        return Message::select(Some(drag.clip_id)).map_or_else(canvas::Action::capture, |m| {
            canvas::Action::publish(m).and_capture()
        });
    }
    // Preserve the displayed snap unless the release carries a newer position.
    let candidate = if let Some(candidate) = drag
        .candidate
        .take()
        .filter(|_| position == drag.last_position)
    {
        candidate
    } else {
        let project = program.snapshot.project();
        let Some((_, source_clip)) = move_drag::locate_drag_clip(project, &drag) else {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        move_drag::compute_clip_move(
            project,
            &program.viewport_for_bounds(bounds),
            program.tokens.ui_scale,
            &program.locked_tracks,
            &program.markers,
            (program.playhead)(),
            &drag,
            source_clip,
            &program.selected,
            position.x - bounds.x,
            position.y - bounds.y,
        )
    };
    if candidate.validity == move_drag::ClipMoveValidity::NewTrack {
        let Some(kind) = candidate.new_track_kind else {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let Some(message) = Message::move_clip_to_new_track(
            drag.base_identity,
            drag.base_revision,
            drag.clip_id.clone(),
            kind,
            candidate.timeline_start,
        ) else {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::capture();
        };
        cancel_move_drag(program, &drag, false);
        return canvas::Action::publish(message).and_capture();
    }
    let Some(target_track_id) = candidate
        .target_track_id
        .as_ref()
        .filter(|id| candidate.is_valid() && !program.locked_tracks.contains(*id))
    else {
        cancel_move_drag(program, &drag, true);
        return canvas::Action::request_redraw().and_capture();
    };
    if target_track_id == &drag.source_track_id && candidate.timeline_start == drag.source_start {
        cancel_move_drag(program, &drag, true);
        return canvas::Action::request_redraw().and_capture();
    }
    if drag.is_duplicate() {
        let Some(index) = candidate.target_track_index else {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let ids = if program.selected.contains(&drag.clip_id) {
            program.selected.iter().cloned().collect()
        } else {
            vec![drag.clip_id.clone()]
        };
        let cmd = kerframe_core::EditCommand::DuplicateClips {
            clip_ids: ids,
            delta_us: candidate.timeline_start - drag.source_start,
            target_track_offset: index as i32 - drag.source_track_index as i32,
        };
        cancel_move_drag(program, &drag, true);
        return Message::edit(drag.base_identity, drag.base_revision, cmd)
            .map_or_else(canvas::Action::capture, |m| {
                canvas::Action::publish(m).and_capture()
            });
    }
    if program.selected.contains(&drag.clip_id) && program.selected.len() > 1 {
        let project = program.snapshot.project();
        let Some(target_index) = candidate.target_track_index else {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let offset = target_index as i64 - drag.source_track_index as i64;
        let delta = candidate.timeline_start - drag.source_start;
        let overwrite = candidate.validity == move_drag::ClipMoveValidity::Overwrite;
        let mut commands = Vec::with_capacity(program.selected.len() * 2);
        if overwrite {
            commands.extend(
                program
                    .selected
                    .iter()
                    .cloned()
                    .map(|clip_id| kerframe_core::EditCommand::RemoveClip { clip_id }),
            );
        }
        let mut valid = true;
        for id in &program.selected {
            let Some((source_track, _, clip)) = project.find_clip(id) else {
                valid = false;
                break;
            };
            let Some(source_index) = project
                .timeline
                .tracks
                .iter()
                .position(|track| track.id == source_track.id)
            else {
                valid = false;
                break;
            };
            let Ok(target_index) = usize::try_from(source_index as i64 + offset) else {
                valid = false;
                break;
            };
            let Some(target_track) = project.timeline.tracks.get(target_index) else {
                valid = false;
                break;
            };
            let Some(new_start) = clip.timeline_start.checked_add(delta) else {
                valid = false;
                break;
            };
            if overwrite {
                let mut copy = clip.clone();
                copy.timeline_start = new_start;
                commands.push(kerframe_core::EditCommand::OverwriteClip {
                    track_id: target_track.id.clone(),
                    clip: Box::new(copy),
                });
            } else {
                commands.push(kerframe_core::EditCommand::MoveClip {
                    clip_id: id.clone(),
                    target_track_id: target_track.id.clone(),
                    timeline_start: new_start,
                });
            }
        }
        if !valid || commands.is_empty() {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::request_redraw().and_capture();
        }
        let Some(message) = Message::move_clips(drag.base_identity, drag.base_revision, commands)
        else {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::capture();
        };
        cancel_move_drag(program, &drag, false);
        return canvas::Action::publish(message).and_capture();
    }
    if candidate.validity == move_drag::ClipMoveValidity::Overwrite {
        let project = program.snapshot.project();
        let Some((_, _, clip)) = project.find_clip(&drag.clip_id) else {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let mut copy = clip.clone();
        copy.timeline_start = candidate.timeline_start;
        let commands = vec![
            kerframe_core::EditCommand::RemoveClip {
                clip_id: drag.clip_id.clone(),
            },
            kerframe_core::EditCommand::OverwriteClip {
                track_id: target_track_id.clone(),
                clip: Box::new(copy),
            },
        ];
        let Some(message) = Message::move_clips(drag.base_identity, drag.base_revision, commands)
        else {
            cancel_move_drag(program, &drag, true);
            return canvas::Action::capture();
        };
        cancel_move_drag(program, &drag, false);
        return canvas::Action::publish(message).and_capture();
    }
    let Some(message) = Message::move_clip(
        drag.base_identity,
        drag.clip_id.clone(),
        target_track_id.clone(),
        candidate.timeline_start,
    ) else {
        cancel_move_drag(program, &drag, true);
        return canvas::Action::capture();
    };
    cancel_move_drag(program, &drag, false);
    canvas::Action::publish(message).and_capture()
}

fn pan_action<M: TimelineMessage>(dx: f32, width: f32) -> canvas::Action<M> {
    if dx != 0.
        && let Some(message) = M::timeline_wheel(ScrollDelta::Pixels { x: dx, y: 0. }, 0., width)
    {
        return canvas::Action::publish(message);
    }
    canvas::Action::request_redraw()
}
fn handle_mouse<Message: TimelineMessage>(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    mouse_event: &iced::mouse::Event,
    bounds: Rectangle,
    cursor: iced::mouse::Cursor,
) -> Option<canvas::Action<Message>> {
    use iced::mouse::{Button, Event};
    if let Some((button, last)) = state.pan {
        match mouse_event {
            Event::CursorMoved { position } => {
                state.pending_cursor = Some(*position);
                return Some(canvas::Action::request_redraw().and_capture());
            }
            Event::ButtonReleased(b) if *b == button => {
                state.pan = None;
                let x = cursor
                    .position()
                    .or(state.pending_cursor.take())
                    .map_or(last, |p| p.x);
                return Some(pan_action(x - last, bounds.width).and_capture());
            }
            _ => return Some(canvas::Action::capture()),
        }
    }
    if let Event::ButtonPressed(b) = mouse_event
        && (*b == Button::Middle || (*b == Button::Left && state.space_down))
        && !state.scrubbing
        && state.clip_drag.is_none()
        && state.handle.is_none()
        && state.marquee.is_none()
    {
        state.pan = Some((*b, cursor.position_over(bounds)?.x));
        return Some(canvas::Action::request_redraw().and_capture());
    }
    match mouse_event {
        Event::ButtonPressed(Button::Right) => {
            let p = cursor.position_over(bounds)?;
            let v = program.viewport_for_bounds(bounds);
            let project = program.snapshot.project();
            let rel_x = p.x - bounds.x;
            let rel_y = p.y - bounds.y;
            let hit = hit_test_timeline(
                project,
                &v,
                program.tokens.ui_scale,
                rel_x,
                rel_y,
                bounds.height,
                &BTreeSet::new(),
            );
            let raw_time = v.x_to_time(rel_x);
            let clip_time = nearest_frame_boundary_us(project.canvas.fps, raw_time);
            if let TimelineHit::Clip { clip, .. } = hit {
                return Message::menu(p - state.scroll_offset, Some(clip.id.clone()), clip_time)
                    .map(|m| canvas::Action::publish(m).and_capture());
            }
            let geometry = TimelineGeometry::new(&v, program.tokens.ui_scale);
            let track = (rel_y >= geometry.ruler_height && rel_x >= 0.0 && rel_x < v.width)
                .then(|| {
                    project
                        .timeline
                        .tracks
                        .get(geometry.track_index_at_y(rel_y))
                        .map(|track| track.id.clone())
                })
                .flatten();
            if track.is_some()
                && let Some(message) = Message::empty_menu(p - state.scroll_offset, track, raw_time)
            {
                return Some(canvas::Action::publish(message).and_capture());
            }
            Message::menu(p - state.scroll_offset, None, clip_time)
                .map(|m| canvas::Action::publish(m).and_capture())
        }

        Event::CursorLeft => {
            if state.handle.is_some()
                || state.clip_drag.is_some()
                || state.scrubbing
                || state.marquee.is_some()
            {
                // Active gestures keep owning the pointer; pending coordinates are clamped
                // to the canvas bounds on the next redraw instead of cancelling the gesture.
                return Some(canvas::Action::request_redraw());
            }
            None
        }
        Event::ButtonPressed(Button::Left) => {
            state.pending_cursor = None;
            if state.clip_drag.is_some() {
                return Some(canvas::Action::capture());
            }
            let position = cursor.position_over(bounds)?;
            let rel_x = position.x - bounds.x;
            let rel_y = position.y - bounds.y;
            let viewport = program.viewport_for_bounds(bounds);
            let p = Point::new(rel_x, rel_y);
            if !state.alt && (state.ctrl || state.shift) && program.tool != TimelineTool::Razor {
                let project = program.snapshot.project();
                let hit = hit_test_timeline(
                    project,
                    &viewport,
                    program.tokens.ui_scale,
                    rel_x,
                    rel_y,
                    bounds.height,
                    &BTreeSet::new(),
                );
                if let TimelineHit::Clip { clip, .. } = hit {
                    let message = if state.ctrl {
                        Message::select_toggle(clip.id.clone())
                    } else {
                        Message::select_range(clip.id.clone())
                    };
                    return message.map_or_else(
                        || Some(canvas::Action::capture()),
                        |m| Some(canvas::Action::publish(m).and_capture()),
                    );
                }
                if matches!(hit, TimelineHit::Empty) {
                    state.marquee = Some(marquee::MarqueeDrag {
                        origin: p,
                        current: p,
                        additive: true,
                    });
                    return Some(canvas::Action::request_redraw().and_capture());
                }
            }
            if let Some(h) = program.handle_at(bounds, p)
                && let Some(d) = program.begin_handle(h, p)
            {
                state.handle = Some(d);
                return Some(canvas::Action::capture());
            }
            Some(match program.tool {
                TimelineTool::Razor => {
                    handle_razor_press(program, state, bounds, &viewport, rel_x, rel_y)
                }
                TimelineTool::Move => {
                    handle_move_press(program, state, bounds, &viewport, rel_x, rel_y)
                }
            })
        }
        Event::CursorMoved { position } => {
            if state.handle.is_some()
                || state.clip_drag.is_some()
                || state.scrubbing
                || state.marquee.is_some()
            {
                // Prefer the content-space cursor supplied by a parent scrollable; fall back to
                // the raw event position for direct canvas usage.
                let position = cursor.position().unwrap_or(*position + state.scroll_offset);
                // Pointer events arrive at up to 4000 Hz on Windows; coalesce them into one
                // drag/snap pass per displayed frame instead of waking App::update per sample.
                state.pending_cursor = Some(position);
                return Some(canvas::Action::request_redraw().and_capture());
            }
            None
        }
        Event::ButtonReleased(Button::Left) => {
            if let Some(mut d) = state.handle.take() {
                state.pending_cursor = None;
                let controller = program.preview_controller.as_ref()?;
                let volume_id = match &d.handle {
                    handles::Handle::Volume(id, ..) => Some(id.clone()),
                    _ => None,
                };
                if controller.is_edit_active(d.token) {
                    let p = match cursor.position() {
                        Some(raw) => {
                            let clamped = clamp_point_to_bounds(raw, bounds);
                            Point::new(clamped.x - bounds.x, clamped.y - bounds.y)
                        }
                        None => d.point,
                    };
                    if p != d.point {
                        program.handle_motion(&mut d, p, bounds);
                    }
                    controller.finish_move_edit(d.token, true);
                    if let Some(cmd) = d.command
                        && let Some(m) = Message::edit(d.token.identity, d.token.revision, cmd)
                    {
                        return Some(canvas::Action::publish(m).and_capture());
                    }
                }
                if let Some(id) = volume_id {
                    controller.clear_clip_volume_preview(&id);
                }
                return Some(canvas::Action::request_redraw().and_capture());
            }
            if state.clip_drag.is_some() {
                return Some(
                    finish_clip_drag_release(program, state, cursor, bounds).and_capture(),
                );
            }
            if let Some(marquee) = state.marquee.take() {
                state.pending_cursor = None;
                let current = cursor
                    .position()
                    .map(|position| {
                        let clamped = clamp_point_to_bounds(position, bounds);
                        Point::new(clamped.x - bounds.x, clamped.y - bounds.y)
                    })
                    .unwrap_or(marquee.current);
                let mut marquee = marquee;
                marquee.current = current;
                let drag = marquee.exceeded_threshold(program.tokens.ui_scale);
                if drag {
                    let viewport = program.viewport_for_bounds(bounds);
                    let ids = marquee::clips_in_marquee(
                        program.snapshot.project(),
                        &viewport,
                        program.tokens.ui_scale,
                        &program.locked_tracks,
                        marquee.origin,
                        marquee.current,
                    );
                    if let Some(message) = Message::box_select(ids, marquee.additive) {
                        return Some(canvas::Action::publish(message).and_capture());
                    }
                } else if !marquee.additive
                    && let Some(message) = Message::select(None)
                {
                    return Some(canvas::Action::publish(message).and_capture());
                }
                return Some(canvas::Action::request_redraw().and_capture());
            }
            if state.scrubbing {
                state.scrubbing = false;
                let resume = std::mem::take(&mut state.resume_after_scrub);
                let dragged = state.scrub_dragged;
                state.scrub_dragged = false;
                state.scrub_origin = None;
                let pending = state.pending_cursor.take();
                let raw = cursor.position().or(pending);
                let final_time = raw.map(|position| {
                    let position = clamp_point_to_bounds(position, bounds);
                    let viewport = program.viewport_for_bounds(bounds);
                    scrub_time_us(&viewport, bounds.width, position.x - bounds.x)
                });
                if let Some(token) = state.scrub_edit.take()
                    && let Some(controller) = &program.preview_controller
                {
                    if dragged {
                        controller.scrub_end(token, final_time, resume);
                    } else {
                        controller.scrub_end_click(token, final_time, resume);
                    }
                }
                return Some(canvas::Action::request_redraw().and_capture());
            }
            None
        }
        Event::WheelScrolled { delta } => {
            if let Some(position) = cursor.position_over(bounds) {
                // Iced can deliver several deltas before rebuilding this canvas.
                if let Some(message) =
                    Message::timeline_wheel(*delta, position.x - bounds.x, bounds.width)
                {
                    return Some(canvas::Action::publish(message).and_capture());
                }
                return Some(canvas::Action::capture());
            }
            None
        }
        _ => None,
    }
}

fn draw_overlap_hatch(frame: &mut canvas::Frame, rect: Rectangle, tokens: &ThemeTokens) {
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

fn draw_move_overlay(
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
    if let Some(kind) = candidate.new_track_kind {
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
        let mut row_label = canvas::Text::from(format!("+ {prefix}{next_number}"));
        row_label.position = Point::new(8.0 * scale, row_top + 4.0 * scale);
        row_label.color = tokens.ui.text_primary.to_iced();
        row_label.size = (11.0 * scale).into();
        row_label.font = fonts::GEIST_MONO;
        frame.fill_text(row_label);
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
            frame.fill_rectangle(rect.position(), rect.size(), fill);
            frame.stroke_rectangle(
                rect.position(),
                rect.size(),
                canvas::Stroke::default()
                    .with_color(border)
                    .with_width(2.0 * tokens.metrics.border_width),
            );
            if let Some(label) = timeline_label(drag.clip_id.as_str(), rect.width, scale) {
                let mut text = canvas::Text::from(label);
                text.position = Point::new(rect.x + 4.0 * scale, rect.y + 4.0 * scale);
                text.color = tokens.ui.text_primary.to_iced();
                text.size = (11.0 * scale).into();
                text.font = fonts::GEIST_MONO;
                frame.fill_text(text);
            }
        }
        return;
    }
    let target_index = candidate
        .target_track_index
        .unwrap_or(drag.source_track_index);
    let offset = target_index as i64 - drag.source_track_index as i64;
    let delta = candidate.timeline_start.saturating_sub(drag.source_start);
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
        frame.fill_rectangle(rect.position(), rect.size(), fill);
        frame.stroke_rectangle(
            rect.position(),
            rect.size(),
            canvas::Stroke::default()
                .with_color(border)
                .with_width(2.0 * tokens.metrics.border_width),
        );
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
            text.size = (11.0 * scale).into();
            text.font = fonts::GEIST_MONO;
            frame.fill_text(text);
        }
    }
    if let Some(snap) = candidate.snap {
        let guide_x = viewport.time_to_x(snap.time_us);
        if (0.0..=size.width).contains(&guide_x) {
            let guide_width = tokens.metrics.border_width * scale;
            frame.fill_rectangle(
                Point::new(guide_x - guide_width * 0.5, 0.0),
                Size::new(guide_width, size.height),
                tokens.nle.snap_guide.to_iced(),
            );
        }
    }
}

impl TimelineProgram<'_> {
    fn viewport_for_bounds(&self, bounds: Rectangle) -> TimelineViewport {
        let viewport = self.viewport.with_width(bounds.width.max(1.0));
        match self.mode {
            TimelineMode::TracksOnly => viewport.without_ruler(),
            TimelineMode::Full | TimelineMode::RulerOnly => viewport,
        }
    }
}

impl<Message: TimelineMessage> canvas::Program<Message> for TimelineProgram<'_> {
    type State = TimelineState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if let canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(m)) = event {
            state.alt = m.alt();
            state.ctrl = m.control() || m.command();
            state.shift = m.shift();
        }
        if matches!(event, canvas::Event::Window(iced::window::Event::Unfocused)) {
            state.alt = false;
            state.ctrl = false;
            state.shift = false;
        }
        if (state.handle.as_ref().is_some_and(|d| {
            self.preview_controller
                .as_ref()
                .is_none_or(|c| !c.is_edit_active(d.token))
        }) || matches!(
            event,
            canvas::Event::Window(iced::window::Event::Unfocused)
                | canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                    key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                    ..
                })
        )) && let Some(d) = state.handle.take()
            && let Some(c) = &self.preview_controller
        {
            state.pending_cursor = None;
            if let handles::Handle::Volume(id, ..) = &d.handle {
                c.clear_clip_volume_preview(id);
            }
            c.finish_move_edit(d.token, true);
            return Some(canvas::Action::request_redraw().and_capture());
        }
        {
            use iced::keyboard::{Event as KeyEvent, Key, key::Named};
            match event {
                canvas::Event::Keyboard(KeyEvent::KeyPressed {
                    key: Key::Named(Named::Space),
                    ..
                }) => state.space_down = true,
                canvas::Event::Keyboard(KeyEvent::KeyReleased {
                    key: Key::Named(Named::Space),
                    ..
                }) => state.space_down = false,
                canvas::Event::Window(iced::window::Event::Unfocused)
                | canvas::Event::Keyboard(KeyEvent::KeyPressed {
                    key: Key::Named(Named::Escape),
                    ..
                }) => {
                    state.space_down = false;
                    if state.pan.take().is_some() {
                        state.pending_cursor = None;
                        return Some(canvas::Action::request_redraw());
                    }
                }
                _ => {}
            }
        }
        let scrub_stale = state.scrubbing
            && state.scrub_edit.is_some_and(|token| {
                token.identity != self.snapshot.identity()
                    || token.revision != self.snapshot.revision()
                    || self
                        .preview_controller
                        .as_ref()
                        .is_some_and(|controller| !controller.is_edit_active(token))
            });
        if scrub_stale {
            state.scrubbing = false;
            state.resume_after_scrub = false;
            state.scrub_dragged = false;
            state.scrub_origin = None;
            state.pending_cursor = None;
            state.scrub_edit = None;
        }
        if let canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            ..
        }) = event
            && let Some(drag) = state.clip_drag.take()
        {
            state.pending_cursor = None;
            let visible = drag.candidate.is_some();
            cancel_move_drag(self, &drag, true);
            return Some(if visible {
                canvas::Action::request_redraw().and_capture()
            } else {
                canvas::Action::capture()
            });
        }
        if let canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            ..
        }) = event
            && state.marquee.take().is_some()
        {
            state.pending_cursor = None;
            return Some(canvas::Action::request_redraw().and_capture());
        }
        if let canvas::Event::Window(iced::window::Event::Unfocused) = event {
            state.pending_cursor = None;
            if let Some(drag) = state.clip_drag.take() {
                let visible = drag.candidate.is_some();
                cancel_move_drag(self, &drag, true);
                return visible.then(canvas::Action::request_redraw);
            }
            if state.scrubbing {
                state.scrubbing = false;
                state.resume_after_scrub = false;
                state.scrub_dragged = false;
                state.scrub_origin = None;
                if let Some(token) = state.scrub_edit.take()
                    && let Some(controller) = &self.preview_controller
                {
                    controller.scrub_cancel(token);
                }
                return Some(canvas::Action::request_redraw());
            }
            if state.marquee.take().is_some() {
                state.pending_cursor = None;
                return Some(canvas::Action::request_redraw());
            }
        }
        if let Some(drag) = state.clip_drag.take() {
            if self.allows_clip_drag(&drag) {
                state.clip_drag = Some(drag);
            } else {
                state.pending_cursor = None;
                cancel_move_drag(self, &drag, true);
            }
        }
        if let canvas::Event::Mouse(mouse_event) = event
            && let Some(action) = handle_mouse(self, state, mouse_event, bounds, cursor)
        {
            return Some(action);
        }
        if matches!(
            event,
            canvas::Event::Window(iced::window::Event::RedrawRequested(_))
        ) {
            if state
                .clip_drag
                .as_ref()
                .is_some_and(|drag| invalid_move(self, drag))
                && let Some(drag) = state.clip_drag.take()
            {
                state.pending_cursor = None;
                cancel_move_drag(self, &drag, true);
            }
            if let Some((_, last)) = &mut state.pan
                && let Some(p) = state.pending_cursor.take()
            {
                let dx = p.x - *last;
                *last = p.x;
                return Some(pan_action(dx, bounds.width));
            }
            process_pending_cursor(self, state, bounds);
            if self.emit_bounds
                && let Some(message) = take_bounds_message(state, bounds)
            {
                return Some(canvas::Action::publish(message));
            }
            let playhead = (self.playhead)();
            if state.last_playhead_us != Some(playhead) {
                state.last_playhead_us = Some(playhead);
            }
            let now = iced::time::Instant::now();
            if (self.is_playing)() || self.needs_redraw.as_ref().is_some_and(|needs| needs()) {
                return Some(canvas::Action::request_redraw_at(now + REDRAW_INTERVAL));
            }
            if let Some(remaining) = self
                .preview_controller
                .as_ref()
                .and_then(|controller| controller.scrub_deadline_remaining())
            {
                return Some(canvas::Action::request_redraw_at(
                    now + remaining + Duration::from_millis(2),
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
        if state.pan.is_some() {
            return iced::mouse::Interaction::Grabbing;
        }
        if state.space_down && cursor.is_over(bounds) {
            return iced::mouse::Interaction::Grab;
        }
        if let Some(drag) = &state.clip_drag
            && self.allows_clip_drag(drag)
            && !drag.is_stale(self.snapshot.revision(), self.snapshot.identity())
        {
            if drag
                .candidate
                .as_ref()
                .is_some_and(|c| !c.validity.is_valid())
            {
                return iced::mouse::Interaction::NotAllowed;
            }
            return iced::mouse::Interaction::Grabbing;
        }
        if state.scrubbing {
            return iced::mouse::Interaction::ResizingHorizontally;
        }
        let Some(position) = cursor.position_over(bounds) else {
            return iced::mouse::Interaction::None;
        };
        if let Some(h) = self.handle_at(
            bounds,
            Point::new(position.x - bounds.x, position.y - bounds.y),
        ) {
            return if matches!(h, handles::Handle::Volume(..)) {
                iced::mouse::Interaction::ResizingVertically
            } else {
                iced::mouse::Interaction::ResizingHorizontally
            };
        }
        match self.tool {
            TimelineTool::Razor => {
                let viewport = self.viewport_for_bounds(bounds);
                match hit_test_timeline(
                    self.snapshot.project(),
                    &viewport,
                    self.tokens.ui_scale,
                    position.x - bounds.x,
                    position.y - bounds.y,
                    bounds.height,
                    &self.locked_tracks,
                ) {
                    TimelineHit::Ruler => iced::mouse::Interaction::ResizingHorizontally,
                    hit @ TimelineHit::Clip { .. }
                        if hit
                            .split_target(self.snapshot.project().canvas.fps)
                            .is_some() =>
                    {
                        iced::mouse::Interaction::Crosshair
                    }
                    TimelineHit::Clip { .. } | TimelineHit::LockedTrack { .. } => {
                        iced::mouse::Interaction::NotAllowed
                    }
                    TimelineHit::Empty => iced::mouse::Interaction::Crosshair,
                    TimelineHit::Outside => iced::mouse::Interaction::None,
                }
            }
            TimelineTool::Move => {
                let viewport = self.viewport_for_bounds(bounds);
                let empty_locked = BTreeSet::new();
                let locked = if state.alt {
                    &empty_locked
                } else {
                    &self.locked_tracks
                };
                match hit_test_timeline(
                    self.snapshot.project(),
                    &viewport,
                    self.tokens.ui_scale,
                    position.x - bounds.x,
                    position.y - bounds.y,
                    bounds.height,
                    locked,
                ) {
                    TimelineHit::Ruler => iced::mouse::Interaction::ResizingHorizontally,
                    TimelineHit::Clip { .. } => iced::mouse::Interaction::None,
                    TimelineHit::Empty => iced::mouse::Interaction::None,
                    TimelineHit::LockedTrack { .. } => iced::mouse::Interaction::NotAllowed,
                    TimelineHit::Outside => iced::mouse::Interaction::None,
                }
            }
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let viewport = self.viewport_for_bounds(bounds);
        let static_geometry = self.cache.draw(renderer, bounds.size(), |frame| {
            self.draw_static(frame, &viewport)
        });
        let label_geometry = self.label_geometry(renderer, bounds);
        let overlay = self.draw_overlay_geometry(state, renderer, bounds);
        vec![static_geometry, label_geometry, overlay]
    }
}

fn clipped_bounds(bounds: Rectangle, viewport: &Rectangle) -> Option<Rectangle> {
    if bounds.width < 1.0 || bounds.height < 1.0 {
        return None;
    }
    bounds
        .intersection(viewport)
        .filter(|clipped| clipped.width >= 1.0 && clipped.height >= 1.0)
}

/// Custom timeline widget combining cached Canvas geometry, UI-device GPU waveform/filmstrip
/// primitives in the same base layer (text labels render above GPU primitives) and a clipped
/// overlay layer for playhead/drag/snap guides above them.
pub struct TimelineWidget<'a, Message: TimelineMessage> {
    program: TimelineProgram<'a>,
    width: Length,
    height: Length,
    _message: PhantomData<Message>,
}

impl<'a, Message: TimelineMessage> TimelineWidget<'a, Message> {
    #[cfg(test)]
    pub(crate) fn update_input(
        &self,
        state: &mut TimelineState,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
        shell: &mut Shell<'_, Message>,
    ) {
        self.update_input_clipped(state, event, bounds, bounds, cursor, shell);
    }

    fn update_input_clipped(
        &self,
        state: &mut TimelineState,
        event: &iced::Event,
        bounds: Rectangle,
        clip: Rectangle,
        cursor: iced::mouse::Cursor,
        shell: &mut Shell<'_, Message>,
    ) {
        state.scroll_offset = if self.program.mode == TimelineMode::TracksOnly {
            Vector::new(0., clip.y - bounds.y)
        } else {
            Vector::ZERO
        };
        let cursor_in_clip = cursor
            .position()
            .is_some_and(|position| clip.contains(position));
        let active_gesture = state.pan.is_some()
            || state.handle.is_some()
            || state.clip_drag.is_some()
            || state.scrubbing
            || state.marquee.is_some();
        let blocked = match event {
            iced::Event::Mouse(
                iced::mouse::Event::ButtonPressed(_) | iced::mouse::Event::WheelScrolled { .. },
            ) => !cursor_in_clip,
            iced::Event::Mouse(
                iced::mouse::Event::ButtonReleased(_) | iced::mouse::Event::CursorMoved { .. },
            ) => !cursor_in_clip && !active_gesture,
            _ => false,
        };
        if blocked {
            return;
        }
        if let Some(action) = <TimelineProgram<'_> as canvas::Program<Message>>::update(
            &self.program,
            state,
            event,
            bounds,
            cursor,
        ) {
            let (message, redraw_request, event_status) = action.into_inner();
            shell.request_redraw_at(redraw_request);
            if let Some(message) = message {
                shell.publish(message);
            }
            if event_status == iced::event::Status::Captured {
                shell.capture_event();
            }
        }
    }

    #[must_use]
    pub fn new(program: TimelineProgram<'a>) -> Self {
        Self {
            program,
            width: Length::Fill,
            height: Length::Fill,
            _message: PhantomData,
        }
    }

    #[must_use]
    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    #[must_use]
    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }
}

impl<'a, Message: TimelineMessage + 'a> Widget<Message, Theme, iced::Renderer>
    for TimelineWidget<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<TimelineState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(TimelineState::default())
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: self.width,
            height: self.height,
        }
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, self.width, self.height)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: iced::mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clipped) = clipped_bounds(bounds, viewport) else {
            return;
        };
        let state = tree.state.downcast_mut::<TimelineState>();
        self.update_input_clipped(state, event, bounds, clipped, cursor, shell);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> iced::mouse::Interaction {
        let bounds = layout.bounds();
        let Some(clipped) = clipped_bounds(bounds, viewport) else {
            return iced::mouse::Interaction::None;
        };
        if cursor
            .position()
            .is_none_or(|position| !clipped.contains(position))
        {
            return iced::mouse::Interaction::None;
        }
        let state = tree.state.downcast_ref::<TimelineState>();
        <TimelineProgram<'_> as canvas::Program<Message>>::mouse_interaction(
            &self.program,
            state,
            bounds,
            cursor,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: iced::mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clipped) = clipped_bounds(bounds, viewport) else {
            return;
        };
        let state = tree.state.downcast_ref::<TimelineState>();
        let static_geometry = self.program.draw_static_geometry(renderer, bounds);
        let gpu_frame = self.program.gpu_frame(bounds);
        renderer.with_layer(clipped, |renderer| {
            renderer.with_translation(Vector::new(bounds.x, bounds.y), |renderer| {
                GeometryRenderer::draw_geometry(renderer, static_geometry);
            });
            if let Some(frame) = &gpu_frame {
                if let Some(peaks) = &frame.peaks {
                    PrimitiveRenderer::draw_primitive(renderer, bounds, peaks.clone());
                }
                if let Some(filmstrip) = &frame.filmstrip {
                    PrimitiveRenderer::draw_primitive(renderer, bounds, filmstrip.clone());
                }
            }
        });
        let labels = self.program.label_geometry(renderer, bounds);
        renderer.with_layer(clipped, |renderer| {
            renderer.with_translation(Vector::new(bounds.x, bounds.y), |renderer| {
                GeometryRenderer::draw_geometry(renderer, labels);
            });
            let overlay = self
                .program
                .draw_overlay_geometry(state, &*renderer, bounds);
            renderer.with_translation(Vector::new(bounds.x, bounds.y), |renderer| {
                GeometryRenderer::draw_geometry(renderer, overlay);
            });
        });
    }
}

impl<'a, Message: TimelineMessage + 'a> From<TimelineWidget<'a, Message>>
    for Element<'a, Message, Theme, iced::Renderer>
{
    fn from(widget: TimelineWidget<'a, Message>) -> Self {
        Element::new(widget)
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
        let scale = self.tokens.ui_scale;
        let pad_x = 6.0 * scale;
        let line_height = 12.0 * scale * 1.2;
        let pad_y = ((bounds.height - line_height) * 0.5).max(0.0);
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
        Animated, Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId,
        Interpolation, Keyframe, Project, Rational, TextClipData, TimeUs, Track, TrackId,
        TrackKind, Vec2,
    };
    use kerframe_render::{PreviewOverride, PreviewScale};

    use crate::preview_control::PreviewController;
    use crate::transport::Transport;

    use super::{
        DEFAULT_TIMELINE_SPAN_US, DEFAULT_TRACK_HEIGHT, MIN_VIEW_SPAN_US, TimecodeProgram,
        TimelineGeometry, TimelineHit, TimelineMarker, TimelineMessage, TimelineProgram,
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
            assert_eq!(super::ruler_step_us(&viewport, scale), step);
            assert!(viewport.time_to_x(125_000 + step) >= 96.0 * scale);
        }
        Ok(())
    }

    fn track_with_clips(count: usize) -> Track {
        let mut track = Track::new(TrackId::from("t"), TrackKind::Video, "Video");
        for index in 0..count {
            let start = index as TimeUs * 1_000_000;
            let clip = Clip::new_media(
                ClipId::from(format!("clip-{index}")),
                AssetId::from("a"),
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
            &viewport,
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
            &viewport,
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
        assert_eq!(scrub_time_us(&viewport, 1_000.0, 500.0), 2_000_000);
        assert_eq!(scrub_time_us(&viewport, 1_000.0, -50.0), 1_000_000);
        assert_eq!(scrub_time_us(&viewport, 1_000.0, 5_000.0), 3_000_000);
        Ok(())
    }

    #[test]
    fn timeline_click_drag_release_updates_shared_transport_without_messages()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let tokens =
            registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(
            1,
            Project::new(CanvasSettings::default()),
        ));
        let transport = Arc::new(Transport::new(None, None, 10_000_000));
        let controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::clone(&transport),
        );
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let cache = canvas::Cache::new();
        let playhead_transport = Arc::clone(&transport);
        let program = TimelineProgram::new(
            snapshot,
            tokens.clone(),
            &viewport,
            Arc::new(move || playhead_transport.playhead_us()),
            Arc::new(|| false),
            &cache,
        )
        .with_preview_controller(Arc::clone(&controller));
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
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
                &program, state, event, bounds, cursor,
            )
        };
        let press =
            canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
        let action = update_timeline(
            &mut state,
            &press,
            iced::mouse::Cursor::Available(Point::new(400.0, 10.0)),
        )
        .ok_or("press action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(transport.playhead_us(), 5_000_000);
        let drag = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(200.0, 10.0),
        });
        let action = update_timeline(
            &mut state,
            &drag,
            iced::mouse::Cursor::Available(Point::new(200.0, 10.0)),
        )
        .ok_or("drag action")?;
        let (message, redraw_request, status) = action.into_inner();
        assert_eq!(message, None, "cursor motion must coalesce locally");
        assert!(matches!(
            redraw_request,
            iced::window::RedrawRequest::NextFrame
        ));
        assert_eq!(status, iced::event::Status::Captured);
        let _ = update_timeline(
            &mut state,
            &canvas::Event::Mouse(iced::mouse::Event::CursorLeft),
            iced::mouse::Cursor::Unavailable,
        );
        assert!(state.pending_cursor.is_some());
        let redraw_event = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        let action = update_timeline(&mut state, &redraw_event, iced::mouse::Cursor::Unavailable)
            .ok_or("scrub redraw schedules the pending debounce")?;
        let (message, redraw_request, status) = action.into_inner();
        assert_eq!(message, None);
        assert!(matches!(redraw_request, iced::window::RedrawRequest::At(_)));
        assert_eq!(status, iced::event::Status::Ignored);
        assert_eq!(transport.playhead_us(), 2_500_000);
        let release = canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left,
        ));
        let action = update_timeline(
            &mut state,
            &release,
            iced::mouse::Cursor::Available(Point::new(600.0, 10.0)),
        )
        .ok_or("release action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(transport.playhead_us(), 7_500_000);
        assert_eq!(controller.active_edit(), None);
        let moved = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(100.0, 10.0),
        });
        assert!(
            update_timeline(
                &mut state,
                &moved,
                iced::mouse::Cursor::Available(Point::new(100.0, 10.0)),
            )
            .is_none()
        );

        let timecode = TimecodeProgram::new(tokens, Arc::new(|| 500_000), Arc::new(|| false));
        let mut timecode_state = Default::default();
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        assert!(
            <TimecodeProgram as canvas::Program<TestAction>>::update(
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
            <TimecodeProgram as canvas::Program<TestAction>>::update(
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
        let transport = Arc::new(Transport::new(None, None, 10_000_000));
        let controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::clone(&transport),
        );
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let cache = canvas::Cache::new();
        let playing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let playing_flag = Arc::clone(&playing);
        let playhead_transport = Arc::clone(&transport);
        let program = TimelineProgram::new(
            snapshot,
            tokens,
            &viewport,
            Arc::new(move || playhead_transport.playhead_us()),
            Arc::new(move || playing_flag.load(std::sync::atomic::Ordering::Acquire)),
            &cache,
        )
        .with_preview_controller(controller);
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
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
                &program,
                &mut state,
                &press,
                bounds,
                iced::mouse::Cursor::Available(Point::new(50.0, 150.0)),
            )
            .is_none()
        );
        // Press inside with non-zero origin maps absolute x - bounds.x.
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &press,
            bounds,
            iced::mouse::Cursor::Available(Point::new(500.0, 60.0)),
        )
        .ok_or("inside press action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(transport.playhead_us(), 5_000_000);
        // Drag far outside the widget vertically and to the left clamps to start.
        let drag_left = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(-400.0, 999.0),
        });
        let redraw_event = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &drag_left,
            bounds,
            iced::mouse::Cursor::Available(Point::new(-400.0, 999.0)),
        )
        .ok_or("drag left action")?;
        let (message, redraw_request, status) = action.into_inner();
        assert_eq!(message, None);
        assert!(matches!(
            redraw_request,
            iced::window::RedrawRequest::NextFrame
        ));
        assert_eq!(status, iced::event::Status::Captured);
        let _ = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &redraw_event,
            bounds,
            iced::mouse::Cursor::Unavailable,
        );
        assert_eq!(transport.playhead_us(), 0);
        // Drag past the right edge, also outside vertical bounds, clamps to end.
        let drag_right = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(2_000.0, -100.0),
        });
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &drag_right,
            bounds,
            iced::mouse::Cursor::Available(Point::new(2_000.0, -100.0)),
        )
        .ok_or("drag right action")?;
        assert_eq!(action.into_inner().0, None);
        let _ = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &redraw_event,
            bounds,
            iced::mouse::Cursor::Unavailable,
        );
        assert_eq!(transport.playhead_us(), 10_000_000);
        // Release outside bounds still uses absolute x - bounds.x and ends the drag.
        let release = canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left,
        ));
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &release,
            bounds,
            iced::mouse::Cursor::Available(Point::new(500.0, 500.0)),
        )
        .ok_or("release action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(transport.playhead_us(), 5_000_000);
        // Focus loss cancels an active scrub capture without capturing the window event.
        let _ = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &press,
            bounds,
            iced::mouse::Cursor::Available(Point::new(500.0, 150.0)),
        );
        let unfocused = canvas::Event::Window(iced::window::Event::Unfocused);
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &unfocused,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .ok_or("unfocus action")?;
        assert_eq!(action.into_inner().2, iced::event::Status::Ignored);
        assert!(!state.scrubbing);
        assert!(state.pending_cursor.is_none());
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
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
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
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
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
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
            TimelineGeometry::new(&viewport, 1.0).track_height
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
            hit_test_timeline(&project, &viewport, scale, x, y, 300.0, &locked)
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

        let scaled = TimelineGeometry::new(&viewport, 2.0);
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
        let panned_hit =
            |x: f32| hit_test_timeline(&project, &panned, 1.0, x, 50.0, 300.0, &locked);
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
            hit_test_timeline(&project, &viewport, 1.0, 50.0, 50.0, 300.0, &locked_tracks),
            TimelineHit::LockedTrack {
                track_id: &TrackId::from("t1")
            }
        );
        assert_eq!(
            hit_test_timeline(&project, &viewport, 1.0, 50.0, 10.0, 300.0, &locked_tracks),
            TimelineHit::Ruler
        );
        assert_eq!(
            hit_test_timeline(&project, &viewport, 1.0, 50.0, 128.0, 300.0, &locked_tracks),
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
        viewport: impl super::ViewportArg,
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
            razor_split_target(project, &viewport, 1.0, x, y, 300.0, &locked)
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
                &viewport,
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
                &viewport,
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
        Wheel {
            delta: iced::mouse::ScrollDelta,
            x: f32,
            width: f32,
        },
        Split {
            clip_id: ClipId,
            at_us: TimeUs,
        },
        Move {
            clip_id: ClipId,
            target_track_id: TrackId,
            timeline_start: TimeUs,
        },
        MoveClips(Vec<kerframe_core::EditCommand>),
        MoveToNewTrack {
            clip_id: ClipId,
            kind: TrackKind,
            timeline_start: TimeUs,
        },
    }

    impl TimelineMessage for TestAction {
        fn timeline_wheel(delta: iced::mouse::ScrollDelta, x: f32, width: f32) -> Option<Self> {
            Some(Self::Wheel { delta, x, width })
        }

        fn split_clip(clip_id: ClipId, at_us: TimeUs) -> Option<Self> {
            Some(Self::Split { clip_id, at_us })
        }

        fn move_clip(
            _snapshot_id: u64,
            clip_id: ClipId,
            target_track_id: TrackId,
            timeline_start: TimeUs,
        ) -> Option<Self> {
            Some(Self::Move {
                clip_id,
                target_track_id,
                timeline_start,
            })
        }

        fn move_clips(
            _snapshot_id: u64,
            _revision: u64,
            commands: Vec<kerframe_core::EditCommand>,
        ) -> Option<Self> {
            Some(Self::MoveClips(commands))
        }

        fn move_clip_to_new_track(
            _snapshot_id: u64,
            _revision: u64,
            clip_id: ClipId,
            kind: TrackKind,
            timeline_start: TimeUs,
        ) -> Option<Self> {
            Some(Self::MoveToNewTrack {
                clip_id,
                kind,
                timeline_start,
            })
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
        let transport = Arc::new(Transport::new(None, None, 10_000_000));
        let controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::clone(&transport),
        );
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
        let playhead_transport = Arc::clone(&transport);
        let razor = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            &viewport,
            Arc::new(move || playhead_transport.playhead_us()),
            Arc::new(|| false),
            &cache,
        )
        .with_tool(TimelineTool::Razor)
        .with_preview_controller(Arc::clone(&controller));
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
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(transport.playhead_us(), 1_000_000);
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &razor,
            &mut state,
            &release,
            bounds,
            cursor(bounds.x + 160.0, ruler_y),
        )
        .ok_or("ruler release action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(transport.playhead_us(), 2_000_000);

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
            iced::mouse::Interaction::Crosshair
        );
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &razor,
                &state,
                bounds,
                cursor(inside_x, ruler_y),
            ),
            iced::mouse::Interaction::ResizingHorizontally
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

        let playhead_transport = Arc::clone(&transport);
        let scrub = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            &viewport,
            Arc::new(move || playhead_transport.playhead_us()),
            Arc::new(|| false),
            &cache,
        )
        .with_preview_controller(Arc::clone(&controller));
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
            iced::mouse::Interaction::None
        );
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &scrub,
            &mut scrub_state,
            &press,
            bounds,
            cursor(inside_x, ruler_y),
        )
        .ok_or("scrub press action")?;
        let (message, _, status) = action.into_inner();
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(transport.playhead_us(), 1_000_000);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &scrub,
                &scrub_state,
                bounds,
                cursor(inside_x, inside_y),
            ),
            iced::mouse::Interaction::ResizingHorizontally
        );

        let release_action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &scrub,
            &mut scrub_state,
            &release,
            bounds,
            overlay,
        )
        .ok_or("release over overlay")?;
        let (message, _, status) = release_action.into_inner();
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(transport.playhead_us(), 1_000_000);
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

    fn move_bounds() -> Rectangle {
        Rectangle {
            x: 40.0,
            y: 30.0,
            width: 1000.0,
            height: 300.0,
        }
    }

    fn point_at(bounds: Rectangle, rel_x: f32, rel_y: f32) -> Point {
        Point::new(bounds.x + rel_x, bounds.y + rel_y)
    }

    fn move_project() -> Project {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.push_track(text_track("t1", &[("a", 1_000_000, 2_000_000)]));
        project.push_track(text_track("t2", &[]));
        project
    }

    fn move_program<'a>(
        snapshot: Arc<kerframe_core::ProjectSnapshot>,
        tokens: &crate::theme::ThemeTokens,
        viewport: impl super::ViewportArg,
        cache: &'a canvas::Cache,
        locked: &BTreeSet<TrackId>,
        markers: Vec<TimelineMarker>,
        playhead_us: TimeUs,
    ) -> TimelineProgram<'a> {
        let controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::new(Transport::new(
                None,
                None,
                timeline_end_us(snapshot.project()),
            )),
        );
        move_program_with_controller(
            snapshot,
            tokens,
            viewport,
            cache,
            locked,
            markers,
            playhead_us,
            controller,
        )
    }

    fn move_program_with_controller<'a>(
        snapshot: Arc<kerframe_core::ProjectSnapshot>,
        tokens: &crate::theme::ThemeTokens,
        viewport: impl super::ViewportArg,
        cache: &'a canvas::Cache,
        locked: &BTreeSet<TrackId>,
        markers: Vec<TimelineMarker>,
        playhead_us: TimeUs,
        controller: Arc<PreviewController>,
    ) -> TimelineProgram<'a> {
        let mut program = TimelineProgram::new(
            snapshot,
            tokens.clone(),
            viewport,
            Arc::new(move || playhead_us),
            Arc::new(|| false),
            cache,
        )
        .with_tool(TimelineTool::Move)
        .with_locked_tracks(locked)
        .with_preview_controller(controller);
        program.set_markers(markers);
        program
    }

    fn program_preview(program: &TimelineProgram<'_>) -> Option<PreviewOverride> {
        program
            .preview_controller
            .as_ref()
            .and_then(|controller| controller.preview_override())
    }

    fn assert_move_preview(program: &TimelineProgram<'_>, expected: &PreviewOverride) {
        assert_eq!(program_preview(program).as_ref(), Some(expected));
    }

    fn assert_no_move_preview(program: &TimelineProgram<'_>) {
        assert_eq!(program_preview(program), None);
    }

    fn test_update(
        program: &TimelineProgram<'_>,
        state: &mut super::TimelineState,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<(Option<TestAction>, iced::event::Status)> {
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            program, state, event, bounds, cursor,
        )?;
        let (message, _, status) = action.into_inner();
        Some((message, status))
    }

    fn move_mouse(
        program: &TimelineProgram<'_>,
        state: &mut super::TimelineState,
        event: iced::mouse::Event,
        bounds: Rectangle,
        point: Point,
    ) -> Option<(Option<TestAction>, iced::event::Status)> {
        test_update(
            program,
            state,
            &canvas::Event::Mouse(event),
            bounds,
            iced::mouse::Cursor::Available(point),
        )
    }

    fn move_press(
        program: &TimelineProgram<'_>,
        state: &mut super::TimelineState,
        bounds: Rectangle,
        point: Point,
    ) -> Option<(Option<TestAction>, iced::event::Status)> {
        move_mouse(
            program,
            state,
            iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left),
            bounds,
            point,
        )
    }

    fn move_move(
        program: &TimelineProgram<'_>,
        state: &mut super::TimelineState,
        bounds: Rectangle,
        point: Point,
    ) -> Option<(Option<TestAction>, iced::event::Status)> {
        let cursor_action = move_mouse(
            program,
            state,
            iced::mouse::Event::CursorMoved { position: point },
            bounds,
            point,
        )?;
        assert_eq!(
            cursor_action.0, None,
            "CursorMoved must not publish drag/snap messages before RedrawRequested"
        );
        if cursor_action.1 != iced::event::Status::Captured {
            return Some(cursor_action);
        }
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        test_update(
            program,
            state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Available(point),
        )
        .or(Some((None, iced::event::Status::Ignored)))
    }

    fn move_release(
        program: &TimelineProgram<'_>,
        state: &mut super::TimelineState,
        bounds: Rectangle,
        point: Point,
    ) -> Option<(Option<TestAction>, iced::event::Status)> {
        move_mouse(
            program,
            state,
            iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left),
            bounds,
            point,
        )
    }

    #[test]
    fn pending_cursor_coalesces_high_rate_moves_into_one_redraw_pass()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let locked = BTreeSet::new();
        let program = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            0,
        );
        let bounds = move_bounds();
        let mut state = super::TimelineState::default();
        let press_point = point_at(bounds, 120.0, 50.0);
        move_press(&program, &mut state, bounds, press_point).ok_or("press")?;
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        for step in 0..100 {
            let x = 130.0 + step as f32 * 1.5;
            let point = point_at(bounds, x, 50.0);
            let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
                &program,
                &mut state,
                &canvas::Event::Mouse(iced::mouse::Event::CursorMoved { position: point }),
                bounds,
                iced::mouse::Cursor::Available(point),
            )
            .ok_or("cursor move action")?;
            let (message, redraw_request, status) = action.into_inner();
            assert_eq!(message, None, "no message on pointer move {step}");
            assert!(matches!(
                redraw_request,
                iced::window::RedrawRequest::NextFrame
            ));
            assert_eq!(status, iced::event::Status::Captured);
        }
        let last = point_at(bounds, 130.0 + 99.0 * 1.5, 50.0);
        assert_eq!(state.pending_cursor, Some(last));
        assert!(
            state
                .clip_drag
                .as_ref()
                .is_some_and(|drag| drag.candidate.is_none()),
            "drag math is deferred until RedrawRequested"
        );
        assert!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
                &program,
                &mut state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Available(last),
            )
            .is_none()
        );
        assert_eq!(
            program_preview(&program).map(|preview| preview.timeline_start),
            Some(2_585_000)
        );
        assert!(state.pending_cursor.is_none());
        assert!(
            state
                .clip_drag
                .as_ref()
                .and_then(|drag| drag.candidate.as_ref())
                .is_some()
        );
        let (release_message, _) =
            move_release(&program, &mut state, bounds, last).ok_or("release")?;
        assert!(matches!(release_message, Some(TestAction::Move { .. })));
        move_press(&program, &mut state, bounds, press_point).ok_or("quick press")?;
        move_mouse(
            &program,
            &mut state,
            iced::mouse::Event::CursorMoved { position: last },
            bounds,
            last,
        )
        .ok_or("quick move")?;
        let (quick, _) = test_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
                iced::mouse::Button::Left,
            )),
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .ok_or("quick release")?;
        assert_eq!(quick, release_message);
        assert!(state.pending_cursor.is_none());
        Ok(())
    }

    #[test]
    fn move_tool_threshold_grab_offset_and_release_emit_single_move_action()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let locked = BTreeSet::new();
        let program = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            0,
        );
        let bounds = move_bounds();
        let mut state = super::TimelineState::default();
        let press_point = point_at(bounds, 120.0, 50.0);
        let (message, status) =
            move_press(&program, &mut state, bounds, press_point).ok_or("move press action")?;
        assert_eq!(message, None, "press only arms the drag gesture");
        assert_eq!(status, iced::event::Status::Captured);
        assert!(
            state
                .clip_drag
                .as_ref()
                .is_some_and(|drag| drag.candidate.is_none())
        );

        let (message, status) =
            move_move(&program, &mut state, bounds, point_at(bounds, 123.0, 50.0))
                .ok_or("below-threshold move action")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(
            state
                .clip_drag
                .as_ref()
                .is_some_and(|drag| drag.candidate.is_none()),
            "movement within the click threshold must not start a drag"
        );
        let (message, status) =
            move_release(&program, &mut state, bounds, point_at(bounds, 123.0, 50.0))
                .ok_or("below-threshold release action")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert!(state.clip_drag.is_none());

        let _ = move_press(&program, &mut state, bounds, press_point).ok_or("second press")?;
        let (message, status) =
            move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 50.0))
                .ok_or("active drag move action")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert_move_preview(
            &program,
            &PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                trim: None,
                clip_id: ClipId::from("a"),
                source_start: 1_000_000,
                target_track_id: TrackId::from("t1"),
                timeline_start: 2_900_000,
            },
        );
        let drag = state.clip_drag.as_ref().ok_or("active drag state")?;
        let candidate = drag.candidate.as_ref().ok_or("move candidate")?;
        assert_eq!(candidate.timeline_start, 2_900_000);
        assert!(candidate.validity.is_valid());
        assert!(candidate.snap.is_none());

        let (message, status) =
            move_release(&program, &mut state, bounds, point_at(bounds, 310.0, 50.0))
                .ok_or("move release action")?;
        assert_eq!(
            message,
            Some(TestAction::Move {
                clip_id: ClipId::from("a"),
                target_track_id: TrackId::from("t1"),
                timeline_start: 2_900_000,
            })
        );
        assert_eq!(status, iced::event::Status::Captured);
        assert!(state.clip_drag.is_none());
        assert!(
            move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 50.0)).is_none(),
            "events after release must not restart the drag"
        );
        Ok(())
    }

    #[test]
    fn move_tool_handles_zoom_pan_origin_ui_scale_and_track_switching()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut tokens = tokens_for_timeline()?;
        tokens.ui_scale = 2.0;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(1_000_000, 5_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let locked = BTreeSet::new();
        let program = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            0,
        );
        let bounds = Rectangle {
            x: 100.0,
            y: 50.0,
            width: 1000.0,
            height: 400.0,
        };
        let mut state = super::TimelineState::default();
        let press_point = point_at(bounds, 250.0, 100.0);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &program,
                &state,
                bounds,
                iced::mouse::Cursor::Available(press_point),
            ),
            iced::mouse::Interaction::None
        );
        let (message, _) =
            move_press(&program, &mut state, bounds, press_point).ok_or("scaled press")?;
        assert_eq!(message, None);
        let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 255.0, 100.0))
            .ok_or("scaled small move")?;
        assert_eq!(
            message, None,
            "5px movement is below the 4px * ui_scale=2 threshold"
        );
        let (message, status) =
            move_move(&program, &mut state, bounds, point_at(bounds, 750.0, 200.0))
                .ok_or("cross-track move")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert_move_preview(
            &program,
            &PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                trim: None,
                clip_id: ClipId::from("a"),
                source_start: 1_000_000,
                target_track_id: TrackId::from("t2"),
                timeline_start: 3_000_000,
            },
        );
        let drag = state.clip_drag.as_ref().ok_or("scaled drag state")?;
        let candidate = drag.candidate.as_ref().ok_or("scaled candidate")?;
        assert_eq!(candidate.target_track_index, Some(1));
        assert_eq!(candidate.timeline_start, 3_000_000);
        assert!(candidate.validity.is_valid());
        let (message, _) =
            move_release(&program, &mut state, bounds, point_at(bounds, 750.0, 200.0))
                .ok_or("cross-track release")?;
        assert_eq!(
            message,
            Some(TestAction::Move {
                clip_id: ClipId::from("a"),
                target_track_id: TrackId::from("t2"),
                timeline_start: 3_000_000,
            })
        );
        Ok(())
    }

    fn snap_project() -> Project {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.push_track(text_track(
            "t1",
            &[("drag", 0, 2_000_000), ("other", 4_000_000, 1_000_000)],
        ));
        project
    }

    fn keyed_project() -> Result<Project, Box<dyn std::error::Error>> {
        let mut project = snap_project();
        let mut keyed = Clip::new_text(
            ClipId::from("keyed"),
            TextClipData::plain("keyed"),
            6_000_000,
            2_000_000,
        );
        keyed.transform.position = Animated::Keyframed(vec![
            Keyframe::new(500_000, Vec2::new(0.0, 0.0), Interpolation::Linear),
            Keyframe::new(1_500_000, Vec2::new(1.0, 0.0), Interpolation::Linear),
        ]);
        let mut track = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "t2");
        track.clips.push(Arc::new(keyed));
        project.timeline.tracks.push(Arc::new(track));
        Ok(project)
    }

    #[test]
    fn move_snap_keeps_zero_with_playhead_and_end_marker_nearby()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let cache = canvas::Cache::new();
        let bounds = move_bounds();
        let program = move_program(
            Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project())),
            &tokens,
            TimelineViewport::new(0, 10_000_000, bounds.width)?,
            &cache,
            &BTreeSet::new(),
            vec![TimelineMarker {
                time_us: 2_040_000,
                label: "end".into(),
            }],
            50_000,
        );
        for x in [1.0, 80.0, 81.0] {
            let mut state = super::TimelineState::default();
            move_press(&program, &mut state, bounds, point_at(bounds, 180.0, 50.0))
                .ok_or("press")?;
            let at = point_at(bounds, x, 50.0);
            move_move(&program, &mut state, bounds, at).ok_or("drag")?;
            let (message, _) = move_release(&program, &mut state, bounds, at).ok_or("release")?;
            assert!(
                matches!(
                    message,
                    Some(TestAction::Move {
                        timeline_start: 0,
                        ..
                    })
                ),
                "{message:?} at {x}"
            );
        }
        Ok(())
    }

    #[test]
    fn move_snap_prefers_free_side_of_neighbor_for_short_clips()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let cache = canvas::Cache::new();
        let bounds = move_bounds();
        for cross_track in [false, true] {
            let mut project = Project::new(CanvasSettings::default());
            let mut source = vec![("a", 1_000_000, 40_000)];
            let neighbor = ("b", 2_000_000, 1_000_000);
            if !cross_track {
                source.push(neighbor);
            }
            project.push_track(text_track("t1", &source));
            if cross_track {
                project.push_track(text_track("t2", &[neighbor]));
            }
            let program = move_program(
                Arc::new(kerframe_core::ProjectSnapshot::new(1, project)),
                &tokens,
                TimelineViewport::new(0, 10_000_000, bounds.width)?,
                &cache,
                &BTreeSet::new(),
                vec![],
                0,
            );
            for (x, expected) in [
                (200.0, 1_960_000),
                (202.0, 1_960_000),
                (298.0, 3_000_000),
                (300.0, 3_000_000),
            ] {
                let mut state = super::TimelineState::default();
                move_press(&program, &mut state, bounds, point_at(bounds, 102.0, 50.0))
                    .ok_or("press")?;
                let at = point_at(bounds, x, if cross_track { 106.0 } else { 50.0 });
                move_move(&program, &mut state, bounds, at).ok_or("drag")?;
                let (message, _) =
                    move_release(&program, &mut state, bounds, at).ok_or("release")?;
                assert!(
                    matches!(message, Some(TestAction::Move { timeline_start, .. }) if timeline_start == expected),
                    "{message:?} at {x}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn clip_move_snaps_both_edges_playhead_markers_keyframes_and_pixel_radius()
    -> Result<(), Box<dyn std::error::Error>> {
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let project = snap_project();
        let id = ClipId::from("drag");
        let threshold_radius = super::move_drag::SNAP_RADIUS_PX;
        let target = text_track("empty", &[]);
        let snap = |project: &Project,
                    markers: &[TimelineMarker],
                    playhead: TimeUs,
                    proposed: TimeUs,
                    duration: TimeUs,
                    radius: f32,
                    scale: f32| {
            super::move_drag::snap_clip_move_start(
                project,
                &target,
                markers,
                playhead,
                &id,
                i128::from(proposed),
                duration,
                radius,
                &viewport,
                scale,
            )
        };

        let (start, snap_info) = snap(&project, &[], 0, 3_940_000, 500_000, threshold_radius, 1.0);
        assert_eq!(start, 4_000_000);
        assert_eq!(snap_info.map(|snap| snap.time_us), Some(4_000_000));

        let (start, snap_info) = snap(&project, &[], 0, 3_550_000, 500_000, threshold_radius, 1.0);
        assert_eq!(start, 3_500_000, "end edge snaps to the other clip start");
        assert_eq!(snap_info.map(|snap| snap.time_us), Some(4_000_000));

        let (start, snap_info) = snap(&project, &[], 0, 3_900_000, 500_000, threshold_radius, 1.0);
        assert_eq!(start, 3_900_000, "outside pixel radius keeps raw position");
        assert!(snap_info.is_none());

        let (start, snap_info) = snap(
            &project,
            &[],
            1_000_000,
            1_060_000,
            200_000,
            threshold_radius,
            1.0,
        );
        assert_eq!(start, 1_000_000, "start edge snaps to playhead");
        assert_eq!(snap_info.map(|snap| snap.time_us), Some(1_000_000));

        let markers = vec![TimelineMarker {
            time_us: 2_500_000,
            label: "marker".to_owned(),
        }];
        let (start, snap_info) = snap(
            &project,
            &markers,
            0,
            2_460_000,
            100_000,
            threshold_radius,
            1.0,
        );
        assert_eq!(start, 2_500_000, "marker is a snap target");
        assert_eq!(snap_info.map(|snap| snap.time_us), Some(2_500_000));

        let keyed = keyed_project()?;
        let (start, snap_info) = snap(&keyed, &[], 0, 6_460_000, 100_000, threshold_radius, 1.0);
        assert_eq!(start, 6_500_000, "other clip keyframe is a snap target");
        assert_eq!(snap_info.map(|snap| snap.time_us), Some(6_500_000));

        let mut bare = Project::new(CanvasSettings::default());
        let mut own_clip = Clip::new_text(
            ClipId::from("drag"),
            TextClipData::plain("drag"),
            0,
            2_000_000,
        );
        own_clip.transform.position = Animated::Keyframed(vec![Keyframe::new(
            1_500_000,
            Vec2::new(0.0, 0.0),
            Interpolation::Linear,
        )]);
        let mut own_track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "t1");
        own_track.clips.push(Arc::new(own_clip));
        bare.push_track(own_track);
        let (start, snap_info) = snap(&bare, &[], 0, 1_980_000, 100_000, threshold_radius, 1.0);
        assert_eq!(
            start, 1_980_000,
            "dragged clip must not self-snap to its old end"
        );
        assert!(snap_info.is_none());
        let (start, snap_info) = snap(&bare, &[], 0, 1_470_000, 100_000, threshold_radius, 1.0);
        assert_eq!(
            start, 1_470_000,
            "dragged clip must not self-snap to its own keyframe"
        );
        assert!(snap_info.is_none());

        let (start, snap_info) = snap(
            &bare,
            &[],
            8_000_000,
            -500_000,
            500_000,
            threshold_radius,
            1.0,
        );
        assert_eq!(start, 0, "negative proposed start clamps to zero");
        assert!(snap_info.is_none());
        let max_start = TimeUs::MAX - 1_000_000;
        let (start, snap_info) = snap(
            &bare,
            &[],
            8_000_000,
            TimeUs::MAX,
            1_000_000,
            threshold_radius,
            1.0,
        );
        assert_eq!(
            start, max_start,
            "overflow start clamps below TimeUs::MAX - duration"
        );
        assert!(snap_info.is_none());
        assert_eq!(start.checked_add(1_000_000), Some(TimeUs::MAX));
        let (start, snap_info) = snap(
            &bare,
            &[],
            TimeUs::MAX,
            max_start - 50_000,
            1_000_000,
            threshold_radius,
            1.0,
        );
        assert_eq!(
            start, max_start,
            "end snap to playhead near TimeUs::MAX stays valid"
        );
        assert_eq!(snap_info.map(|snap| snap.time_us), Some(TimeUs::MAX));

        let (_, scaled_small) = snap(&project, &[], 0, 3_900_000, 500_000, threshold_radius, 0.5);
        assert!(
            scaled_small.is_none(),
            "half ui_scale halves the pixel radius"
        );
        let (start, scaled_large) =
            snap(&project, &[], 0, 3_900_000, 500_000, threshold_radius, 2.0);
        assert_eq!(start, 4_000_000, "double ui_scale doubles the pixel radius");
        assert!(scaled_large.is_some());
        Ok(())
    }

    #[test]
    fn move_tool_snaps_to_marker_shows_candidate_and_clears_on_noop()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let locked = BTreeSet::new();
        let program = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            vec![TimelineMarker {
                time_us: 2_000_000,
                label: "marker".to_owned(),
            }],
            0,
        );
        let bounds = move_bounds();
        let mut state = super::TimelineState::default();
        let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
            .ok_or("marker press")?;
        let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 212.0, 50.0))
            .ok_or("marker move")?;
        assert_eq!(message, None);
        assert_move_preview(
            &program,
            &PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                trim: None,
                clip_id: ClipId::from("a"),
                source_start: 1_000_000,
                target_track_id: TrackId::from("t1"),
                timeline_start: 2_000_000,
            },
        );
        let drag = state.clip_drag.as_ref().ok_or("marker drag")?;
        let candidate = drag.candidate.as_ref().ok_or("marker candidate")?;
        assert_eq!(candidate.timeline_start, 2_000_000);
        assert_eq!(candidate.snap.map(|snap| snap.time_us), Some(2_000_000));

        let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
            .ok_or("return to original move")?;
        assert_eq!(message, None);
        assert_no_move_preview(&program);
        let (message, status) =
            move_release(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
                .ok_or("noop release")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_no_move_preview(&program);
        assert!(state.clip_drag.is_none());
        Ok(())
    }

    #[test]
    fn release_preserves_displayed_snap_when_clock_and_window_change()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::new(Transport::new(None, None, 10_000_000)),
        );
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let program = move_program_with_controller(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &BTreeSet::new(),
            Vec::new(),
            3_300_000,
            Arc::clone(&controller),
        );
        let after = move_program_with_controller(
            snapshot,
            &tokens,
            &viewport,
            &cache,
            &BTreeSet::new(),
            Vec::new(),
            4_100_000,
            controller,
        );
        let bounds = move_bounds();
        let press = point_at(bounds, 150.0, 50.0);
        let moved = point_at(bounds, 383.0, 50.0);
        for width in [1000.0, 1200.0] {
            let mut state = super::TimelineState::default();
            move_press(&program, &mut state, bounds, press).ok_or("press")?;
            let (preview, _) = move_move(&program, &mut state, bounds, moved).ok_or("drag")?;
            assert_eq!(preview, None);
            assert_eq!(
                program_preview(&program).map(|preview| preview.timeline_start),
                Some(3_300_000)
            );
            let (message, _) =
                move_release(&after, &mut state, Rectangle { width, ..bounds }, moved)
                    .ok_or("release")?;
            assert!(matches!(
                message,
                Some(TestAction::Move {
                    timeline_start: 3_300_000,
                    ..
                })
            ));
        }
        Ok(())
    }

    #[test]
    fn return_to_origin_and_drop_below_tracks_do_not_move_clip()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let program = move_program(
            snapshot,
            &tokens,
            &viewport,
            &cache,
            &BTreeSet::new(),
            Vec::new(),
            1_030_000,
        );
        let bounds = move_bounds();
        let press = point_at(bounds, 150.0, 50.0);
        for dest in [press, point_at(bounds, 350.0, 200.0)] {
            let mut state = super::TimelineState::default();
            move_press(&program, &mut state, bounds, press).ok_or("press")?;
            move_move(&program, &mut state, bounds, point_at(bounds, 350.0, 106.0))
                .ok_or("drag")?;
            let (preview, _) = move_move(&program, &mut state, bounds, dest).ok_or("return")?;
            assert_eq!(preview, None);
            assert_no_move_preview(&program);
            let (message, _) = move_release(&program, &mut state, bounds, dest).ok_or("release")?;
            assert_eq!(message, None);
            assert_no_move_preview(&program);
        }
        Ok(())
    }

    #[test]
    fn move_tool_cancels_on_escape_unfocus_outside_and_stale_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let locked = BTreeSet::new();
        let program = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            0,
        );
        let bounds = move_bounds();
        let mut state = super::TimelineState::default();
        let active_point = point_at(bounds, 310.0, 50.0);
        let press_point = point_at(bounds, 120.0, 50.0);
        let activate = |state: &mut super::TimelineState| {
            let _ = move_press(&program, state, bounds, press_point);
            let result = move_move(&program, state, bounds, active_point);
            assert_eq!(result, Some((None, iced::event::Status::Ignored)));
            assert!(program_preview(&program).is_some());
        };

        activate(&mut state);
        let escape = canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
            location: iced::keyboard::Location::Standard,
            modifiers: iced::keyboard::Modifiers::NONE,
            text: None,
            repeat: false,
        });
        let (message, status) = test_update(
            &program,
            &mut state,
            &escape,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .ok_or("escape cancel action")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_no_move_preview(&program);
        assert!(state.clip_drag.is_none());
        assert!(move_release(&program, &mut state, bounds, active_point).is_none());

        move_press(&program, &mut state, bounds, press_point).ok_or("arm drag")?;
        assert_eq!(
            test_update(
                &program,
                &mut state,
                &escape,
                bounds,
                iced::mouse::Cursor::Unavailable
            ),
            Some((None, iced::event::Status::Captured))
        );

        activate(&mut state);
        let unfocused = canvas::Event::Window(iced::window::Event::Unfocused);
        let (message, status) = test_update(
            &program,
            &mut state,
            &unfocused,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .ok_or("unfocus cancel action")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert_no_move_preview(&program);
        assert!(state.clip_drag.is_none());

        activate(&mut state);
        state.pending_cursor = Some(active_point);
        let (message, status) = test_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(iced::mouse::Event::CursorLeft),
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .ok_or("cursor left move")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(program_preview(&program).is_some());
        assert!(state.has_clip_drag(), "CursorLeft must not cancel a drag");
        assert_eq!(
            test_update(
                &program,
                &mut state,
                &escape,
                bounds,
                iced::mouse::Cursor::Unavailable
            ),
            Some((None, iced::event::Status::Captured))
        );
        assert_no_move_preview(&program);
        assert!(!state.has_clip_drag());

        activate(&mut state);
        let outside = Point::new(bounds.x + bounds.width + 5.0, bounds.y + 50.0);
        let (message, status) =
            move_move(&program, &mut state, bounds, outside).ok_or("outside clamped move")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(
            program_preview(&program).is_some(),
            "outside movement clamps to canvas bounds instead of cancelling"
        );
        assert!(state.has_clip_drag());
        assert_eq!(
            test_update(
                &program,
                &mut state,
                &escape,
                bounds,
                iced::mouse::Cursor::Unavailable
            ),
            Some((None, iced::event::Status::Captured))
        );
        assert_no_move_preview(&program);
        assert!(!state.has_clip_drag());

        activate(&mut state);
        let (message, status) = move_release(
            &program,
            &mut state,
            bounds,
            Point::new(bounds.x - 10.0, bounds.y + 50.0),
        )
        .ok_or("outside release action")?;
        assert_eq!(
            message,
            Some(TestAction::Move {
                clip_id: ClipId::from("a"),
                target_track_id: TrackId::from("t1"),
                timeline_start: 0,
            })
        );
        assert_eq!(status, iced::event::Status::Captured);
        assert!(!state.has_clip_drag());

        activate(&mut state);
        let switched = Arc::new(kerframe_core::ProjectSnapshot::new(
            snapshot.revision(),
            snapshot.project().clone(),
        ));
        let shared_controller = Arc::clone(
            program
                .preview_controller
                .as_ref()
                .ok_or("program controller")?,
        );
        shared_controller.on_project_changed(Arc::clone(&switched));
        let stale_program = move_program_with_controller(
            switched,
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            0,
            Arc::clone(&shared_controller),
        );
        let (message, status) = move_move(&stale_program, &mut state, bounds, active_point)
            .ok_or("stale move cancel action")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert_no_move_preview(&stale_program);
        assert!(state.clip_drag.is_none());
        assert!(move_release(&stale_program, &mut state, bounds, active_point).is_none());

        move_press(&stale_program, &mut state, bounds, press_point).ok_or("fresh press")?;
        let (message, status) =
            move_move(&stale_program, &mut state, bounds, active_point).ok_or("fresh drag")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(program_preview(&stale_program).is_some());
        let final_snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(
            snapshot.revision(),
            snapshot.project().clone(),
        ));
        shared_controller.on_project_changed(Arc::clone(&final_snapshot));
        let final_program = move_program_with_controller(
            final_snapshot,
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            0,
            shared_controller,
        );
        let (message, status) = move_release(&final_program, &mut state, bounds, active_point)
            .ok_or("stale release cancel action")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_no_move_preview(&final_program);
        assert!(
            !matches!(message, Some(TestAction::Move { .. })),
            "stale release must never emit a move transaction"
        );
        Ok(())
    }

    #[test]
    fn move_tool_rejects_locked_tracks_without_emitting_move()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let bounds = move_bounds();
        let mut state = super::TimelineState::default();

        let mut locked = BTreeSet::new();
        locked.insert(TrackId::from("t1"));
        let locked_source = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            0,
        );
        let clip_point = point_at(bounds, 120.0, 50.0);
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                &locked_source,
                &state,
                bounds,
                iced::mouse::Cursor::Available(clip_point),
            ),
            iced::mouse::Interaction::NotAllowed
        );
        let (message, status) = move_press(&locked_source, &mut state, bounds, clip_point)
            .ok_or("locked source press")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert!(state.clip_drag.is_none());

        locked.clear();
        locked.insert(TrackId::from("t2"));
        let locked_target = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            2_930_000,
        );
        let _ = move_press(
            &locked_target,
            &mut state,
            bounds,
            point_at(bounds, 120.0, 50.0),
        )
        .ok_or("target press")?;
        let (message, status) = move_move(
            &locked_target,
            &mut state,
            bounds,
            point_at(bounds, 310.0, 106.0),
        )
        .ok_or("locked target move")?;
        let candidate = state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .ok_or("candidate")?;
        assert_eq!(candidate.snap, None);
        assert_eq!(candidate.timeline_start, 2_900_000);
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Ignored);
        assert_no_move_preview(&locked_target);
        let drag = state.clip_drag.as_ref().ok_or("locked target drag")?;
        assert_eq!(
            drag.candidate.as_ref().map(|candidate| candidate.validity),
            Some(super::move_drag::ClipMoveValidity::Locked)
        );
        let (message, _) = move_release(
            &locked_target,
            &mut state,
            bounds,
            point_at(bounds, 310.0, 106.0),
        )
        .ok_or("locked target release")?;
        assert_eq!(message, None);
        assert!(!matches!(message, Some(TestAction::Move { .. })));
        Ok(())
    }

    #[test]
    fn move_tool_rejects_incompatible_and_overlapping_tracks_and_checks_media_compatibility()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.push_track(text_track(
            "t1",
            &[("a", 1_000_000, 2_000_000), ("b", 5_000_000, 1_000_000)],
        ));
        project.push_track(text_track("t2", &[("c", 4_000_000, 1_000_000)]));
        project.push_track(Track::new(TrackId::from("t3"), TrackKind::Video, "Video"));
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, project));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let locked = BTreeSet::new();
        let bounds = move_bounds();
        let program = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            2_930_000,
        );
        let mut state = super::TimelineState::default();

        let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
            .ok_or("incompatible press")?;
        let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 160.0))
            .ok_or("incompatible move")?;
        let candidate = state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .ok_or("candidate")?;
        assert_eq!(candidate.snap, None);
        assert_eq!(candidate.timeline_start, 2_900_000);
        assert_eq!(message, None);
        assert_no_move_preview(&program);
        assert_eq!(
            state
                .clip_drag
                .as_ref()
                .and_then(|drag| drag.candidate.as_ref())
                .map(|candidate| candidate.validity),
            Some(super::move_drag::ClipMoveValidity::Incompatible)
        );
        let (message, _) =
            move_release(&program, &mut state, bounds, point_at(bounds, 310.0, 160.0))
                .ok_or("incompatible release")?;
        assert_eq!(message, None);
        assert_no_move_preview(&program);
        assert!(!matches!(message, Some(TestAction::Move { .. })));

        let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
            .ok_or("overlap press")?;
        let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 106.0))
            .ok_or("overlap move")?;
        assert_eq!(message, None);
        assert_move_preview(
            &program,
            &PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                trim: None,
                clip_id: ClipId::from("a"),
                source_start: 1_000_000,
                target_track_id: TrackId::from("t2"),
                timeline_start: 2_900_000,
            },
        );
        assert_eq!(
            state
                .clip_drag
                .as_ref()
                .and_then(|drag| drag.candidate.as_ref())
                .map(|candidate| candidate.validity),
            Some(super::move_drag::ClipMoveValidity::Overwrite)
        );
        let (message, _) =
            move_release(&program, &mut state, bounds, point_at(bounds, 310.0, 106.0))
                .ok_or("overlap release")?;
        assert!(matches!(
            message,
            Some(TestAction::MoveClips(commands))
                if matches!(commands.as_slice(), [
                    kerframe_core::EditCommand::RemoveClip { .. },
                    kerframe_core::EditCommand::OverwriteClip { .. }
                ])
        ));
        assert_no_move_preview(&program);

        let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
            .ok_or("same-track overlap press")?;
        let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 470.0, 50.0))
            .ok_or("same-track overlap move")?;
        assert_eq!(message, None);
        assert_move_preview(
            &program,
            &PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                trim: None,
                clip_id: ClipId::from("a"),
                source_start: 1_000_000,
                target_track_id: TrackId::from("t1"),
                timeline_start: 4_500_000,
            },
        );
        assert_eq!(
            state
                .clip_drag
                .as_ref()
                .and_then(|drag| drag.candidate.as_ref())
                .map(|candidate| candidate.validity),
            Some(super::move_drag::ClipMoveValidity::Overwrite)
        );
        let (message, _) =
            move_release(&program, &mut state, bounds, point_at(bounds, 470.0, 50.0))
                .ok_or("same-track overlap release")?;
        assert!(matches!(
            message,
            Some(TestAction::MoveClips(commands))
                if matches!(commands.as_slice(), [
                    kerframe_core::EditCommand::RemoveClip { .. },
                    kerframe_core::EditCommand::OverwriteClip { .. }
                ])
        ));

        let video_meta = AssetMetadata {
            duration_us: 10_000_000,
            width: 320,
            height: 180,
            audio_streams: vec![kerframe_core::AudioStreamInfo {
                stream_index: 0,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        };
        let mut compat_project = Project::new(CanvasSettings::default());
        compat_project.assets.insert(
            AssetId::from("video"),
            Arc::new(Asset::new(
                AssetId::from("video"),
                AssetKind::Video,
                "v.mp4",
                "",
                video_meta.clone(),
            )),
        );
        compat_project.assets.insert(
            AssetId::from("audio"),
            Arc::new(Asset::new(
                AssetId::from("audio"),
                AssetKind::Audio,
                "a.wav",
                "",
                video_meta,
            )),
        );
        compat_project.assets.insert(
            AssetId::from("image"),
            Arc::new(Asset::new(
                AssetId::from("image"),
                AssetKind::Image,
                "i.png",
                "",
                AssetMetadata {
                    width: 320,
                    height: 180,
                    ..AssetMetadata::default()
                },
            )),
        );
        let video_clip = Clip::new_media(
            ClipId::from("video-clip"),
            AssetId::from("video"),
            0,
            0,
            1_000_000,
        );
        let audio_clip = Clip::new_media(
            ClipId::from("audio-clip"),
            AssetId::from("audio"),
            0,
            0,
            1_000_000,
        );
        let image_clip = Clip::new_media(
            ClipId::from("image-clip"),
            AssetId::from("image"),
            0,
            0,
            1_000_000,
        );
        let text_clip = Clip::new_text(
            ClipId::from("text-clip"),
            TextClipData::plain("text"),
            0,
            1_000_000,
        );
        use super::move_drag::clip_compatible_with_track;
        assert!(clip_compatible_with_track(
            &compat_project,
            &video_clip,
            TrackKind::Video
        ));
        assert!(!clip_compatible_with_track(
            &compat_project,
            &video_clip,
            TrackKind::OverlayText
        ));
        assert!(!clip_compatible_with_track(
            &compat_project,
            &image_clip,
            TrackKind::OverlayText
        ));
        assert!(clip_compatible_with_track(
            &compat_project,
            &video_clip,
            TrackKind::Audio
        ));
        assert!(clip_compatible_with_track(
            &compat_project,
            &audio_clip,
            TrackKind::Audio
        ));
        assert!(!clip_compatible_with_track(
            &compat_project,
            &audio_clip,
            TrackKind::Video
        ));
        assert!(clip_compatible_with_track(
            &compat_project,
            &image_clip,
            TrackKind::Video
        ));
        assert!(!clip_compatible_with_track(
            &compat_project,
            &image_clip,
            TrackKind::Audio
        ));
        assert!(clip_compatible_with_track(
            &compat_project,
            &text_clip,
            TrackKind::OverlayText
        ));
        assert!(!clip_compatible_with_track(
            &compat_project,
            &text_clip,
            TrackKind::Video
        ));
        assert!(!clip_compatible_with_track(
            &compat_project,
            &text_clip,
            TrackKind::Audio
        ));
        Ok(())
    }

    #[test]
    fn link_badge_requires_at_least_two_group_members() -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings::default());
        let mut single = text_clip("single", 0, 1_000_000);
        Arc::make_mut(&mut single).link_group = Some("orphan".into());
        project.push_track(Track {
            clips: vec![Arc::clone(&single)],
            ..Track::new(TrackId::from("t1"), TrackKind::OverlayText, "t1")
        });
        assert!(!super::clip_badge_text(&project, &single, &BTreeSet::new()).contains("link"));
        let mut paired = (*single).clone();
        paired.id = ClipId::from("pair");
        let mut second = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "t2");
        second.push_clip(paired);
        project.push_track(second);
        assert!(super::clip_badge_text(&project, &single, &BTreeSet::new()).contains("link"));
        Ok(())
    }

    #[test]
    fn move_to_new_track_requires_dragging_beyond_top_or_bottom_edge()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let program = move_program(
            snapshot,
            &tokens,
            &viewport,
            &cache,
            &BTreeSet::new(),
            Vec::new(),
            0,
        );
        let bounds = move_bounds();
        let mut state = super::TimelineState::default();
        let press = point_at(bounds, 120.0, 50.0);
        move_press(&program, &mut state, bounds, press).ok_or("press")?;
        let above = point_at(bounds, 130.0, 5.0);
        move_move(&program, &mut state, bounds, above).ok_or("top move")?;
        let candidate = state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .ok_or("candidate")?;
        assert_eq!(
            candidate.validity,
            super::move_drag::ClipMoveValidity::NewTrack
        );
        assert_eq!(candidate.new_track_kind, Some(TrackKind::OverlayText));
        let (message, _) = move_release(&program, &mut state, bounds, above).ok_or("release")?;
        assert!(matches!(
            message,
            Some(TestAction::MoveToNewTrack {
                kind: TrackKind::OverlayText,
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn move_overlay_draws_overwrite_hatch_and_new_track_ghost()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::renderer::Headless;
        let tokens = tokens_for_timeline()?;
        let mut project = move_project();
        Arc::make_mut(&mut project.timeline.tracks[0])
            .clips
            .push(text_clip("b", 7_000_000, 1_000_000));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let size = iced::Size::new(1000.0, 300.0);
        let renderer = pollster::block_on(iced::Renderer::new(
            crate::fonts::GEIST,
            iced::Pixels(14.0),
            Some("tiny-skia"),
        ))
        .ok_or("renderer")?;
        let clip = &project.timeline.tracks[0].clips[0];
        let drag = super::ClipDrag {
            base_revision: 1,
            base_identity: 1,
            edit: None,
            duplicate: false,
            clip_id: clip.id.clone(),
            source_track_id: TrackId::from("t1"),
            source_track_index: 0,
            source_track_kind: TrackKind::OverlayText,
            source_start: clip.timeline_start,
            duration: clip.duration,
            grab_offset_us: 0,
            press_x: 0.0,
            press_y: 0.0,
            clip_is_text: true,
            last_position: Point::ORIGIN,
            candidate: None,
        };
        let overwrite = super::ClipMoveCandidate {
            target_track_index: Some(0),
            target_track_id: Some(TrackId::from("t1")),
            new_track_kind: None,
            timeline_start: 7_000_000,
            snap: None,
            validity: super::move_drag::ClipMoveValidity::Overwrite,
        };
        let mut frame = canvas::Frame::new(&renderer, size);
        super::draw_move_overlay(
            &mut frame,
            size,
            &viewport,
            &tokens,
            &project,
            &drag,
            &overwrite,
            &BTreeSet::new(),
        );
        let _ = frame.into_geometry();

        let new_track = super::ClipMoveCandidate {
            target_track_index: None,
            target_track_id: None,
            new_track_kind: Some(TrackKind::OverlayText),
            timeline_start: 1_000_000,
            snap: None,
            validity: super::move_drag::ClipMoveValidity::NewTrack,
        };
        let mut frame = canvas::Frame::new(&renderer, size);
        super::draw_move_overlay(
            &mut frame,
            size,
            &viewport,
            &tokens,
            &project,
            &drag,
            &new_track,
            &BTreeSet::new(),
        );
        let _ = frame.into_geometry();
        Ok(())
    }

    #[test]
    fn ghost_colors_and_snap_guide_use_theme_tokens() -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let (fill, border) =
            super::move_drag::ghost_colors(&tokens, true, TrackKind::OverlayText, true);
        assert_eq!(border, tokens.nle.selection_ring.to_iced());
        assert_eq!(fill, tokens.nle.clip_text_bg.to_iced().scale_alpha(0.55));
        let (fill, border) =
            super::move_drag::ghost_colors(&tokens, false, TrackKind::Audio, false);
        assert_eq!(border, tokens.ui.danger.to_iced());
        assert_eq!(fill, tokens.ui.danger.to_iced().scale_alpha(0.18));
        let (fill, border) = super::move_drag::ghost_colors(&tokens, false, TrackKind::Video, true);
        assert_eq!(border, tokens.nle.selection_ring.to_iced());
        assert_eq!(fill, tokens.nle.clip_video_bg.to_iced().scale_alpha(0.55));
        assert_ne!(tokens.nle.snap_guide, tokens.nle.playhead);
        Ok(())
    }

    #[test]
    fn timeline_program_publishes_layout_bounds_once_from_redraw_events()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{TimelineMessage, TimelineProgram, TimelineState, TimelineViewport};
        use crate::theme::{ThemeOverrides, ThemeRegistry};
        #[derive(Debug, PartialEq)]
        struct BoundsMessage(u32, u32);
        impl TimelineMessage for BoundsMessage {
            fn timeline_bounds_changed(width: f32, height: f32) -> Option<Self> {
                Some(Self(width.to_bits(), height.to_bits()))
            }
        }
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
            tokens,
            &viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        let mut state = TimelineState::default();
        let bounds = Rectangle {
            x: 40.0,
            y: 20.0,
            width: 800.0,
            height: 300.0,
        };
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        let action = <TimelineProgram<'_> as canvas::Program<BoundsMessage>>::update(
            &program,
            &mut state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .ok_or("first redraw publishes bounds")?;
        let (message, _, _) = action.into_inner();
        assert_eq!(
            message,
            Some(BoundsMessage(800.0_f32.to_bits(), 300.0_f32.to_bits()))
        );
        assert!(
            <TimelineProgram<'_> as canvas::Program<BoundsMessage>>::update(
                &program,
                &mut state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Unavailable,
            )
            .is_none(),
            "paused redraw with unchanged bounds does not self-schedule"
        );
        let resized = Rectangle {
            width: 900.0,
            ..bounds
        };
        state.scrubbing = true;
        state.pending_cursor = Some(Point::new(200.0, 100.0));
        let widget = super::TimelineWidget::<BoundsMessage>::new(program);
        let mut messages = Vec::new();
        let mut shell = iced::advanced::Shell::new(&mut messages);
        for _ in 0..2 {
            widget.update_input(
                &mut state,
                &redraw,
                resized,
                iced::mouse::Cursor::Unavailable,
                &mut shell,
            );
            assert!(!shell.is_event_captured());
        }
        assert_eq!(
            messages,
            vec![BoundsMessage(900f32.to_bits(), 300f32.to_bits())]
        );
        Ok(())
    }

    #[test]
    fn alt_drag_multiselect_marks_candidate_invalid_when_any_copy_target_is_locked()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let mut project = move_project();
        let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
        t2.push_clip(Clip::new_text(
            ClipId::from("b"),
            TextClipData::plain("b"),
            2_000_000,
            1_000_000,
        ));
        project.timeline.tracks[1] = Arc::new(t2);
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, project));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let mut locked = BTreeSet::new();
        locked.insert(TrackId::from("t2"));
        let program = move_program(
            Arc::clone(&snapshot),
            &tokens,
            &viewport,
            &cache,
            &locked,
            Vec::new(),
            0,
        )
        .with_selection(&BTreeSet::from([ClipId::from("a"), ClipId::from("b")]));
        let bounds = move_bounds();
        let mut state = super::TimelineState::default();
        let press_point = point_at(bounds, 120.0, 50.0);
        let target_point = point_at(bounds, 400.0, 50.0);
        let _ = test_update(
            &program,
            &mut state,
            &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                iced::keyboard::Modifiers::ALT,
            )),
            bounds,
            iced::mouse::Cursor::Available(press_point),
        );
        let (message, _) =
            move_press(&program, &mut state, bounds, press_point).ok_or("alt press")?;
        assert_eq!(message, None);
        let (message, _) = move_move(&program, &mut state, bounds, target_point)
            .ok_or("alt invalid multi drag")?;
        assert_eq!(message, None);
        let candidate = state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .ok_or("candidate")?;
        assert_eq!(
            candidate.validity,
            super::move_drag::ClipMoveValidity::Locked,
            "ghost preview must be invalid when a selected copy targets a locked track"
        );
        assert!(!candidate.is_valid());
        let (message, _) = move_release(&program, &mut state, bounds, target_point)
            .ok_or("alt invalid release")?;
        assert_eq!(message, None);
        assert!(state.clip_drag.is_none());
        assert!(
            program
                .preview_controller
                .as_ref()
                .is_some_and(|controller| controller.active_edit().is_none())
        );
        Ok(())
    }

    #[test]
    fn tracks_only_mode_and_scrolled_viewport_clip_hit_testing()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::new(Transport::new(None, None, 2_000_000)),
        );
        let program = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            &viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        )
        .with_preview_controller(controller)
        .with_mode(super::TimelineMode::TracksOnly);
        let bounds = Rectangle {
            x: 40.0,
            y: 0.0,
            width: 1000.0,
            height: 180.0,
        };
        let layout = TimelineGeometry::new(program.viewport_for_bounds(bounds), tokens.ui_scale);
        assert_eq!(layout.ruler_height, 0.0);
        assert_eq!(layout.track_top(0), 0.0);
        assert_eq!(
            super::clipped_bounds(
                bounds,
                &Rectangle {
                    y: 100.0,
                    height: 60.0,
                    ..bounds
                }
            ),
            Some(Rectangle {
                x: 40.0,
                y: 100.0,
                width: 1000.0,
                height: 60.0
            })
        );

        let widget = super::TimelineWidget::<TestAction>::new(program);
        let viewport = Rectangle {
            x: 40.0,
            y: 100.0,
            width: 1000.0,
            height: 60.0,
        };
        let mut state = super::TimelineState::default();
        let mut messages = Vec::new();
        let press =
            canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
        // Click at content y=10 (empty part of track0) lies above the visible clip [100,160)
        // and must be ignored even though it is inside the scrolled content bounds.
        let hidden_point = Point::new(840.0, 10.0);
        let mut shell = iced::advanced::Shell::new(&mut messages);
        widget.update_input_clipped(
            &mut state,
            &press,
            bounds,
            super::clipped_bounds(bounds, &viewport).unwrap(),
            iced::mouse::Cursor::Available(hidden_point),
            &mut shell,
        );
        assert!(!state.scrubbing);
        assert!(messages.is_empty());

        // The same click inside the visible slice hits the track surface and starts marquee.
        let visible_point = Point::new(840.0, 105.0);
        let mut shell = iced::advanced::Shell::new(&mut messages);
        widget.update_input_clipped(
            &mut state,
            &press,
            bounds,
            super::clipped_bounds(bounds, &viewport).unwrap(),
            iced::mouse::Cursor::Available(visible_point),
            &mut shell,
        );
        assert!(state.marquee.is_some());
        assert!(shell.is_event_captured());
        let outside = Point::new(840., -5.);
        widget.update_input_clipped(
            &mut state,
            &canvas::Event::Mouse(iced::mouse::Event::CursorMoved { position: outside }),
            bounds,
            viewport,
            iced::mouse::Cursor::Unavailable,
            &mut shell,
        );
        assert_eq!(state.pending_cursor, Some(Point::new(840., 95.)));
        Ok(())
    }

    #[test]
    fn ruler_and_tracks_modes_share_horizontal_mapping_for_equal_widths()
    -> Result<(), Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, move_project()));
        let root = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        let bounds = Rectangle {
            x: 206.0,
            y: 22.0,
            width: 800.0,
            height: 56.0,
        };
        let ruler = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            &root,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        )
        .with_mode(super::TimelineMode::RulerOnly);
        let tracks = TimelineProgram::new(
            snapshot,
            tokens,
            &root,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        )
        .with_mode(super::TimelineMode::TracksOnly);
        let ruler_view = ruler.viewport_for_bounds(bounds);
        let tracks_view = tracks.viewport_for_bounds(bounds);
        assert_eq!(ruler_view.width, tracks_view.width);
        assert_eq!(
            ruler_view.time_to_x(4_628_000),
            tracks_view.time_to_x(4_628_000)
        );
        assert!(ruler_view.ruler_height > 0.0);
        assert_eq!(tracks_view.ruler_height, 0.0);
        Ok(())
    }
    #[test]
    fn session_track_heights_support_more_than_32_tracks_and_guard_index_queries()
    -> Result<(), Box<dyn std::error::Error>> {
        let heights: Vec<f32> = (0..40)
            .map(|index| 36.0 + (index % 5) as f32 * 12.0)
            .collect();
        let viewport =
            TimelineViewport::new(0, 10_000_000, 800.0)?.with_track_heights(heights.clone());
        assert_eq!(viewport.track_heights.len(), 40);
        let geometry = super::TrackLayout::new(&viewport, 1.0);
        assert_eq!(geometry.track_height_at(39), heights[39]);
        let expected_top: f32 = 22.0 + heights[..39].iter().sum::<f32>();
        assert!((geometry.track_top(39) - expected_top).abs() < 0.01);
        let middle = expected_top + heights[39] * 0.5;
        assert_eq!(geometry.track_index_at_y(middle), 39);
        // Unaccounted space after the explicit heights uses arithmetic with the default height.
        let tail_y = geometry.track_top(40) + 56.0 * 2.5;
        assert_eq!(geometry.track_index_at_y(tail_y), 42);
        // Invalid coordinates never loop or panic.
        assert_eq!(geometry.track_index_at_y(f32::NAN), 0);
        assert_eq!(geometry.track_index_at_y(f32::INFINITY), 0);
        assert_eq!(geometry.track_index_at_y(f32::NEG_INFINITY), 0);
        assert_eq!(geometry.track_index_at_y(-1.0), 0);
        // Invalid and non-positive explicit dimensions fall back safely instead of looping.
        let bad = TimelineViewport::new(0, 10_000_000, 800.0)?.with_track_heights(vec![
            0.0,
            f32::NAN,
            f32::INFINITY,
            -4.0,
        ]);
        let bad_geometry = super::TrackLayout::new(&bad, 1.0);
        assert_eq!(bad_geometry.track_height_at(0), DEFAULT_TRACK_HEIGHT);
        assert_eq!(bad_geometry.track_height_at(1), DEFAULT_TRACK_HEIGHT);
        assert_eq!(bad_geometry.track_height_at(2), DEFAULT_TRACK_HEIGHT);
        assert_eq!(bad_geometry.track_height_at(3), DEFAULT_TRACK_HEIGHT);
        assert_eq!(bad_geometry.track_index_at_y(22.0 + 56.0 * 3.5), 3);
        Ok(())
    }
    #[test]
    fn narrow_clip_fade_hit_zones_leave_both_edges_and_trim_accessible_and_locked_has_none()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.push_track(text_track("t1", &[("narrow", 1_000_000, 50_000)]));
        let tokens = tokens_for_timeline()?;
        let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
        let cache = canvas::Cache::new();
        let bounds = Rectangle {
            x: 40.0,
            y: 30.0,
            width: 1_000.0,
            height: 300.0,
        };
        let a = viewport.time_to_x(1_000_000);
        let b = viewport.time_to_x(1_050_000);
        assert!((b - a - 5.0).abs() < 0.01, "narrow clip is 5px wide");
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, project.clone()));
        let program = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            &viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        let left_fade = program
            .handle_at(bounds, Point::new(a + 0.4, 28.0))
            .ok_or("left fade handle")?;
        assert!(matches!(
            left_fade,
            super::handles::Handle::Fade(_, super::handles::FadeKind::VideoIn)
        ));
        let right_fade = program
            .handle_at(bounds, Point::new(b - 0.4, 28.0))
            .ok_or("right fade handle")?;
        assert!(matches!(
            right_fade,
            super::handles::Handle::Fade(_, super::handles::FadeKind::VideoOut)
        ));
        let left_trim = program
            .handle_at(bounds, Point::new(a + 0.4, 50.0))
            .ok_or("left trim handle below fade band")?;
        assert!(matches!(
            left_trim,
            super::handles::Handle::Trim(_, kerframe_core::TrimEdge::Start)
        ));
        let right_trim = program
            .handle_at(bounds, Point::new(b - 0.4, 50.0))
            .ok_or("right trim handle below fade band")?;
        assert!(matches!(
            right_trim,
            super::handles::Handle::Trim(_, kerframe_core::TrimEdge::End)
        ));
        // Locked tracks expose no fade/trim handles.
        let mut locked = project;
        Arc::make_mut(&mut locked.timeline.tracks[0]).locked = true;
        let locked_snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(2, locked));
        let locked_program = TimelineProgram::new(
            locked_snapshot,
            tokens,
            &viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        assert!(
            locked_program
                .handle_at(bounds, Point::new(a + 0.4, 28.0))
                .is_none()
        );
        assert!(
            locked_program
                .handle_at(bounds, Point::new(a + 0.4, 50.0))
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn fade_handles_follow_envelope_ends_across_zoom_scroll_coincident_and_audio()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        let mut track = text_track("t1", &[("clip", 1_000_000, 2_000_000)]);
        {
            let clip = Arc::make_mut(&mut track.clips[0]);
            clip.video_fade_in_us = 500_000;
            clip.video_fade_out_us = 400_000;
        }
        project.push_track(track);
        let tokens = tokens_for_timeline()?;
        let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
        let bounds = Rectangle {
            x: 40.0,
            y: 30.0,
            width: 1_000.0,
            height: 300.0,
        };
        let cache = canvas::Cache::new();
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, project.clone()));
        let program = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            &viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        let in_x = viewport.time_to_x(1_500_000);
        let out_x = viewport.time_to_x(2_600_000);
        assert!(matches!(
            program.handle_at(bounds, Point::new(in_x, 28.0)),
            Some(super::handles::Handle::Fade(
                _,
                super::handles::FadeKind::VideoIn
            ))
        ));
        assert!(matches!(
            program.handle_at(bounds, Point::new(out_x, 28.0)),
            Some(super::handles::Handle::Fade(
                _,
                super::handles::FadeKind::VideoOut
            ))
        ));
        assert!(matches!(
            program.handle_at(bounds, Point::new(viewport.time_to_x(1_000_000), 28.0)),
            Some(super::handles::Handle::Trim(
                _,
                kerframe_core::TrimEdge::Start
            ))
        ));
        assert!(matches!(
            program.handle_at(bounds, Point::new(viewport.time_to_x(3_000_000), 28.0)),
            Some(super::handles::Handle::Trim(
                _,
                kerframe_core::TrimEdge::End
            ))
        ));

        // Zoom and scroll shift handle x coordinates together with the envelope ends.
        let zoomed = TimelineViewport::new(1_200_000, 3_000_000, 1_000.0)?;
        let zoomed_program = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            &zoomed,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        assert!(matches!(
            zoomed_program.handle_at(bounds, Point::new(zoomed.time_to_x(1_500_000), 28.0)),
            Some(super::handles::Handle::Fade(
                _,
                super::handles::FadeKind::VideoIn
            ))
        ));
        assert!(matches!(
            zoomed_program.handle_at(bounds, Point::new(zoomed.time_to_x(2_600_000), 28.0)),
            Some(super::handles::Handle::Fade(
                _,
                super::handles::FadeKind::VideoOut
            ))
        ));

        // A scrolled-out fade-in handle stays outside the viewport instead of snapping to x=0.
        let scrolled = TimelineViewport::new(1_600_000, 2_600_000, 1_000.0)?;
        let scrolled_program = TimelineProgram::new(
            Arc::clone(&snapshot),
            tokens.clone(),
            &scrolled,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        assert!(
            scrolled_program
                .handle_at(bounds, Point::new(0.0, 28.0))
                .is_none()
        );

        // Coincident fade handles tie-break by pointer side around the shared envelope point.
        let mut coincident = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        let mut coincident_track = text_track("t1", &[("clip", 1_000_000, 2_000_000)]);
        {
            let clip = Arc::make_mut(&mut coincident_track.clips[0]);
            clip.video_fade_in_us = 1_000_000;
            clip.video_fade_out_us = 1_000_000;
        }
        coincident.push_track(coincident_track);
        let coincident_snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(2, coincident));
        let coincident_program = TimelineProgram::new(
            coincident_snapshot,
            tokens.clone(),
            &viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        let middle = viewport.time_to_x(2_000_000);
        assert!(matches!(
            coincident_program.handle_at(bounds, Point::new(middle - 1.0, 28.0)),
            Some(super::handles::Handle::Fade(
                _,
                super::handles::FadeKind::VideoIn
            ))
        ));
        assert!(matches!(
            coincident_program.handle_at(bounds, Point::new(middle + 1.0, 28.0)),
            Some(super::handles::Handle::Fade(
                _,
                super::handles::FadeKind::VideoOut
            ))
        ));

        // Audio tracks place handles from AudioParams fades, not the video fade fields.
        let mut audio_project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        let mut audio_clip = Clip::new_text(
            ClipId::from("audio-clip"),
            TextClipData::plain("audio"),
            1_000_000,
            2_000_000,
        );
        audio_clip.video_fade_in_us = 100_000;
        audio_clip.video_fade_out_us = 100_000;
        audio_clip.audio.fade_in_us = 300_000;
        audio_clip.audio.fade_out_us = 250_000;
        audio_track.push_clip(audio_clip);
        audio_project.push_track(audio_track);
        let audio_snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(3, audio_project));
        let audio_program = TimelineProgram::new(
            audio_snapshot,
            tokens,
            &viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &cache,
        );
        assert!(matches!(
            audio_program.handle_at(bounds, Point::new(viewport.time_to_x(1_300_000), 28.0)),
            Some(super::handles::Handle::Fade(
                _,
                super::handles::FadeKind::AudioIn
            ))
        ));
        assert!(matches!(
            audio_program.handle_at(bounds, Point::new(viewport.time_to_x(2_750_000), 28.0)),
            Some(super::handles::Handle::Fade(
                _,
                super::handles::FadeKind::AudioOut
            ))
        ));
        Ok(())
    }
}
