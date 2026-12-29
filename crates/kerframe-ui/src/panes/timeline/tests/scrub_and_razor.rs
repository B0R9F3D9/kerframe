use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn timeline_click_drag_release_updates_shared_transport_without_messages()
-> Result<(), Box<dyn std::error::Error>> {
    let registry = ThemeRegistry::builtin();
    let tokens = registry.resolve(
        kerframe_design::theme::DEFAULT_THEME_ID,
        &ThemeOverrides::default(),
    )?;
    let snapshot = Arc::new(ProjectSnapshot::new(
        1,
        Project::new(CanvasSettings::default()),
    ));
    let transport = Arc::new(Transport::new(None, None, 10_000_000));
    let controller = PreviewController::new(
        Arc::clone(&snapshot),
        PreviewScale::Full,
        Arc::clone(&transport),
    );
    let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let cache = canvas::Cache::new();
    let playhead_transport = Arc::clone(&transport);
    let program = TimelineProgram::new(
        snapshot,
        tokens,
        &viewport,
        Arc::new(move || playhead_transport.playhead_us()),
        Arc::new(|| false),
        &cache,
    )
    .with_preview_controller(Arc::clone(&controller));
    let mut state = TimelineState::default();
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 240.0,
    };
    let action = program_update(
        &program,
        &mut state,
        &left_press_event(),
        bounds,
        cursor_at(400.0, 10.0),
    )
    .ok_or("press action")?;
    assert_eq!(action.0, None);
    assert_eq!(action.2, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 5_000_000);

    let action = program_update(
        &program,
        &mut state,
        &cursor_moved_event(200.0, 10.0),
        bounds,
        cursor_at(200.0, 10.0),
    )
    .ok_or("drag action")?;
    assert_eq!(action.0, None, "cursor motion must coalesce locally");
    assert!(matches!(action.1, iced::window::RedrawRequest::NextFrame));
    assert_eq!(action.2, iced::event::Status::Captured);
    let _ = program_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(iced::mouse::Event::CursorLeft),
        bounds,
        iced::mouse::Cursor::Unavailable,
    );
    assert!(state.pending_cursor.is_some());
    let action = program_update(
        &program,
        &mut state,
        &redraw_now_event(),
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("scrub redraw schedules the pending debounce")?;
    assert_eq!(action.0, None);
    assert!(matches!(action.1, iced::window::RedrawRequest::At(_)));
    assert_eq!(action.2, iced::event::Status::Ignored);
    assert_eq!(transport.playhead_us(), 2_500_000);

    let action = program_update(
        &program,
        &mut state,
        &left_release_event(),
        bounds,
        cursor_at(600.0, 10.0),
    )
    .ok_or("release action")?;
    assert_eq!(action.0, None);
    assert_eq!(action.2, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 7_500_000);
    assert_eq!(controller.active_edit(), None);
    assert!(
        program_update(
            &program,
            &mut state,
            &cursor_moved_event(100.0, 10.0),
            bounds,
            cursor_at(100.0, 10.0),
        )
        .is_none()
    );
    Ok(())
}

