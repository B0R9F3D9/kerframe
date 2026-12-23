//! Test group.

use super::*;

#[test]
fn trackpad_uses_only_the_dominant_axis_per_event() {
    use iced::mouse::ScrollDelta::{Lines, Pixels};
    let pixels = |x, y| wheel_parameters(Pixels { x, y });
    for sign in [-1.0, 1.0] {
        let delta = 80.0 * sign;
        assert_eq!(pixels(delta, -3.0), (delta, 1.0));
        let vertical = pixels(0.0, delta);
        assert_ne!(vertical.1, 1.0);
        assert_eq!(pixels(3.0, delta), vertical);
        assert_eq!(pixels(-delta, delta), vertical);
        assert_eq!(pixels(delta, f32::NAN), (delta, 1.0));
        assert_eq!(pixels(f32::INFINITY, delta), vertical);
    }
    assert_eq!(pixels(0.0, 0.0), (0.0, 1.0));
    let (dx, zoom) = wheel_parameters(Lines { x: 1.0, y: 1.0 });
    assert_ne!(dx, 0.0);
    assert!(zoom > 1.0);
}

#[test]
fn short_clip_labels_fit_a_single_line() {
    assert_eq!(timeline_label("B1_split_5005000", 5.0, 1.0), None);
    assert_eq!(
        timeline_label("B1_split_5005000", 58.0, 2.0).as_deref(),
        Some("B1…")
    );
    assert_eq!(timeline_label("Track", 90.0, 1.0).as_deref(), Some("Track"));
    assert_eq!(
        timeline_label("abc\ndef", 90.0, 1.0).as_deref(),
        Some("ab…")
    );
}

#[test]
fn ruler_labels_keep_spacing_across_resize_zoom_and_ui_scale() -> Result<(), TimelineError> {
    for (span, width, scale, step) in [
        (10_000_000, 320.0, 1.0, 5_000_000),
        (10_000_000, 478.0, 1.0, 2_500_000),
        (10_000_000, 800.0, 1.0, 2_000_000),
        (10_000_000, 1000.0, 1.0, 1_000_000),
        (10_000_000, 1000.0, 2.0, 2_000_000),
        (100_000, 1000.0, 1.0, 10_000),
        (3_600_000_000, 800.0, 1.0, 600_000_000),
    ] {
        let viewport = TimelineViewport::new(125_000, 125_000 + span, width)?;
        assert_eq!(ruler_step_us(&viewport, scale), step);
        assert!(viewport.time_to_x(125_000 + step) >= 96.0 * scale);
    }
    Ok(())
}

#[test]
fn visible_clips_uses_partition_point_and_returns_only_intersections() {
    let track = track_with_clips(1_000);
    let visible = visible_clips(&track, 100_250_000, 101_500_000);
    assert_eq!(visible.len(), 2);
    assert_eq!(visible[0].id, ClipId::from("clip-100"));
    assert_eq!(visible[1].id, ClipId::from("clip-101"));
    assert!(visible_clips(&track, 10_000, 10_000).is_empty());
    assert!(visible_clips(&track, 1_000_000_000, 1_000_100_000).is_empty());
}

#[test]
fn viewport_clamps_extreme_navigation_and_keeps_long_project_anchor() -> Result<(), TimelineError> {
    let edge = TimelineViewport::new(TimeUs::MAX - 10_000_000, TimeUs::MAX, 478.0)?;
    assert_eq!(edge.pan(1), edge);
    assert_eq!(edge.pan(TimeUs::MIN).start_us, 0);
    assert_eq!(edge.zoom_at(239.0, 0.5).end_us, TimeUs::MAX);
    assert_eq!(edge.zoom_at(0.0, 1e-310).span_us(), TimeUs::MAX);
    assert_eq!(edge.x_to_time(500.0), TimeUs::MAX);
    let long = TimelineViewport::new(0, 360_000_000_000, 1198.0)?;
    let zoomed = long.zoom_at(940.25, 4.0);
    assert!(long.x_to_time(940.25).abs_diff(zoomed.x_to_time(940.25)) <= 1);
    Ok(())
}

