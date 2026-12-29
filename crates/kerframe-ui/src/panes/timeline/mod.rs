//! Two-layer timeline `Canvas`: cached static geometry and lightweight playhead overlay.

mod draw;
mod events;
pub mod geometry;
mod handles;
mod interaction;
mod markers;
mod marquee;
pub mod media;
mod move_drag;
mod render;
mod widget;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use iced::mouse::ScrollDelta;
use iced::widget::canvas;
use iced::{Point, Rectangle, Vector};
use kerframe_core::{
    AssetId, ClipId, MarkerId, Project, ProjectSnapshot, TimeUs, TrackId, TrackKind,
};

use crate::panes::timeline::media::TimelineMediaService;
use kerframe_design::theme::ThemeTokens;
use kerframe_session::playback::preview_control::{ActiveInteractiveEdit, PreviewController};
use move_drag::ClipDrag;

#[cfg(test)]
use draw::{clip_badge_text, draw_move_overlay, timeline_label};
pub(crate) use draw::{ruler_step_us, wheel_parameters};
pub(crate) use geometry::display_order;
pub use geometry::{
    DEFAULT_TRACK_HEIGHT, MIN_VIEW_SPAN_US, RULER_HEIGHT, SessionTrackHeights, TimelineError,
    TimelineGeometry, TimelineHit, TimelineView, TimelineViewport, TrackLayout, hit_test_timeline,
    nearest_frame_boundary_us, scrub_time_us, visible_clips,
};
#[cfg(test)]
use iced::Size;
#[cfg(test)]
use kerframe_design::fonts;
pub(crate) use markers::snap_marker_time;
pub use markers::{snap_time_us, snap_time_us_with_context};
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

    fn seek(_time_us: TimeUs) -> Option<Self> {
        None
    }

    fn marker_menu(_p: Point, _marker_id: MarkerId) -> Option<Self> {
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
        self.invalidate_cache();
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

    fn viewport_for_bounds(&self, bounds: Rectangle) -> TimelineViewport {
        let viewport = self.viewport.with_width(bounds.width.max(1.0));
        match self.mode {
            TimelineMode::TracksOnly => viewport.without_ruler(),
            TimelineMode::Full | TimelineMode::RulerOnly => viewport,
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

#[cfg(test)]
mod tests;
