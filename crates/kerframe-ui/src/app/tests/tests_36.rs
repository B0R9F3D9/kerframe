//! Task 3.6 coverage: timeline markers and J/K/L shuttle.

use super::*;
use crate::app::runtime::update::next_shuttle_rate;
use crate::timeline::{TimelineMode, TimelineProgram, TimelineState, TimelineViewport};
use iced::keyboard::{Key, Modifiers, key::Code, key::Physical};
use kerframe_audio::ShuttleRate;
use kerframe_core::{EditCommand, Marker, MarkerColor, MarkerId, TrackId};

fn marker_project() -> Project {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 10_000_000)]);
    project.timeline.markers = vec![
        Marker::new(MarkerId::from("m1"), 1_000_000, "First"),
        Marker::new(MarkerId::from("m2"), 3_000_000, "Second"),
    ];
    project
}

fn key_event(code: Code, key: &str, modifiers: Modifiers) -> iced::Event {
    iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key: Key::Character(key.into()),
        modified_key: Key::Character(key.into()),
        physical_key: Physical::Code(code),
        location: iced::keyboard::Location::Standard,
        modifiers,
        text: None,
        repeat: false,
    })
}

#[test]
fn marker_and_shuttle_shortcuts_are_bound_to_physical_keys() {
    use crate::app::runtime::update::shortcut;
    assert_eq!(
        shortcut(key_event(Code::KeyJ, "о", Modifiers::NONE)),
        Some(Message::ShuttleReverse)
    );
    assert_eq!(
        shortcut(key_event(Code::KeyK, "л", Modifiers::NONE)),
        Some(Message::ShuttleStop)
    );
    assert_eq!(
        shortcut(key_event(Code::KeyL, "д", Modifiers::NONE)),
        Some(Message::ShuttleForward)
    );
    assert_eq!(
        shortcut(key_event(Code::KeyM, "ь", Modifiers::NONE)),
        Some(Message::Action(Action::AddMarker))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyM, "M", Modifiers::SHIFT)),
        Some(Message::Action(Action::NextMarker))
    );
    assert_eq!(
        shortcut(key_event(
            Code::KeyM,
            "M",
            Modifiers::COMMAND | Modifiers::SHIFT
        )),
        Some(Message::Action(Action::PreviousMarker))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyL, "l", Modifiers::COMMAND)),
        Some(Message::Action(Action::ToggleLinkGroup))
    );
    assert_eq!(App::menu_hint("Add Marker", None), "M");
}

#[test]
fn shuttle_rate_ladder_matches_signed_steps() {
    let forward = |current, playing| next_shuttle_rate(current, playing, true);
    let reverse = |current, playing| next_shuttle_rate(current, playing, false);
    assert_eq!(forward(ShuttleRate::PAUSED, false), ShuttleRate::NORMAL);
    assert_eq!(
        forward(ShuttleRate::NORMAL, true),
        ShuttleRate::new(2, 1).unwrap()
    );
    assert_eq!(
        forward(ShuttleRate::new(2, 1).unwrap(), true),
        ShuttleRate::new(4, 1).unwrap()
    );
    assert_eq!(
        forward(ShuttleRate::new(4, 1).unwrap(), true),
        ShuttleRate::new(8, 1).unwrap()
    );
    assert_eq!(
        forward(ShuttleRate::new(8, 1).unwrap(), true),
        ShuttleRate::new(8, 1).unwrap()
    );
    assert_eq!(
        reverse(ShuttleRate::PAUSED, false),
        ShuttleRate::new(-1, 1).unwrap()
    );
    assert_eq!(
        reverse(ShuttleRate::NORMAL, true),
        ShuttleRate::new(-1, 1).unwrap()
    );
    assert_eq!(
        reverse(ShuttleRate::new(-1, 1).unwrap(), true),
        ShuttleRate::new(-2, 1).unwrap()
    );
    assert_eq!(
        reverse(ShuttleRate::new(-2, 1).unwrap(), true),
        ShuttleRate::new(-4, 1).unwrap()
    );
    assert_eq!(
        reverse(ShuttleRate::new(-4, 1).unwrap(), true),
        ShuttleRate::new(-8, 1).unwrap()
    );
}

