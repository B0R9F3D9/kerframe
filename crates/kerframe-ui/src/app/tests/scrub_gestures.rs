use super::*;

fn exact_scrub_request(app: &App, playhead_us: TimeUs) -> kerframe_session::PreviewRequest {
    kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    }
}

fn scrub_widget_app() -> Result<
    (
        App,
        Arc<PreviewRenderer<kerframe_render::RgbaFrame>>,
        PreviewRequestLog,
    ),
    Box<dyn std::error::Error>,
> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(&mut project, "t1", &[("title", 0, 8_000_000)]);
    let mut app = test_app_with_project(project)?;
    let (renderer, log) = spawn_test_preview(&mut app)?;
    Ok((app, renderer, log))
}

#[test]
fn widget_scrub_streams_intermediate_frames_and_playhead() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, renderer, log) = scrub_widget_app()?;
    let cache = canvas::Cache::new();
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(500_000), bounds.y + 10.0);
    let press = harness.press(press_point);
    assert_eq!(
        (
            press.captured,
            press.widgets_invalid,
            press.layout_invalid,
            harness.messages.is_empty(),
        ),
        (true, false, false, true)
    );
    assert_eq!(app.transport().playhead_us(), 500_000);
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::Scrub)
    );
    let click_request = app.preview_request();
    assert!(!click_request.interactive_scrub);
    let click_frame = renderer
        .wait_for_request(&click_request, Duration::from_secs(2))
        .ok_or("single scrub click exact frame")?;
    assert_eq!(click_frame.dimensions(), (64, 36));
    let mut last_point = press_point;
    let mut pointer_time = 600_000;
    let mut rendered_frames = renderer.rendered_count();
    let mut intermediate_frames = BTreeSet::new();
    for group in 0..5 {
        for _ in 0..20 {
            let point = Point::new(bounds.x + viewport.time_to_x(pointer_time), bounds.y + 10.0);
            pointer_time += 30_000;
            last_point = point;
            let moved = harness.move_to(point);
            assert_eq!(
                (
                    moved.captured,
                    moved.widgets_invalid,
                    moved.layout_invalid,
                    matches!(moved.redraw, iced::window::RedrawRequest::NextFrame),
                    harness.messages.is_empty(),
                ),
                (true, false, false, true, true)
            );
        }
        let redraw = harness.redraw_at(last_point);
        assert!(!redraw.captured);
        assert!(!redraw.widgets_invalid && !redraw.layout_invalid);
        assert!(
            matches!(redraw.redraw, iced::window::RedrawRequest::At(_)),
            "scrub preview/timer must schedule redraw without App messages"
        );
        assert!(
            harness.messages.is_empty(),
            "scrubbing must not publish App messages (group {group})"
        );
        let expected_time = scrub_time_us(&viewport, bounds.width, last_point.x - bounds.x);
        assert_eq!(
            (
                app.transport().playhead_us(),
                app.active_interactive_edit().map(|edit| edit.kind),
            ),
            (expected_time, Some(InteractiveEditKind::Scrub))
        );
        let request = app.preview_request();
        assert_eq!(
            (
                request.interactive_scrub,
                request.playhead_us,
                request.render_dimensions(),
            ),
            (true, expected_time, (16, 9))
        );
        let expected_hash = request.root_node_hash();
        wait_logged_request(&log, Duration::from_secs(2), |logged| {
            logged.interactive_scrub
                && logged.root_node_hash() == expected_hash
                && logged.playhead_us == request.render_playhead_us()
                && logged.render_dimensions() == (16, 9)
        })?;
        rendered_frames += 1;
        wait_rendered_at_least(&renderer, rendered_frames, Duration::from_secs(2))?;
        let frame = renderer
            .frame_for_current(TimeUs::MAX)
            .ok_or("intermediate scrub frame")?;
        intermediate_frames.insert(frame.pts_us);
        assert!(
            harness.messages.is_empty(),
            "preview readiness during scrub must not publish App messages"
        );
    }
    assert!(
        intermediate_frames.len() >= 2,
        "scrubbing must update rendered playhead frames: {intermediate_frames:?}"
    );
    Ok(())
}

