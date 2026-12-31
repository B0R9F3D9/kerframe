use super::*;
use iced::advanced::layout;
use iced::advanced::widget::Tree;
use iced::advanced::widget::operation::{focusable, text_input as text_input_op};
use iced::futures::StreamExt;
use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
use kerframe_design::icons::Icon;

fn backspace_key_event() -> iced::Event {
    iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Named(Named::Backspace),
        modified_key: Key::Named(Named::Backspace),
        physical_key: Physical::Code(Code::Backspace),
        location: Location::Standard,
        modifiers: Modifiers::NONE,
        text: None,
        repeat: false,
    })
}

fn backspace_rename_messages(
    app: &App,
    renderer: &iced::Renderer,
    size: iced::Size,
    input_id: iced::widget::Id,
) -> (bool, Vec<Message>) {
    let key_event = backspace_key_event();
    let mut element = app.view();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        renderer,
        &layout::Limits::new(iced::Size::ZERO, size),
    );
    let mut focus = focusable::focus::<()>(input_id.clone());
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), renderer, &mut focus);
    let mut move_front = text_input_op::move_cursor_to_front::<()>(input_id.clone());
    element.as_widget_mut().operate(
        &mut tree,
        layout::Layout::new(&node),
        renderer,
        &mut move_front,
    );
    let cursor = mouse::Cursor::Available(Point::new(100.0, 100.0));
    let (first, captured_first) = dispatch_view_event(
        &mut element,
        &mut tree,
        &node,
        renderer,
        size,
        cursor,
        &key_event,
    );
    let mut select_all = text_input_op::select_all::<()>(input_id);
    element.as_widget_mut().operate(
        &mut tree,
        layout::Layout::new(&node),
        renderer,
        &mut select_all,
    );
    let (second, captured_second) = dispatch_view_event(
        &mut element,
        &mut tree,
        &node,
        renderer,
        size,
        cursor,
        &key_event,
    );
    let mut messages = first;
    messages.extend(second);
    (captured_first || captured_second, messages)
}

#[test]
fn focused_rename_input_consumes_backspace_without_deleting_clip()
-> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = test_app_with_project(widget_project())?;
    let track_id = TrackId::from("t1");
    let clip_id = ClipId::from("a");
    app.selected_clips = BTreeSet::from([clip_id.clone()]);
    let size = iced::Size::new(1100.0, 760.0);
    let input_id = top_bar::track_name_input_id(&track_id);
    let _ = app.update(Message::BeginRename(track_id.clone()));
    assert!(app.menu.is_none());
    let expected_name = app
        .snapshot()
        .project()
        .find_track(&track_id)
        .ok_or("track")?
        .1
        .name
        .clone();
    assert_eq!(app.rename, Some((track_id.clone(), expected_name.clone())));
    app.rename = None;
    let key_event = backspace_key_event();
    let (captured, messages) = backspace_rename_messages(&app, &renderer, size, input_id);
    assert!(captured);
    assert_eq!(
        messages,
        vec![
            Message::Rename(track_id.clone(), expected_name),
            Message::Rename(track_id.clone(), String::new()),
        ],
        "focused name input must consume Backspace as text editing"
    );
    let shortcut = if captured {
        None
    } else {
        update::shortcut(key_event.clone())
    };
    assert_eq!(shortcut, None);
    assert_eq!(
        update::shortcut(key_event),
        Some(Message::Action(Action::Delete)),
        "raw Backspace is still a global Delete shortcut when Ignored"
    );
    for message in messages {
        let _ = app.update(message);
    }
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 1);
    assert_eq!(
        app.snapshot().project().timeline.tracks[0].clips[0].id,
        clip_id
    );
    assert_eq!(app.engine.undo_depth(), 0);
    assert_eq!(app.rename, Some((track_id, String::new())));
    Ok(())
}

