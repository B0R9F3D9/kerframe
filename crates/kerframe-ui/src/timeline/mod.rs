//! Two-layer timeline `Canvas`: cached static geometry and lightweight playhead overlay.

mod handles;
mod marquee;
mod move_drag;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use iced::mouse::ScrollDelta;
use iced::widget::canvas;
use iced::{Point, Rectangle, Size, Theme, Vector};
use kerframe_core::{AssetId, ClipId, Project, ProjectSnapshot, TimeUs, TrackId, TrackKind};

use crate::fonts;
use crate::preview_control::{ActiveInteractiveEdit, InteractiveEditKind, PreviewController};
use crate::theme::ThemeTokens;
use crate::timeline_media::{TimelineGpuFrame, TimelineMediaService};
use move_drag::ClipDrag;

mod draw;
mod widget;
pub(crate) use crate::timeline_geometry::display_order;
pub use crate::timeline_geometry::{
    DEFAULT_TRACK_HEIGHT, MIN_VIEW_SPAN_US, RULER_HEIGHT, SessionTrackHeights, TimelineError,
    TimelineGeometry, TimelineHit, TimelineView, TimelineViewport, TrackLayout, hit_test_timeline,
    nearest_frame_boundary_us, scrub_time_us, visible_clips,
};
use draw::{badge_background_width, clip_badge_text, draw_move_overlay, timeline_label};
pub(crate) use draw::{ruler_step_us, wheel_parameters};
pub use widget::{TimecodeProgram, TimecodeState, TimelineWidget};

