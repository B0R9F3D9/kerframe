//! Compact drag/scrub/wheel numeric channel field for the color picker.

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

use super::{ChannelId, ChannelMode, ColorPickerEvent, Hsva};

use crate::fonts;
use crate::style;
use crate::theme::ThemeTokens;
use crate::widgets::wheel::Wheel;

const DRAG_THRESHOLD: f32 = 3.0;

#[must_use]
pub fn channel_input_id(channel: ChannelId) -> iced::widget::Id {
    iced::widget::Id::from(format!("color-picker-channel:{}", channel.label()))
}

fn same_hsva(a: Hsva, b: Hsva) -> bool {
    (a.h - b.h).abs() < 1e-5
        && (a.s - b.s).abs() < 1e-5
        && (a.v - b.v).abs() < 1e-5
        && (a.a - b.a).abs() < 1e-5
}

fn quantize(channel: ChannelId, mode: ChannelMode, value: f32) -> f32 {
    let (min, max) = match (mode, channel) {
        (ChannelMode::Rgb, ChannelId::R | ChannelId::G | ChannelId::B) => (0.0, 255.0),
        (ChannelMode::Hsv, ChannelId::H) => (0.0, 360.0),
        (_, ChannelId::A) => (0.0, 100.0),
        (_, ChannelId::S | ChannelId::V) => (0.0, 100.0),
        _ => (0.0, 255.0),
    };
    if value.is_finite() {
        value.round().clamp(min, max)
    } else {
        min
    }
}

pub struct ChannelField<'a, M, Target> {
    pub tokens: ThemeTokens,
    pub channel: ChannelId,
    pub mode: ChannelMode,
    pub hsva: Hsva,
    pub value: f32,
    pub editing: bool,
    pub input: Element<'a, M>,
    pub on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
}

struct ChannelDrag {
    start: Point,
    start_value: f32,
    start_hsva: Hsva,
    current_value: f32,
    current_hsva: Hsva,
    moved: bool,
}

#[derive(Default)]
struct State {
    key: Option<(ChannelMode, ChannelId)>,
    drag: Option<ChannelDrag>,
    pending_cursor: Option<Point>,
    shift: bool,
    wheel: Wheel,
}

impl State {
    fn sync(&mut self, mode: ChannelMode, channel: ChannelId) {
        if self.key != Some((mode, channel)) {
            let shift = self.shift;
            *self = Self {
                key: Some((mode, channel)),
                shift,
                ..Self::default()
            };
        }
    }

    fn reset_gesture(&mut self) {
        self.drag = None;
        self.pending_cursor = None;
    }

    fn display_value(&self, fallback: f32) -> f32 {
        self.drag
            .as_ref()
            .map_or(fallback, |drag| drag.current_value)
    }

    fn apply_pending<M, Target>(&mut self, field: &ChannelField<'_, M, Target>) -> bool {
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
        let step = field.channel.step_per_pixel(field.mode) * if self.shift { 0.1 } else { 1.0 };
        let next_value = quantize(field.channel, field.mode, drag.start_value + dx * step);
        let next_hsva = field
            .channel
            .apply_display_value(drag.start_hsva, field.mode, next_value);
        if (next_value - drag.current_value).abs() <= f32::EPSILON
            && same_hsva(next_hsva, drag.current_hsva)
        {
            return false;
        }
        drag.current_value = next_value;
        drag.current_hsva = next_hsva;
        true
    }
}

