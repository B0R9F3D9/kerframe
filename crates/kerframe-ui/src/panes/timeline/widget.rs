//! Timeline canvas widget wrapper and lightweight timecode canvas program.

use std::marker::PhantomData;
use std::sync::Arc;

use iced::advanced::Renderer as _;
use iced::advanced::graphics::geometry::Renderer as GeometryRenderer;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell, renderer};
use iced::widget::canvas;
use iced::{Element, Length, Point, Rectangle, Size, Theme, Vector};
use iced_wgpu::primitive::Renderer as PrimitiveRenderer;

use super::{
    REDRAW_INTERVAL, TimeUs, TimelineMessage, TimelineMode, TimelineProgram, TimelineState,
    format_timecode_us,
};
use kerframe_design::fonts;
use kerframe_design::theme::ThemeTokens;

pub(crate) fn clipped_bounds(bounds: Rectangle, viewport: &Rectangle) -> Option<Rectangle> {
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

    pub(crate) fn update_input_clipped(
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
        cursor: iced::mouse::Cursor,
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
                .draw_overlay_geometry(state, &*renderer, bounds, cursor);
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