#[test]
fn timeline_drag_uses_absolute_x_and_clamps_outside_vertical_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(
        1,
        Project::new(CanvasSettings::default()),
    ));
    let transport = Arc::new(Transport::new(None, None, 10_000_000));
    let controller = PreviewController::new(
        Arc::clone(&snapshot),
        PreviewScale::Full,
        Arc::clone(&transport),
    );
    let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let cache = canvas::Cache::new();
    let playing = Arc::new(AtomicBool::new(false));
    let playing_flag = Arc::clone(&playing);
    let playhead_transport = Arc::clone(&transport);
    let program = TimelineProgram::new(
        snapshot,
        tokens,
        &viewport,
        Arc::new(move || playhead_transport.playhead_us()),
        Arc::new(move || playing_flag.load(Ordering::Acquire)),
        &cache,
    )
    .with_preview_controller(controller);
    let bounds = Rectangle {
        x: 100.0,
        y: 50.0,
        width: 800.0,
        height: 200.0,
    };
    let mut state = TimelineState::default();
    let press = left_press_event();
    let release = left_release_event();
    let drag_left = cursor_moved_event(-400.0, 999.0);
    let redraw_event = redraw_now_event();
    assert!(
        program_update(&program, &mut state, &press, bounds, cursor_at(50.0, 150.0)).is_none(),
        "press outside bounds is ignored"
    );
    let action = program_update(&program, &mut state, &press, bounds, cursor_at(500.0, 60.0))
        .ok_or("inside press action")?;
    assert_eq!(action.0, None);
    assert_eq!(action.2, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 5_000_000);
    let action = program_update(
        &program,
        &mut state,
        &drag_left,
        bounds,
        cursor_at(-400.0, 999.0),
    )
    .ok_or("drag left action")?;
    assert_eq!(action.0, None);
    assert!(matches!(action.1, iced::window::RedrawRequest::NextFrame));
    assert_eq!(action.2, iced::event::Status::Captured);
    let _ = program_update(
        &program,
        &mut state,
        &redraw_event,
        bounds,
        iced::mouse::Cursor::Unavailable,
    );
    assert_eq!(transport.playhead_us(), 0);
    let action = program_update(
        &program,
        &mut state,
        &cursor_moved_event(2_000.0, -100.0),
        bounds,
        cursor_at(2_000.0, -100.0),
    )
    .ok_or("drag right action")?;
    assert_eq!(action.0, None);
    let _ = program_update(
        &program,
        &mut state,
        &redraw_event,
        bounds,
        iced::mouse::Cursor::Unavailable,
    );
    assert_eq!(transport.playhead_us(), 10_000_000);
    let action = program_update(
        &program,
        &mut state,
        &release,
        bounds,
        cursor_at(500.0, 500.0),
    )
    .ok_or("release action")?;
    assert_eq!(action.0, None);
    assert_eq!(action.2, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 5_000_000);
    Ok(())
}

