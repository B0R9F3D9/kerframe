use super::*;

#[test]
fn dismissing_rejected_cut_only_clears_the_banner() -> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 5_000_000)]);
    let mut app = test_app_with_project(project)?;
    let _ = app.update(Message::Seek(1_000_000));
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip"),
        at_us: 0,
    });
    assert!(app.action_error().is_some());
    let revision = app.snapshot().revision();
    let _ = app.update(Message::DismissActionError);
    assert!(app.action_error().is_none());
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.transport().playhead_us(), 1_000_000);
    assert_eq!(app.timeline_tool(), TimelineTool::Razor);
    assert!(!app.can_undo());
    assert!(!app.can_redo());
    Ok(())
}

fn razor_clips_app() -> Result<(App, Rectangle, canvas::Cache), Box<dyn std::error::Error>> {
    let project = project_with_clips(
        Rational::new(30_000, 1_001),
        &[("clip-a", 0, 2_000_000), ("clip-b", 2_000_000, 2_000_000)],
    );
    let mut app = test_app_with_project(project)?;
    let bounds = Rectangle {
        x: 40.0,
        y: 20.0,
        width: 1_000.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    assert_eq!(app.timeline_tool(), TimelineTool::Razor);
    Ok((app, bounds, cache))
}

#[test]
fn razor_split_uses_project_frame_grid_once_and_undo_redo_controls()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_clips_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point_a = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    assert_eq!(
        timeline_interaction(&program, &state, bounds, point_a),
        mouse::Interaction::Crosshair
    );
    let (message, status) =
        timeline_press(&program, &mut state, bounds, point_a).ok_or("razor press")?;
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        message,
        Some(Message::SplitClip {
            clip_id: ClipId::from("clip-a"),
            at_us: 1_001_000
        })
    );
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Razor split"));
    assert!(app.can_undo());
    assert!(!app.can_redo());
    let snapshot = app.snapshot();
    let clips = &snapshot.project().timeline.tracks[0].clips;
    assert_eq!(clips.len(), 3);
    assert_eq!(clips[0].duration, 1_001_000);
    assert_eq!(clips[1].timeline_start, 1_001_000);
    assert_eq!(clips[1].timeline_end(), 2_000_000);
    assert_eq!(clips[2].id, ClipId::from("clip-b"));
    Ok(())
}

#[test]
fn razor_release_and_repeated_press_do_not_make_second_cut()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_clips_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point_a = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point_a).ok_or("razor press")?;
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert!(
        timeline_release(&program, &mut state, bounds, point_a).is_none(),
        "release must not make a second cut"
    );
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);

    let program = timeline_program(&app, &cache);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, point_a).ok_or("same-point press")?;
    assert_eq!(message, None, "rounded boundary equals clip edge");
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    Ok(())
}

#[test]
fn razor_second_split_adds_cut_to_second_clip() -> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_clips_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point_a = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point_a).ok_or("razor press")?;
    if let Some(message) = message {
        let _ = app.update(message);
    }
    let point_b = Point::new(bounds.x + viewport.time_to_x(3_000_000), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point_b).ok_or("second split press")?;
    assert_eq!(
        message,
        Some(Message::SplitClip {
            clip_id: ClipId::from("clip-b"),
            at_us: 3_003_000
        })
    );
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert_eq!(app.snapshot().revision(), 2);
    assert_eq!(app.engine.undo_depth(), 2);
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 4);
    Ok(())
}

#[test]
fn razor_undo_redo_restores_cuts_and_preserves_view_and_playhead()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, _bounds, _cache) = razor_clips_app()?;
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-a"),
        at_us: 1_001_000,
    });
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-b"),
        at_us: 3_003_000,
    });
    assert_eq!(app.snapshot().revision(), 2);
    assert_eq!(app.engine.undo_depth(), 2);
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 4);
    assert!(app.set_timeline_view(TimelineView {
        start_us: 500_000,
        span_us: 4_000_000
    }));
    let _ = app.update(Message::Seek(750_000));
    let manual = app.timeline_view();
    let playhead = app.transport().playhead_us();
    let _ = app.update(Message::Undo);
    assert_eq!(
        (
            app.snapshot().revision(),
            app.snapshot().project().timeline.tracks[0].clips.len(),
            app.can_undo(),
            app.can_redo(),
            app.timeline_view(),
            app.transport().playhead_us(),
        ),
        (3, 3, true, true, manual, playhead)
    );
    let _ = app.update(Message::Undo);
    assert_eq!(
        (
            app.snapshot().revision(),
            app.snapshot().project().timeline.tracks[0].clips.len(),
            app.can_undo(),
            app.can_redo(),
        ),
        (4, 2, false, true)
    );
    let _ = app.update(Message::Redo);
    let _ = app.update(Message::Redo);
    assert_eq!(
        (
            app.snapshot().revision(),
            app.snapshot().project().timeline.tracks[0].clips.len(),
            app.can_undo(),
            app.can_redo(),
            app.action_error(),
            app.timeline_view(),
            app.transport().playhead_us(),
        ),
        (6, 4, true, false, None, manual, playhead)
    );
    Ok(())
}

#[test]
fn failed_undo_redo_and_invalid_split_preserve_revision() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, _bounds, _cache) = razor_clips_app()?;
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-a"),
        at_us: 1_001_000,
    });
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-b"),
        at_us: 3_003_000,
    });
    assert_eq!(app.snapshot().revision(), 2);
    let _ = app.update(Message::Undo);
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), 4);
    assert!(!app.can_undo());
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), 4);
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Undo failed"))
    );
    let _ = app.update(Message::Redo);
    let _ = app.update(Message::Redo);
    assert_eq!(app.snapshot().revision(), 6);
    assert!(!app.can_redo());
    let _ = app.update(Message::Redo);
    assert_eq!(app.snapshot().revision(), 6);
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Redo failed"))
    );
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-a"),
        at_us: 0,
    });
    assert_eq!(app.snapshot().revision(), 6);
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Edit rejected"))
    );
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), 7);
    assert!(app.action_error().is_none());
    Ok(())
}

