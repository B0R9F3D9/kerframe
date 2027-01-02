//! Splitter widgets and shared shell layout helpers.

use crate::app::{App, Message, PanelKind, SplitterKind};
use crate::panes::timeline::RULER_HEIGHT;
use crate::protocol::ui_layout::PANEL_HEADER_HEIGHT;
use crate::protocol::ui_layout::UiLayout;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell};
use iced::widget::{button, column, container, space, text};
use iced::{
    Background, Border, Element, Fill, Length, Point, Rectangle, Shadow, Size, Theme, Vector, mouse,
};
use kerframe_design::style;
use kerframe_design::style::button_ghost;
use kerframe_design::widgets::{controls::FOOTER_HEIGHT, menu};

pub(crate) const SPLITTER_THICKNESS: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitterOrientation {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug)]
struct DragState {
    start_pointer: f32,
    start_size: f32,
    last_size: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct SplitterState {
    drag: Option<DragState>,
}

pub(crate) struct SplitterWidget<'a> {
    pub(crate) kind: SplitterKind,
    pub(crate) orientation: SplitterOrientation,
    pub(crate) current_size: f32,
    pub(crate) min_size: f32,
    pub(crate) max_size: f32,
    pub(crate) scale: f32,
    pub(crate) line_color: iced::Color,
    pub(crate) active_color: iced::Color,
    pub(crate) background: iced::Color,
    pub(crate) on_commit: Box<dyn Fn(f32) -> Message + 'a>,
}

impl<'a> SplitterWidget<'a> {
    fn pointer_axis(&self, point: Point) -> f32 {
        match self.orientation {
            SplitterOrientation::Vertical => point.x,
            SplitterOrientation::Horizontal => point.y,
        }
    }

    fn size_for_delta(&self, drag: &DragState, pointer: f32) -> f32 {
        let delta = match (self.kind, self.orientation) {
            (SplitterKind::LeftWidth, _) => pointer - drag.start_pointer,
            (SplitterKind::InspectorWidth, _) => drag.start_pointer - pointer,
            (SplitterKind::TimelineHeight, _) => drag.start_pointer - pointer,
        };
        (drag.start_size + delta / self.scale)
            .clamp(self.min_size, self.max_size.max(self.min_size))
    }
}