#[test]
fn marker_add_navigate_rename_and_color_are_single_undo_steps()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(marker_project())?;
    app.show_welcome = false;
    let _ = app.update(Message::Seek(2_000_000));
    let _ = app.update(Message::Action(Action::AddMarker));
    let project = app.snapshot();
    assert_eq!(project.project().timeline.markers.len(), 3);
    assert_eq!(project.project().timeline.markers[1].time_us, 2_000_000);
    assert_eq!(project.project().timeline.markers[1].name, "Marker 3");

    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().project().timeline.markers.len(), 2);
    let _ = app.update(Message::Redo);
    assert_eq!(app.snapshot().project().timeline.markers.len(), 3);

    let _ = app.update(Message::Seek(0));
    let _ = app.update(Message::Action(Action::NextMarker));
    assert_eq!(app.transport().playhead_us(), 1_000_000);
    let _ = app.update(Message::Action(Action::NextMarker));
    assert_eq!(app.transport().playhead_us(), 2_000_000);
    let _ = app.update(Message::Action(Action::NextMarker));
    assert_eq!(app.transport().playhead_us(), 3_000_000);
    let _ = app.update(Message::Action(Action::PreviousMarker));
    assert_eq!(app.transport().playhead_us(), 2_000_000);

    let id = MarkerId::from("m1");
    let _ = app.update(Message::BeginRenameMarker(id.clone()));
    assert!(app.marker_rename.is_some());
    let _ = app.update(Message::MarkerRenameInput("Intro".to_owned()));
    let _ = app.update(Message::CommitMarkerRename);
    assert!(
        app.snapshot()
            .project()
            .find_marker(&id)
            .is_some_and(|(_, marker)| marker.name == "Intro")
    );
    assert!(app.marker_rename.is_none());

    let _ = app.update(Message::SetMarkerColor(
        id.clone(),
        Some(MarkerColor::Purple),
    ));
    assert_eq!(
        app.snapshot().project().find_marker(&id).unwrap().1.color,
        Some(MarkerColor::Purple)
    );
    // Marker no-ops must not create empty Undo steps.
    let revision = app.snapshot().revision();
    let undo_depth = app.engine.undo_depth();
    let _ = app.update(Message::BeginRenameMarker(id.clone()));
    let _ = app.update(Message::CommitMarkerRename);
    let _ = app.update(Message::SetMarkerColor(
        id.clone(),
        Some(MarkerColor::Purple),
    ));
    let time_us = app.snapshot().project().find_marker(&id).unwrap().1.time_us;
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        revision,
        Box::new(EditCommand::MoveMarker {
            marker_id: id.clone(),
            time_us,
        }),
    ));
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    let _ = app.update(Message::Undo);
    assert_eq!(
        app.snapshot().project().find_marker(&id).unwrap().1.color,
        None
    );
    Ok(())
}

#[test]
fn jkl_shuttle_changes_transport_rate_and_k_pauses() -> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("a", 0, 10_000_000)]);
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let _ = app.update(Message::Seek(2_000_000));

    let _ = app.update(Message::ShuttleForward);
    assert!(app.transport().is_playing());
    assert_eq!(app.transport().playback_rate(), ShuttleRate::NORMAL);
    let _ = app.update(Message::ShuttleForward);
    assert_eq!(
        app.transport().playback_rate(),
        ShuttleRate::new(2, 1).unwrap()
    );
    let _ = app.update(Message::ShuttleForward);
    assert_eq!(
        app.transport().playback_rate(),
        ShuttleRate::new(4, 1).unwrap()
    );
    let _ = app.update(Message::ShuttleForward);
    assert_eq!(
        app.transport().playback_rate(),
        ShuttleRate::new(8, 1).unwrap()
    );
    let _ = app.update(Message::ShuttleStop);
    assert!(!app.transport().is_playing());
    assert_eq!(app.transport().playback_rate(), ShuttleRate::PAUSED);

    let _ = app.update(Message::ShuttleReverse);
    assert!(app.transport().is_playing());
    assert_eq!(
        app.transport().playback_rate(),
        ShuttleRate::new(-1, 1).unwrap()
    );
    let _ = app.update(Message::ShuttleReverse);
    assert_eq!(
        app.transport().playback_rate(),
        ShuttleRate::new(-2, 1).unwrap()
    );
    let _ = app.update(Message::ShuttleStop);
    assert_eq!(app.transport().playback_rate(), ShuttleRate::PAUSED);
    Ok(())
}

