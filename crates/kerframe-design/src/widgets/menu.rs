use super::elided;
use crate::fonts;
use crate::style;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell, overlay};
use iced::{Element, Length, Point, Rectangle, Size, Theme, Vector, mouse};

/// Wraps a widget and emits a context-menu message with the pointer position on right click,
/// while delegating every other interaction (including cursor shape) to the wrapped content.
struct RightClickArea<'a, Message> {
    content: Element<'a, Message>,
    on_right_press: Box<dyn Fn(Point) -> Message + 'a>,
}

impl<'a, Message> RightClickArea<'a, Message> {
    fn new(
        content: impl Into<Element<'a, Message>>,
        on_right_press: impl Fn(Point) -> Message + 'a,
    ) -> Self {
        Self {
            content: content.into(),
            on_right_press: Box::new(on_right_press),
        }
    }
}

#[derive(Default)]
struct RightClickState;

impl<Message> Widget<Message, Theme, iced::Renderer> for RightClickArea<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<RightClickState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(RightClickState)
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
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
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if shell.is_event_captured() {
            return;
        }
        if matches!(
            event,
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
        ) && cursor.is_over(layout.bounds())
            && let Some(position) = cursor.position()
        {
            if !viewport.contains(position) || !position.x.is_finite() || !position.y.is_finite() {
                return;
            }
            shell.publish((self.on_right_press)(position));
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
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
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

pub fn right_click_area<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    on_right_press: impl Fn(Point) -> Message + 'a,
) -> Element<'a, Message> {
    Element::new(RightClickArea::new(content, on_right_press))
}

struct PointerArea<'a, Message> {
    content: Element<'a, Message>,
}

impl<Message> Widget<Message, Theme, iced::Renderer> for PointerArea<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<RightClickState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(RightClickState)
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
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
        self.content.as_widget_mut().update(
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

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) && cursor.is_over(*viewport) {
            mouse::Interaction::Pointer
        } else {
            self.content.as_widget().mouse_interaction(
                &tree.children[0],
                layout,
                cursor,
                viewport,
                renderer,
            )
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
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

pub fn arrows<'a, Message: 'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Element::new(PointerArea {
        content: content.into(),
    })
}

const MENU_CONTAINER_PAD_X: f32 = 8.0;
const MENU_ITEM_PAD_X: f32 = 16.0;
const MENU_CHECK_GUTTER: f32 = 16.0;
const MENU_SHORTCUT_GAP: f32 = 24.0;
const MENU_MIN_WIDTH: f32 = 152.0;
const MENU_MAX_WIDTH: f32 = 260.0;

/// Computes the compact width of one dropdown/context menu from its actual labels,
/// shortcut hints and checkmark gutter instead of using one fixed wide constant.
pub struct MenuWidth {
    scale: f32,
    max_label: f32,
    max_hint: f32,
    has_shortcuts: bool,
    has_checkable: bool,
}

impl MenuWidth {
    pub fn new(scale: f32) -> Self {
        Self {
            scale: if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            },
            max_label: 0.0,
            max_hint: 0.0,
            has_shortcuts: false,
            has_checkable: false,
        }
    }

    pub fn add(&mut self, label: &str, hint: Option<&str>, checkable: bool) {
        let label_width =
            elided::measure_text(label, style::FONT_CONTROL * self.scale, fonts::GEIST);
        self.max_label = self.max_label.max(label_width);
        if let Some(hint) = hint.filter(|hint| !hint.is_empty()) {
            let hint_width =
                elided::measure_text(hint, style::FONT_HUD * self.scale, fonts::GEIST_MONO);
            self.max_hint = self.max_hint.max(hint_width);
            self.has_shortcuts = true;
        }
        self.has_checkable |= checkable;
    }

    pub fn width(&self) -> f32 {
        let mut width = (MENU_CONTAINER_PAD_X + MENU_ITEM_PAD_X) * self.scale + self.max_label;
        if self.has_checkable {
            width += MENU_CHECK_GUTTER * self.scale;
        }
        if self.has_shortcuts {
            width += MENU_SHORTCUT_GAP * self.scale + self.max_hint;
        }
        width.clamp(MENU_MIN_WIDTH * self.scale, MENU_MAX_WIDTH * self.scale)
    }
}