#[test]
fn widget_scrub_quiet_period_requests_exact_frame_and_idles()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, renderer, _log) = scrub_widget_app()?;
    let cache = canvas::Cache::new();
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(500_000), bounds.y + 10.0);
    let _ = harness.press(press_point);
    let last_point = Point::new(bounds.x + viewport.time_to_x(4_000_000), bounds.y + 10.0);
    let _ = harness.move_to(last_point);
    let _ = harness.redraw_at(last_point);
    let quiet_playhead = app.transport().playhead_us();
    let exact_request = exact_scrub_request(&app, quiet_playhead);
    let quiet_redraw = harness.redraw_at(last_point);
    assert!(!quiet_redraw.captured);
    assert!(
        matches!(quiet_redraw.redraw, iced::window::RedrawRequest::At(_)),
        "the pending 60 ms debounce schedules its deadline redraw"
    );
    assert!(harness.messages.is_empty());
    let exact_frame = renderer
        .wait_for_request(&exact_request, Duration::from_secs(2))
        .ok_or("60 ms quiet period must request full-resolution frame")?;
    assert_eq!(exact_frame.dimensions(), (64, 36));
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    assert!(harness.state.is_scrubbing());
    assert!(harness.messages.is_empty());
    let idle_redraw = harness.redraw_at(last_point);
    assert!(!idle_redraw.captured);
    assert_eq!(
        idle_redraw.redraw,
        iced::window::RedrawRequest::Wait,
        "after the exact frame completes the paused timeline has no self-sustaining redraw"
    );
    assert!(harness.messages.is_empty());
    Ok(())
}

#[test]
fn widget_scrub_fast_release_requests_exact_frame_without_debounce_rerender()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, renderer, _log) = scrub_widget_app()?;
    let cache = canvas::Cache::new();
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(500_000), bounds.y + 10.0);
    let _ = harness.press(press_point);
    let mut release_point = press_point;
    for step in 0..3 {
        let point = Point::new(
            bounds.x + viewport.time_to_x(4_000_000 + step * 100_000),
            bounds.y + 10.0,
        );
        release_point = point;
        let moved = harness.move_to(point);
        assert!(moved.captured);
        assert!(harness.messages.is_empty());
    }
    let release_expect = scrub_time_us(&viewport, bounds.width, release_point.x - bounds.x);
    let release = harness.release_outside();
    assert!(release.captured);
    assert!(!release.widgets_invalid && !release.layout_invalid);
    assert!(harness.messages.is_empty());
    assert!(!harness.state.is_scrubbing());
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.transport().playhead_us(), release_expect);
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    let release_request = exact_scrub_request(&app, release_expect);
    let release_frame = renderer
        .wait_for_request(&release_request, Duration::from_secs(2))
        .ok_or("release must immediately request exact full-size frame")?;
    assert_eq!(release_frame.dimensions(), (64, 36));
    let rendered_after_release = renderer.rendered_count();
    crate::test_support::pause(SCRUB_DEBOUNCE + Duration::from_millis(20));
    assert_eq!(renderer.rendered_count(), rendered_after_release);
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    Ok(())
}

#[test]
fn widget_scrub_unfocus_cancels_gesture_and_debounce() -> Result<(), Box<dyn std::error::Error>> {
    let (mut app, renderer, _log) = scrub_widget_app()?;
    let cache = canvas::Cache::new();
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let viewport = app.timeline_view().viewport(bounds.width);
    let cancel_press_point = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 10.0);
    let press = harness.press(cancel_press_point);
    assert!(press.captured);
    let moved_point = Point::new(bounds.x + viewport.time_to_x(2_000_000), bounds.y + 10.0);
    let moved = harness.move_to(moved_point);
    assert!(moved.captured);
    let redraw = harness.redraw_at(moved_point);
    assert!(!redraw.captured);
    assert!(app.preview_controller.is_interactive_scrub());
    assert!(app.preview_controller.has_pending_scrub_debounce());
    let unfocused = harness.unfocus();
    assert!(!unfocused.captured);
    assert!(!unfocused.widgets_invalid && !unfocused.layout_invalid);
    assert!(harness.messages.is_empty());
    assert!(!harness.state.is_scrubbing());
    assert!(app.active_interactive_edit().is_none());
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    assert!(!app.preview_controller.is_interactive_scrub());
    assert_eq!(app.transport().playhead_us(), 2_000_000);
    let cancel_request = exact_scrub_request(&app, 2_000_000);
    let cancel_frame = renderer
        .wait_for_request(&cancel_request, Duration::from_secs(2))
        .ok_or("cancelled scrub must request exact frame")?;
    assert_eq!(cancel_frame.dimensions(), (64, 36));
    let rendered_after_cancel = renderer.rendered_count();
    crate::test_support::pause(SCRUB_DEBOUNCE + Duration::from_millis(20));
    assert_eq!(renderer.rendered_count(), rendered_after_cancel);
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    Ok(())
}

#[test]
fn widget_razor_ruler_scrub_uses_direct_transport_path() -> Result<(), Box<dyn std::error::Error>> {
    let (mut app, renderer, _log) = scrub_widget_app()?;
    let cache = canvas::Cache::new();
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let viewport = app.timeline_view().viewport(bounds.width);
    let ruler_y = bounds.y + 10.0;
    let razor_press_point = Point::new(bounds.x + viewport.time_to_x(1_000_000), ruler_y);
    let press = harness.press(razor_press_point);
    assert!(press.captured);
    assert!(harness.messages.is_empty());
    assert_eq!(app.transport().playhead_us(), 1_000_000);
    let razor_release_point = Point::new(bounds.x + viewport.time_to_x(2_500_000), ruler_y);
    let release = harness.release(razor_release_point);
    assert!(release.captured);
    assert!(harness.messages.is_empty());
    assert_eq!(app.transport().playhead_us(), 2_500_000);
    assert!(!harness.state.is_scrubbing());
    let razor_request = exact_scrub_request(&app, 2_500_000);
    let razor_frame = renderer
        .wait_for_request(&razor_request, Duration::from_secs(2))
        .ok_or("razor ruler release must request exact frame")?;
    assert_eq!(razor_frame.dimensions(), (64, 36));
    Ok(())
}