#[test]
fn viewport_zoom_and_pan_preserve_anchor_and_clamp_zero() -> Result<(), Box<dyn std::error::Error>>
{
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    assert_eq!(viewport.time_to_x(5_000_000), 500.0);
    assert_eq!(viewport.x_to_time(500.0), 5_000_000);
    let zoomed = viewport.zoom_at(250.0, 2.0);
    assert_eq!(zoomed.span_us(), 5_000_000);
    assert_eq!(zoomed.x_to_time(250.0), viewport.x_to_time(250.0));
    assert_eq!(zoomed.pan(-9_000_000).start_us, 0);
    assert_eq!(zoomed.pan(1_000_000).start_us, zoomed.start_us + 1_000_000);
    assert!(TimelineViewport::new(10, 10, 100.0).is_err());
    Ok(())
}

#[test]
fn viewport_and_snap_keep_precision_on_long_timelines_and_ntsc()
-> Result<(), Box<dyn std::error::Error>> {
    let viewport = TimelineViewport::new(10_000_000_000, 10_010_000_000, 1_000.0)?;
    let time = 10_005_000_123;
    assert!((viewport.x_to_time(viewport.time_to_x(time)) - time).abs() <= 5);
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30_000, 1_001),
        ..CanvasSettings::default()
    });
    project.timeline.tracks.push(Arc::new(track_with_clips(1)));
    let boundary = project.canvas.fps.frame_to_us_round(30_000);
    assert_eq!(snap_time_us(&project, &[], boundary + 800, 2_000), boundary);
    Ok(())
}