#[test]
fn timeline_drag_releases_focus_and_limits_playback_redraws()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(
        1,
        Project::new(CanvasSettings::default()),
    ));
    let transport = Arc::new(Transport::new(None, None, 10_000_000));
    let controller = PreviewController::new(
        Arc::clone(&snapshot),
        PreviewScale::Full,
        Arc::clone(&transport),
    );
    let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let cache = canvas::Cache::new();
    let playing = Arc::new(AtomicBool::new(false));
    let playing_flag = Arc::clone(&playing);
    let playhead_transport = Arc::clone(&transport);
    let program = TimelineProgram::new(
        snapshot,
        tokens,
        &viewport,
        Arc::new(move || playhead_transport.playhead_us()),
        Arc::new(move || playing_flag.load(Ordering::Acquire)),
        &cache,
    )
    .with_preview_controller(controller);
    let bounds = Rectangle {
        x: 100.0,
        y: 50.0,
        width: 800.0,
        height: 200.0,
    };
    let mut state = TimelineState::default();
    let press = left_press_event();
    let drag_left = cursor_moved_event(-400.0, 999.0);
    let redraw_event = redraw_now_event();
    let _ = program_update(
        &program,
        &mut state,
        &press,
        bounds,
        cursor_at(500.0, 150.0),
    );
    let unfocused = canvas::Event::Window(iced::window::Event::Unfocused);
    let action = program_update(
        &program,
        &mut state,
        &unfocused,
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("unfocus action")?;
    assert_eq!(action.2, iced::event::Status::Ignored);
    assert!(!state.scrubbing);
    assert!(state.pending_cursor.is_none());
    assert!(
        program_update(
            &program,
            &mut state,
            &drag_left,
            bounds,
            cursor_at(-400.0, 999.0),
        )
        .is_none(),
        "drag must stop after focus loss"
    );
    assert!(
        program_update(
            &program,
            &mut state,
            &redraw_event,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_none()
    );
    playing.store(true, Ordering::Release);
    assert!(
        program_update(
            &program,
            &mut state,
            &redraw_event,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_some()
    );
    Ok(())
}

#[test]
fn razor_split_target_rounds_absolutely_and_rejects_edges() -> Result<(), Box<dyn std::error::Error>>
{
    let ntsc = Rational::new(30_000, 1_001);
    let mut project = Project::new(CanvasSettings {
        fps: ntsc,
        ..CanvasSettings::default()
    });
    project.push_track(text_track("t1", &[("a", 0, 1_001_000)]));
    project.push_track(text_track("t2", &[("offset", 500_000, 2_000_000)]));
    let viewport = TimelineViewport::new(0, 10_000_000, 10_000.0)?;
    let locked = BTreeSet::new();
    let target = |project: &Project, time_us: TimeUs, y: f32| {
        let x = viewport.time_to_x(time_us);
        razor_split_target(project, &viewport, 1.0, x, y, 300.0, &locked)
    };
    assert_eq!(
        target(&project, 500_000, 50.0),
        Some((ClipId::from("a"), 500_500))
    );
    assert_eq!(
        target(&project, 520_000, 106.0),
        Some((ClipId::from("offset"), 533_867))
    );
    assert_eq!(target(&project, 1_001_000, 50.0), None, "clip end edge");
    assert_eq!(target(&project, 10_000, 10.0), None, "ruler");
    assert_eq!(target(&project, 3_000_000, 50.0), None, "empty space");

    let mut edge_project = Project::new(CanvasSettings {
        fps: ntsc,
        ..CanvasSettings::default()
    });
    edge_project.push_track(text_track("t1", &[("left", 1_001_000, 1_001_000)]));
    assert_eq!(target(&edge_project, 1_010_000, 50.0), None);
    assert_eq!(
        target(&edge_project, 1_020_000, 50.0),
        Some((ClipId::from("left"), 1_034_367))
    );
    assert_eq!(target(&edge_project, 1_995_000, 50.0), None);

    let mut seam_project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    seam_project.push_track(text_track(
        "t1",
        &[("left", 0, 1_000_000), ("right", 1_000_000, 1_000_000)],
    ));
    let exact_seam = viewport.time_to_x(1_000_000);
    assert_eq!(
        razor_split_target(
            &seam_project,
            &viewport,
            1.0,
            exact_seam,
            50.0,
            300.0,
            &locked
        ),
        None
    );
    assert_eq!(target(&seam_project, 990_000, 50.0), None);
    assert_eq!(
        target(&seam_project, 980_000, 50.0),
        Some((ClipId::from("left"), 966_667))
    );

    let mut locked_tracks = BTreeSet::new();
    locked_tracks.insert(TrackId::from("t1"));
    assert_eq!(
        razor_split_target(
            &seam_project,
            &viewport,
            1.0,
            viewport.time_to_x(500_000),
            50.0,
            300.0,
            &locked_tracks
        ),
        None
    );
    Ok(())
}

struct ProgramFixture {
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    transport: Arc<Transport>,
    controller: Arc<PreviewController>,
    viewport: TimelineViewport,
    cache: canvas::Cache,
}

impl ProgramFixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.push_track(text_track(
            "t1",
            &[("a", 0, 2_000_000), ("b", 2_000_000, 2_000_000)],
        ));
        let snapshot = Arc::new(ProjectSnapshot::new(1, project));
        let tokens = tokens_for_timeline()?;
        let transport = Arc::new(Transport::new(None, None, 10_000_000));
        let controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::clone(&transport),
        );
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let cache = canvas::Cache::new();
        Ok(Self {
            snapshot,
            tokens,
            transport,
            controller,
            viewport,
            cache,
        })
    }

    fn program_for<'a>(
        &self,
        viewport: &'a TimelineViewport,
        cache: &'a canvas::Cache,
    ) -> TimelineProgram<'a> {
        let transport = Arc::clone(&self.transport);
        TimelineProgram::new(
            Arc::clone(&self.snapshot),
            self.tokens.clone(),
            viewport,
            Arc::new(move || transport.playhead_us()),
            Arc::new(|| false),
            cache,
        )
    }

    fn razor(&self) -> TimelineProgram<'_> {
        self.program_for(&self.viewport, &self.cache)
            .with_tool(TimelineTool::Razor)
            .with_preview_controller(Arc::clone(&self.controller))
    }

    fn scrub(&self) -> TimelineProgram<'_> {
        self.program_for(&self.viewport, &self.cache)
            .with_preview_controller(Arc::clone(&self.controller))
    }
}

fn fixture_bounds() -> Rectangle {
    Rectangle {
        x: 40.0,
        y: 30.0,
        width: 800.0,
        height: 200.0,
    }
}

