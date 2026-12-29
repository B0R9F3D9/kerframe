//! Interactive shader programs for picker areas and clickable swatches.

use std::sync::Arc;

use iced::widget::shader::{self, Action};
use iced::{Rectangle, keyboard, mouse, window};

use super::primitive::{PickerData, PickerPrimitive, PickerTheme, next_picker_id};
use super::{ColorPickerEvent, DragArea, Hsva, Rgba};
use crate::widgets::wheel::Wheel;

fn hsva_array(hsva: Hsva) -> [f32; 4] {
    [hsva.h, hsva.s, hsva.v, hsva.a]
}

fn same_color(a: Hsva, b: Hsva) -> bool {
    (a.h - b.h).abs() < 1e-5
        && (a.s - b.s).abs() < 1e-5
        && (a.v - b.v).abs() < 1e-5
        && (a.a - b.a).abs() < 1e-5
}

struct AreaDrag {
    current: Hsva,
}

pub struct AreaState {
    id: u64,
    drag: Option<AreaDrag>,
    pending_cursor: Option<iced::Point>,
    shift: bool,
    wheel: Wheel,
}

impl Default for AreaState {
    fn default() -> Self {
        Self {
            id: next_picker_id(),
            drag: None,
            pending_cursor: None,
            shift: false,
            wheel: Wheel::default(),
        }
    }
}

impl AreaState {
    fn apply_pending<M, Target>(
        &mut self,
        program: &AreaProgram<M, Target>,
        bounds: Rectangle,
    ) -> bool {
        let Some(position) = self.pending_cursor.take() else {
            return false;
        };
        let Some(drag) = self.drag.as_mut() else {
            return false;
        };
        let next = program.hsva_at(position, bounds);
        if same_color(next, drag.current) {
            return false;
        }
        drag.current = next;
        true
    }
}

pub struct AreaProgram<M, Target> {
    area: DragArea,
    hsva: Hsva,
    theme: PickerTheme,
    on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
}

impl<M, Target> AreaProgram<M, Target> {
    pub fn new(
        area: DragArea,
        hsva: Hsva,
        theme: PickerTheme,
        on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
    ) -> Self {
        Self {
            area,
            hsva,
            theme,
            on_event,
        }
    }

    fn hsva_at(&self, position: iced::Point, bounds: Rectangle) -> Hsva {
        let width = bounds.width.max(1.0);
        let height = bounds.height.max(1.0);
        let x = ((position.x - bounds.x) / width).clamp(0.0, 1.0);
        let y = ((position.y - bounds.y) / height).clamp(0.0, 1.0);
        let pad = height * 0.5;
        let span = (width - 2.0 * pad).max(1.0);
        let track = ((position.x - bounds.x - pad) / span).clamp(0.0, 1.0);
        match self.area {
            DragArea::Sv => Hsva {
                s: x,
                v: 1.0 - y,
                ..self.hsva
            },
            DragArea::Hue => Hsva {
                h: track * 360.0,
                ..self.hsva
            },
            DragArea::Alpha => Hsva {
                a: track,
                ..self.hsva
            },
        }
    }

    fn emit(&self, event: ColorPickerEvent<Target>, capture: bool) -> Action<M> {
        let action = Action::publish((self.on_event)(event));
        if capture {
            action.and_capture()
        } else {
            action
        }
    }
}

impl<M, Target> shader::Program<M> for AreaProgram<M, Target> {
    type State = AreaState;
    type Primitive = PickerPrimitive;