impl<'a> Widget<Message, Theme, iced::Renderer> for SplitterWidget<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<SplitterState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(SplitterState::default())
    }

    fn children(&self) -> Vec<Tree> {
        Vec::new()
    }

    fn diff(&self, _tree: &mut Tree) {}

    fn size(&self) -> Size<Length> {
        let thickness = SPLITTER_THICKNESS * self.scale;
        match self.orientation {
            SplitterOrientation::Vertical => Size::new(Length::Fixed(thickness), Fill),
            SplitterOrientation::Horizontal => Size::new(Fill, Length::Fixed(thickness)),
        }
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let thickness = SPLITTER_THICKNESS * self.scale;
        let size = match self.orientation {
            SplitterOrientation::Vertical => limits.resolve(
                Length::Fixed(thickness),
                Fill,
                Size::new(thickness, limits.max().height),
            ),
            SplitterOrientation::Horizontal => limits.resolve(
                Fill,
                Length::Fixed(thickness),
                Size::new(limits.max().width, thickness),
            ),
        };
        layout::Node::new(size)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let state = tree.state.downcast_mut::<SplitterState>();
        match event {
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                // Only start a drag when the press lands inside this splitter and its viewport.
                let Some(position) = cursor.position() else {
                    return;
                };
                if !bounds.contains(position) || !viewport.contains(position) {
                    return;
                }
                let axis = self.pointer_axis(position);
                let size = self.current_size.max(self.min_size);
                state.drag = Some(DragState {
                    start_pointer: axis,
                    start_size: size,
                    last_size: size,
                });
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let Some(drag) = state.drag.as_mut() else {
                    return;
                };
                // `Cursor::Unavailable` means the pointer left the window; keep the last
                // valid clamped size until release.
                if let Some(position) = cursor.position() {
                    drag.last_size = self.size_for_delta(drag, self.pointer_axis(position));
                }
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let Some(drag) = state.drag.take() else {
                    return;
                };
                // Release outside the window is still a valid end of the drag; use the last
                // clamped size when no pointer position is available.
                let final_size = match (cursor.position(), cursor.is_over(bounds)) {
                    (Some(position), true) => {
                        self.size_for_delta(&drag, self.pointer_axis(position))
                    }
                    (Some(position), false) => {
                        self.size_for_delta(&drag, self.pointer_axis(position))
                    }
                    (None, _) => drag.last_size,
                };
                let final_size = final_size.clamp(self.min_size, self.max_size.max(self.min_size));
                shell.publish((self.on_commit)(final_size));
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Window(iced::window::Event::Unfocused) if state.drag.is_some() => {
                let drag = state.drag.take().unwrap_or(DragState {
                    start_pointer: 0.0,
                    start_size: self.current_size,
                    last_size: self.current_size,
                });
                shell.publish((self.on_commit)(
                    drag.last_size
                        .clamp(self.min_size, self.max_size.max(self.min_size)),
                ));
                shell.request_redraw();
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
        let state = tree.state.downcast_ref::<SplitterState>();
        if state.drag.is_some() || cursor.is_over(layout.bounds()) {
            match self.orientation {
                SplitterOrientation::Vertical => mouse::Interaction::ResizingHorizontally,
                SplitterOrientation::Horizontal => mouse::Interaction::ResizingVertically,
            }
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer;
        let bounds = layout.bounds();
        let state = tree.state.downcast_ref::<SplitterState>();
        let active = state.drag.is_some() || cursor.is_over(bounds);
        renderer.fill_quad(
            iced::advanced::renderer::Quad {
                bounds,
                border: Border::default(),
                shadow: Shadow::default(),
                snap: true,
            },
            Background::Color(self.background),
        );
        let line_width = if active { 2.0 } else { 1.0 };
        let line = match self.orientation {
            SplitterOrientation::Vertical => Rectangle {
                x: bounds.x + (bounds.width - line_width) / 2.0,
                y: bounds.y,
                width: line_width,
                height: bounds.height,
            },
            SplitterOrientation::Horizontal => Rectangle {
                x: bounds.x,
                y: bounds.y + (bounds.height - line_width) / 2.0,
                width: bounds.width,
                height: line_width,
            },
        };
        renderer.fill_quad(
            iced::advanced::renderer::Quad {
                bounds: line,
                border: Border::default(),
                shadow: Shadow::default(),
                snap: true,
            },
            Background::Color(if active {
                self.active_color
            } else {
                self.line_color
            }),
        );
    }
    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        _: &iced::Renderer,
        _: &Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, Theme, iced::Renderer>> {
        let drag = tree.state.downcast_ref::<SplitterState>().drag?;
        let b = layout.bounds() + translation;
        let delta = (drag.last_size - drag.start_size) * self.scale;
        let rect = match self.kind {
            SplitterKind::LeftWidth | SplitterKind::InspectorWidth => Rectangle {
                x: b.center_x() - 1.
                    + if self.kind == SplitterKind::LeftWidth {
                        delta
                    } else {
                        -delta
                    },
                width: 2.,
                ..b
            },
            SplitterKind::TimelineHeight => Rectangle {
                y: b.center_y() - 1. - delta,
                height: 2.,
                ..b
            },
        };
        Some(iced::advanced::overlay::Element::new(Box::new(Guide(
            rect,
            self.active_color,
        ))))
    }
}
struct Guide(Rectangle, iced::Color);
impl iced::advanced::Overlay<Message, Theme, iced::Renderer> for Guide {
    fn layout(&mut self, _: &iced::Renderer, _: Size) -> layout::Node {
        layout::Node::new(self.0.size()).move_to(self.0.position())
    }
    fn draw(
        &self,
        r: &mut iced::Renderer,
        _: &Theme,
        _: &iced::advanced::renderer::Style,
        l: Layout<'_>,
        _: mouse::Cursor,
    ) {
        use iced::advanced::Renderer;
        r.with_layer(l.bounds(), |r| {
            r.fill_quad(
                iced::advanced::renderer::Quad {
                    bounds: l.bounds(),
                    ..Default::default()
                },
                self.1,
            )
        });
    }
}

impl App {
    pub(crate) fn splitter_handle<'a>(
        &'a self,
        kind: SplitterKind,
        orientation: SplitterOrientation,
        current_size: f32,
        min_size: f32,
        max_size: f32,
    ) -> Element<'a, Message> {
        Element::new(SplitterWidget {
            kind,
            orientation,
            current_size,
            min_size,
            max_size,
            scale: self.tokens.ui_scale,
            line_color: self.tokens.ui.border_subtle.to_iced(),
            active_color: self.tokens.ui.border_strong.to_iced(),
            background: self.tokens.ui.bg_panel.to_iced(),
            on_commit: Box::new(move |size| Message::SplitterCommitted(kind, size)),
        })
    }

    pub(crate) fn effective_layout(&self, size: Size) -> UiLayout {
        let scale = self.tokens.ui_scale.max(0.01);
        let viewport_width = size.width / scale;
        let viewport_height = size.height / scale;
        let mut layout = self.layout.clone();
        layout.clamp_for_viewport(viewport_width, viewport_height);
        let rows: f32 = self
            .snapshot
            .project()
            .timeline
            .tracks
            .iter()
            .map(|t| self.track_height(&t.id))
            .sum();
        let full = rows + RULER_HEIGHT + FOOTER_HEIGHT;
        if (0.0..=style::CONTROL_HEIGHT).contains(&(full - layout.timeline_height_px)) {
            layout.timeline_height_px = full;
            layout.clamp_for_viewport(viewport_width, viewport_height);
        }
        if viewport_width < 780. {
            layout.inspector_collapsed = true;
        }
        if viewport_width < 580. {
            layout.left_collapsed = true;
        }
        layout
    }

    pub(crate) fn tab<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let label = container(
            text(label)
                .wrapping(text::Wrapping::None)
                .size(11. * s)
                .color(
                    if active {
                        ui.text_primary
                    } else {
                        ui.text_muted
                    }
                    .to_iced(),
                ),
        )
        .padding([0., 5. * s])
        .center_y(26. * s);
        let underline = container(space())
            .width(Fill)
            .height(2. * s)
            .style(move |_| container::Style {
                background: active.then(|| ui.text_primary.to_iced().into()),
                ..Default::default()
            });
        button(column![label, underline].width(Length::Shrink))
            .padding(0)
            .on_press(msg)
            .style(|_, st| button_ghost(&self.tokens, st))
            .into()
    }

    pub(crate) fn panel_header<'a>(
        &'a self,
        kind: PanelKind,
        tabs: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let content = container(
            iced::widget::scrollable(tabs)
                .direction(iced::widget::scrollable::Direction::Horizontal(
                    iced::widget::scrollable::Scrollbar::hidden(),
                ))
                .width(Fill),
        )
        .clip(true)
        .width(Fill)
        .height(PANEL_HEADER_HEIGHT * self.tokens.ui_scale)
        .style(|_| container::Style {
            background: Some(self.tokens.ui.bg_surface.to_iced().into()),
            ..Default::default()
        });
        menu::right_click_area(content, move |point| Message::PanelMenu(point, kind))
    }
}