#[test]
fn marker_ruler_drag_emits_one_move_command_and_click_seeks()
-> Result<(), Box<dyn std::error::Error>> {
    let app = test_app_with_project(marker_project())?;
    let bounds = Rectangle::new(Point::ORIGIN, iced::Size::new(1000.0, 120.0));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = TimelineProgram::new(
        app.snapshot(),
        app.tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_preview_controller(Arc::clone(&app.preview_controller));
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, Point::new(100.0, 10.0));
    let _ = timeline_press(&program, &mut state, bounds, Point::new(100.0, 10.0));
    let _ = timeline_move_drag(&program, &mut state, bounds, Point::new(300.0, 10.0));
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        Point::new(300.0, 10.0),
    )
    .ok_or("marker release")?;
    match message {
        Some(Message::Edit(_, _, command)) => {
            assert!(matches!(
                *command,
                EditCommand::MoveMarker { marker_id, time_us }
                    if marker_id == MarkerId::from("m1") && time_us == 3_000_000
            ));
        }
        other => return Err(format!("unexpected drag message: {other:?}").into()),
    }

    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, Point::new(100.0, 10.0));
    let _ = timeline_press(&program, &mut state, bounds, Point::new(100.0, 10.0));
    assert!(matches!(
        app.preview_controller.active_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::MarkerDrag)
    ));
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        Point::new(100.0, 10.0),
    )
    .ok_or("marker click release")?;
    assert_eq!(message, Some(Message::Seek(1_000_000)));
    assert!(app.preview_controller.active_edit().is_none());

    let mut state = TimelineState::default();
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
        bounds,
        Point::new(100.0, 10.0),
    )
    .ok_or("marker context menu")?;
    assert!(matches!(
        message,
        Some(Message::MarkerMenu(_, id)) if id == MarkerId::from("m1")
    ));
    Ok(())
}

#[test]
fn marker_ruler_only_mode_draws_markers_on_the_ruler() -> Result<(), Box<dyn std::error::Error>> {
    let app = test_app_with_project(marker_project())?;
    let bounds = Rectangle::new(Point::ORIGIN, iced::Size::new(1000.0, 22.0));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = TimelineProgram::new(
        app.snapshot(),
        app.tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_mode(TimelineMode::RulerOnly);
    use iced::advanced::graphics::geometry::Renderer as _;
    use iced::advanced::renderer::{Headless, Renderer as _};
    let mut renderer = pollster::block_on(iced::Renderer::new(
        fonts::GEIST,
        iced::Pixels(16.),
        Some("tiny-skia"),
    ))
    .ok_or("missing renderer")?;
    renderer.reset(bounds);
    let geometry = program.label_geometry(&renderer, bounds);
    renderer.draw_geometry(geometry);
    let pixels = renderer.screenshot(iced::Size::new(1000, 22), 1.0, iced::Color::WHITE);
    let pixel = |x: usize, y: usize| {
        let index = (y * 1000 + x) * 4;
        [pixels[index], pixels[index + 1], pixels[index + 2]]
    };
    assert_ne!(pixel(100, 4), pixel(500, 4));
    Ok(())
}

#[test]
fn shuttle_hotkeys_are_blocked_while_typing_or_interactive_drag_is_active()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(marker_project())?;
    let _ = app.update(Message::BeginRenameMarker(MarkerId::from("m1")));
    assert!(app.marker_rename.is_some());
    for message in [
        Message::ShuttleForward,
        Message::ShuttleReverse,
        Message::ShuttleStop,
    ] {
        let _ = app.update(message);
        assert!(!app.transport().is_playing());
        assert_eq!(app.transport().playback_rate(), ShuttleRate::PAUSED);
    }
    let _ = app.update(Message::CancelMarkerRename);

    let _ = app.update(Message::BeginRename(TrackId::from("t1")));
    if app.rename.is_none() {
        app.rename = Some((TrackId::from("t1"), "Track".to_owned()));
    }
    let _ = app.update(Message::ShuttleForward);
    assert!(!app.transport().is_playing());
    app.rename = None;
    app.rename_focus = None;

    let snapshot = app.snapshot();
    let token = app.preview_controller.begin_interactive_edit(
        InteractiveEditKind::MoveClip,
        snapshot.identity(),
        snapshot.revision(),
    );
    let _ = app.update(Message::ShuttleForward);
    assert!(!app.transport().is_playing());
    let _ = app.update(Message::ShuttleReverse);
    assert!(!app.transport().is_playing());
    let _ = app.update(Message::ShuttleStop);
    assert!(!app.transport().is_playing());
    app.preview_controller.finish_move_edit(token, true);
    Ok(())
}