impl<M, Target> ChannelField<'_, M, Target> {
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
            shell.publish((self.on_event)(ColorPickerEvent::ChannelTextCancel));
            shell.capture_event();
            return true;
        }
        if let iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && !inside
        {
            shell.publish((self.on_event)(ColorPickerEvent::ChannelTextSubmit {
                channel: self.channel,
            }));
            shell.request_redraw();
            return true;
        }
        false
    }

    fn handle_press(&mut self, state: &mut State, cursor: mouse::Cursor, shell: &mut Shell<'_, M>) {
        let Some(position) = cursor.position() else {
            return;
        };
        state.drag = Some(ChannelDrag {
            start: position,
            start_value: self.value,
            start_hsva: self.hsva,
            current_value: self.value,
            current_hsva: self.hsva,
            moved: false,
        });
        state.pending_cursor = None;
        state.wheel = Wheel::default();
        shell.request_redraw();
        shell.capture_event();
    }

    fn handle_wheel(&self, state: &mut State, delta: mouse::ScrollDelta, shell: &mut Shell<'_, M>) {
        if let Some(forward) = state.wheel.direction(delta) {
            let direction = if forward { -1.0 } else { 1.0 };
            let next_value = quantize(self.channel, self.mode, self.value + direction);
            let next_hsva = self
                .channel
                .apply_display_value(self.hsva, self.mode, next_value);
            if !same_hsva(next_hsva, self.hsva) {
                shell.publish((self.on_event)(ColorPickerEvent::ChannelCommit {
                    channel: self.channel,
                    hsva: next_hsva,
                    gesture: false,
                }));
            }
        }
    }

    fn handle_redraw(&mut self, state: &mut State, shell: &mut Shell<'_, M>) {
        if state.apply_pending(self)
            && let Some(drag) = state.drag.as_ref()
        {
            shell.publish((self.on_event)(ColorPickerEvent::ChannelPreview {
                channel: self.channel,
                hsva: drag.current_hsva,
            }));
        }
    }

    fn handle_release(
        &mut self,
        state: &mut State,
        event: &iced::Event,
        inside: bool,
        shell: &mut Shell<'_, M>,
    ) {
        state.apply_pending(self);
        let Some(drag) = state.drag.take() else {
            return;
        };
        state.pending_cursor = None;
        if drag.moved {
            shell.publish((self.on_event)(ColorPickerEvent::ChannelCommit {
                channel: self.channel,
                hsva: drag.current_hsva,
                gesture: true,
            }));
        } else if inside && matches!(event, iced::Event::Mouse(_)) {
            shell.publish((self.on_event)(ColorPickerEvent::ChannelBeginText {
                channel: self.channel,
            }));
        }
        shell.request_redraw();
        shell.capture_event();
    }
}

impl<M, Target> Widget<M, Theme, iced::Renderer> for ChannelField<'_, M, Target> {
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
        let child = self.input.as_widget_mut().layout(
            &mut tree.children[0],
            renderer,
            &layout::Limits::new(size, size),
        );
        layout::Node::with_children(size, vec![child])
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
        state.sync(self.mode, self.channel);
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
            | iced::Event::Window(iced::window::Event::Unfocused)
                if state.drag.is_some() =>
            {
                self.handle_release(state, event, inside, shell);
            }
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            }) if state.drag.is_some() => {
                state.reset_gesture();
                shell.publish((self.on_event)(ColorPickerEvent::ChannelCancel));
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
                    radius: self.tokens.metrics.radius_sm.into(),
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
                content: self.channel.label().to_owned(),
                font: fonts::GEIST_MONO,
                size: size.into(),
                line_height: text::LineHeight::default(),
                bounds: content_bounds,
                align_x: TextAlignment::Left,
                align_y: Vertical::Center,
                shaping: text::Shaping::Advanced,
                wrapping: text::Wrapping::None,
            },
            Point::new(bounds.x + pad, bounds.y + bounds.height * 0.5),
            self.tokens.ui.text_muted.to_iced(),
            *viewport,
        );
        let formatted = format!("{:.0}", state.display_value(self.value));
        renderer.fill_text(
            Text {
                content: formatted,
                font: fonts::GEIST_MONO,
                size: size.into(),
                line_height: text::LineHeight::default(),
                bounds: content_bounds,
                align_x: TextAlignment::Right,
                align_y: Vertical::Center,
                shaping: text::Shaping::Advanced,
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