fn playback_scrub_app() -> Result<(App, canvas::Cache), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(&mut project, "t1", &[("title", 0, 8_000_000)]);
    let mut app = test_app_with_project(project)?;
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    let _ = app.transport().take_test_command_log();
    Ok((app, canvas::Cache::new()))
}

#[test]
fn widget_ruler_drag_during_playback_pauses_and_arms_once() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, cache) = playback_scrub_app()?;
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let viewport = app.timeline_view().viewport(bounds.width);
    let ruler_y = bounds.y + 10.0;
    let press_time = 500_000;
    let press_point = Point::new(bounds.x + viewport.time_to_x(press_time), ruler_y);
    let press = harness.press(press_point);
    assert!(press.captured);
    assert!(!app.transport().is_playing(), "ruler press pauses audio");
    assert_eq!(app.transport().playhead_us(), press_time);
    let commands = app.transport().take_test_command_log();
    assert!(
        matches!(
            commands.as_slice(),
            [kerframe_session::audio::PlaybackCommand::Pause]
        ),
        "only Pause on press: {commands:?}"
    );
    for pointer_time in [1_000_000, 2_000_000] {
        let point = Point::new(bounds.x + viewport.time_to_x(pointer_time), ruler_y);
        let moved = harness.move_to(point);
        assert!(moved.captured);
        let redraw = harness.redraw_at(point);
        assert!(!redraw.captured);
        assert_eq!(app.transport().playhead_us(), pointer_time);
        assert!(
            app.transport().take_test_command_log().is_empty(),
            "drag moves must not emit Locate or Pause commands"
        );
        assert!(harness.messages.is_empty());
    }
    let release_time = 2_500_000;
    let release_point = Point::new(bounds.x + viewport.time_to_x(release_time), ruler_y);
    let release = harness.release(release_point);
    assert!(release.captured);
    assert!(harness.messages.is_empty());
    assert!(!harness.state.is_scrubbing());
    assert!(app.transport().is_playing());
    assert_eq!(app.transport().anchor_us(), release_time);
    assert!(app.transport().playhead_us() >= release_time);
    let commands = app.transport().take_test_command_log();
    assert_eq!(
        commands.len(),
        2,
        "drag release arms exactly once: {commands:?}"
    );
    let token = match commands[0] {
        kerframe_session::audio::PlaybackCommand::Arm {
            timeline_us, token, ..
        } => {
            assert_eq!(timeline_us, release_time);
            token
        }
        ref other => return Err(format!("expected Arm, got {other:?}").into()),
    };
    assert_eq!(
        commands[1],
        kerframe_session::audio::PlaybackCommand::StartArmed { token }
    );
    Ok(())
}

#[test]
fn widget_ruler_click_during_playback_arms_once() -> Result<(), Box<dyn std::error::Error>> {
    let (mut app, cache) = playback_scrub_app()?;
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let viewport = app.timeline_view().viewport(bounds.width);
    let ruler_y = bounds.y + 10.0;
    let click_time = 3_000_000;
    let click_point = Point::new(bounds.x + viewport.time_to_x(click_time), ruler_y);
    let press = harness.press(click_point);
    assert!(press.captured);
    assert!(!app.transport().is_playing());
    let commands = app.transport().take_test_command_log();
    assert!(matches!(
        commands.as_slice(),
        [kerframe_session::audio::PlaybackCommand::Pause]
    ));
    let release = harness.move_to(click_point);
    assert!(release.captured);
    let release = harness.release(click_point);
    assert!(release.captured);
    assert!(harness.messages.is_empty());
    assert!(app.transport().is_playing());
    assert_eq!(app.transport().anchor_us(), click_time);
    assert!(app.transport().playhead_us() >= click_time);
    let commands = app.transport().take_test_command_log();
    assert_eq!(
        commands.len(),
        2,
        "click release arms exactly once: {commands:?}"
    );
    let token = match commands[0] {
        kerframe_session::audio::PlaybackCommand::Arm {
            timeline_us, token, ..
        } => {
            assert_eq!(timeline_us, click_time);
            token
        }
        ref other => return Err(format!("expected Arm, got {other:?}").into()),
    };
    assert_eq!(
        commands[1],
        kerframe_session::audio::PlaybackCommand::StartArmed { token }
    );
    Ok(())
}
