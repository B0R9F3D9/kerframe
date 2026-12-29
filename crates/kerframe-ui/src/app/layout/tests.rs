//! Tests for the parent module.

use std::cell::RefCell;
use std::rc::Rc;

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::Tree;
use iced::{Event, Point, Rectangle, Size, mouse};

use super::SplitterKind;
use crate::app::Message;
use crate::app::view::chrome::{SplitterOrientation, SplitterWidget};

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
}

#[test]
fn vertical_splitter_clamps_release_outside_bounds_to_maximum() {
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

#[test]
fn resizing_preserves_preferred_sizes_and_commits_only_the_dragged_panel()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = crate::app::tests::test_app_with_project(kerframe_core::Project::new(
        kerframe_core::CanvasSettings::default(),
    ))?;
    app.tokens.ui_scale = 1.;
    app.layout.left_width_px = 283.;
    app.layout.timeline_height_px = 275.;
    let preferred = app.layout.clone();
    let large = Size::new(1280., 720.);
    let small = Size::new(780., 425.);
    let _ = app.update(Message::WindowResized(small));
    let constrained = app.effective_layout(small);
    assert!(constrained.left_width_px < preferred.left_width_px);
    assert!(constrained.timeline_height_px < preferred.timeline_height_px);
    let _ = app.update(Message::WindowResized(large));
    assert_eq!(app.effective_layout(large), preferred);

    let _ = app.update(Message::WindowResized(small));
    let _ = app.update(Message::SplitterCommitted(
        SplitterKind::TimelineHeight,
        140.,
    ));
    let _ = app.update(Message::WindowResized(large));
    assert_eq!(app.layout.timeline_height_px, 140.);
    assert_eq!(app.layout.left_width_px, preferred.left_width_px);
    assert_eq!(app.layout.inspector_width_px, preferred.inspector_width_px);
    Ok(())
}

#[test]
fn project_settings_scrolls_only_the_body_in_short_windows()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = crate::app::tests::test_app_with_project(kerframe_core::Project::new(
        kerframe_core::CanvasSettings::default(),
    ))?;
    let renderer = renderer();
    let _ = app.update(Message::OpenProjectSettings);
    for scale in [1., 1.5] {
        app.tokens.ui_scale = scale;
        for height in [310., 720.] {
            let size = Size::new(600. * scale, height * scale);
            let _ = app.update(Message::WindowResized(size));
            let mut view = app.project_settings_overlay(iced::widget::space().into());
            let mut tree = Tree::new(&view);
            let root = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, size),
            );
            let card = &root.children()[1].children()[1].children()[0];
            let column = &card.children()[0];
            let [_, _, body, _, footer] = column.children() else {
                return Err("missing modal sections".into());
            };
            let footer_height = (kerframe_design::style::MODAL_HEIGHT + 20.) * scale;
            assert!((footer.size().height - footer_height).abs() < 0.01);
            assert!(footer.bounds().y + footer_height <= size.height + 0.01);
            let content = &body.children()[0].children()[0];
            assert_eq!(content.size().height > body.size().height, height == 310.);
        }
    }
    Ok(())
}

#[test]
fn short_context_menu_keeps_full_height_rows_inside_a_scrollable()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_design::widgets::menu::MenuWidth;
    let app = crate::app::tests::test_app_with_project(kerframe_core::Project::new(
        kerframe_core::CanvasSettings::default(),
    ))?;
    let renderer = renderer();
    let scale = app.tokens.ui_scale;
    let mut widths = MenuWidth::new(scale);
    widths.add("Unlink", None, false);
    let mut choices = iced::widget::column![];
    for _ in 0..12 {
        choices = choices.push(app.menu_entry("Unlink", Message::DismissActionError));
    }
    let size = Size::new(840. * scale, 240. * scale);
    let mut menu =
        app.context_menu_panel(choices, widths.width(), 12, 0, size, Point::new(800., 200.));
    let mut tree = Tree::new(&menu);
    let node =
        menu.as_widget_mut()
            .layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
    let panel = &node.children()[0];
    assert!(panel.bounds().y + panel.size().height <= size.height);
    let scroll = &panel.children()[0];
    let entries = &scroll.children()[0];
    assert!(entries.size().height > scroll.size().height);
    for entry in entries.children() {
        assert!(
            (entry.size().height - kerframe_design::style::CONTROL_HEIGHT * scale).abs() < 0.01
        );
    }
    Ok(())
}

#[test]
fn empty_editor_background_keeps_default_cursor() -> Result<(), Box<dyn std::error::Error>> {
    let app =
        crate::app::tests::test_app_with_project(kerframe_core::Project::new(Default::default()))?;
    let renderer = renderer();
    let mut view = app.view();
    let mut tree = Tree::new(&view);
    let size = Size::new(1280., 800.);
    let node =
        view.as_widget_mut()
            .layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
    let layout = Layout::new(&node);

    for (cursor, expected) in [
        (
            mouse::Cursor::Available(Point::new(640., 220.)),
            mouse::Interaction::Idle,
        ),
        (mouse::Cursor::Unavailable, mouse::Interaction::None),
        (
            mouse::Cursor::Available(Point::new(1300., 820.)),
            mouse::Interaction::None,
        ),
    ] {
        let interaction =
            view.as_widget()
                .mouse_interaction(&tree, layout, cursor, &layout.bounds(), &renderer);

        assert_eq!(interaction, expected, "{cursor:?}");
    }
    Ok(())
}
