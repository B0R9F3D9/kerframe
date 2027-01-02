//! Timeline viewports, track geometry and hit testing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use kerframe_core::{
    Clip, ClipId, Project, Rational, TimeUs, Track, TrackId, TrackKind, round_i128,
};
use thiserror::Error;

pub use crate::protocol::ui_layout::{DEFAULT_TRACK_HEIGHT, RULER_HEIGHT};
pub const MIN_VIEW_SPAN_US: TimeUs = 100_000;
const CLIP_VERTICAL_INSET: f32 = 4.0;
const CLIP_HEADER_HEIGHT: f32 = 14.0;

/// Maps a pointer x-coordinate inside `bounds_width` to a clamped timeline timestamp.
#[must_use]
pub fn scrub_time_us(viewport: &TimelineViewport, bounds_width: f32, x: f32) -> TimeUs {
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
    fn top(&self, track_index: usize) -> Option<f32> {
        self.tops.get(track_index).copied()
    }
    fn index(&self, row: usize) -> usize {
        self.order.get(row).copied().unwrap_or(row)
    }
    pub(crate) fn snap_enabled(&self) -> bool {
        self.snap_enabled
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

    /// Stable digest of the vertical layout for GPU frame cache invalidation.
    pub(crate) fn cache_key(&self) -> u64 {
        const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut hash = OFFSET;
        let mut mix = |value: u64| {
            hash ^= value;
            hash = hash.wrapping_mul(PRIME);
        };
        mix(self.heights.len() as u64);
        for height in self.heights.iter() {
            mix(u64::from(height.to_bits()));
        }
        mix(self.order.len() as u64);
        for &index in self.order.iter() {
            mix(index as u64);
        }
        mix(self.tops.len() as u64);
        for top in self.tops.iter() {
            mix(u64::from(top.to_bits()));
        }
        mix(self.audio_start.map_or(u64::MAX, |index| index as u64));
        hash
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

/// Applies per-track session heights and display ordering to a base horizontal viewport.
pub(crate) fn apply_track_heights(
    viewport: &TimelineViewport,
    project: &Project,
    track_heights: &BTreeMap<TrackId, f32>,
    snap_enabled: bool,
) -> TimelineViewport {
    let heights = project
        .timeline
        .tracks
        .iter()
        .map(|track| {
            track_heights
                .get(&track.id)
                .copied()
                .unwrap_or(DEFAULT_TRACK_HEIGHT)
        })
        .collect();
    let mut view = viewport.with_track_heights(heights);
    view.track_heights.arrange(project, snap_enabled);
    view
}

impl TimelineViewport {
    pub(crate) fn x_to_clamped_time(&self, x: f32) -> TimeUs {
        self.x_to_time(x).max(0)
    }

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
    pub fn new(viewport: &TimelineViewport, ui_scale: f32) -> Self {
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
        if let Some(top) = self.track_heights.top(track_index) {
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
        self.clip_vertical_range_from_top(self.track_top(track_index), track_index)
    }

    pub(super) fn clip_vertical_range_from_top(&self, top: f32, track_index: usize) -> (f32, f32) {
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
    viewport: &TimelineViewport,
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
    pub(crate) fn split_target(self, fps: Rational) -> Option<(&'a ClipId, TimeUs)> {
        let Self::Clip { clip, time_us } = self else {
            return None;
        };
        let at_us = nearest_frame_boundary_us(fps, time_us);
        (at_us > clip.timeline_start && at_us < clip.timeline_end()).then_some((&clip.id, at_us))
    }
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
