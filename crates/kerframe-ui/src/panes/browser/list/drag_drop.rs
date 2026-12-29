use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use iced::widget::canvas;
use iced::{Point, Rectangle, Size, Theme};

use kerframe_core::{Project, TimeUs};

use super::{DragPayload, DragSlot};
use crate::panes::browser::Event;
use crate::panes::timeline::geometry::{TimelineView, TimelineViewport};
use crate::protocol::Message;
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::theme::ThemeTokens;
use kerframe_session::importing::Destination;

pub(crate) fn snap_drop_time(
    project: &Project,
    playhead_us: TimeUs,
    viewport: &TimelineViewport,
    width: f32,
    raw_time: TimeUs,
) -> TimeUs {
    if width <= 0.0 {
        return raw_time;
    }
    let threshold_us = ((viewport.span_us() as f64) * 8.0 / f64::from(width)).max(1.0) as TimeUs;
    let mut best = raw_time;
    let mut best_distance = threshold_us.saturating_add(1);
    let mut consider = |candidate: TimeUs| {
        let distance = candidate.saturating_sub(raw_time).abs();
        if distance <= threshold_us && distance < best_distance {
            best_distance = distance;
            best = candidate.max(0);
        }
    };
    consider(playhead_us);
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            consider(clip.timeline_start);
            consider(clip.timeline_end());
        }
    }
    best.max(0)
}

/// Data required to resolve a timeline drop without borrowing the application shell.
pub(crate) struct TimelineDropTarget<'a> {
    pub view: TimelineView,
    pub project: &'a Project,
    pub track_heights: &'a BTreeMap<kerframe_core::TrackId, f32>,
    pub snap_enabled: bool,
    pub playhead_us: TimeUs,
}

impl TimelineDropTarget<'_> {
    fn viewport(&self, width: f32) -> TimelineViewport {
        crate::panes::timeline::geometry::apply_track_heights(
            &self.view.viewport(width),
            self.project,
            self.track_heights,
            self.snap_enabled,
        )
        .without_ruler()
    }
}

enum DropTargetKind<'a> {
    Pool,
    Timeline(TimelineDropTarget<'a>),
}

/// Masks the pointer during internal drag and paints a theme-driven drop highlight.
pub(crate) struct DropTarget<'a> {
    drag: DragSlot,
    tokens: &'a ThemeTokens,
    target: DropTargetKind<'a>,
}

impl<'a> DropTarget<'a> {
    pub(crate) fn pool(drag: DragSlot, tokens: &'a ThemeTokens) -> Self {
        Self {
            drag,
            tokens,
            target: DropTargetKind::Pool,
        }
    }

    pub(crate) fn timeline(
        drag: DragSlot,
        tokens: &'a ThemeTokens,
        target: TimelineDropTarget<'a>,
    ) -> Self {
        Self {
            drag,
            tokens,
            target: DropTargetKind::Timeline(target),
        }
    }
}

