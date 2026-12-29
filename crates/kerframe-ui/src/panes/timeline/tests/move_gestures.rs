use super::*;

#[test]
fn pending_cursor_coalesces_high_rate_moves_into_one_redraw_pass()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let locked = BTreeSet::new();
    let program = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        Vec::new(),
        0,
    );
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let press_point = point_at(bounds, 120.0, 50.0);
    move_press(&program, &mut state, bounds, press_point).ok_or("press")?;
    let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ));
    for step in 0..100 {
        let x = 130.0 + step as f32 * 1.5;
        let point = point_at(bounds, x, 50.0);
        let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &canvas::Event::Mouse(iced::mouse::Event::CursorMoved { position: point }),
            bounds,
            iced::mouse::Cursor::Available(point),
        )
        .ok_or("cursor move action")?;
        let (message, redraw_request, status) = action.into_inner();
        assert_eq!(message, None, "no message on pointer move {step}");
        assert!(matches!(
            redraw_request,
            iced::window::RedrawRequest::NextFrame
        ));
        assert_eq!(status, iced::event::Status::Captured);
    }
    let last = point_at(bounds, 130.0 + 99.0 * 1.5, 50.0);
    assert_eq!(state.pending_cursor, Some(last));
    assert!(
        state
            .clip_drag
            .as_ref()
            .is_some_and(|drag| drag.candidate.is_none()),
        "drag math is deferred until RedrawRequested"
    );
    assert!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Available(last),
        )
        .is_none()
    );
    assert_eq!(
        program_preview(&program).map(|preview| preview.timeline_start),
        Some(2_585_000)
    );
    assert!(state.pending_cursor.is_none());
    assert!(
        state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .is_some()
    );
    let (release_message, _) = move_release(&program, &mut state, bounds, last).ok_or("release")?;
    assert!(matches!(release_message, Some(TestAction::Move { .. })));
    move_press(&program, &mut state, bounds, press_point).ok_or("quick press")?;
    move_mouse(
        &program,
        &mut state,
        iced::mouse::Event::CursorMoved { position: last },
        bounds,
        last,
    )
    .ok_or("quick move")?;
    let (quick, _) = test_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left,
        )),
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("quick release")?;
    assert_eq!(quick, release_message);
    assert!(state.pending_cursor.is_none());
    Ok(())
}

#[test]
fn move_tool_threshold_grab_offset_and_release_emit_single_move_action()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let locked = BTreeSet::new();
    let program = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        Vec::new(),
        0,
    );
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let press_point = point_at(bounds, 120.0, 50.0);
    let (message, status) =
        move_press(&program, &mut state, bounds, press_point).ok_or("move press action")?;
    assert_eq!(message, None, "press only arms the drag gesture");
    assert_eq!(status, iced::event::Status::Captured);
    assert!(
        state
            .clip_drag
            .as_ref()
            .is_some_and(|drag| drag.candidate.is_none())
    );

    let (message, status) = move_move(&program, &mut state, bounds, point_at(bounds, 123.0, 50.0))
        .ok_or("below-threshold move action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(
        state
            .clip_drag
            .as_ref()
            .is_some_and(|drag| drag.candidate.is_none()),
        "movement within the click threshold must not start a drag"
    );
    let (message, status) =
        move_release(&program, &mut state, bounds, point_at(bounds, 123.0, 50.0))
            .ok_or("below-threshold release action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert!(state.clip_drag.is_none());

    let _ = move_press(&program, &mut state, bounds, press_point).ok_or("second press")?;
    let (message, status) = move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 50.0))
        .ok_or("active drag move action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert_move_preview(
        &program,
        &PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t1"),
            timeline_start: 2_900_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        },
    );
    let drag = state.clip_drag.as_ref().ok_or("active drag state")?;
    let candidate = drag.candidate.as_ref().ok_or("move candidate")?;
    assert_eq!(candidate.timeline_start, 2_900_000);
    assert!(candidate.validity.is_valid());
    assert!(candidate.snap.is_none());

    let (message, status) =
        move_release(&program, &mut state, bounds, point_at(bounds, 310.0, 50.0))
            .ok_or("move release action")?;
    assert_eq!(
        message,
        Some(TestAction::Move {
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 2_900_000,
        })
    );
    assert_eq!(status, iced::event::Status::Captured);
    assert!(state.clip_drag.is_none());
    assert!(
        move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 50.0)).is_none(),
        "events after release must not restart the drag"
    );
    Ok(())
}

