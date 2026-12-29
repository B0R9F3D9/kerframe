//! Compact drag/scrub/wheel numeric field reused across UI panels.

use std::sync::Arc;

use iced::advanced::layout::{self, Layout};
use iced::advanced::text::{Alignment as TextAlignment, Renderer as _, Text};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Renderer, Shell};
use iced::alignment::Vertical;
use iced::keyboard;
use iced::widget::text;
use iced::{
    Background, Border, Element, Fill, Length, Point, Rectangle, Shadow, Size, Theme, mouse,
};

use crate::fonts;
use crate::style;
use crate::theme::ThemeTokens;
use crate::widgets::wheel::Wheel;

const DRAG_THRESHOLD: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrubNumberEvent {
    Preview { value: f32 },
    Commit { value: f32, gesture: bool },
    Cancel,
    BeginText,
    TextCancel,
    TextSubmit,
}

pub struct ScrubNumber<'a, M> {
    pub tokens: &'a ThemeTokens,
    pub label: &'a str,
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub step_per_pixel: f32,
    pub wheel_step: f32,
    pub quantization: f32,
    pub decimals: usize,
    pub editing: bool,
    pub input: Element<'a, M>,
    pub on_event: Arc<dyn Fn(ScrubNumberEvent) -> M + Send + Sync + 'a>,
}

struct Drag {
    start: Point,
    start_value: f32,
    current_value: f32,
    moved: bool,
}

#[derive(Default)]
struct State {
    drag: Option<Drag>,
    pending_cursor: Option<Point>,
    shift: bool,
    wheel: Wheel,
}

impl State {
    fn reset_gesture(&mut self) {
        self.drag = None;
        self.pending_cursor = None;
    }

    fn display_value(&self, fallback: f32) -> f32 {
        self.drag
            .as_ref()
            .map_or(fallback, |drag| drag.current_value)
    }

    fn apply_pending<M>(&mut self, field: &ScrubNumber<'_, M>) -> bool {
        let Some(position) = self.pending_cursor.take() else {
            return false;
        };
        let Some(drag) = self.drag.as_mut() else {
            return false;
        };
        let dx = position.x - drag.start.x;
        if !drag.moved && dx.abs() < DRAG_THRESHOLD {
            return false;
        }
        drag.moved = true;
        let step = field.step_per_pixel() * if self.shift { 0.1 } else { 1.0 };
        let next_value = field.quantize(drag.start_value + dx * step);
        if next_value == drag.current_value {
            return false;
        }
        drag.current_value = next_value;
        true
    }
}

impl<M> ScrubNumber<'_, M> {
    fn range(&self) -> (f32, f32) {
        let min = if self.min.is_finite() { self.min } else { 0.0 };
        let max = if self.max.is_finite() && self.max >= min {
            self.max
        } else {
            min
        };
        (min, max)
    }

    fn step_per_pixel(&self) -> f32 {
        if self.step_per_pixel.is_finite() && self.step_per_pixel > 0.0 {
            self.step_per_pixel
        } else {
            1.0
        }
    }

    fn wheel_step(&self) -> f32 {
        if self.wheel_step.is_finite() && self.wheel_step > 0.0 {
            self.wheel_step
        } else {
            1.0
        }
    }

    fn quantize(&self, value: f32) -> f32 {
        let (min, max) = self.range();
        if !value.is_finite() {
            return min;
        }
        let value = if self.quantization.is_finite() && self.quantization > 0.0 {
            (value / self.quantization).round() * self.quantization
        } else {
            value
        };
        value.clamp(min, max)
    }

    fn handle_editing_event(
        &mut self,
        event: &iced::Event,
        inside: bool,
        shell: &mut Shell<'_, M>,
    ) -> bool {
        if let iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Escape),
            ..
        }) = event
        {
            shell.publish((self.on_event)(ScrubNumberEvent::TextCancel));
            shell.capture_event();
            return true;
        }
        if let iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && !inside
        {
            shell.publish((self.on_event)(ScrubNumberEvent::TextSubmit));
            shell.request_redraw();
            return true;
        }
        false
    }

    fn handle_press(&mut self, state: &mut State, cursor: mouse::Cursor, shell: &mut Shell<'_, M>) {
        let Some(position) = cursor.position() else {
            return;
        };
        let value = self.quantize(self.value);
        state.drag = Some(Drag {
            start: position,
            start_value: value,
            current_value: value,
            moved: false,
        });
        state.pending_cursor = None;
        state.wheel = Wheel::default();
        shell.request_redraw();
        shell.capture_event();
    }

    fn handle_wheel(
        &mut self,
        state: &mut State,
        delta: mouse::ScrollDelta,
        shell: &mut Shell<'_, M>,
    ) {
        let Some(forward) = state.wheel.direction(delta) else {
            return;
        };
        let direction = if forward { -1.0 } else { 1.0 };
        let next_value = self.quantize(self.value + direction * self.wheel_step());
        if (next_value - self.value).abs() > f32::EPSILON {
            shell.publish((self.on_event)(ScrubNumberEvent::Commit {
                value: next_value,
                gesture: false,
            }));
        }
    }

    fn handle_redraw(&mut self, state: &mut State, shell: &mut Shell<'_, M>) {
        if state.apply_pending(self)
            && let Some(drag) = state.drag.as_ref()
        {
            shell.publish((self.on_event)(ScrubNumberEvent::Preview {
                value: drag.current_value,
            }));
        }
    }

    fn handle_release(
        &mut self,
        state: &mut State,
        event: &iced::Event,
        inside: bool,
        shell: &mut Shell<'_, M>,
        capture: bool,
    ) {
        state.apply_pending(self);
        let Some(drag) = state.drag.take() else {
            return;
        };
        state.pending_cursor = None;
        if drag.moved {
            shell.publish((self.on_event)(ScrubNumberEvent::Commit {
                value: drag.current_value,
                gesture: true,
            }));
        } else if inside && matches!(event, iced::Event::Mouse(_)) {
            shell.publish((self.on_event)(ScrubNumberEvent::BeginText));
        }
        shell.request_redraw();
        if capture {
            shell.capture_event();
        }
    }
}

