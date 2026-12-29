use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell, overlay};
use iced::{Element, Length, Rectangle, Size, Theme, Vector, mouse};

pub struct WheelPickList<'a, Message> {
    pub content: Element<'a, Message>,
    pub step: Box<dyn Fn(bool) -> Option<Message> + 'a>,
}
#[derive(Default)]
pub struct Wheel {
    pixels: f32,
}
impl Wheel {
    pub fn direction(&mut self, delta: mouse::ScrollDelta) -> Option<bool> {
        let y = match delta {
            mouse::ScrollDelta::Lines { y, .. } => {
                self.pixels = 0.;
                y
            }
            mouse::ScrollDelta::Pixels { y, .. } => {
                if !y.is_finite() {
                    self.pixels = 0.;
                    return None;
                }
                if y * self.pixels < 0. {
                    self.pixels = 0.;
                }
                self.pixels += y;
                if self.pixels.abs() < 24. {
                    return None;
                }
                self.pixels %= 24.;
                y
            }
        };
        (y.is_finite() && y != 0.).then_some(y < 0.)
    }
}
impl<Message> Widget<Message, Theme, iced::Renderer> for WheelPickList<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Wheel>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Wheel::default())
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
        let over = cursor.is_over(layout.bounds()) && cursor.is_over(*viewport);
        if !over {
            tree.state.downcast_mut::<Wheel>().pixels = 0.;
        }
        if let iced::Event::Mouse(mouse::Event::WheelScrolled { delta }) = event
            && over
            && !shell.is_event_captured()
            && self
                .content
                .as_widget_mut()
                .overlay(
                    &mut tree.children[0],
                    layout,
                    renderer,
                    viewport,
                    Vector::ZERO,
                )
                .is_none()
            && let Some(next) = tree.state.downcast_mut::<Wheel>().direction(*delta)
            && let Some(message) = (self.step)(next)
        {
            shell.capture_event();
            shell.publish(message);
            return;
        }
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

/// Wraps an enabled pick list so mouse-wheel steps through its options.
/// Disabled controls are returned untouched so scrolling passes to the parent.
pub fn attach_wheel<'a, T, Message>(
    content: Element<'a, Message>,
    options: std::rc::Rc<[T]>,
    selected_index: Option<usize>,
    enabled: bool,
    select: impl Fn(T) -> Message + 'a,
) -> Element<'a, Message>
where
    T: Clone + 'a,
    Message: 'a,
{
    if !enabled {
        return content;
    }
    let select = std::rc::Rc::new(select);
    let step = {
        let select = std::rc::Rc::clone(&select);
        move |next: bool| {
            let i = selected_index?;
            let target = if next {
                i.checked_add(1)?
            } else {
                i.checked_sub(1)?
            };
            options.get(target).cloned().map(|v| select(v))
        }
    };
    Element::new(WheelPickList {
        content,
        step: Box::new(step),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nonfinite_scroll_resets_partial_step() {
        let mut wheel = Wheel::default();
        let pixels = |y| mouse::ScrollDelta::Pixels { x: 0., y };

        assert_eq!(wheel.direction(pixels(20.)), None);
        assert_eq!(wheel.direction(pixels(f32::NAN)), None);
        assert_eq!(wheel.direction(pixels(4.)), None);
        assert_eq!(wheel.direction(pixels(20.)), Some(false));
        assert_eq!(
            wheel.direction(mouse::ScrollDelta::Lines {
                x: 0.,
                y: f32::INFINITY
            }),
            None
        );
    }

    #[test]
    fn wheel_steps_and_reverses_without_residual_motion() {
        let mut wheel = Wheel::default();
        let pixels = |y| mouse::ScrollDelta::Pixels { x: 0., y };
        assert_eq!(wheel.direction(pixels(20.)), None);
        assert_eq!(wheel.direction(pixels(-12.)), None);
        assert_eq!(wheel.direction(pixels(-12.)), Some(true));
        assert_eq!(
            wheel.direction(mouse::ScrollDelta::Lines { x: 0., y: 3. }),
            Some(false)
        );
        assert_eq!(
            wheel.direction(mouse::ScrollDelta::Lines { x: 0., y: -1. }),
            Some(true)
        );
    }
}