#[test]
fn snapping_and_timecode_and_program_cache_clear() -> Result<(), Box<dyn std::error::Error>> {
    let track = track_with_clips(2);
    let mut project = Project::new(CanvasSettings::default());
    project.timeline.tracks.push(Arc::new(track));
    let markers = vec![Marker::new(MarkerId::from("m1"), 250_000, "marker")];
    assert_eq!(snap_time_us(&project, &markers, 505_000, 10_000), 500_000);
    assert_eq!(snap_time_us(&project, &markers, 245_000, 10_000), 250_000);
    project.timeline.markers = markers;
    assert_eq!(format_timecode_us(3_723_004_000), "01:02:03.004");
    let registry = ThemeRegistry::builtin();
    let tokens = registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
    let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let cache = canvas::Cache::new();
    let mut program = TimelineProgram::new(
        Arc::new(ProjectSnapshot::new(1, project)),
        tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    program.set_selection(Some(ClipId::from("clip-0")));
    program.update_view(
        Arc::new(ProjectSnapshot::new(
            1,
            Project::new(CanvasSettings::default()),
        )),
        tokens,
        &viewport,
    );
    program.invalidate_cache();
    Ok(())
}
#[test]
fn timeline_end_uses_latest_clip_end_and_scrub_maps_clamped_x()
-> Result<(), Box<dyn std::error::Error>> {
    let track = track_with_clips(3);
    let mut project = Project::new(CanvasSettings::default());
    project.timeline.tracks.push(Arc::new(track));
    assert_eq!(timeline_end_us(&project), 2_500_000);
    assert_eq!(timeline_end_us(&Project::new(CanvasSettings::default())), 0);
    let viewport = TimelineViewport::new(1_000_000, 3_000_000, 1_000.0)?;
    assert_eq!(scrub_time_us(&viewport, 1_000.0, 500.0), 2_000_000);
    assert_eq!(scrub_time_us(&viewport, 1_000.0, -50.0), 1_000_000);
    assert_eq!(scrub_time_us(&viewport, 1_000.0, 5_000.0), 3_000_000);
    Ok(())
}

#[test]
fn timeline_click_drag_release_updates_shared_transport_without_messages()
-> Result<(), Box<dyn std::error::Error>> {
    let registry = ThemeRegistry::builtin();
    let tokens = registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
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
        tokens.clone(),
        &viewport,
        Arc::new(move || playhead_transport.playhead_us()),
        Arc::new(|| false),
        &cache,
    )
    .with_preview_controller(Arc::clone(&controller));
    let mut state = Default::default();
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 240.0,
    };
    let update_timeline =
        |state: &mut TimelineState, event: &canvas::Event, cursor: iced::mouse::Cursor| {
            <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
                &program, state, event, bounds, cursor,
            )
        };
    let press = canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
    let action = update_timeline(
        &mut state,
        &press,
        iced::mouse::Cursor::Available(Point::new(400.0, 10.0)),
    )
    .ok_or("press action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 5_000_000);
    let drag = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
        position: Point::new(200.0, 10.0),
    });
    let action = update_timeline(
        &mut state,
        &drag,
        iced::mouse::Cursor::Available(Point::new(200.0, 10.0)),
    )
    .ok_or("drag action")?;
    let (message, redraw_request, status) = action.into_inner();
    assert_eq!(message, None, "cursor motion must coalesce locally");
    assert!(matches!(
        redraw_request,
        iced::window::RedrawRequest::NextFrame
    ));
    assert_eq!(status, iced::event::Status::Captured);
    let _ = update_timeline(
        &mut state,
        &canvas::Event::Mouse(iced::mouse::Event::CursorLeft),
        iced::mouse::Cursor::Unavailable,
    );
    assert!(state.pending_cursor.is_some());
    let redraw_event = canvas::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ));
    let action = update_timeline(&mut state, &redraw_event, iced::mouse::Cursor::Unavailable)
        .ok_or("scrub redraw schedules the pending debounce")?;
    let (message, redraw_request, status) = action.into_inner();
    assert_eq!(message, None);
    assert!(matches!(redraw_request, iced::window::RedrawRequest::At(_)));
    assert_eq!(status, iced::event::Status::Ignored);
    assert_eq!(transport.playhead_us(), 2_500_000);
    let release = canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
        iced::mouse::Button::Left,
    ));
    let action = update_timeline(
        &mut state,
        &release,
        iced::mouse::Cursor::Available(Point::new(600.0, 10.0)),
    )
    .ok_or("release action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 7_500_000);
    assert_eq!(controller.active_edit(), None);
    let moved = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
        position: Point::new(100.0, 10.0),
    });
    assert!(
        update_timeline(
            &mut state,
            &moved,
            iced::mouse::Cursor::Available(Point::new(100.0, 10.0)),
        )
        .is_none()
    );

    let timecode = TimecodeProgram::new(tokens, Arc::new(|| 500_000), Arc::new(|| false));
    let mut timecode_state = Default::default();
    let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ));
    assert!(
        <TimecodeProgram as canvas::Program<TestAction>>::update(
            &timecode,
            &mut timecode_state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_none(),
        "paused timecode must not schedule self-sustaining redraws"
    );
    assert!(
        <TimecodeProgram as canvas::Program<TestAction>>::update(
            &timecode,
            &mut timecode_state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_none()
    );
    Ok(())
}

#[test]
fn timeline_drag_uses_absolute_x_for_nonzero_origin_clamps_outside_y_and_releases_focus()
-> Result<(), Box<dyn std::error::Error>> {
    use super::TimelineState;
    let registry = ThemeRegistry::builtin();
    let tokens = registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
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
    let playing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let playing_flag = Arc::clone(&playing);
    let playhead_transport = Arc::clone(&transport);
    let program = TimelineProgram::new(
        snapshot,
        tokens,
        &viewport,
        Arc::new(move || playhead_transport.playhead_us()),
        Arc::new(move || playing_flag.load(std::sync::atomic::Ordering::Acquire)),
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
    let press = canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
    // Press outside bounds is ignored.
    assert!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &press,
            bounds,
            iced::mouse::Cursor::Available(Point::new(50.0, 150.0)),
        )
        .is_none()
    );
    // Press inside with non-zero origin maps absolute x - bounds.x.
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &program,
        &mut state,
        &press,
        bounds,
        iced::mouse::Cursor::Available(Point::new(500.0, 60.0)),
    )
    .ok_or("inside press action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 5_000_000);
    // Drag far outside the widget vertically and to the left clamps to start.
    let drag_left = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
        position: Point::new(-400.0, 999.0),
    });
    let redraw_event = canvas::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ));
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &program,
        &mut state,
        &drag_left,
        bounds,
        iced::mouse::Cursor::Available(Point::new(-400.0, 999.0)),
    )
    .ok_or("drag left action")?;
    let (message, redraw_request, status) = action.into_inner();
    assert_eq!(message, None);
    assert!(matches!(
        redraw_request,
        iced::window::RedrawRequest::NextFrame
    ));
    assert_eq!(status, iced::event::Status::Captured);
    let _ = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &program,
        &mut state,
        &redraw_event,
        bounds,
        iced::mouse::Cursor::Unavailable,
    );
    assert_eq!(transport.playhead_us(), 0);
    // Drag past the right edge, also outside vertical bounds, clamps to end.
    let drag_right = canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
        position: Point::new(2_000.0, -100.0),
    });
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &program,
        &mut state,
        &drag_right,
        bounds,
        iced::mouse::Cursor::Available(Point::new(2_000.0, -100.0)),
    )
    .ok_or("drag right action")?;
    assert_eq!(action.into_inner().0, None);
    let _ = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &program,
        &mut state,
        &redraw_event,
        bounds,
        iced::mouse::Cursor::Unavailable,
    );
    assert_eq!(transport.playhead_us(), 10_000_000);
    // Release outside bounds still uses absolute x - bounds.x and ends the drag.
    let release = canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
        iced::mouse::Button::Left,
    ));
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &program,
        &mut state,
        &release,
        bounds,
        iced::mouse::Cursor::Available(Point::new(500.0, 500.0)),
    )
    .ok_or("release action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 5_000_000);
    // Focus loss cancels an active scrub capture without capturing the window event.
    let _ = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &program,
        &mut state,
        &press,
        bounds,
        iced::mouse::Cursor::Available(Point::new(500.0, 150.0)),
    );
    let unfocused = canvas::Event::Window(iced::window::Event::Unfocused);
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &program,
        &mut state,
        &unfocused,
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("unfocus action")?;
    assert_eq!(action.into_inner().2, iced::event::Status::Ignored);
    assert!(!state.scrubbing);
    assert!(state.pending_cursor.is_none());
    assert!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &drag_left,
            bounds,
            iced::mouse::Cursor::Available(Point::new(-400.0, 999.0)),
        )
        .is_none(),
        "drag must stop after focus loss"
    );
    // Playback redraw is cadence-limited via request_redraw_at; paused redraw is not
    // self-sustaining.
    let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ));
    assert!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_none()
    );
    playing.store(true, std::sync::atomic::Ordering::Release);
    assert!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &program,
            &mut state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_some()
    );
    Ok(())
}