fn razor_hit_app() -> Result<(App, Rectangle, canvas::Cache), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[("left", 0, 2_000_000), ("right", 2_000_000, 2_000_000)],
    );
    push_text_track(&mut project, "t2", &[("other", 0, 4_000_000)]);
    let mut app = test_app_with_project(project)?;
    let bounds = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 800.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    Ok((app, bounds, cache))
}

#[test]
fn razor_rejects_seam_empty_and_outside_presses() -> Result<(), Box<dyn std::error::Error>> {
    let (app, bounds, cache) = razor_hit_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let track0_y = bounds.y + 106.0;
    let seam_x = bounds.x + viewport.time_to_x(2_000_000);
    let program = timeline_program(&app, &cache);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, Point::new(seam_x, track0_y))
            .ok_or("seam press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let (message, _) = timeline_press(
        &program,
        &mut state,
        bounds,
        Point::new(bounds.x + viewport.time_to_x(6_000_000), track0_y),
    )
    .ok_or("empty press")?;
    assert_eq!(message, None);
    assert_eq!(
        timeline_press(
            &program,
            &mut state,
            bounds,
            Point::new(bounds.x - 5.0, track0_y),
        ),
        None,
        "press outside bounds is ignored"
    );
    assert_eq!(app.snapshot().revision(), 0);
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn razor_locked_tracks_report_not_allowed_and_block_splits()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_hit_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let track0_y = bounds.y + 106.0;
    let track1_y = bounds.y + 50.0;
    let seam_x = bounds.x + viewport.time_to_x(2_000_000);
    app.set_track_locked(TrackId::from("t1"), true);
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("left"),
        at_us: 1_000_000,
    });
    assert_eq!(app.engine.undo_depth(), 1);
    let program = timeline_program(&app, &cache);
    let left_point = Point::new(bounds.x + viewport.time_to_x(1_000_000), track0_y);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, left_point).ok_or("locked press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        timeline_interaction(&program, &state, bounds, left_point),
        mouse::Interaction::NotAllowed
    );
    assert_eq!(app.snapshot().revision(), 1);

    app.set_track_locked(TrackId::from("t1"), false);
    app.set_track_locked(TrackId::from("t2"), true);
    let program = timeline_program(&app, &cache);
    let (message, _) = timeline_press(&program, &mut state, bounds, Point::new(seam_x, track1_y))
        .ok_or("locked second track press")?;
    assert_eq!(message, None);
    app.set_track_locked(TrackId::from("t2"), false);
    let program = timeline_program(&app, &cache);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, left_point).ok_or("split press")?;
    assert_eq!(
        message,
        Some(Message::SplitClip {
            clip_id: ClipId::from("left"),
            at_us: 1_000_000
        })
    );
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert_eq!(app.snapshot().revision(), 5);
    Ok(())
}

#[test]
fn razor_and_move_ruler_scrub_track_playhead_without_edit_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_hit_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let ruler_y = bounds.y + 10.0;
    let program = timeline_program(&app, &cache);
    let ruler_point = Point::new(bounds.x + viewport.time_to_x(1_500_000), ruler_y);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, ruler_point).ok_or("ruler press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(app.transport().playhead_us(), 1_500_000);
    assert_eq!(app.snapshot().revision(), 0);
    let (message, status) = timeline_release(
        &program,
        &mut state,
        bounds,
        Point::new(bounds.x + viewport.time_to_x(3_000_000), ruler_y),
    )
    .ok_or("ruler release")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(app.transport().playhead_us(), 3_000_000);

    let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
    assert_eq!(app.timeline_tool(), TimelineTool::Move);
    let mut state = TimelineState::default();
    let program = timeline_program(&app, &cache);
    let point = Point::new(bounds.x + viewport.time_to_x(500_000), ruler_y);
    assert_eq!(
        timeline_interaction(&program, &state, bounds, point),
        mouse::Interaction::ResizingHorizontally
    );
    let (message, status) =
        timeline_press(&program, &mut state, bounds, point).ok_or("scrub press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(app.transport().playhead_us(), 500_000);
    assert_eq!(app.snapshot().revision(), 0);
    assert_eq!(
        timeline_interaction(&program, &state, bounds, point),
        mouse::Interaction::ResizingHorizontally
    );
    Ok(())
}

#[test]
fn middle_drag_coalesces_pointer_motion() -> Result<(), Box<dyn std::error::Error>> {
    let app = test_app_with_project(widget_project())?;
    let cache = canvas::Cache::new();
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let bounds = widget_bounds();
    let start = Point::new(120., 70.);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let mut send = |event, point| {
        timeline_mouse_update(&program, &mut state, &event, bounds, point).and_then(|v| v.0)
    };
    assert!(
        send(
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Middle)),
            start
        )
        .is_none()
    );
    for x in [125., 133., 145.] {
        let position = Point::new(x, 70.);
        assert!(
            send(
                canvas::Event::Mouse(mouse::Event::CursorMoved { position }),
                position
            )
            .is_none()
        );
    }
    assert!(matches!(
        send(
            canvas::Event::Window(iced::window::Event::RedrawRequested(Instant::now())),
            start
        ),
        Some(Message::TimelineWheel {
            delta: mouse::ScrollDelta::Pixels { x: 25., y: 0. },
            ..
        })
    ));
    Ok(())
}
