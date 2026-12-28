use super::*;
use crate::app::tests::{ensure_test_fonts, test_app_with_project, test_renderer};
use iced::{
    Rectangle, Size,
    advanced::{
        Shell, clipboard,
        layout::{Layout, Limits},
        widget::Tree,
    },
    mouse,
};
use kerframe_core::{CanvasSettings, Project};
use std::time::Duration;

#[test]
fn countdown_excludes_hover_and_persistent_has_no_deadline() {
    let now = crate::app::tests::test_redraw_instant();
    let at = |n| now + Duration::from_secs(n);
    let mut timer = ToastLifetime::timed(now, Duration::from_secs(5));
    timer.hover(true, at(2));
    assert_eq!(timer.progress(at(30)), Some(0.6));
    timer.hover(false, at(30));
    assert_eq!(timer.progress(at(32)), Some(0.2));
    assert_eq!(timer.progress(at(33)), Some(0.));
    assert_eq!(ToastLifetime::Persistent.progress(at(300)), None);
}

fn close_bounds(layout: Layout<'_>, side: f32) -> Option<Rectangle> {
    let b = layout.bounds();
    if b.width == side && b.height == side {
        Some(b)
    } else {
        layout
            .children()
            .find_map(|child| close_bounds(child, side))
    }
}

#[test]
fn toast_click_closes_each_lifetime_in_all_positions() -> Result<(), Box<dyn std::error::Error>> {
    use ToastPosition::*;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.show_welcome = false;
    for (size, scale) in [
        (Size::new(1200., 800.), 1.),
        (Size::new(400., 300.), 1.25),
        (Size::new(400., 300.), 1.5),
    ] {
        app.tokens.ui_scale = scale;
        app.viewport_size = size;
        for position in [
            TopLeft,
            TopCenter,
            TopRight,
            BottomLeft,
            BottomCenter,
            BottomRight,
        ] {
            app.settings.appearance.toast_position = position;
            for persistent in [false, true] {
                if persistent {
                    app.record_action_error(
                        "Edit rejected: clip source exceeds asset duration".into(),
                    );
                } else {
                    app.notify("Saved".into(), Some("frame.png".into()));
                }
                let mut messages = vec![];
                {
                    let mut widget = app.toast(Space::new().width(Fill).height(Fill).into());
                    let mut tree = Tree::new(&widget);
                    let node = widget.as_widget_mut().layout(
                        &mut tree,
                        &renderer,
                        &Limits::new(size, size),
                    );
                    let layout = Layout::new(&node);
                    let close =
                        close_bounds(layout, CLOSE_SIZE * scale).ok_or("missing close target")?;
                    assert!(
                        Rectangle::with_size(size).contains(close.center()),
                        "{position:?} {close:?}"
                    );
                    assert_eq!(
                        close.center_y() < size.height * 0.5,
                        matches!(position, TopLeft | TopCenter | TopRight)
                    );
                    let card = layout
                        .children()
                        .nth(1)
                        .and_then(|layer| layer.children().next())
                        .ok_or("card")?
                        .bounds();
                    assert!(
                        card.width
                            >= (240. * scale).min(size.width - 28. * scale - 100. * scale) - 1.
                    );
                    assert!(card.x >= 0. && card.x + card.width <= size.width);
                    match position {
                        TopLeft | BottomLeft => assert!((card.x - 14. * scale).abs() < 1.),
                        TopCenter | BottomCenter => {
                            assert!((card.center_x() - size.width / 2.).abs() < 1.)
                        }
                        _ => assert!(card.x + card.width <= size.width - 14. * scale + 1.),
                    }
                    for event in [
                        mouse::Event::ButtonPressed(mouse::Button::Left),
                        mouse::Event::ButtonReleased(mouse::Button::Left),
                    ] {
                        let mut shell = Shell::new(&mut messages);
                        widget.as_widget_mut().update(
                            &mut tree,
                            &iced::Event::Mouse(event),
                            layout,
                            mouse::Cursor::Available(close.center()),
                            &renderer,
                            &mut clipboard::Null,
                            &mut shell,
                            &Rectangle::with_size(size),
                        );
                        assert!(shell.is_event_captured());
                    }
                }
                assert!(
                    messages
                        .iter()
                        .any(|m| matches!(m, Message::DismissToast(_)))
                );
                for message in messages {
                    let _ = app.update(message);
                }
                assert!(app.notice.is_none());
            }
        }
    }
    Ok(())
}