pub const DEFAULT_TIMELINE_SPAN_US: TimeUs = 10_000_000;
pub const ZOOM_BUTTON_FACTOR: f64 = 1.5;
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

    fn split_clip_independent(clip_id: ClipId, at_us: TimeUs) -> Option<Self> {
        Self::split_clip(clip_id, at_us)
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimelineMarker {
    pub time_us: TimeUs,
    pub label: String,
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

pub struct TimelineProgram<'a> {
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    viewport: TimelineViewport,
    selected: BTreeSet<ClipId>,
    markers: Vec<TimelineMarker>,
    tool: TimelineTool,
    locked_tracks: BTreeSet<TrackId>,
    proxy_assets: BTreeSet<AssetId>,
    link_selection: bool,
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
        viewport: &TimelineViewport,
        playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
        is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
        cache: &'a canvas::Cache,
    ) -> Self {
        let viewport = viewport.clone();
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
            link_selection: true,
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
    pub fn with_link_selection(mut self, link_selection: bool) -> Self {
        self.link_selection = link_selection;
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
        viewport: &TimelineViewport,
    ) {
        let viewport = viewport.clone();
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
        self.draw_volume_lines(&mut overlay, &viewport, state);
        self.draw_handles(&mut overlay, &viewport, state);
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
            &viewport,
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
        let selected_link_groups: BTreeSet<_> = self
            .selected
            .iter()
            .filter_map(|id| project.find_clip(id))
            .filter_map(|(_, _, clip)| clip.link_group.clone())
            .collect();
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
                } else if clip
                    .link_group
                    .as_ref()
                    .is_some_and(|group| selected_link_groups.contains(group))
                {
                    tokens.nle.linked_ring.to_iced()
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

impl<'a> TimelineProgram<'a> {
    fn invalid_move(&self, drag: &ClipDrag) -> bool {
        drag.is_stale(self.snapshot.revision(), self.snapshot.identity())
            || !self.allows_clip_drag(drag)
            || (!drag.is_duplicate() && self.locked_tracks.contains(&drag.source_track_id))
            || drag.edit.is_some_and(|token| {
                self.preview_controller
                    .as_ref()
                    .is_none_or(|c| !c.is_edit_active(token))
            })
    }

    fn cancel_move_drag(&self, drag: &ClipDrag, submit_base: bool) {
        if let (Some(controller), Some(edit)) = (&self.preview_controller, drag.edit) {
            controller.finish_move_edit(edit, submit_base);
        }
    }

    fn begin_scrub<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        viewport: &TimelineViewport,
        rel_x: f32,
        origin: Point,
    ) -> canvas::Action<Message> {
        let time = scrub_time_us(viewport, bounds.width, rel_x);
        state.scrubbing = true;
        state.resume_after_scrub = (self.is_playing)();
        state.scrub_dragged = false;
        state.scrub_origin = Some(origin);
        state.pending_cursor = None;
        if let Some(controller) = &self.preview_controller {
            let token = controller.begin_interactive_edit(
                InteractiveEditKind::Scrub,
                self.snapshot.identity(),
                self.snapshot.revision(),
            );
            state.scrub_edit = Some(token);
            controller.scrub_begin(token, time);
        } else {
            state.scrub_edit = None;
        }
        canvas::Action::request_redraw().and_capture()
    }

    fn handle_razor_press<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        viewport: &TimelineViewport,
        rel_x: f32,
        rel_y: f32,
    ) -> canvas::Action<Message> {
        let hit = hit_test_timeline(
            self.snapshot.project(),
            viewport,
            self.tokens.ui_scale,
            rel_x,
            rel_y,
            bounds.height,
            &self.locked_tracks,
        );
        if matches!(hit, TimelineHit::Ruler) {
            return self.begin_scrub(
                state,
                bounds,
                viewport,
                rel_x,
                Point::new(bounds.x + rel_x, bounds.y + rel_y),
            );
        }
        if let Some((clip_id, at_us)) = hit.split_target(self.snapshot.project().canvas.fps) {
            let message = if state.ctrl || !self.link_selection {
                Message::split_clip_independent(clip_id.clone(), at_us)
            } else {
                Message::split_clip(clip_id.clone(), at_us)
            };
            if let Some(message) = message {
                return canvas::Action::publish(message).and_capture();
            }
        }
        canvas::Action::capture()
    }

    fn handle_move_press<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        viewport: &TimelineViewport,
        rel_x: f32,
        rel_y: f32,
    ) -> canvas::Action<Message> {
        let project = self.snapshot.project();
        let empty_locked = BTreeSet::new();
        let locked = if state.alt {
            &empty_locked
        } else {
            &self.locked_tracks
        };
        let hit = hit_test_timeline(
            project,
            viewport,
            self.tokens.ui_scale,
            rel_x,
            rel_y,
            bounds.height,
            locked,
        );
        match hit {
            TimelineHit::Ruler => self.begin_scrub(
                state,
                bounds,
                viewport,
                rel_x,
                Point::new(bounds.x + rel_x, bounds.y + rel_y),
            ),
            TimelineHit::Clip { clip, time_us } => {
                let geometry = TimelineGeometry::new(viewport, self.tokens.ui_scale);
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
                let edit = self.preview_controller.as_ref().map(|controller| {
                    controller.begin_interactive_edit(
                        if state.alt {
                            InteractiveEditKind::DuplicateClips
                        } else {
                            InteractiveEditKind::MoveClip
                        },
                        self.snapshot.identity(),
                        self.snapshot.revision(),
                    )
                });
                let independent = state.ctrl && !state.shift;
                let mut group_ids = BTreeSet::new();
                if !state.alt
                    && !independent
                    && self.selected.contains(&clip.id)
                    && self.selected.len() > 1
                {
                    group_ids.extend(self.selected.iter().cloned());
                } else {
                    group_ids.insert(clip.id.clone());
                }
                if self.link_selection
                    && !state.alt
                    && !independent
                    && let Some(group) = &clip.link_group
                {
                    for other_track in &project.timeline.tracks {
                        if other_track.locked || self.locked_tracks.contains(&other_track.id) {
                            continue;
                        }
                        for other in &other_track.clips {
                            if other.link_group.as_ref() == Some(group) {
                                group_ids.insert(other.id.clone());
                            }
                        }
                    }
                }
                state.clip_drag = Some(ClipDrag {
                    base_revision: self.snapshot.revision(),
                    base_identity: self.snapshot.identity(),
                    edit,
                    duplicate: state.alt,
                    independent,
                    group_ids,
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
        &self,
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
        if drag.candidate.is_none() && !drag.exceeds_threshold(rel_x, rel_y, self.tokens.ui_scale) {
            state.clip_drag = Some(drag);
            return;
        }
        let project = self.snapshot.project();
        let Some((_, source_clip)) = move_drag::locate_drag_clip(project, &drag) else {
            self.cancel_move_drag(&drag, true);
            return;
        };
        let viewport = self.viewport_for_bounds(bounds);
        let candidate = move_drag::compute_clip_move(
            project,
            &viewport,
            self.tokens.ui_scale,
            &self.locked_tracks,
            &self.markers,
            (self.playhead)(),
            &drag,
            source_clip,
            &self.selected,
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
                (&self.preview_controller, edit, state.clip_drag.as_ref())
        {
            let preview = drag
                .candidate
                .as_ref()
                .and_then(|candidate| move_drag::preview_override_for(drag, candidate, project));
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

    fn process_pending_cursor(&self, state: &mut TimelineState, bounds: Rectangle) {
        let Some(position) = state.pending_cursor.take() else {
            return;
        };
        let position = clamp_point_to_bounds(position, bounds);
        let rel = Point::new(position.x - bounds.x, position.y - bounds.y);
        if let Some(d) = state.handle.as_mut() {
            self.handle_motion(d, rel, bounds);
            return;
        }
        if state.clip_drag.is_some() {
            self.update_clip_drag_cursor(state, position, bounds);
            return;
        }
        if let Some(marquee) = state.marquee.as_mut() {
            marquee.current = Point::new(position.x - bounds.x, position.y - bounds.y);
            return;
        }
        if state.scrubbing {
            let threshold = 3.0 * self.tokens.ui_scale;
            let exceeds = state.scrub_origin.is_none_or(|origin| {
                (position.x - origin.x).abs() > threshold
                    || (position.y - origin.y).abs() > threshold
            });
            if !state.scrub_dragged && !exceeds {
                return;
            }
            state.scrub_dragged = true;
            let viewport = self.viewport_for_bounds(bounds);
            let time = scrub_time_us(&viewport, bounds.width, rel.x);
            if let (Some(controller), Some(token)) = (&self.preview_controller, state.scrub_edit) {
                controller.scrub_update(token, time);
            }
        }
    }

    fn finish_clip_drag_release<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        cursor: iced::mouse::Cursor,
        bounds: Rectangle,
    ) -> canvas::Action<Message> {
        let pending = state.pending_cursor.take();
        let Some(mut drag) = state.clip_drag.take() else {
            return canvas::Action::capture();
        };
        if self.invalid_move(&drag) {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::request_redraw().and_capture();
        }
        let raw_position = match cursor {
            iced::mouse::Cursor::Unavailable => pending,
            _ => cursor.position().or(pending),
        };
        let Some(raw_position) = raw_position else {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let position = clip_drag_pointer(raw_position, bounds);
        if drag.candidate.is_none()
            && !drag.exceeds_threshold(
                position.x - bounds.x,
                position.y - bounds.y,
                self.tokens.ui_scale,
            )
        {
            self.cancel_move_drag(&drag, true);
            let message = if drag.independent {
                Message::select_toggle(drag.clip_id)
            } else {
                Message::select(Some(drag.clip_id))
            };
            return message.map_or_else(canvas::Action::capture, |m| {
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
            let project = self.snapshot.project();
            let Some((_, source_clip)) = move_drag::locate_drag_clip(project, &drag) else {
                self.cancel_move_drag(&drag, true);
                return canvas::Action::request_redraw().and_capture();
            };
            move_drag::compute_clip_move(
                project,
                &self.viewport_for_bounds(bounds),
                self.tokens.ui_scale,
                &self.locked_tracks,
                &self.markers,
                (self.playhead)(),
                &drag,
                source_clip,
                &self.selected,
                position.x - bounds.x,
                position.y - bounds.y,
            )
        };
        if candidate.validity == move_drag::ClipMoveValidity::NewTrack {
            let Some(kind) = candidate.new_track_kind else {
                self.cancel_move_drag(&drag, true);
                return canvas::Action::request_redraw().and_capture();
            };
            let Some(message) = Message::move_clip_to_new_track(
                drag.base_identity,
                drag.base_revision,
                drag.clip_id.clone(),
                kind,
                candidate.timeline_start,
            ) else {
                self.cancel_move_drag(&drag, true);
                return canvas::Action::capture();
            };
            self.cancel_move_drag(&drag, false);
            return canvas::Action::publish(message).and_capture();
        }
        let Some(target_track_id) = candidate
            .target_track_id
            .as_ref()
            .filter(|id| candidate.is_valid() && !self.locked_tracks.contains(*id))
        else {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        if target_track_id == &drag.source_track_id && candidate.timeline_start == drag.source_start
        {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::request_redraw().and_capture();
        }
        if drag.is_duplicate() {
            let Some(index) = candidate.target_track_index else {
                self.cancel_move_drag(&drag, true);
                return canvas::Action::request_redraw().and_capture();
            };
            let ids = if self.selected.contains(&drag.clip_id) {
                self.selected.iter().cloned().collect()
            } else {
                vec![drag.clip_id.clone()]
            };
            let cmd = kerframe_core::EditCommand::DuplicateClips {
                clip_ids: ids,
                delta_us: candidate.timeline_start - drag.source_start,
                target_track_offset: index as i32 - drag.source_track_index as i32,
            };
            self.cancel_move_drag(&drag, true);
            return Message::edit(drag.base_identity, drag.base_revision, cmd)
                .map_or_else(canvas::Action::capture, |m| {
                    canvas::Action::publish(m).and_capture()
                });
        }
        if !drag.independent && drag.group_ids.len() > 1 {
            let project = self.snapshot.project();
            let Some(target_index) = candidate.target_track_index else {
                self.cancel_move_drag(&drag, true);
                return canvas::Action::request_redraw().and_capture();
            };
            let offset = target_index as i64 - drag.source_track_index as i64;
            let delta = candidate.timeline_start - drag.source_start;
            let overwrite = candidate.validity == move_drag::ClipMoveValidity::Overwrite;
            let mut commands = Vec::with_capacity(drag.group_ids.len() * 2);
            if overwrite {
                commands.extend(
                    drag.group_ids
                        .iter()
                        .cloned()
                        .map(|clip_id| kerframe_core::EditCommand::RemoveClip { clip_id }),
                );
            }
            let mut valid = true;
            for id in &drag.group_ids {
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
                self.cancel_move_drag(&drag, true);
                return canvas::Action::request_redraw().and_capture();
            }
            let Some(message) =
                Message::move_clips(drag.base_identity, drag.base_revision, commands)
            else {
                self.cancel_move_drag(&drag, true);
                return canvas::Action::capture();
            };
            self.cancel_move_drag(&drag, false);
            return canvas::Action::publish(message).and_capture();
        }
        if candidate.validity == move_drag::ClipMoveValidity::Overwrite {
            let project = self.snapshot.project();
            let Some((_, _, clip)) = project.find_clip(&drag.clip_id) else {
                self.cancel_move_drag(&drag, true);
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
            let Some(message) =
                Message::move_clips(drag.base_identity, drag.base_revision, commands)
            else {
                self.cancel_move_drag(&drag, true);
                return canvas::Action::capture();
            };
            self.cancel_move_drag(&drag, false);
            return canvas::Action::publish(message).and_capture();
        }
        let Some(message) = Message::move_clip(
            drag.base_identity,
            drag.clip_id.clone(),
            target_track_id.clone(),
            candidate.timeline_start,
        ) else {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::capture();
        };
        self.cancel_move_drag(&drag, false);
        canvas::Action::publish(message).and_capture()
    }

    fn pan_action<M: TimelineMessage>(dx: f32, width: f32) -> canvas::Action<M> {
        if dx != 0.
            && let Some(message) =
                M::timeline_wheel(ScrollDelta::Pixels { x: dx, y: 0. }, 0., width)
        {
            return canvas::Action::publish(message);
        }
        canvas::Action::request_redraw()
    }
    fn handle_mouse<Message: TimelineMessage>(
        &self,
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
                    return Some(Self::pan_action(x - last, bounds.width).and_capture());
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
                let v = self.viewport_for_bounds(bounds);
                let project = self.snapshot.project();
                let rel_x = p.x - bounds.x;
                let rel_y = p.y - bounds.y;
                let hit = hit_test_timeline(
                    project,
                    &v,
                    self.tokens.ui_scale,
                    rel_x,
                    rel_y,
                    bounds.height,
                    &BTreeSet::new(),
                );
                let raw_time = v.x_to_time(rel_x);
                let clip_time = nearest_frame_boundary_us(project.canvas.fps, raw_time);
                if let TimelineHit::Clip { clip, .. } = hit {
                    return Message::menu(
                        p - state.scroll_offset,
                        Some(clip.id.clone()),
                        clip_time,
                    )
                    .map(|m| canvas::Action::publish(m).and_capture());
                }
                let geometry = TimelineGeometry::new(&v, self.tokens.ui_scale);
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
                    && let Some(message) =
                        Message::empty_menu(p - state.scroll_offset, track, raw_time)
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
                let viewport = self.viewport_for_bounds(bounds);
                let p = Point::new(rel_x, rel_y);
                let ctrl_trim = state.ctrl
                    && !state.shift
                    && self
                        .handle_at(bounds, p)
                        .is_some_and(|h| matches!(h, handles::Handle::Trim(..)));
                if !state.alt
                    && (state.ctrl || state.shift)
                    && self.tool != TimelineTool::Razor
                    && !ctrl_trim
                {
                    let project = self.snapshot.project();
                    let hit = hit_test_timeline(
                        project,
                        &viewport,
                        self.tokens.ui_scale,
                        rel_x,
                        rel_y,
                        bounds.height,
                        &BTreeSet::new(),
                    );
                    if let TimelineHit::Clip { clip, .. } = hit {
                        if state.ctrl && !state.shift {
                            if !self.selected.contains(&clip.id) {
                                return Message::select_toggle(clip.id.clone()).map_or_else(
                                    || Some(canvas::Action::capture()),
                                    |m| Some(canvas::Action::publish(m).and_capture()),
                                );
                            }
                        } else {
                            return Message::select_range(clip.id.clone()).map_or_else(
                                || Some(canvas::Action::capture()),
                                |m| Some(canvas::Action::publish(m).and_capture()),
                            );
                        }
                    } else if matches!(hit, TimelineHit::Empty) {
                        state.marquee = Some(marquee::MarqueeDrag {
                            origin: p,
                            current: p,
                            additive: true,
                        });
                        return Some(canvas::Action::request_redraw().and_capture());
                    }
                }
                if let Some(h) = self.handle_at(bounds, p)
                    && let Some(mut d) = self.begin_handle(h, p)
                {
                    d.ripple = state.alt && matches!(d.handle, handles::Handle::Trim(..));
                    d.independent = state.ctrl && !state.shift;
                    state.handle = Some(d);
                    return Some(canvas::Action::capture());
                }
                Some(match self.tool {
                    TimelineTool::Razor => {
                        self.handle_razor_press(state, bounds, &viewport, rel_x, rel_y)
                    }
                    TimelineTool::Move => {
                        self.handle_move_press(state, bounds, &viewport, rel_x, rel_y)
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
                    let controller = self.preview_controller.as_ref()?;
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
                            self.handle_motion(&mut d, p, bounds);
                        }
                        controller.finish_move_edit(d.token, true);
                        let mut commands = Vec::new();
                        if let Some(cmd) = d.command {
                            commands.push(cmd);
                        }
                        commands.extend(d.extra_commands);
                        if commands.len() == 1 {
                            if let Some(m) = Message::edit(
                                d.token.identity,
                                d.token.revision,
                                commands.remove(0),
                            ) {
                                return Some(canvas::Action::publish(m).and_capture());
                            }
                        } else if commands.len() > 1
                            && let Some(m) =
                                Message::move_clips(d.token.identity, d.token.revision, commands)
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
                        self.finish_clip_drag_release(state, cursor, bounds)
                            .and_capture(),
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
                    let drag = marquee.exceeded_threshold(self.tokens.ui_scale);
                    if drag {
                        let viewport = self.viewport_for_bounds(bounds);
                        let ids = marquee::clips_in_marquee(
                            self.snapshot.project(),
                            &viewport,
                            self.tokens.ui_scale,
                            &self.locked_tracks,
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
                        let viewport = self.viewport_for_bounds(bounds);
                        scrub_time_us(&viewport, bounds.width, position.x - bounds.x)
                    });
                    if let Some(token) = state.scrub_edit.take()
                        && let Some(controller) = &self.preview_controller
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
            self.cancel_move_drag(&drag, true);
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
                self.cancel_move_drag(&drag, true);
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
                self.cancel_move_drag(&drag, true);
            }
        }
        if let canvas::Event::Mouse(mouse_event) = event
            && let Some(action) = self.handle_mouse(state, mouse_event, bounds, cursor)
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
                .is_some_and(|drag| self.invalid_move(drag))
                && let Some(drag) = state.clip_drag.take()
            {
                state.pending_cursor = None;
                self.cancel_move_drag(&drag, true);
            }
            if let Some((_, last)) = &mut state.pan
                && let Some(p) = state.pending_cursor.take()
            {
                let dx = p.x - *last;
                *last = p.x;
                return Some(Self::pan_action(dx, bounds.width));
            }
            self.process_pending_cursor(state, bounds);
            if self.emit_bounds
                && let Some(message) = Self::take_bounds_message(state, bounds)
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

#[cfg(test)]
mod tests;
