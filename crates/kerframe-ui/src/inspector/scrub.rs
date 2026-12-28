//! Drag-to-scrub numeric field. `CursorMoved` stays local to the widget; only
//! `RedrawRequested` recomputes the transient preview, and release publishes one commit.

use std::sync::Arc;
use std::time::{Duration, Instant};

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
use kerframe_core::ProjectSnapshot;

use super::model::InspectorField;
use crate::app::Message;
use crate::fonts;
use crate::preview_control::{ActiveInteractiveEdit, InteractiveEditKind, PreviewController};
use crate::style;
use crate::theme::ThemeTokens;

const DRAG_THRESHOLD: f32 = 3.0;
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(320);

pub(crate) struct ScrubField<'a> {
    pub tokens: ThemeTokens,
    pub field: InspectorField,
    pub value: f32,
    pub suffix: &'static str,
    pub step_per_pixel: f32,
    pub editing: bool,
    pub snapshot: Arc<ProjectSnapshot>,
    pub controller: Arc<PreviewController>,
    pub input: Element<'a, Message>,
}

struct Drag {
    start: Point,
    start_value: f32,
    current: f32,
    moved: bool,
}

#[derive(Default)]
pub(crate) struct State {
    field_key: Option<String>,
    drag: Option<Drag>,
    pending_cursor: Option<Point>,
    current: Option<f32>,
    last_click: Option<(Instant, Point)>,
    token: Option<ActiveInteractiveEdit>,
    shift: bool,
    wheel: crate::widgets::wheel::Wheel,
}

impl State {
    fn sync(&mut self, key: &str) {
        if self.field_key.as_deref() != Some(key) {
            *self = Self {
                field_key: Some(key.to_owned()),
                shift: self.shift,
                ..Self::default()
            };
        }
    }

    fn reset_gesture(&mut self) {
        self.drag = None;
        self.pending_cursor = None;
        self.current = None;
        self.token = None;
    }

    fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    fn display_value(&self, committed: f32) -> f32 {
        self.current.unwrap_or(committed)
    }

    fn advance_drag_value(&mut self, value: f32, moved: bool) -> bool {
        let Some(drag) = self.drag.as_mut() else {
            return false;
        };
        drag.moved = true;
        if (drag.current - value).abs() <= f32::EPSILON && moved {
            return false;
        }
        drag.current = value;
        self.current = Some(value);
        true
    }

    fn apply_pending(&mut self, field: &ScrubField<'_>) -> bool {
        let Some(position) = self.pending_cursor.take() else {
            return self.drag.as_ref().is_some_and(|drag| drag.moved);
        };
        let Some(drag) = self.drag.as_ref() else {
            return false;
        };
        let start_x = drag.start.x;
        let start_value = drag.start_value;
        let moved = drag.moved;
        if !moved && (position.x - start_x).abs() < DRAG_THRESHOLD {
            return false;
        }
        let token = if moved {
            self.token
        } else {
            let token = field.controller.begin_interactive_edit(
                InteractiveEditKind::InspectorDrag,
                field.snapshot.identity(),
                field.snapshot.revision(),
            );
            self.token = field.controller.is_edit_active(token).then_some(token);
            self.token
        };
        let value = field.value_for(position.x, start_x, start_value, self.shift);
        if !self.advance_drag_value(value, moved) {
            return true;
        }
        if let Some(token) = token {
            field.apply_preview(token, value);
        }
        true
    }
}