#[test]
fn timeline_view_normalizes_bounds_and_zooms_around_cursor()
-> Result<(), Box<dyn std::error::Error>> {
    let bound = 10_000_000;
    let fitted = TimelineView::fit(bound);
    assert_eq!(
        fitted,
        TimelineView {
            start_us: 0,
            span_us: bound
        }
    );
    assert_eq!(
        TimelineView {
            start_us: -500_000,
            span_us: 1_000_000
        }
        .normalize(bound),
        TimelineView {
            start_us: 0,
            span_us: 1_000_000
        }
    );
    assert_eq!(
        TimelineView {
            start_us: 9_750_000,
            span_us: 1_000_000
        }
        .normalize(bound),
        TimelineView {
            start_us: 9_000_000,
            span_us: 1_000_000
        }
    );
    assert_eq!(
        TimelineView {
            start_us: 0,
            span_us: 1
        }
        .normalize(bound)
        .span_us,
        MIN_VIEW_SPAN_US
    );
    assert_eq!(
        TimelineView {
            start_us: 0,
            span_us: bound * 2
        }
        .normalize(bound),
        fitted
    );

    let zoomed = fitted.zoom_at_ratio(0.25, 2.0, bound);
    assert_eq!(
        zoomed,
        TimelineView {
            start_us: 1_250_000,
            span_us: 5_000_000
        }
    );
    let anchor_before = fitted.viewport(1_000.0).x_to_time(250.0);
    let anchor_after = zoomed.viewport(1_000.0).x_to_time(250.0);
    assert!((anchor_before - anchor_after).abs() <= 1);

    let center = fitted.zoom_center(2.0, bound);
    assert_eq!(
        center,
        TimelineView {
            start_us: 2_500_000,
            span_us: 5_000_000
        }
    );
    let minimum = fitted.zoom_center(1_000.0, bound);
    assert_eq!(minimum.span_us, MIN_VIEW_SPAN_US);
    assert!(minimum.start_us >= 0 && minimum.end_us() <= bound);
    assert_eq!(zoomed.zoom_center(0.5, bound), fitted);
    assert_eq!(fitted.zoom_center(0.5, bound), fitted);

    let mid = TimelineView {
        start_us: 2_000_000,
        span_us: 5_000_000,
    };
    assert_eq!(fitted.scroll_pixels(100.0, 1_000.0, bound), fitted);
    assert_eq!(mid.scroll_pixels(100.0, 1_000.0, bound).start_us, 1_500_000);
    assert_eq!(
        mid.scroll_pixels(-100.0, 1_000.0, bound).start_us,
        2_500_000
    );
    assert_eq!(mid.scroll_pixels(1_000_000.0, 1_000.0, bound).start_us, 0);
    assert_eq!(
        mid.scroll_pixels(-1_000_000.0, 1_000.0, bound).start_us,
        5_000_000
    );

    let wheel_anchor = mid.viewport(1_000.0).x_to_time(250.0);
    let wheeled = mid.wheel(0.0, 2.0, 250.0, 1_000.0, bound);
    assert_eq!(wheeled.span_us, 2_500_000);
    assert!((wheeled.viewport(1_000.0).x_to_time(250.0) - wheel_anchor).abs() <= 1);
    let combined = mid.wheel(-100.0, 2.0, 250.0, 1_000.0, bound);
    assert_eq!(combined.start_us, wheeled.start_us + 250_000);
    assert!(combined.end_us() <= bound);

    let viewport = TimelineViewport::new(9_000_000, 11_000_000, 1_000.0)?.normalized(bound);
    assert_eq!(
        (viewport.start_us, viewport.end_us),
        (8_000_000, 10_000_000)
    );
    assert_eq!(viewport.track_height, DEFAULT_TRACK_HEIGHT);
    let bounded_zoom = mid.viewport(1_000.0).zoom_at_bounded(250.0, 2.0, bound);
    assert!((bounded_zoom.x_to_time(250.0) - wheel_anchor).abs() <= 1);
    let bounded_pan = mid.viewport(1_000.0).pan_bounded(1_000_000, bound);
    assert_eq!(bounded_pan.start_us, 3_000_000);
    assert_eq!(
        viewport.track_height,
        TimelineGeometry::new(&viewport, 1.0).track_height
    );

    assert_eq!(fitted.zoom_at_ratio(0.5, f64::NAN, bound), fitted);
    assert_eq!(fitted.zoom_at_ratio(0.5, 0.0, bound), fitted);
    assert_eq!(fitted.scroll_pixels(f32::NAN, 1_000.0, bound), fitted);
    assert_eq!(fitted.scroll_pixels(10.0, 0.0, bound), fitted);
    assert_eq!(
        TimelineView {
            start_us: i64::MAX,
            span_us: i64::MAX
        }
        .normalize(bound),
        fitted
    );
    Ok(())
}