#[test]
fn move_tool_handles_zoom_pan_origin_ui_scale_and_track_switching()
-> Result<(), Box<dyn std::error::Error>> {
    let mut tokens = tokens_for_timeline()?;
    tokens.ui_scale = 2.0;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(1_000_000, 5_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let locked = BTreeSet::new();
    let program = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        Vec::new(),
        0,
    );
    let bounds = Rectangle {
        x: 100.0,
        y: 50.0,
        width: 1000.0,
        height: 400.0,
    };
    let mut state = TimelineState::default();
    let press_point = point_at(bounds, 250.0, 100.0);
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &program,
            &state,
            bounds,
            iced::mouse::Cursor::Available(press_point),
        ),
        iced::mouse::Interaction::None
    );
    let (message, _) =
        move_press(&program, &mut state, bounds, press_point).ok_or("scaled press")?;
    assert_eq!(message, None);
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 255.0, 100.0))
        .ok_or("scaled small move")?;
    assert_eq!(
        message, None,
        "5px movement is below the 4px * ui_scale=2 threshold"
    );
    let (message, status) = move_move(&program, &mut state, bounds, point_at(bounds, 750.0, 200.0))
        .ok_or("cross-track move")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert_move_preview(
        &program,
        &PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t2"),
            timeline_start: 3_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        },
    );
    let drag = state.clip_drag.as_ref().ok_or("scaled drag state")?;
    let candidate = drag.candidate.as_ref().ok_or("scaled candidate")?;
    assert_eq!(candidate.target_track_index, Some(1));
    assert_eq!(candidate.timeline_start, 3_000_000);
    assert!(candidate.validity.is_valid());
    let (message, _) = move_release(&program, &mut state, bounds, point_at(bounds, 750.0, 200.0))
        .ok_or("cross-track release")?;
    assert_eq!(
        message,
        Some(TestAction::Move {
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 3_000_000,
        })
    );
    Ok(())
}

#[test]
fn release_preserves_displayed_snap_when_clock_and_window_change()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let controller = PreviewController::new(
        Arc::clone(&snapshot),
        PreviewScale::Full,
        Arc::new(Transport::new(None, None, 10_000_000)),
    );
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = move_program_with_controller(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &BTreeSet::new(),
        3_300_000,
        Arc::clone(&controller),
    );
    let after = move_program_with_controller(
        snapshot,
        &tokens,
        &viewport,
        &cache,
        &BTreeSet::new(),
        4_100_000,
        controller,
    );
    let bounds = move_bounds();
    let press = point_at(bounds, 150.0, 50.0);
    let moved = point_at(bounds, 383.0, 50.0);
    for width in [1000.0, 1200.0] {
        let mut state = TimelineState::default();
        move_press(&program, &mut state, bounds, press).ok_or("press")?;
        let (preview, _) = move_move(&program, &mut state, bounds, moved).ok_or("drag")?;
        assert_eq!(preview, None);
        assert_eq!(
            program_preview(&program).map(|preview| preview.timeline_start),
            Some(3_300_000)
        );
        let (message, _) = move_release(&after, &mut state, Rectangle { width, ..bounds }, moved)
            .ok_or("release")?;
        assert!(matches!(
            message,
            Some(TestAction::Move {
                timeline_start: 3_300_000,
                ..
            })
        ));
    }
    Ok(())
}

