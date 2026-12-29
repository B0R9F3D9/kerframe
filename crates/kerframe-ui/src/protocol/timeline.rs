//! Timeline widget message contract.

use iced::{Point, mouse::ScrollDelta};
use kerframe_core::{ClipId, MarkerId, TimeUs, TrackId, TrackKind};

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