#[test]
fn timeline_program_razor_click_and_ruler_use_actual_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ProgramFixture::new()?;
    let razor = fixture.razor();
    let bounds = fixture_bounds();
    let mut state = TimelineState::default();
    let press = left_press_event();
    let release = left_release_event();
    let viewport = &fixture.viewport;
    let inside_x = bounds.x + viewport.time_to_x(1_000_000);
    let inside_y = bounds.y + 50.0;
    assert_eq!(timeline_end_us(fixture.snapshot.project()), 4_000_000);

    let action = program_update(
        &razor,
        &mut state,
        &press,
        bounds,
        cursor_at(inside_x, inside_y),
    )
    .ok_or("razor press action")?;
    assert_eq!(
        action.0,
        Some(TestAction::Split {
            clip_id: ClipId::from("a"),
            at_us: 1_000_000
        })
    );
    assert_eq!(action.2, iced::event::Status::Captured);
    assert!(
        program_update(
            &razor,
            &mut state,
            &release,
            bounds,
            cursor_at(inside_x, inside_y),
        )
        .is_none(),
        "release after razor split must not emit a second cut"
    );

    let ruler_y = bounds.y + 10.0;
    let action = program_update(
        &razor,
        &mut state,
        &press,
        bounds,
        cursor_at(inside_x, ruler_y),
    )
    .ok_or("ruler press action")?;
    assert_eq!(action.0, None);
    assert_eq!(action.2, iced::event::Status::Captured);
    assert_eq!(fixture.transport.playhead_us(), 1_000_000);
    let action = program_update(
        &razor,
        &mut state,
        &release,
        bounds,
        cursor_at(bounds.x + 160.0, ruler_y),
    )
    .ok_or("ruler release action")?;
    assert_eq!(action.0, None);
    assert_eq!(action.2, iced::event::Status::Captured);
    assert_eq!(fixture.transport.playhead_us(), 2_000_000);

    let seam_x = bounds.x + viewport.time_to_x(2_000_000);
    let action = program_update(
        &razor,
        &mut state,
        &press,
        bounds,
        cursor_at(seam_x, inside_y),
    )
    .ok_or("seam press action")?;
    assert_eq!(action.0, None);
    assert_eq!(action.2, iced::event::Status::Captured);
    let action = program_update(
        &razor,
        &mut state,
        &press,
        bounds,
        cursor_at(bounds.x + 480.0, inside_y),
    )
    .ok_or("empty press action")?;
    assert_eq!(action.0, None);
    assert!(
        program_update(
            &razor,
            &mut state,
            &press,
            bounds,
            cursor_at(10.0, inside_y)
        )
        .is_none()
    );
    Ok(())
}

#[test]
fn timeline_program_razor_interaction_shapes_follow_hover() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = ProgramFixture::new()?;
    let razor = fixture.razor();
    let scrub = fixture.scrub();
    let bounds = fixture_bounds();
    let state = TimelineState::default();
    let viewport = &fixture.viewport;
    let inside_x = bounds.x + viewport.time_to_x(1_000_000);
    let inside_y = bounds.y + 50.0;
    let seam_x = bounds.x + viewport.time_to_x(2_000_000);
    let ruler_y = bounds.y + 10.0;
    assert_eq!(
        program_interaction(&razor, &state, bounds, cursor_at(inside_x, inside_y)),
        iced::mouse::Interaction::Crosshair
    );
    assert_eq!(
        program_interaction(&razor, &state, bounds, cursor_at(seam_x, inside_y)),
        iced::mouse::Interaction::Crosshair
    );
    assert_eq!(
        program_interaction(&razor, &state, bounds, cursor_at(inside_x, ruler_y)),
        iced::mouse::Interaction::ResizingHorizontally
    );
    assert_eq!(
        program_interaction(&razor, &state, bounds, cursor_at(10.0, inside_y)),
        iced::mouse::Interaction::None
    );
    let overlay = iced::mouse::Cursor::Levitating(Point::new(inside_x, inside_y));
    assert_eq!(
        program_interaction(&scrub, &state, bounds, overlay),
        iced::mouse::Interaction::None
    );
    assert_eq!(
        program_interaction(&razor, &state, bounds, overlay),
        iced::mouse::Interaction::None
    );
    Ok(())
}