#[test]
fn ring_requests_frames_only_while_running_and_expires_once() {
    use iced::widget::shader::Program;
    let start = crate::app::tests::test_redraw_instant();
    let mut ring = ring::Ring {
        id: 7,
        lifetime: ToastLifetime::timed(start, Duration::from_secs(5)),
        color: iced::Color::default(),
        track: iced::Color::default(),
    };
    let mut sent = ring::RingState::default();
    let frame = |ring: &ring::Ring, sent: &mut ring::RingState, seconds| {
        ring.update(
            sent,
            &iced::Event::Window(iced::window::Event::RedrawRequested(
                start + Duration::from_secs(seconds),
            )),
            Rectangle::default(),
            mouse::Cursor::Unavailable,
        )
        .map(iced::widget::Action::into_inner)
    };
    assert!(matches!(
        frame(&ring, &mut sent, 1),
        Some((None, iced::window::RedrawRequest::At(at), _)) if at==start+Duration::from_secs(1)+ring::RING_FRAME_STEP
    ));
    let deadline = start + Duration::from_secs(5);
    let at = deadline - Duration::from_millis(6);
    let last = ring
        .update(
            &mut sent,
            &iced::Event::Window(iced::window::Event::RedrawRequested(at)),
            Rectangle::default(),
            mouse::Cursor::Unavailable,
        )
        .map(iced::widget::Action::into_inner);
    assert!(matches!(last,Some((None,iced::window::RedrawRequest::At(t),_)) if t==deadline));
    ring.lifetime.hover(true, start + Duration::from_secs(2));
    assert!(frame(&ring, &mut sent, 10).is_none());
    ring.lifetime.hover(false, start + Duration::from_secs(11));
    assert!(matches!(
        frame(&ring, &mut sent, 14),
        Some((Some(Message::DismissToast(7)), _, _))
    ));
    assert!(frame(&ring, &mut sent, 15).is_none());
}

#[test]
fn toast_shader_validates_without_device() -> Result<(), Box<dyn std::error::Error>> {
    use wgpu::naga::{
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };
    let module = wgsl::parse_str(include_str!("shaders/toast_ring.wgsl"))?;
    Validator::new(ValidationFlags::all(), Capabilities::empty()).validate(&module)?;
    Ok(())
}

#[test]
fn replacement_priority_and_modal_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    use crate::settings_modal::SettingsMessage;
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.show_welcome = false;
    for hovered in [false, true] {
        app.notify("First".into(), None);
        let id = app.notice_id;
        let _ = app.update(Message::ToastHover(id, hovered));
        app.notify("Second".into(), None);
        let _ = app.update(Message::DismissToast(id));
        let current = app.notice.as_ref().ok_or("replacement")?;
        assert_eq!(current.message, "Second");
        assert_eq!(
            matches!(
                current.lifetime,
                ToastLifetime::Timed {
                    resumed_at: None,
                    ..
                }
            ),
            hovered
        );
        let _ = app.update(Message::Settings(SettingsMessage::Open));
        assert!(app.notice.is_none());
        let _ = app.update(Message::Settings(SettingsMessage::Close));
        assert!(app.notice.is_none());
    }
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    app.notify("Completed while hidden".into(), None);
    let hidden = app.notice.as_mut().ok_or("hidden notice")?;
    hidden.lifetime = ToastLifetime::Timed {
        duration: Duration::from_secs(5),
        elapsed: Duration::from_secs(5),
        resumed_at: None,
    };
    let _ = app.update(Message::Settings(SettingsMessage::Close));
    assert!(app.notice.is_none());
    app.record_action_error("Failure".into());
    let id = app.notice_id;
    app.notify("Saved".into(), Some("new.png".into()));
    app.notify("Ready".into(), None);
    assert_eq!(app.status_notice(), Some("Failure"));
    assert_eq!(app.action_error(), Some("Failure"));
    let _ = app.update(Message::DismissToast(id));
    assert!(app.action_error().is_none() && app.notice.is_none());
    let zero = ToastLifetime::Timed {
        duration: Duration::ZERO,
        elapsed: Duration::ZERO,
        resumed_at: None,
    };
    assert_eq!(
        zero.progress(crate::app::tests::test_redraw_instant()),
        Some(0.)
    );
    Ok(())
}