impl canvas::Program<Message> for DropTarget<'_> {
    type State = ();

    fn update(
        &self,
        _: &mut (),
        event: &iced::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if self.drag.load().is_none() {
            return None;
        }
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { .. })
        ) {
            if cursor.position_in(bounds).is_some() {
                return Some(canvas::Action::request_redraw());
            }
            return None;
        }
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                iced::mouse::Button::Left
            ))
        ) {
            let pos = cursor.position_in(bounds)?;
            let payload = self.drag.swap(None)?;
            let destination = match &self.target {
                DropTargetKind::Pool => Destination::Pool,
                DropTargetKind::Timeline(target) => {
                    let viewport = target.viewport(bounds.width);
                    let geometry =
                        crate::panes::timeline::TrackLayout::new(&viewport, self.tokens.ui_scale);
                    let track = target
                        .project
                        .timeline
                        .tracks
                        .get(geometry.track_index_at_y(pos.y));
                    let raw_time = viewport.x_to_time(pos.x).max(0);
                    Destination::Timeline(
                        snap_drop_time(
                            target.project,
                            target.playhead_us,
                            &viewport,
                            bounds.width,
                            raw_time,
                        ),
                        track.map(|track| track.id.clone()),
                    )
                }
            };
            return Some(
                canvas::Action::publish(Message::Browser(Event::Drop(
                    (*payload).clone(),
                    destination,
                )))
                .and_capture(),
            );
        }
        None
    }

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some(payload) = self.drag.load_full() else {
            return Vec::new();
        };
        let Some(pos) = cursor.position_in(bounds) else {
            return Vec::new();
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let tokens = self.tokens;
        let color = tokens.nle.selection_ring.to_iced();
        match &self.target {
            DropTargetKind::Pool => {
                frame.fill_rectangle(
                    Point::ORIGIN,
                    bounds.size(),
                    tokens.nle.work_area_fill.to_iced(),
                );
                frame.stroke_rectangle(
                    Point::ORIGIN,
                    bounds.size(),
                    canvas::Stroke::default()
                        .with_color(color)
                        .with_width(tokens.metrics.border_width.max(1.0)),
                );
            }
            DropTargetKind::Timeline(target) => {
                let viewport = target.viewport(bounds.width);
                let layout = crate::panes::timeline::TrackLayout::new(&viewport, tokens.ui_scale);
                let index = layout.track_index_at_y(pos.y);
                frame.fill_rectangle(
                    Point::new(0.0, layout.track_top(index)),
                    Size::new(bounds.width, layout.track_height_at(index)),
                    tokens.nle.work_area_fill.to_iced(),
                );
                let snapped = snap_drop_time(
                    target.project,
                    target.playhead_us,
                    &viewport,
                    bounds.width,
                    viewport.x_to_time(pos.x).max(0),
                );
                let guide_x = viewport.time_to_x(snapped).clamp(0.0, bounds.width);
                frame.fill_rectangle(
                    Point::new(guide_x, 0.0),
                    Size::new(tokens.metrics.border_width, bounds.height),
                    color,
                );
                let label = match &*payload {
                    DragPayload::Path(path) => path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    DragPayload::Asset(id) => id.to_string(),
                };
                let mut text = canvas::Text::from(label);
                text.position = Point::new(pos.x + 8.0, pos.y);
                text.color = tokens.ui.text_primary.to_iced();
                text.size = (style::FONT_CONTROL * tokens.ui_scale).into();
                text.font = fonts::GEIST_MONO;
                frame.fill_text(text);
            }
        }
        vec![frame.into_geometry()]
    }
}

/// Full-window pointer tracker and drag-release guard layered above the editor.
///
/// When no internal drag is active it only records the last cursor position and never captures
/// events, so ordinary clicks produce no `App::Message` traffic.
pub(crate) struct DragOverlay<'a> {
    pub cursor_tracker: Arc<Mutex<Point>>,
    pub drag: DragSlot,
    pub tokens: &'a ThemeTokens,
}

impl canvas::Program<Message> for DragOverlay<'_> {
    type State = ();

    fn update(
        &self,
        _: &mut (),
        event: &iced::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if let iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) = event
            && let Ok(mut tracker) = self.cursor_tracker.lock()
        {
            *tracker = *position;
        }
        if self.drag.load().is_none() {
            return None;
        }
        let cancel = matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                iced::mouse::Button::Left
            )) | iced::Event::Window(iced::window::Event::Unfocused)
        );
        if cancel {
            return Some(canvas::Action::publish(Message::Browser(Event::DragEnded)));
        }
        if matches!(
            event,
            iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
        ) {
            return Some(canvas::Action::publish(Message::Browser(Event::DragEnded)).and_capture());
        }
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { .. })
        ) && cursor.position_in(bounds).is_some()
        {
            return Some(canvas::Action::request_redraw());
        }
        None
    }

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some(payload) = self.drag.load_full() else {
            return Vec::new();
        };
        let Some(pos) = cursor.position_in(bounds) else {
            return Vec::new();
        };
        let tokens = self.tokens;
        let label = match &*payload {
            DragPayload::Path(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            DragPayload::Asset(id) => id.to_string(),
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let mut text = canvas::Text::from(label);
        text.position = Point::new(pos.x + 10.0, pos.y + 6.0);
        text.color = tokens.ui.text_primary.to_iced();
        text.size = (style::FONT_CONTROL * tokens.ui_scale).into();
        text.font = fonts::GEIST_MONO;
        frame.fill_text(text);
        vec![frame.into_geometry()]
    }
}