#[test]
fn nearest_frame_boundary_uses_ntsc_grid_and_absolute_time() {
    let ntsc = Rational::new(30_000, 1_001);
    assert_eq!(ntsc.frame_to_us_round(30), 1_001_000);
    assert_eq!(ntsc.frame_to_us_round(31), 1_034_367);
    assert_eq!(nearest_frame_boundary_us(ntsc, 1_001_000), 1_001_000);
    assert_eq!(nearest_frame_boundary_us(ntsc, 1_020_000), 1_034_367);
    assert_eq!(nearest_frame_boundary_us(ntsc, 1_017_000), 1_001_000);
    assert_eq!(nearest_frame_boundary_us(Rational::new(30, 1), 16_666), 0);
    assert_eq!(
        nearest_frame_boundary_us(Rational::new(30, 1), 16_667),
        33_333
    );
    assert_eq!(
        nearest_frame_boundary_us(Rational::new(30, 1), 100_001),
        100_000
    );
    assert_eq!(nearest_frame_boundary_us(ntsc, -100), 0);
}

#[test]
fn hit_testing_handles_origin_scale_ruler_gaps_clips_and_locks()
-> Result<(), Box<dyn std::error::Error>> {
    let project = hit_project(Rational::new(30_000, 1_001));
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let locked = BTreeSet::new();
    let hit = |x: f32, y: f32, scale: f32| {
        hit_test_timeline(&project, &viewport, scale, x, y, 300.0, &locked)
    };
    assert_eq!(
        hit(50.0, 50.0, 1.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("a"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );
    assert_eq!(
        hit(200.0, 50.0, 1.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("b"))
                .ok_or("missing test clip")?
                .2,
            time_us: 2_000_000,
        }
    );
    assert_eq!(
        hit(450.0, 50.0, 1.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("d"))
                .ok_or("missing test clip")?
                .2,
            time_us: 4_500_000,
        }
    );
    assert_eq!(hit(100.0, 50.0, 1.0), TimelineHit::Empty, "seam");
    assert_eq!(hit(350.0, 50.0, 1.0), TimelineHit::Empty, "gap");
    assert_eq!(hit(50.0, 10.0, 1.0), TimelineHit::Ruler);
    assert_eq!(hit(50.0, 22.0, 1.0), TimelineHit::Empty, "track top");
    assert_eq!(hit(50.0, 26.0, 1.0), TimelineHit::Empty, "clip top edge");
    assert_eq!(hit(50.0, 74.0, 1.0), TimelineHit::Empty, "clip bottom edge");
    assert_eq!(hit(50.0, 75.0, 1.0), TimelineHit::Empty, "clip gap");
    assert_eq!(
        hit(50.0, 128.0, 1.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("second"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );
    assert_eq!(hit(-1.0, 50.0, 1.0), TimelineHit::Outside);
    assert_eq!(hit(1_000.0, 50.0, 1.0), TimelineHit::Outside);
    assert_eq!(hit(50.0, 300.0, 1.0), TimelineHit::Outside);
    assert_eq!(hit(50.0, 150.0, 1.0), TimelineHit::Empty, "no third track");

    let scaled = TimelineGeometry::new(&viewport, 2.0);
    assert_eq!(scaled.ruler_height, 44.0);
    assert_eq!(scaled.track_height, 112.0);
    assert_eq!(scaled.clip_vertical_range(0), (52.0, 148.0));
    assert_eq!(hit(50.0, 43.0, 2.0), TimelineHit::Ruler);
    assert_eq!(hit(50.0, 44.0, 2.0), TimelineHit::Empty);
    assert_eq!(hit(50.0, 45.0, 2.0), TimelineHit::Empty);
    assert_eq!(hit(50.0, 51.0, 2.0), TimelineHit::Empty);
    assert_eq!(
        hit(50.0, 60.0, 2.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("a"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );
    assert_eq!(hit(50.0, 148.0, 2.0), TimelineHit::Empty);
    assert_eq!(
        hit(50.0, 200.0, 2.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("second"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );

    let panned = TimelineViewport::new(2_000_000, 6_000_000, 400.0)?;
    let panned_hit = |x: f32| hit_test_timeline(&project, &panned, 1.0, x, 50.0, 300.0, &locked);
    assert_eq!(
        panned_hit(0.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("b"))
                .ok_or("missing test clip")?
                .2,
            time_us: 2_000_000,
        }
    );
    assert_eq!(
        panned_hit(50.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("b"))
                .ok_or("missing test clip")?
                .2,
            time_us: 2_500_000,
        }
    );
    assert_eq!(panned_hit(200.0), TimelineHit::Empty, "visible clip edge");
    assert_eq!(
        panned_hit(250.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("d"))
                .ok_or("missing test clip")?
                .2,
            time_us: 4_500_000,
        }
    );

    let mut locked_tracks = BTreeSet::new();
    locked_tracks.insert(TrackId::from("t1"));
    assert_eq!(
        hit_test_timeline(&project, &viewport, 1.0, 50.0, 50.0, 300.0, &locked_tracks),
        TimelineHit::LockedTrack {
            track_id: &TrackId::from("t1")
        }
    );
    assert_eq!(
        hit_test_timeline(&project, &viewport, 1.0, 50.0, 10.0, 300.0, &locked_tracks),
        TimelineHit::Ruler
    );
    assert_eq!(
        hit_test_timeline(&project, &viewport, 1.0, 50.0, 128.0, 300.0, &locked_tracks),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("second"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );
    assert_eq!(timeline_bound_us(&project), DEFAULT_TIMELINE_SPAN_US);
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

#[test]
fn timeline_program_razor_ruler_cursor_and_wheel_use_actual_bounds()
-> Result<(), Box<dyn std::error::Error>> {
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
    let bounds = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 800.0,
        height: 200.0,
    };
    let cursor = |x: f32, y: f32| iced::mouse::Cursor::Available(Point::new(x, y));
    let press = canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
    let release = canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
        iced::mouse::Button::Left,
    ));

    assert_eq!(timeline_end_us(snapshot.project()), 4_000_000);
    let playhead_transport = Arc::clone(&transport);
    let razor = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &viewport,
        Arc::new(move || playhead_transport.playhead_us()),
        Arc::new(|| false),
        &cache,
    )
    .with_tool(TimelineTool::Razor)
    .with_preview_controller(Arc::clone(&controller));
    let mut state = TimelineState::default();
    let inside_x = bounds.x + viewport.time_to_x(1_000_000);
    let inside_y = bounds.y + 50.0;
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &razor,
        &mut state,
        &press,
        bounds,
        cursor(inside_x, inside_y),
    )
    .ok_or("razor press action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(
        message,
        Some(TestAction::Split {
            clip_id: ClipId::from("a"),
            at_us: 1_000_000
        })
    );
    assert_eq!(status, iced::event::Status::Captured);
    assert!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &razor,
            &mut state,
            &release,
            bounds,
            cursor(inside_x, inside_y),
        )
        .is_none(),
        "release after razor split must not emit a second cut"
    );

    let ruler_y = bounds.y + 10.0;
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &razor,
        &mut state,
        &press,
        bounds,
        cursor(inside_x, ruler_y),
    )
    .ok_or("ruler press action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 1_000_000);
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &razor,
        &mut state,
        &release,
        bounds,
        cursor(bounds.x + 160.0, ruler_y),
    )
    .ok_or("ruler release action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 2_000_000);

    let seam_x = bounds.x + viewport.time_to_x(2_000_000);
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &razor,
        &mut state,
        &press,
        bounds,
        cursor(seam_x, inside_y),
    )
    .ok_or("seam press action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &razor,
        &mut state,
        &press,
        bounds,
        cursor(bounds.x + 480.0, inside_y),
    )
    .ok_or("empty press action")?;
    assert_eq!(action.into_inner().0, None);
    assert!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &razor,
            &mut state,
            &press,
            bounds,
            cursor(10.0, inside_y),
        )
        .is_none()
    );

    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &razor,
            &state,
            bounds,
            cursor(inside_x, inside_y),
        ),
        iced::mouse::Interaction::Crosshair
    );
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &razor,
            &state,
            bounds,
            cursor(seam_x, inside_y),
        ),
        iced::mouse::Interaction::Crosshair
    );
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &razor,
            &state,
            bounds,
            cursor(inside_x, ruler_y),
        ),
        iced::mouse::Interaction::ResizingHorizontally
    );
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &razor,
            &state,
            bounds,
            cursor(10.0, inside_y),
        ),
        iced::mouse::Interaction::None
    );

    let playhead_transport = Arc::clone(&transport);
    let scrub = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &viewport,
        Arc::new(move || playhead_transport.playhead_us()),
        Arc::new(|| false),
        &cache,
    )
    .with_preview_controller(Arc::clone(&controller));
    let overlay = iced::mouse::Cursor::Levitating(Point::new(inside_x, inside_y));
    for program in [&scrub, &razor] {
        assert_eq!(
            <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
                program, &state, bounds, overlay,
            ),
            iced::mouse::Interaction::None
        );
    }
    let mut scrub_state = TimelineState::default();
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &scrub,
            &scrub_state,
            bounds,
            cursor(inside_x, inside_y),
        ),
        iced::mouse::Interaction::None
    );
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &scrub,
        &mut scrub_state,
        &press,
        bounds,
        cursor(inside_x, ruler_y),
    )
    .ok_or("scrub press action")?;
    let (message, _, status) = action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 1_000_000);
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &scrub,
            &scrub_state,
            bounds,
            cursor(inside_x, inside_y),
        ),
        iced::mouse::Interaction::ResizingHorizontally
    );

    let release_action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &scrub,
        &mut scrub_state,
        &release,
        bounds,
        overlay,
    )
    .ok_or("release over overlay")?;
    let (message, _, status) = release_action.into_inner();
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(transport.playhead_us(), 1_000_000);
    assert!(!scrub_state.scrubbing);

    let wheel = canvas::Event::Mouse(iced::mouse::Event::WheelScrolled {
        delta: ScrollDelta::Lines { x: 0.0, y: 1.0 },
    });
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &scrub,
        &mut scrub_state,
        &wheel,
        bounds,
        cursor(bounds.x + 200.0, inside_y),
    )
    .ok_or("wheel zoom action")?;
    assert_eq!(
        action.into_inner().0,
        Some(TestAction::Wheel {
            delta: ScrollDelta::Lines { x: 0.0, y: 1.0 },
            x: 200.0,
            width: 800.0
        })
    );

    let panned_viewport = TimelineViewport::new(1_000_000, 5_000_000, 800.0)?;
    let panned = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens,
        &panned_viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    let horizontal = canvas::Event::Mouse(iced::mouse::Event::WheelScrolled {
        delta: ScrollDelta::Pixels { x: -80.0, y: 0.0 },
    });
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &panned,
        &mut scrub_state,
        &horizontal,
        bounds,
        cursor(bounds.x + 400.0, inside_y),
    )
    .ok_or("horizontal wheel action")?;
    assert_eq!(
        action.into_inner().0,
        Some(TestAction::Wheel {
            delta: ScrollDelta::Pixels { x: -80.0, y: 0.0 },
            x: 400.0,
            width: 800.0
        })
    );
    assert!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
            &panned,
            &mut scrub_state,
            &horizontal,
            bounds,
            cursor(10.0, inside_y),
        )
        .is_none(),
        "wheel outside bounds must be ignored"
    );

    let locked_viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let mut locked_tracks = BTreeSet::new();
    locked_tracks.insert(TrackId::from("t1"));
    let locked_program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens_for_timeline()?,
        &locked_viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_tool(TimelineTool::Razor)
    .with_locked_tracks(&locked_tracks);
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        &locked_program,
        &mut state,
        &press,
        bounds,
        cursor(inside_x, inside_y),
    )
    .ok_or("locked press action")?;
    assert_eq!(action.into_inner().0, None);
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &locked_program,
            &state,
            bounds,
            cursor(inside_x, inside_y),
        ),
        iced::mouse::Interaction::NotAllowed
    );
    Ok(())
}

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
fn move_snap_keeps_zero_with_playhead_and_end_marker_nearby()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let cache = canvas::Cache::new();
    let bounds = move_bounds();
    let program = move_program(
        Arc::new(ProjectSnapshot::new(1, move_project())),
        &tokens,
        &TimelineViewport::new(0, 10_000_000, bounds.width)?,
        &cache,
        &BTreeSet::new(),
        vec![Marker::new(MarkerId::from("end"), 2_040_000, "end")],
        50_000,
    );
    for x in [1.0, 80.0, 81.0] {
        let mut state = TimelineState::default();
        move_press(&program, &mut state, bounds, point_at(bounds, 180.0, 50.0)).ok_or("press")?;
        let at = point_at(bounds, x, 50.0);
        move_move(&program, &mut state, bounds, at).ok_or("drag")?;
        let (message, _) = move_release(&program, &mut state, bounds, at).ok_or("release")?;
        assert!(
            matches!(
                message,
                Some(TestAction::Move {
                    timeline_start: 0,
                    ..
                })
            ),
            "{message:?} at {x}"
        );
    }
    Ok(())
}
