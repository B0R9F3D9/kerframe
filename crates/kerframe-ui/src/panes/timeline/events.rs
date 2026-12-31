use std::collections::BTreeSet;
use std::time::Duration;

use iced::widget::canvas;
use iced::{Point, Rectangle, Theme};

use super::handles;
use super::{
    REDRAW_INTERVAL, TimelineHit, TimelineMessage, TimelineProgram, TimelineState, TimelineTool,
    hit_test_timeline,
};

impl TimelineProgram<'_> {
    pub(crate) fn cancel_inactive_handle<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        event: &canvas::Event,
    ) -> Option<canvas::Action<Message>> {
        let inactive = state.handle.as_ref().is_some_and(|d| {
            self.preview_controller
                .as_ref()
                .is_none_or(|c| !c.is_edit_active(d.token))
        });
        let cancel_event = matches!(
            event,
            canvas::Event::Window(iced::window::Event::Unfocused)
                | canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                    key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                    ..
                })
        );
        if !(inactive || cancel_event) {
            return None;
        }
        let d = state.handle.take()?;
        let controller = self.preview_controller.as_ref()?;
        state.pending_cursor = None;
        if let handles::Handle::Volume(id, ..) = &d.handle {
            controller.clear_clip_volume_preview(id);
        }
        controller.finish_move_edit(d.token, true);
        Some(canvas::Action::request_redraw().and_capture())
    }

    pub(crate) fn handle_key_event<Message: TimelineMessage>(
        state: &mut TimelineState,
        event: &canvas::Event,
    ) -> Option<canvas::Action<Message>> {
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
        None
    }

    pub(crate) fn cancel_stale_scrub(&self, state: &mut TimelineState) {
        let scrub_stale = state.scrubbing
            && state.scrub_edit.is_some_and(|token| {
                token.identity != self.snapshot.identity()
                    || token.revision != self.snapshot.revision()
                    || self
                        .preview_controller
                        .as_ref()
                        .is_some_and(|controller| !controller.is_edit_active(token))
            });
        if !scrub_stale {
            return;
        }
        state.scrubbing = false;
        state.resume_after_scrub = false;
        state.scrub_dragged = false;
        state.scrub_origin = None;
        state.pending_cursor = None;
        state.scrub_edit = None;
    }

    pub(crate) fn handle_escape_or_unfocus<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        event: &canvas::Event,
    ) -> Option<canvas::Action<Message>> {
        if matches!(
            event,
            canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
        ) && let Some(drag) = state.clip_drag.take()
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
        if matches!(
            event,
            canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
        ) && state.marquee.take().is_some()
        {
            state.pending_cursor = None;
            return Some(canvas::Action::request_redraw().and_capture());
        }
        if matches!(event, canvas::Event::Window(iced::window::Event::Unfocused)) {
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
        None
    }

    pub(crate) fn handle_redraw_event<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
    ) -> Option<canvas::Action<Message>> {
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
        None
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
        if let Some(action) = self.cancel_inactive_handle(state, event) {
            return Some(action);
        }
        if let Some(action) = Self::handle_key_event(state, event) {
            return Some(action);
        }
        self.cancel_stale_scrub(state);
        if let Some(action) = self.handle_escape_or_unfocus(state, event) {
            return Some(action);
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
            return self.handle_redraw_event(state, bounds);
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
        cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let viewport = self.viewport_for_bounds(bounds);
        let static_geometry = self.cache.draw(renderer, bounds.size(), |frame| {
            self.draw_static(frame, &viewport)
        });
        let label_geometry = self.label_geometry(renderer, bounds);
        let overlay = self.draw_overlay_geometry(state, renderer, bounds, cursor);
        vec![static_geometry, label_geometry, overlay]
    }
}