#[test]
fn toast_actions_are_scoped_to_the_notice_and_revision() -> Result<(), Box<dyn std::error::Error>> {
    use crate::app::{Action, model::toast::ToastAction};
    use kerframe_core::{Clip, ClipId, TextClipData, Track, TrackId, TrackKind};
    let mut project = Project::new(CanvasSettings::default());
    let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
    for (id, start) in [("a", 0), ("b", 2_000_000)] {
        track.push_clip(Clip::new_text(
            ClipId::from(id),
            TextClipData::plain("Title"),
            start,
            1_000_000,
        ));
    }
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    app.selected_clips
        .extend([ClipId::from("a"), ClipId::from("b")]);
    let _ = app.update(Message::Action(Action::Delete));
    assert!(matches!(
        app.notice.as_ref().and_then(|t| t.action.as_ref()),
        Some(ToastAction::Undo { .. })
    ));
    let id = app.notice_id;
    let _ = app.update(Message::ToastAction(id));
    assert_eq!(app.snapshot.project().timeline.tracks[0].clips.len(), 2);
    app.record_action_error("Codec unavailable".into());
    let _ = app.update(Message::ToastAction(id));
    assert_eq!(app.action_error(), Some("Codec unavailable"));
    assert!(matches!(
        app.notice.as_ref().and_then(|t| t.action.as_ref()),
        Some(ToastAction::CopyError)
    ));
    app.selected_clips.clear();
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.notice.is_none());
    for _ in 0..5 {
        app.record_action_warning("Cannot link".into());
    }
    assert_eq!(
        app.notice.as_ref().and_then(|t| t.repeats.as_deref()),
        Some("×5")
    );
    let path = std::path::Path::new("demo.kerframe.json");
    app.project_saved(path, true);
    assert_eq!(app.notice.as_ref().and_then(|t| t.path()), Some(path));
    app.project_saved(path, false);
    assert!(app.notice.as_ref().is_some_and(|t| t.action.is_none()));
    Ok(())
}

#[test]
fn inherited_hover_ends_on_old_exit_and_copy_feedback_is_local()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.show_welcome = false;
    app.notify("First".into(), None);
    let first = app.notice_id;
    app.update_toast_hover(first, true);
    app.notify("Second".into(), None);
    app.update_toast_hover(first, false);
    assert!(matches!(
        app.notice.as_ref().map(|t| t.lifetime),
        Some(ToastLifetime::Timed {
            resumed_at: Some(_),
            ..
        })
    ));
    app.update_toast_hover(app.notice_id, true);
    app.update_toast_hover(first, false);
    assert_eq!(app.toast_hover_owner, Some(app.notice_id));
    app.record_action_error("Codec unavailable".into());
    let _ = app.update(Message::ToastAction(app.notice_id));
    assert!(app.notice.as_ref().is_some_and(|t| t.copied));
    app.record_action_error("Another error".into());
    assert!(app.notice.as_ref().is_some_and(|t| !t.copied));
    Ok(())
}

#[test]
fn repeated_save_keeps_card_height() -> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.show_welcome = false;
    let size = Size::new(1200., 800.);
    app.viewport_size = size;
    for _ in 0..2 {
        app.project_saved(std::path::Path::new("demo.kerframe.json"), false);
        let mut widget = app.toast(Space::new().width(Fill).height(Fill).into());
        let mut tree = Tree::new(&widget);
        let node = widget
            .as_widget_mut()
            .layout(&mut tree, &renderer, &Limits::new(size, size));
        let card = Layout::new(&node)
            .children()
            .nth(1)
            .and_then(|layer| layer.children().next())
            .ok_or("card")?;
        assert_eq!(card.bounds().height, CLOSE_SIZE + 16.);
    }
    Ok(())
}