#[test]
fn shuttle_hotkeys_are_blocked_by_project_settings_and_captured_search_input()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(marker_project())?;
    app.open_project_settings();
    assert!(app.project_settings.is_some());
    for message in [
        Message::ShuttleForward,
        Message::ShuttleReverse,
        Message::ShuttleStop,
    ] {
        let _ = app.update(message);
        assert!(!app.transport().is_playing());
        assert_eq!(app.transport().playback_rate(), ShuttleRate::PAUSED);
    }

    // Explorer and Media search fields are iced text inputs; while focused they capture key
    // presses, so runtime_event_message must not turn J/K/L into shuttle commands.
    let window = iced::window::Id::unique();
    for (code, key, expected) in [
        (Code::KeyJ, "j", Message::ShuttleReverse),
        (Code::KeyK, "k", Message::ShuttleStop),
        (Code::KeyL, "l", Message::ShuttleForward),
    ] {
        let event = key_event(code, key, Modifiers::NONE);
        assert_eq!(
            runtime_event_message(event.clone(), iced::event::Status::Captured, window),
            None
        );
        assert_eq!(
            runtime_event_message(event, iced::event::Status::Ignored, window),
            Some(expected)
        );
    }
    Ok(())
}

#[test]
fn shuttle_and_marker_shortcuts_are_blocked_while_modal_overlays_are_open()
-> Result<(), Box<dyn std::error::Error>> {
    let modals = [("export", 0_u8), ("unsaved", 1_u8), ("welcome", 2_u8)];
    for (name, which) in modals {
        let mut app = test_app_with_project(marker_project())?;
        app.show_welcome = false;
        match which {
            0 => app.export = Some(kerframe_core::ExportConfig::default()),
            1 => app.unsaved_prompt = Some(DestructiveIntent::NewProject),
            _ => app.show_welcome = true,
        }
        let markers_before = app.snapshot().project().timeline.markers.len();
        for message in [
            Message::ShuttleForward,
            Message::ShuttleReverse,
            Message::ShuttleStop,
            Message::Action(Action::AddMarker),
        ] {
            let _ = app.update(message);
        }
        assert!(
            !app.transport().is_playing(),
            "{name} modal must block shuttle transport"
        );
        assert_eq!(
            app.transport().playback_rate(),
            ShuttleRate::PAUSED,
            "{name} modal must keep playback paused"
        );
        assert_eq!(
            app.snapshot().project().timeline.markers.len(),
            markers_before,
            "{name} modal must block marker creation"
        );
    }
    Ok(())
}

#[test]
fn marker_drag_returning_to_origin_cancels_instead_of_committing_stale_move()
-> Result<(), Box<dyn std::error::Error>> {
    let app = test_app_with_project(marker_project())?;
    let bounds = Rectangle::new(Point::ORIGIN, iced::Size::new(1000.0, 120.0));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = TimelineProgram::new(
        app.snapshot(),
        app.tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_preview_controller(Arc::clone(&app.preview_controller));
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, Point::new(100.0, 10.0));
    let _ = timeline_press(&program, &mut state, bounds, Point::new(100.0, 10.0));
    let _ = timeline_move_drag(&program, &mut state, bounds, Point::new(300.0, 10.0));
    let _ = timeline_move_drag(&program, &mut state, bounds, Point::new(100.0, 10.0));
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        Point::new(100.0, 10.0),
    )
    .ok_or("marker return release")?;
    assert_eq!(message, Some(Message::Seek(1_000_000)));
    assert!(app.preview_controller.active_edit().is_none());
    Ok(())
}

#[test]
fn marker_auto_names_skip_existing_numbers_after_deletion() -> Result<(), Box<dyn std::error::Error>>
{
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 10_000_000)]);
    project.timeline.markers = vec![
        Marker::new(MarkerId::from("m1"), 1_000_000, "Marker 1"),
        Marker::new(MarkerId::from("m2"), 2_000_000, "Marker 2"),
    ];
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let snapshot = app.snapshot();
    let _ = app.update(Message::Edit(
        snapshot.identity(),
        snapshot.revision(),
        Box::new(EditCommand::RemoveMarker {
            marker_id: MarkerId::from("m1"),
        }),
    ));
    let _ = app.update(Message::Seek(4_000_000));
    let _ = app.update(Message::Action(Action::AddMarker));
    let project = app.snapshot();
    let added: Vec<_> = project
        .project()
        .timeline
        .markers
        .iter()
        .filter(|marker| marker.time_us == 4_000_000)
        .collect();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].name, "Marker 3");
    Ok(())
}

#[test]
fn marker_menu_closes_track_rename_and_drops_focus() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(marker_project())?;
    app.rename = Some((TrackId::from("t1"), "Editing".to_owned()));
    app.rename_focus = Some(TrackId::from("t1"));
    let _ = app.update(Message::MarkerMenu(Point::ORIGIN, MarkerId::from("m1")));
    assert!(app.rename.is_none());
    assert!(app.rename_focus.is_none());
    assert!(app.marker_menu.is_some());
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.marker_menu.is_none());
    Ok(())
}