#[test]
fn return_to_origin_and_drop_below_tracks_do_not_move_clip()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = move_program(
        snapshot,
        &tokens,
        &viewport,
        &cache,
        &BTreeSet::new(),
        Vec::new(),
        1_030_000,
    );
    let bounds = move_bounds();
    let press = point_at(bounds, 150.0, 50.0);
    for dest in [press, point_at(bounds, 350.0, 200.0)] {
        let mut state = TimelineState::default();
        move_press(&program, &mut state, bounds, press).ok_or("press")?;
        move_move(&program, &mut state, bounds, point_at(bounds, 350.0, 106.0)).ok_or("drag")?;
        let (preview, _) = move_move(&program, &mut state, bounds, dest).ok_or("return")?;
        assert_eq!(preview, None);
        assert_no_move_preview(&program);
        let (message, _) = move_release(&program, &mut state, bounds, dest).ok_or("release")?;
        assert_eq!(message, None);
        assert_no_move_preview(&program);
    }
    Ok(())
}

struct MoveDragFixture {
    tokens: ThemeTokens,
    snapshot: Arc<ProjectSnapshot>,
    viewport: TimelineViewport,
    cache: canvas::Cache,
}

impl MoveDragFixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        Ok(Self {
            tokens,
            snapshot,
            viewport,
            cache,
        })
    }

    fn program(&self) -> TimelineProgram<'_> {
        move_program(
            Arc::clone(&self.snapshot),
            &self.tokens,
            &self.viewport,
            &self.cache,
            &BTreeSet::new(),
            Vec::new(),
            0,
        )
    }
}