#[test]
fn timeline_program_scrub_overlay_and_wheel_use_actual_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = ProgramFixture::new()?;
    let scrub = fixture.scrub();
    let bounds = fixture_bounds();
    let state = TimelineState::default();
    let viewport = &fixture.viewport;
    let inside_x = bounds.x + viewport.time_to_x(1_000_000);
    let inside_y = bounds.y + 50.0;
    let ruler_y = bounds.y + 10.0;
    let press = left_press_event();
    let release = left_release_event();
    let overlay = iced::mouse::Cursor::Levitating(Point::new(inside_x, inside_y));
    assert_eq!(
        program_interaction(&scrub, &state, bounds, cursor_at(inside_x, inside_y)),
        iced::mouse::Interaction::None
    );

    let mut scrub_state = TimelineState::default();
    let action = program_update(
        &scrub,
        &mut scrub_state,
        &press,
        bounds,
        cursor_at(inside_x, ruler_y),
    )
    .ok_or("scrub press action")?;
    assert_eq!(action.0, None);
    assert_eq!(action.2, iced::event::Status::Captured);
    assert_eq!(fixture.transport.playhead_us(), 1_000_000);
    assert_eq!(
        program_interaction(&scrub, &scrub_state, bounds, cursor_at(inside_x, inside_y)),
        iced::mouse::Interaction::ResizingHorizontally
    );

    let release_action = program_update(&scrub, &mut scrub_state, &release, bounds, overlay)
        .ok_or("release over overlay")?;
    assert_eq!(release_action.0, None);
    assert_eq!(release_action.2, iced::event::Status::Captured);
    assert_eq!(fixture.transport.playhead_us(), 1_000_000);
    assert!(!scrub_state.scrubbing);

    let wheel = canvas::Event::Mouse(iced::mouse::Event::WheelScrolled {
        delta: ScrollDelta::Lines { x: 0.0, y: 1.0 },
    });
    let action = program_update(
        &scrub,
        &mut scrub_state,
        &wheel,
        bounds,
        cursor_at(bounds.x + 200.0, inside_y),
    )
    .ok_or("wheel zoom action")?;
    assert_eq!(
        action.0,
        Some(TestAction::Wheel {
            delta: ScrollDelta::Lines { x: 0.0, y: 1.0 },
            x: 200.0,
            width: 800.0
        })
    );

    let panned_viewport = TimelineViewport::new(1_000_000, 5_000_000, 800.0)?;
    let panned = fixture.program_for(&panned_viewport, &fixture.cache);
    let horizontal = canvas::Event::Mouse(iced::mouse::Event::WheelScrolled {
        delta: ScrollDelta::Pixels { x: -80.0, y: 0.0 },
    });
    let action = program_update(
        &panned,
        &mut scrub_state,
        &horizontal,
        bounds,
        cursor_at(bounds.x + 400.0, inside_y),
    )
    .ok_or("horizontal wheel action")?;
    assert_eq!(
        action.0,
        Some(TestAction::Wheel {
            delta: ScrollDelta::Pixels { x: -80.0, y: 0.0 },
            x: 400.0,
            width: 800.0
        })
    );
    assert!(
        program_update(
            &panned,
            &mut scrub_state,
            &horizontal,
            bounds,
            cursor_at(10.0, inside_y),
        )
        .is_none(),
        "wheel outside bounds must be ignored"
    );
    Ok(())
}

#[test]
fn timeline_program_locked_razor_is_not_allowed() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = ProgramFixture::new()?;
    let locked_viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let mut locked_tracks = BTreeSet::new();
    locked_tracks.insert(TrackId::from("t1"));
    let locked_program = fixture
        .program_for(&locked_viewport, &fixture.cache)
        .with_tool(TimelineTool::Razor)
        .with_locked_tracks(&locked_tracks);
    let bounds = fixture_bounds();
    let mut state = TimelineState::default();
    let inside_x = bounds.x + locked_viewport.time_to_x(1_000_000);
    let inside_y = bounds.y + 50.0;
    let action = program_update(
        &locked_program,
        &mut state,
        &left_press_event(),
        bounds,
        cursor_at(inside_x, inside_y),
    )
    .ok_or("locked press action")?;
    assert_eq!(action.0, None);
    assert_eq!(
        program_interaction(
            &locked_program,
            &state,
            bounds,
            cursor_at(inside_x, inside_y)
        ),
        iced::mouse::Interaction::NotAllowed
    );
    Ok(())
}