impl<M> Widget<M, Theme, iced::Renderer> for ScrubNumber<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.input)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.input));
    }

    fn size(&self) -> Size<Length> {
        Size::new(
            Fill,
            Length::Fixed(style::CONTROL_HEIGHT * self.tokens.ui_scale),
        )
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let height = style::CONTROL_HEIGHT * self.tokens.ui_scale;
        let size = limits.resolve(
            Fill,
            Length::Fixed(height),
            Size::new(limits.max().width, height),
        );
        self.input.as_widget_mut().layout(
            &mut tree.children[0],
            renderer,
            &layout::Limits::new(size, size),
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.input
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        if let iced::Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
            state.shift = modifiers.shift();
        }
        let bounds = layout.bounds();
        let inside = cursor
            .position()
            .is_some_and(|position| bounds.contains(position) && viewport.contains(position));

        if self.editing {
            if !self.handle_editing_event(event, inside, shell) {
                self.input.as_widget_mut().update(
                    &mut tree.children[0],
                    event,
                    layout,
                    cursor,
                    renderer,
                    clipboard,
                    shell,
                    viewport,
                );
            }
            return;
        }

        match event {
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if inside => {
                self.handle_press(state, cursor, shell);
            }
            iced::Event::Mouse(mouse::Event::WheelScrolled { delta })
                if inside && state.drag.is_none() =>
            {
                shell.capture_event();
                self.handle_wheel(state, *delta, shell);
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { position }) if state.drag.is_some() => {
                state.pending_cursor = Some(*position);
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Window(iced::window::Event::RedrawRequested(_))
                if state.drag.is_some() =>
            {
                self.handle_redraw(state, shell);
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                if state.drag.is_some() =>
            {
                self.handle_release(state, event, inside, shell, true);
            }
            iced::Event::Window(iced::window::Event::Unfocused) if state.drag.is_some() => {
                self.handle_release(state, event, inside, shell, false);
            }
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            }) if state.drag.is_some() => {
                state.reset_gesture();
                shell.publish((self.on_event)(ScrubNumberEvent::Cancel));
                shell.request_redraw();
                shell.capture_event();
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State>();
        if state.drag.is_some() {
            return mouse::Interaction::ResizingHorizontally;
        }
        if cursor.is_over(layout.bounds()) {
            if self.editing {
                mouse::Interaction::Text
            } else {
                mouse::Interaction::ResizingHorizontally
            }
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        if self.editing {
            self.input.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                layout,
                cursor,
                viewport,
            );
            return;
        }
        let state = tree.state.downcast_ref::<State>();
        let bounds = layout.bounds();
        let active = state.drag.is_some();
        let hovered = cursor.is_over(bounds);
        let background = if active || hovered {
            self.tokens.ui.bg_hover.to_iced()
        } else {
            self.tokens.ui.bg_surface.to_iced()
        };
        let border_color = if active {
            self.tokens.nle.selection_ring.to_iced()
        } else {
            self.tokens.ui.border_subtle.to_iced()
        };
        renderer.fill_quad(
            iced::advanced::renderer::Quad {
                bounds,
                border: Border {
                    color: border_color,
                    width: self.tokens.metrics.border_width,
                    radius: (self.tokens.metrics.radius_sm * self.tokens.ui_scale).into(),
                },
                shadow: Shadow::default(),
                snap: true,
            },
            Background::Color(background),
        );
        let s = self.tokens.ui_scale;
        let size = style::FONT_HUD * s;
        let pad = 5.0 * s;
        let content_bounds = Size::new((bounds.width - pad * 2.0).max(1.0), bounds.height);
        renderer.fill_text(
            Text {
                content: self.label.to_owned(),
                font: fonts::GEIST_MONO,
                size: size.into(),
                line_height: text::LineHeight::default(),
                bounds: content_bounds,
                align_x: TextAlignment::Left,
                align_y: Vertical::Center,
                shaping: text::Shaping::Basic,
                wrapping: text::Wrapping::None,
            },
            Point::new(bounds.x + pad, bounds.y + bounds.height * 0.5),
            self.tokens.ui.text_muted.to_iced(),
            *viewport,
        );
        let formatted = format!("{:.*}", self.decimals, state.display_value(self.value));
        renderer.fill_text(
            Text {
                content: formatted,
                font: fonts::GEIST_MONO,
                size: size.into(),
                line_height: text::LineHeight::default(),
                bounds: content_bounds,
                align_x: TextAlignment::Right,
                align_y: Vertical::Center,
                shaping: text::Shaping::Basic,
                wrapping: text::Wrapping::None,
            },
            Point::new(
                bounds.x + bounds.width - pad,
                bounds.y + bounds.height * 0.5,
            ),
            if active {
                self.tokens.nle.selection_ring.to_iced()
            } else {
                self.tokens.ui.text_primary.to_iced()
            },
            *viewport,
        );
    }
}