impl ScrubField<'_> {
    fn quantize(&self, value: f32, shift: bool) -> f32 {
        let decimals = self.field.decimals() as i32;
        let quantum = 10_f32.powi(-decimals) * if shift { 0.1 } else { 1.0 };
        let project = self.snapshot.project();
        self.field
            .clamp_in(project, (value / quantum).round() * quantum)
    }

    fn value_for(&self, cursor_x: f32, start_x: f32, start_value: f32, shift: bool) -> f32 {
        let step = self.step_per_pixel * if shift { 0.1 } else { 1.0 };
        let project = self.snapshot.project();
        let raw = start_value + (cursor_x - start_x) * step;
        self.quantize(self.field.clamp_in(project, raw), shift)
    }

    fn apply_preview(&self, token: ActiveInteractiveEdit, value: f32) {
        if let Some(linear) = self.field.live_clip_volume(value)
            && let Some(clip_id) = self.field.clip_id()
        {
            self.controller.preview_clip_volume(clip_id, linear);
            return;
        }
        if let Some(track_id) = self
            .field
            .track_id()
            .filter(|_| self.field.is_live_track_gain())
        {
            self.controller.preview_track_gain(track_id, value);
            return;
        }
        if !self.field.supports_visual_preview() {
            return;
        }
        let mut project = self.snapshot.project().clone();
        if self.field.apply_preview(&mut project, value) {
            self.controller.preview_inspector_project(token, project);
        }
    }

    fn cancel_preview(&self, token: ActiveInteractiveEdit) {
        if let Some(clip_id) = self.field.clip_id().filter(|_| self.field.is_live_volume()) {
            self.controller.clear_clip_volume_preview(clip_id);
        }
        if self.field.is_live_track_gain() && self.field.track_id().is_some() {
            self.controller.clear_track_gain_preview();
        }
        let live_audio = self.field.is_live_volume() || self.field.is_live_track_gain();
        self.controller.finish_inspector_edit(token, !live_audio);
    }

    fn draw_normal(
        &self,
        renderer: &mut iced::Renderer,
        bounds: Rectangle,
        cursor: mouse::Cursor,
        state: &State,
        viewport: &Rectangle,
    ) {
        let active = state.is_dragging();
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
        let display = state.display_value(self.value);
        let formatted = format!(
            "{}{}",
            super::format_field_value(&self.field, display),
            self.suffix
        );
        let s = self.tokens.ui_scale;
        let size = style::FONT_HUD * s;
        let pad = 6.0 * s;
        let content_bounds = Size::new((bounds.width - pad * 2.0).max(1.0), bounds.height);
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

impl Widget<Message, Theme, iced::Renderer> for ScrubField<'_> {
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
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        state.sync(&self.field.key());
        if let iced::Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
            state.shift = modifiers.shift();
        }
        let bounds = layout.bounds();
        let inside = cursor
            .position()
            .is_some_and(|position| bounds.contains(position) && viewport.contains(position));

        if self.editing {
            if let iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            }) = event
            {
                shell.publish(Message::InspectorCancelText(self.field.clone()));
                shell.capture_event();
                return;
            }
            if let iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event {
                if inside {
                    if let Some(position) = cursor.position() {
                        let now = Instant::now();
                        if state.last_click.is_some_and(|(at, last)| {
                            now.saturating_duration_since(at) <= DOUBLE_CLICK_WINDOW
                                && (last.x - position.x).abs() <= 6.0
                                && (last.y - position.y).abs() <= 6.0
                        }) {
                            state.last_click = None;
                            state.reset_gesture();
                            let reset = self.field.reset_value_in(self.snapshot.project());
                            shell.publish(Message::InspectorCommit {
                                field: self.field.clone(),
                                value: reset,
                                gesture: false,
                            });
                            shell.capture_event();
                            return;
                        }
                        state.last_click = Some((now, position));
                    }
                } else {
                    shell.publish(Message::InspectorSubmitText(self.field.clone()));
                    shell.request_redraw();
                    return;
                }
            }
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
            return;
        }

        match event {
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if inside => {
                let Some(position) = cursor.position() else {
                    return;
                };
                let now = Instant::now();
                if state.last_click.is_some_and(|(at, last)| {
                    now.saturating_duration_since(at) <= DOUBLE_CLICK_WINDOW
                        && (last.x - position.x).abs() <= 6.0
                        && (last.y - position.y).abs() <= 6.0
                }) {
                    state.last_click = None;
                    state.reset_gesture();
                    let reset = self.field.reset_value_in(self.snapshot.project());
                    shell.publish(Message::InspectorCommit {
                        field: self.field.clone(),
                        value: reset,
                        gesture: false,
                    });
                    shell.capture_event();
                    return;
                }
                state.last_click = Some((now, position));
                state.drag = Some(Drag {
                    start: position,
                    start_value: self.value,
                    current: self.value,
                    moved: false,
                });
                state.pending_cursor = None;
                state.current = None;
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Mouse(mouse::Event::WheelScrolled { delta })
                if inside && !state.is_dragging() =>
            {
                shell.capture_event();
                if let Some(down) = state.wheel.direction(*delta) {
                    let value = match (&self.field, down) {
                        (InspectorField::AudioMicroFade(_), false) if self.value == 0. => 5.,
                        (InspectorField::AudioMicroFade(_), true) if self.value <= 5. => 0.,
                        _ => {
                            self.value_for(if down { -1. } else { 1. }, 0., self.value, state.shift)
                        }
                    };
                    if (value - self.value).abs() > f32::EPSILON {
                        shell.publish(Message::InspectorCommit {
                            field: self.field.clone(),
                            value,
                            gesture: false,
                        });
                    }
                }
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { position }) if state.drag.is_some() => {
                state.pending_cursor = Some(*position);
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Window(iced::window::Event::RedrawRequested(_))
                if state.drag.is_some() =>
            {
                state.apply_pending(self);
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | iced::Event::Window(iced::window::Event::Unfocused)
                if state.is_dragging() =>
            {
                state.apply_pending(self);
                let Some(drag) = state.drag.take() else {
                    return;
                };
                let changed = (drag.current - drag.start_value).abs() > f32::EPSILON;
                if let Some(token) = state.token.take() {
                    if changed {
                        self.controller.finish_inspector_edit(token, false);
                    } else {
                        self.cancel_preview(token);
                    }
                }
                state.reset_gesture();
                if drag.moved {
                    state.last_click = None;
                }
                if changed {
                    shell.publish(Message::InspectorCommit {
                        field: self.field.clone(),
                        value: drag.current,
                        gesture: true,
                    });
                } else if !drag.moved && inside && matches!(event, iced::Event::Mouse(_)) {
                    shell.publish(Message::InspectorBeginText(self.field.clone()));
                }
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            })
            | iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
                if state.drag.is_some() =>
            {
                let token = state.token.take();
                state.reset_gesture();
                if let Some(token) = token {
                    self.cancel_preview(token);
                }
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
        self.draw_normal(renderer, layout.bounds(), cursor, state, viewport);
    }
}