#[test]
fn rename_focus_tracks_first_click_blurs_on_outside_click_and_escape()
-> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    for (label, glyph) in [
        ("Play", Icon::Play.glyph()),
        ("Loop", Icon::Repeat.glyph()),
        ("Select", "Select"),
        ("+", Icon::Plus.glyph()),
        ("Fit", "Fit"),
    ] {
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let before_span = app.timeline_view().span_us;
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        let point = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            let mut probe = TextProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                layout::Layout::new(&node),
                &renderer,
                &mut probe,
            );
            let (_, bounds) = probe
                .texts
                .iter()
                .find(|(text, _)| text == glyph)
                .ok_or_else(|| format!("missing button label {label}"))?;
            Point::new(
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            )
        };
        let cursor = mouse::Cursor::Available(point);
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                cursor,
                &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            )
        };
        assert!(
            messages.iter().any(|message| matches!(
                message,
                Message::RenameFocus {
                    track_id: id,
                    focused: false
                } if id == &track_id
            )),
            "clicking {label} must blur the name input: {messages:?}"
        );
        apply_messages(&mut app, messages);
        assert!(app.rename_focus.is_none(), "focus after clicking {label}");
        assert!(app.rename.is_none(), "draft after clicking {label}");
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                cursor,
                &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            )
        };
        apply_messages(&mut app, messages);
        match label {
            "Play" => {
                assert!(
                    app.transport.is_playing(),
                    "Play button must work after blur"
                );
                app.transport.pause();
            }
            "Loop" => assert!(app.transport.loop_enabled()),
            "Select" => assert_eq!(app.timeline_tool, TimelineTool::Move),
            "+" => assert!(app.timeline_view().span_us < before_span),
            "Fit" => assert_eq!(app.timeline_view().span_us, before_span),
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn rename_focus_blurs_on_player_click_and_escape() -> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    {
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        let point = Point::new(550.0, 180.0);
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Available(point),
                &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            )
        };
        assert!(messages.iter().any(|message| matches!(
            message,
            Message::RenameFocus {
                track_id: id,
                focused: false
            } if id == &track_id
        )));
        apply_messages(&mut app, messages);
        assert!(app.rename_focus.is_none());
        assert!(app.rename.is_none());
    }
    {
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        let escape = iced::Event::Keyboard(KeyEvent::KeyPressed {
            key: Key::Named(Named::Escape),
            modified_key: Key::Named(Named::Escape),
            physical_key: Physical::Code(Code::Escape),
            location: Location::Standard,
            modifiers: Modifiers::NONE,
            text: None,
            repeat: false,
        });
        let (messages, captured) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Unavailable,
                &escape,
            )
        };
        assert!(captured);
        assert!(messages.iter().any(|message| matches!(
            message,
            Message::RenameFocus {
                track_id: id,
                focused: false
            } if id == &track_id
        )));
        apply_messages(&mut app, messages);
        assert!(app.rename_focus.is_none());
        assert!(app.rename.is_none());
    }
    Ok(())
}

#[test]
fn rename_focus_blocks_shortcuts_until_blur_then_restores_them()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    let mut app = test_app_with_project(video_project_with_work_area())?;
    app.selected_clips = BTreeSet::from([ClipId::from("a")]);
    app.action(Action::Toggle);
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(!app.snapshot().project().timeline.tracks[0].clips[0].enabled);
    let before_revision = app.snapshot().revision();
    let before_project = app.snapshot().project().clone();
    let mut tree = Tree::new(app.view());
    focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
    for message in [
        Message::Undo,
        Message::Redo,
        Message::Action(Action::Clear),
        Message::Action(Action::Delete),
        Message::Action(Action::Toggle),
        Message::Action(Action::Copy),
    ] {
        let _ = app.update(message);
        assert_eq!(app.snapshot().revision(), before_revision);
        assert_eq!(app.snapshot().project(), &before_project);
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.rename_focus, Some(track_id.clone()));
    }
    let (messages, _) = {
        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        dispatch_view_event(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            size,
            mouse::Cursor::Available(Point::new(550.0, 180.0)),
            &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        )
    };
    apply_messages(&mut app, messages);
    assert!(app.rename_focus.is_none());
    assert!(app.rename.is_none());

    let _ = app.update(Message::Undo);
    assert_eq!(app.engine.undo_depth(), 0);
    assert!(app.snapshot().project().timeline.tracks[0].clips[0].enabled);
    let _ = app.update(Message::Redo);
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(!app.snapshot().project().timeline.tracks[0].clips[0].enabled);
    let _ = app.update(Message::Action(Action::Clear));
    assert!(app.snapshot().project().timeline.work_area.is_none());
    Ok(())
}

struct FocusStateProbe {
    target: iced::widget::Id,
    focused: bool,
}

impl iced::advanced::widget::Operation for FocusStateProbe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        operate(self);
    }

    fn focusable(
        &mut self,
        id: Option<&iced::widget::Id>,
        _bounds: Rectangle,
        state: &mut dyn iced::advanced::widget::operation::Focusable,
    ) {
        if id == Some(&self.target) {
            self.focused = state.is_focused();
        }
    }
}