    fn update(
        &self,
        state: &mut Self::State,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<M>> {
        if let iced::Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
            state.shift = modifiers.shift();
            return None;
        }
        let inside = cursor.is_over(bounds);
        match event {
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                if inside && state.drag.is_none() =>
            {
                let position = cursor.position()?;
                state.drag = Some(AreaDrag { current: self.hsva });
                state.pending_cursor = Some(position);
                state.wheel = Wheel::default();
                Some(Action::request_redraw().and_capture())
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { position }) if state.drag.is_some() => {
                state.pending_cursor = Some(*position);
                Some(Action::request_redraw().and_capture())
            }
            iced::Event::Window(window::Event::RedrawRequested(_)) if state.drag.is_some() => {
                if state.apply_pending(self, bounds) {
                    let hsva = state.drag.as_ref()?.current;
                    let message = (self.on_event)(ColorPickerEvent::AreaPreview {
                        area: self.area,
                        hsva,
                    });
                    Some(Action::publish(message))
                } else {
                    None
                }
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                if state.drag.is_some() =>
            {
                state.apply_pending(self, bounds);
                let drag = state.drag.take()?;
                state.pending_cursor = None;
                Some(self.emit(ColorPickerEvent::AreaCommit { hsva: drag.current }, true))
            }
            iced::Event::Window(window::Event::Unfocused) if state.drag.is_some() => {
                state.apply_pending(self, bounds);
                let drag = state.drag.take()?;
                state.pending_cursor = None;
                Some(self.emit(ColorPickerEvent::AreaCommit { hsva: drag.current }, false))
            }
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            }) if state.drag.is_some() => {
                state.drag = None;
                state.pending_cursor = None;
                Some(self.emit(ColorPickerEvent::AreaCancel, true))
            }
            iced::Event::Mouse(mouse::Event::WheelScrolled { delta })
                if inside && state.drag.is_none() =>
            {
                if let Some(forward) = state.wheel.direction(*delta) {
                    Some(self.emit(
                        ColorPickerEvent::AreaWheel {
                            area: self.area,
                            forward,
                            shift: state.shift,
                        },
                        true,
                    ))
                } else {
                    Some(Action::capture())
                }
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        _cursor: mouse::Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        let hsva = state.drag.as_ref().map_or(self.hsva, |drag| drag.current);
        let values = hsva_array(hsva);
        let data = match self.area {
            DragArea::Sv => PickerData::sv(bounds.width, bounds.height, values, &self.theme),
            DragArea::Hue => PickerData::hue(bounds.width, bounds.height, values, &self.theme),
            DragArea::Alpha => PickerData::alpha(bounds.width, bounds.height, values, &self.theme),
        };
        PickerPrimitive::new(state.id, data)
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.drag.is_some() || cursor.is_over(bounds) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }
}

pub struct SwatchState {
    id: u64,
}

impl Default for SwatchState {
    fn default() -> Self {
        Self {
            id: next_picker_id(),
        }
    }
}

pub enum SwatchKind<Target> {
    Trigger(Target),
    Split,
    Preset(Rgba),
}

pub struct SwatchProgram<M, Target> {
    kind: SwatchKind<Target>,
    color: Rgba,
    original: Option<Rgba>,
    active: bool,
    radius: f32,
    theme: PickerTheme,
    on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
}

impl<M, Target> SwatchProgram<M, Target> {
    #[must_use]
    pub fn trigger(
        target: Target,
        color: Rgba,
        active: bool,
        theme: PickerTheme,
        on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
    ) -> Self {
        Self {
            kind: SwatchKind::Trigger(target),
            color,
            original: None,
            active,
            radius: theme.radius_sm,
            theme,
            on_event,
        }
    }

    #[must_use]
    pub fn split(
        original: Rgba,
        color: Rgba,
        theme: PickerTheme,
        on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
    ) -> Self {
        Self {
            kind: SwatchKind::Split,
            color,
            original: Some(original),
            active: false,
            radius: theme.radius_sm,
            theme,
            on_event,
        }
    }

    #[must_use]
    pub fn preset(
        color: Rgba,
        active: bool,
        theme: PickerTheme,
        on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
    ) -> Self {
        Self {
            kind: SwatchKind::Preset(color),
            color,
            original: None,
            active,
            radius: (theme.radius_sm * 0.75).max(2.0),
            theme,
            on_event,
        }
    }

    fn emit(&self, event: ColorPickerEvent<Target>) -> Action<M> {
        Action::publish((self.on_event)(event)).and_capture()
    }
}

impl<M, Target: Clone> shader::Program<M> for SwatchProgram<M, Target> {
    type State = SwatchState;
    type Primitive = PickerPrimitive;

    fn update(
        &self,
        _state: &mut Self::State,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<M>> {
        if !cursor.is_over(bounds)
            || !matches!(
                event,
                iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            )
        {
            return None;
        }
        match &self.kind {
            SwatchKind::Trigger(target) => {
                let anchor = cursor.position().map_or(bounds, |position| {
                    Rectangle::new(position, iced::Size::ZERO)
                });
                Some(self.emit(ColorPickerEvent::Open {
                    target: target.clone(),
                    anchor,
                }))
            }
            SwatchKind::Split => {
                let left = cursor
                    .position()
                    .is_some_and(|position| position.x < bounds.x + bounds.width * 0.5);
                if left {
                    Some(self.emit(ColorPickerEvent::RevertOriginal))
                } else {
                    Some(Action::capture())
                }
            }
            SwatchKind::Preset(color) => Some(self.emit(ColorPickerEvent::PickPreset(*color))),
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        _cursor: mouse::Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        let border = if self.active {
            self.theme.accent
        } else {
            self.theme.border
        };
        let data = PickerData::swatch(
            bounds.width,
            bounds.height,
            self.radius,
            self.color,
            self.original,
            border,
            &self.theme,
        );
        PickerPrimitive::new(state.id, data)
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if cursor.is_over(bounds) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }
}
