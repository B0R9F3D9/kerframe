//! Tests for the parent module.

use std::cell::RefCell;
use std::rc::Rc;

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::Tree;
use iced::{Event, Point, Rectangle, Size, mouse};

use super::{SplitterKind, SplitterOrientation, SplitterWidget};
use crate::app::Message;

fn renderer() -> iced::Renderer {
    use iced::advanced::renderer::Headless;
    pollster::block_on(iced::Renderer::new(
        iced::Font::DEFAULT,
        iced::Pixels(14.0),
        Some("tiny-skia"),
    ))
    .unwrap()
}

fn make_splitter(
    kind: SplitterKind,
    orientation: SplitterOrientation,
    size: f32,
    commits: Rc<RefCell<Vec<f32>>>,
) -> iced::Element<'static, Message> {
    iced::Element::new(SplitterWidget {
        kind,
        orientation,
        current_size: size,
        min_size: 100.0,
        max_size: 500.0,
        scale: 1.0,
        line_color: iced::Color::BLACK,
        active_color: iced::Color::WHITE,
        background: iced::Color::BLACK,
        on_commit: Box::new(move |value| {
            commits.borrow_mut().push(value);
            Message::DismissActionError
        }),
    })
}

fn send(
    element: &mut iced::Element<'static, Message>,
    tree: &mut Tree,
    node: &layout::Node,
    renderer: &iced::Renderer,
    event: &Event,
    cursor: mouse::Cursor,
) -> (iced::event::Status, Vec<Message>) {
    let mut messages = Vec::new();
    let viewport = Rectangle::new(Point::ORIGIN, Size::new(600.0, 400.0));
    let mut clipboard = iced::advanced::clipboard::Null;
    let mut shell = iced::advanced::Shell::new(&mut messages);
    element.as_widget_mut().update(
        tree,
        event,
        Layout::new(node),
        cursor,
        renderer,
        &mut clipboard,
        &mut shell,
        &viewport,
    );
    (shell.event_status(), messages)
}

#[test]
fn vertical_splitter_checks_press_bounds_and_release_outside_window() {
    let commits = Rc::new(RefCell::new(Vec::new()));
    let mut element = make_splitter(
        SplitterKind::LeftWidth,
        SplitterOrientation::Vertical,
        300.0,
        Rc::clone(&commits),
    );
    let renderer = renderer();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, Size::new(5.0, 400.0)),
    );
    assert_eq!(node.bounds().width, 5.0);

    // Press outside the splitter does not start a drag or capture the event.
    let (status, messages) = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(Point::new(40.0, 20.0)),
    );
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(messages.is_empty());
    let (status, _) = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Available(Point::new(60.0, 20.0)),
    );
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(commits.borrow().is_empty());

    // Press inside, move, then release when the cursor left the window: commits the last
    // clamped size once and does not repeat on a duplicate release.
    let (status, _) = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(Point::new(2.0, 20.0)),
    );
    assert_eq!(status, iced::event::Status::Captured);
    let (status, _) = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(70.0, 20.0),
        }),
        mouse::Cursor::Available(Point::new(70.0, 20.0)),
    );
    assert_eq!(status, iced::event::Status::Captured);
    let (status, _) = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Unavailable,
    );
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(commits.borrow().as_slice(), &[368.0]);
    let (_, _) = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Available(Point::new(500.0, 20.0)),
    );
    assert_eq!(commits.borrow().as_slice(), &[368.0]);

    // Release far outside the bounds clamps to the maximum.
    let _ = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(Point::new(2.0, 20.0)),
    );
    let _ = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(900.0, 20.0),
        }),
        mouse::Cursor::Available(Point::new(900.0, 20.0)),
    );
    let _ = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Available(Point::new(900.0, 20.0)),
    );
    assert_eq!(commits.borrow().last().copied(), Some(500.0));
}

#[test]
fn horizontal_timeline_splitter_drags_up_to_increase_height() {
    let commits = Rc::new(RefCell::new(Vec::new()));
    let mut element = make_splitter(
        SplitterKind::TimelineHeight,
        SplitterOrientation::Horizontal,
        240.0,
        Rc::clone(&commits),
    );
    let renderer = renderer();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, Size::new(600.0, 5.0)),
    );
    assert_eq!(node.bounds().height, 5.0);
    let _ = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(Point::new(30.0, 2.0)),
    );
    let _ = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(30.0, -38.0),
        }),
        mouse::Cursor::Available(Point::new(30.0, -38.0)),
    );
    let _ = send(
        &mut element,
        &mut tree,
        &node,
        &renderer,
        &Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Unavailable,
    );
    assert_eq!(commits.borrow().as_slice(), &[280.0]);
}