#[test]
fn move_tool_escape_and_unfocus_cancel_preview_and_drag() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = MoveDragFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let active_point = point_at(bounds, 310.0, 50.0);
    let press_point = point_at(bounds, 120.0, 50.0);
    let activate = |state: &mut TimelineState| {
        let _ = move_press(&program, state, bounds, press_point);
        let result = move_move(&program, state, bounds, active_point);
        assert_eq!(result, Some((None, iced::event::Status::Ignored)));
        assert!(program_preview(&program).is_some());
    };
    let escape = escape_key_event();

    activate(&mut state);
    let (message, status) = test_update(
        &program,
        &mut state,
        &escape,
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("escape cancel action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_no_move_preview(&program);
    assert!(state.clip_drag.is_none());
    assert!(move_release(&program, &mut state, bounds, active_point).is_none());

    move_press(&program, &mut state, bounds, press_point).ok_or("arm drag")?;
    assert_eq!(
        test_update(
            &program,
            &mut state,
            &escape,
            bounds,
            iced::mouse::Cursor::Unavailable
        ),
        Some((None, iced::event::Status::Captured))
    );

    activate(&mut state);
    let unfocused = canvas::Event::Window(iced::window::Event::Unfocused);
    let (message, status) = test_update(
        &program,
        &mut state,
        &unfocused,
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("unfocus cancel action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert_no_move_preview(&program);
    assert!(state.clip_drag.is_none());
    Ok(())
}

#[test]
fn move_tool_cursor_left_and_outside_move_keep_drag_until_escape()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveDragFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let active_point = point_at(bounds, 310.0, 50.0);
    let press_point = point_at(bounds, 120.0, 50.0);
    let activate = |state: &mut TimelineState| {
        let _ = move_press(&program, state, bounds, press_point);
        let result = move_move(&program, state, bounds, active_point);
        assert_eq!(result, Some((None, iced::event::Status::Ignored)));
        assert!(program_preview(&program).is_some());
    };
    let escape = escape_key_event();

    activate(&mut state);
    state.pending_cursor = Some(active_point);
    let (message, status) = test_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(iced::mouse::Event::CursorLeft),
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("cursor left move")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(program_preview(&program).is_some());
    assert!(state.has_clip_drag(), "CursorLeft must not cancel a drag");
    assert_eq!(
        test_update(
            &program,
            &mut state,
            &escape,
            bounds,
            iced::mouse::Cursor::Unavailable
        ),
        Some((None, iced::event::Status::Captured))
    );
    assert_no_move_preview(&program);
    assert!(!state.has_clip_drag());

    activate(&mut state);
    let outside = Point::new(bounds.x + bounds.width + 5.0, bounds.y + 50.0);
    let (message, status) =
        move_move(&program, &mut state, bounds, outside).ok_or("outside clamped move")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(
        program_preview(&program).is_some(),
        "outside movement clamps to canvas bounds instead of cancelling"
    );
    assert!(state.has_clip_drag());
    assert_eq!(
        test_update(
            &program,
            &mut state,
            &escape,
            bounds,
            iced::mouse::Cursor::Unavailable
        ),
        Some((None, iced::event::Status::Captured))
    );
    assert_no_move_preview(&program);
    assert!(!state.has_clip_drag());
    Ok(())
}

#[test]
fn move_tool_release_outside_emits_move_action() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveDragFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let active_point = point_at(bounds, 310.0, 50.0);
    let press_point = point_at(bounds, 120.0, 50.0);
    let _ = move_press(&program, &mut state, bounds, press_point);
    let result = move_move(&program, &mut state, bounds, active_point);
    assert_eq!(result, Some((None, iced::event::Status::Ignored)));
    assert!(program_preview(&program).is_some());
    let (message, status) = move_release(
        &program,
        &mut state,
        bounds,
        Point::new(bounds.x - 10.0, bounds.y + 50.0),
    )
    .ok_or("outside release action")?;
    assert_eq!(
        message,
        Some(TestAction::Move {
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 0,
        })
    );
    assert_eq!(status, iced::event::Status::Captured);
    assert!(!state.has_clip_drag());
    Ok(())
}

#[test]
fn move_tool_stale_snapshot_cancels_drag_and_release() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveDragFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let active_point = point_at(bounds, 310.0, 50.0);
    let press_point = point_at(bounds, 120.0, 50.0);
    let _ = move_press(&program, &mut state, bounds, press_point);
    let _ = move_move(&program, &mut state, bounds, active_point);
    assert!(program_preview(&program).is_some());

    let switched = Arc::new(ProjectSnapshot::new(
        fixture.snapshot.revision(),
        fixture.snapshot.project().clone(),
    ));
    let shared_controller = Arc::clone(
        program
            .preview_controller
            .as_ref()
            .ok_or("program controller")?,
    );
    shared_controller.on_project_changed(Arc::clone(&switched));
    let locked = BTreeSet::new();
    let stale_program = move_program_with_controller(
        switched,
        &fixture.tokens,
        &fixture.viewport,
        &fixture.cache,
        &locked,
        0,
        Arc::clone(&shared_controller),
    );
    let (message, status) = move_move(&stale_program, &mut state, bounds, active_point)
        .ok_or("stale move cancel action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert_no_move_preview(&stale_program);
    assert!(state.clip_drag.is_none());
    assert!(move_release(&stale_program, &mut state, bounds, active_point).is_none());

    move_press(&stale_program, &mut state, bounds, press_point).ok_or("fresh press")?;
    let (message, status) =
        move_move(&stale_program, &mut state, bounds, active_point).ok_or("fresh drag")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(program_preview(&stale_program).is_some());
    let final_snapshot = Arc::new(ProjectSnapshot::new(
        fixture.snapshot.revision(),
        fixture.snapshot.project().clone(),
    ));
    shared_controller.on_project_changed(Arc::clone(&final_snapshot));
    let final_program = move_program_with_controller(
        final_snapshot,
        &fixture.tokens,
        &fixture.viewport,
        &fixture.cache,
        &locked,
        0,
        shared_controller,
    );
    let (message, status) = move_release(&final_program, &mut state, bounds, active_point)
        .ok_or("stale release cancel action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_no_move_preview(&final_program);
    assert!(
        !matches!(message, Some(TestAction::Move { .. })),
        "stale release must never emit a move transaction"
    );
    Ok(())
}