#[test]
fn marker_jitter_below_drag_threshold_seeks_without_moving_or_snapping()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 10_000_000)]);
    project.timeline.markers = vec![Marker::new(
        MarkerId::from("m"),
        1_250_000,
        "Between frames",
    )];
    let app = test_app_with_project(project)?;
    let bounds = Rectangle::new(Point::ORIGIN, iced::Size::new(1000.0, 120.0));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = TimelineProgram::new(
        app.snapshot(),
        app.tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_preview_controller(Arc::clone(&app.preview_controller));
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, Point::new(125.0, 10.0));
    let _ = timeline_press(&program, &mut state, bounds, Point::new(125.0, 10.0));
    let _ = timeline_move_drag(&program, &mut state, bounds, Point::new(127.0, 10.0));
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        Point::new(127.0, 10.0),
    )
    .ok_or("jitter release")?;
    assert_eq!(message, Some(Message::Seek(1_250_000)));
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(
        app.snapshot()
            .project()
            .find_marker(&MarkerId::from("m"))
            .unwrap()
            .1
            .time_us,
        1_250_000
    );
    Ok(())
}

#[test]
fn tracks_only_right_click_and_press_near_marker_use_clip_not_marker()
-> Result<(), Box<dyn std::error::Error>> {
    let app = test_app_with_project(marker_project())?;
    let bounds = Rectangle::new(Point::ORIGIN, iced::Size::new(1000.0, 120.0));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = TimelineProgram::new(
        app.snapshot(),
        app.tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_mode(TimelineMode::TracksOnly)
    .with_preview_controller(Arc::clone(&app.preview_controller));
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, Point::new(100.0, 10.0));
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
        bounds,
        Point::new(100.0, 10.0),
    )
    .ok_or("context menu")?;
    assert!(
        matches!(
            &message,
            Some(Message::Menu(_, Some(clip), ..)) if clip == &ClipId::from("a")
        ),
        "TracksOnly right click near marker must open clip menu, got {message:?}"
    );

    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, Point::new(100.0, 10.0));
    let _ = timeline_press(&program, &mut state, bounds, Point::new(100.0, 10.0));
    assert!(
        !matches!(
            app.active_interactive_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::MarkerDrag)
        ),
        "TracksOnly press must not grab a marker handle"
    );
    Ok(())
}

#[test]
fn next_marker_does_not_stick_on_marker_past_transport_end()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
    project.timeline.markers = vec![
        Marker::new(MarkerId::from("start"), 0, "Start"),
        Marker::new(MarkerId::from("edge"), 1_000_000, "Edge"),
        Marker::new(MarkerId::from("beyond"), 2_000_000, "Beyond"),
    ];
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let _ = app.update(Message::Seek(0));
    let _ = app.update(Message::Action(Action::NextMarker));
    assert_eq!(app.transport().playhead_us(), 1_000_000);
    let _ = app.update(Message::Action(Action::NextMarker));
    assert_eq!(app.transport().playhead_us(), 1_000_000);
    let _ = app.update(Message::Action(Action::PreviousMarker));
    assert_eq!(app.transport().playhead_us(), 0);
    Ok(())
}

#[test]
fn preview_clock_sample_uses_signed_shuttle_speed_for_lookahead() {
    use kerframe_render::ClockSample;
    let sample = |speed_num, speed_den| ClockSample {
        playhead_us: 1_000_000,
        playing: true,
        speed_num,
        speed_den,
    };
    assert_eq!(sample(1, 1).lookahead_delta_us(16_000), 16_000);
    assert_eq!(sample(2, 1).lookahead_delta_us(16_000), 32_000);
    assert_eq!(sample(8, 1).lookahead_delta_us(16_000), 128_000);
    assert_eq!(sample(-2, 1).lookahead_delta_us(16_000), -32_000);
    assert_eq!(sample(1, 0).lookahead_delta_us(16_000), 0);
    let transport = Transport::new(None, None, 10_000_000);
    transport.seek(1_000_000);
    transport.shuttle(ShuttleRate::new(-4, 1).unwrap());
    let clock = transport.clock_sample();
    assert_eq!((clock.speed_num, clock.speed_den), (-4, 1));
    transport.pause();
    let paused = transport.clock_sample();
    assert_eq!((paused.speed_num, paused.speed_den), (0, 1));
}