#[test]
fn right_click_in_focused_track_name_clears_focus_before_menu()
-> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    let mut app = test_app_with_project(video_project_with_work_area())?;
    let mut tree = Tree::new(app.view());
    focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
    let input_id = top_bar::track_name_input_id(&track_id);
    let click = {
        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        let mut probe = FocusBoundsProbe {
            target: input_id.clone(),
            bounds: None,
        };
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        let bounds = probe.bounds.ok_or("rename input bounds")?;
        Point::new(
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        )
    };
    let (messages, _) = {
        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        dispatch_view_event(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            size,
            mouse::Cursor::Available(click),
            &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
        )
    };
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, Message::Menu(..))),
        "right click inside the name field must still open the header menu: {messages:?}"
    );
    let mut tasks = Vec::new();
    for message in messages {
        tasks.push(app.update(message));
    }
    assert!(app.menu.is_some());
    assert!(app.rename_focus.is_none());
    assert!(app.rename.is_none());

    let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
    for task in tasks {
        let Some(mut stream) = iced_runtime::task::into_stream(task) else {
            continue;
        };
        while let Some(action) = pollster::block_on(stream.next()) {
            if let iced_runtime::Action::Widget(mut operation) = action {
                element.as_widget_mut().operate(
                    &mut tree,
                    layout::Layout::new(&node),
                    &renderer,
                    &mut *operation,
                );
            }
        }
    }
    let mut focus = FocusStateProbe {
        target: input_id,
        focused: true,
    };
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), &renderer, &mut focus);
    assert!(
        !focus.focused,
        "opening the menu must unfocus the name input"
    );
    Ok(())
}

#[test]
fn enter_commits_rename_unfocuses_input_and_restores_shortcuts()
-> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    let mut app = test_app_with_project(video_project_with_work_area())?;
    let mut tree = Tree::new(app.view());
    focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
    let _ = app.update(Message::Rename(track_id.clone(), "Renamed".into()));
    let enter = iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Named(Named::Enter),
        modified_key: Key::Named(Named::Enter),
        physical_key: Physical::Code(Code::Enter),
        location: Location::Standard,
        modifiers: Modifiers::NONE,
        text: None,
        repeat: false,
    });
    let (messages, captured) = {
        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        dispatch_view_event(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            size,
            mouse::Cursor::Unavailable,
            &enter,
        )
    };
    assert!(captured);
    assert!(messages.iter().any(|message| matches!(
        message,
        Message::Property(change)
            if matches!(**change, PropertyChange::TrackName { .. })
    )));
    let mut tasks = Vec::new();
    for message in messages {
        tasks.push(app.update(message));
    }
    assert!(app.rename.is_none());
    assert!(app.rename_focus.is_none());
    assert_eq!(
        app.snapshot()
            .project()
            .find_track(&track_id)
            .ok_or("track")?
            .1
            .name,
        "Renamed"
    );

    let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
    for task in tasks {
        let Some(mut stream) = iced_runtime::task::into_stream(task) else {
            continue;
        };
        while let Some(action) = pollster::block_on(stream.next()) {
            if let iced_runtime::Action::Widget(mut operation) = action {
                element.as_widget_mut().operate(
                    &mut tree,
                    layout::Layout::new(&node),
                    &renderer,
                    &mut *operation,
                );
            }
        }
    }
    let mut probe = FocusStateProbe {
        target: top_bar::track_name_input_id(&track_id),
        focused: true,
    };
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), &renderer, &mut probe);
    assert!(!probe.focused, "Enter must unfocus the track name input");
    drop(element);

    let revision = app.snapshot().revision();
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), revision + 1);
    assert_eq!(
        app.snapshot()
            .project()
            .find_track(&track_id)
            .ok_or("track after undo")?
            .1
            .name,
        "t1"
    );
    assert!(app.snapshot().project().timeline.work_area.is_some());
    let _ = app.update(Message::Action(Action::Clear));
    assert!(app.snapshot().project().timeline.work_area.is_none());
    Ok(())
}

#[test]
fn begin_rename_cursor_move_before_focus_task_keeps_draft() -> Result<(), Box<dyn std::error::Error>>
{
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    let mut app = test_app_with_project(video_project_with_work_area())?;
    let mut tree = Tree::new(app.view());
    let _ = app.update(Message::BeginRename(track_id.clone()));
    assert_eq!(app.rename_focus, Some(track_id.clone()));
    assert!(app.rename.is_some());
    let events = [
        iced::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(550.0, 300.0),
        }),
        iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now())),
    ];
    for event in events {
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Available(Point::new(550.0, 300.0)),
                &event,
            )
        };
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, Message::RenameFocus { focused: false, .. })),
            "events before the async focus task must not cancel BeginRename: {messages:?}"
        );
        apply_messages(&mut app, messages);
        assert_eq!(app.rename_focus, Some(track_id.clone()));
        assert!(app.rename.is_some());
    }
    Ok(())
}
