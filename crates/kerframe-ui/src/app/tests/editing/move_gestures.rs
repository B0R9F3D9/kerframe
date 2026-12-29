use super::*;

fn move_widget_app() -> Result<
    (
        App,
        Arc<PreviewRenderer<kerframe_render::RgbaFrame>>,
        PreviewRequestLog,
    ),
    Box<dyn std::error::Error>,
> {
    let mut app = test_app_with_project(widget_project())?;
    let (renderer, log) = spawn_test_preview(&mut app)?;
    let _ = app.update(Message::Seek(1_500_000));
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
    Ok((app, renderer, log))
}

#[test]
fn widget_move_gesture_keeps_engine_unchanged_and_publishes_no_messages()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, _renderer, _log) = move_widget_app()?;
    let cache = canvas::Cache::new();
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let snapshot_before = app.snapshot();
    let identity = snapshot_before.identity();
    let revision = snapshot_before.revision();
    let undo_before = app.engine.undo_depth();
    let playhead_before = app.transport().playhead_us();
    let view_before = app.timeline_view();
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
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
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::MoveClip)
    );
    let mut last_point = press_point;
    let mut pointer_time = 1_200_000;
    for group in 0..5 {
        for _ in 0..20 {
            let point = Point::new(
                bounds.x + viewport.time_to_x(pointer_time),
                bounds.y + 106.0,
            );
            pointer_time += 20_000;
            last_point = point;
            let moved = harness.move_to(point);
            assert!(moved.captured, "CursorMoved must be captured");
            assert!(!moved.widgets_invalid && !moved.layout_invalid);
            assert!(matches!(
                moved.redraw,
                iced::window::RedrawRequest::NextFrame
            ));
            assert!(
                harness.messages.is_empty(),
                "no App messages on pointer moves"
            );
        }
        let redraw = harness.redraw_at(last_point);
        assert!(
            !redraw.captured,
            "RedrawRequested must not capture the pointer event"
        );
        assert!(!redraw.widgets_invalid && !redraw.layout_invalid);
        assert!(
            matches!(redraw.redraw, iced::window::RedrawRequest::At(_))
                || matches!(redraw.redraw, iced::window::RedrawRequest::Wait),
            "pending paused preview must schedule a redraw without App messages"
        );
        assert!(
            harness.messages.is_empty(),
            "drag preview and redraw must not publish App messages (group {group})"
        );
        assert_eq!(
            (
                app.snapshot().identity(),
                app.snapshot().revision(),
                app.engine.undo_depth(),
                app.transport().playhead_us(),
                app.timeline_view(),
            ),
            (
                identity,
                revision,
                undo_before,
                playhead_before,
                view_before
            )
        );
    }
    Ok(())
}

#[test]
fn widget_move_gesture_streams_intermediate_preview_frames()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, renderer, log) = move_widget_app()?;
    let cache = canvas::Cache::new();
    let base_request = app.preview_request();
    let base = renderer
        .wait_for_request(&base_request, Duration::from_secs(2))
        .ok_or("base preview frame")?;
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
    let _ = harness.press(press_point);
    let mut last_point = press_point;
    let mut expected_hashes = BTreeSet::new();
    let mut pointer_time = 1_200_000;
    let mut rendered_frames = renderer.rendered_count();
    for _ in 0..5 {
        for _ in 0..20 {
            let point = Point::new(
                bounds.x + viewport.time_to_x(pointer_time),
                bounds.y + 106.0,
            );
            pointer_time += 20_000;
            last_point = point;
            let _ = harness.move_to(point);
        }
        let _ = harness.redraw_at(last_point);
        let preview = app
            .preview_override()
            .ok_or("active drag must publish a transient override")?;
        let request = app.preview_request();
        assert_eq!(
            (request.preview_override.clone(), request.interactive_scrub),
            (Some(preview.clone()), false)
        );
        wait_logged_request(&log, Duration::from_secs(2), |logged| {
            logged.root_node_hash() == request.root_node_hash()
                && logged.preview_override == Some(preview.clone())
        })?;
        rendered_frames += 1;
        wait_rendered_at_least(&renderer, rendered_frames, Duration::from_secs(2))?;
        let current = renderer
            .frame_for_current(request.playhead_us)
            .ok_or("intermediate preview frame must be ready")?;
        expected_hashes.insert(current.root_node_hash);
        assert_ne!(
            current.root_node_hash, base.root_node_hash,
            "paused preview must visibly update during the drag"
        );
        assert!(
            harness.messages.is_empty(),
            "preview readiness during move must not publish App messages"
        );
    }
    assert!(
        expected_hashes.len() >= 2,
        "multiple intermediate drag frames must render distinct previews: {expected_hashes:?}"
    );
    Ok(())
}

#[test]
fn widget_move_release_publishes_single_commit_and_undo() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, _renderer, _log) = move_widget_app()?;
    let cache = canvas::Cache::new();
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let bounds = harness.bounds;
    let identity = app.snapshot().identity();
    let revision = app.snapshot().revision();
    let undo_before = app.engine.undo_depth();
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
    let release_point = Point::new(bounds.x + viewport.time_to_x(2_200_000), bounds.y + 106.0);
    let press = harness.press(press_point);
    assert!(press.captured);
    let moved = harness.move_to(release_point);
    assert!(moved.captured);
    assert!(harness.messages.is_empty());
    let _ = harness.redraw_at(release_point);
    let expected_preview = app.preview_override().ok_or("final intermediate preview")?;
    let release = harness.release(release_point);
    assert!(release.captured);
    assert!(!release.widgets_invalid && !release.layout_invalid);
    assert!(app.preview_override().is_none());
    assert!(app.active_interactive_edit().is_none());
    assert!(
        harness.messages.len() == 1,
        "release must publish exactly one commit"
    );
    let commit = harness.messages.remove(0);
    match &commit {
        Message::MoveClip {
            snapshot_id,
            clip_id,
            target_track_id,
            timeline_start,
        } => {
            assert_eq!(*snapshot_id, identity);
            assert_eq!(clip_id, &ClipId::from("a"));
            assert_eq!(target_track_id, &TrackId::from("t1"));
            assert_eq!(*timeline_start, expected_preview.timeline_start);
        }
        other => return Err(format!("unexpected release message: {other:?}").into()),
    }
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_before);
    let _ = app.update(commit);
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Move clip"));
    let moved = app
        .snapshot()
        .project()
        .find_clip(&ClipId::from("a"))
        .ok_or("moved clip")?
        .2
        .timeline_start;
    assert_eq!(moved, expected_preview.timeline_start);
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), 2);
    assert_eq!(
        app.snapshot()
            .project()
            .find_clip(&ClipId::from("a"))
            .ok_or("undone clip")?
            .2
            .timeline_start,
        1_000_000
    );
    assert!(!app.can_undo());
    Ok(())
}

#[test]
fn widget_move_cancel_interaction_and_escape_cancel_drag() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, _renderer, _log) = move_widget_app()?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
    let moved_point = Point::new(bounds.x + viewport.time_to_x(2_200_000), bounds.y + 106.0);
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    for redraw_first in [true, false] {
        let _ = harness.press(press_point);
        let _ = harness.move_to(moved_point);
        assert!(app.active_interactive_edit().is_some());
        app.preview_controller.cancel_interactions(true);
        if redraw_first {
            let _ = harness.redraw_at(moved_point);
            assert!(!harness.state.has_clip_drag());
        }
        let _ = harness.release(moved_point);
        assert!(harness.messages.is_empty());
        assert!(!harness.state.has_clip_drag());
    }
    let press = harness.press(press_point);
    assert!(press.captured);
    assert!(harness.messages.is_empty());
    let cancelled = harness.send(&escape_key_event(), mouse::Cursor::Unavailable);
    assert!(cancelled.captured);
    assert!(harness.messages.is_empty());
    assert!(!harness.state.has_clip_drag());
    assert!(app.preview_override().is_none());
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.snapshot().revision(), 0);
    Ok(())
}

#[test]
fn widget_move_returning_to_origin_clears_override_without_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, _renderer, _log) = move_widget_app()?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
    let moved_point = Point::new(bounds.x + viewport.time_to_x(2_200_000), bounds.y + 106.0);
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let press = harness.press(press_point);
    assert!(press.captured);
    let moved = harness.move_to(moved_point);
    assert!(moved.captured);
    let redraw = harness.redraw_at(moved_point);
    assert!(!redraw.captured);
    assert!(harness.messages.is_empty());
    assert!(app.preview_override().is_some());
    let back = harness.move_to(press_point);
    assert!(back.captured);
    let redraw = harness.redraw_at(press_point);
    assert!(!redraw.captured);
    assert!(harness.messages.is_empty());
    assert!(app.preview_override().is_none());
    let release = harness.release(press_point);
    assert!(release.captured);
    assert!(harness.messages.is_empty());
    assert!(!harness.state.has_clip_drag());
    assert_eq!(app.snapshot().revision(), 0);
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn widget_move_quick_release_uses_pending_position_and_undo()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, _renderer, _log) = move_widget_app()?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
    let moved_point = Point::new(bounds.x + viewport.time_to_x(2_200_000), bounds.y + 106.0);
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let press = harness.press(press_point);
    assert!(press.captured);
    let moved = harness.move_to(moved_point);
    assert!(moved.captured);
    assert!(harness.messages.is_empty());
    let release = harness.release_outside();
    assert!(release.captured);
    assert_eq!(harness.messages.len(), 1);
    let fast_commit = harness.messages.remove(0);
    assert!(app.preview_override().is_none());
    assert!(app.active_interactive_edit().is_none());
    let _ = app.update(fast_commit);
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), 2);
    assert!(!app.can_undo());
    Ok(())
}

#[test]
fn widget_move_snapshot_change_cancels_gesture_and_override()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, _renderer, _log) = move_widget_app()?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let press_point = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
    let moved_point = Point::new(bounds.x + viewport.time_to_x(2_200_000), bounds.y + 106.0);
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let press = harness.press(press_point);
    assert!(press.captured);
    let moved = harness.move_to(moved_point);
    assert!(moved.captured);
    let redraw = harness.redraw_at(moved_point);
    assert!(!redraw.captured);
    assert!(harness.messages.is_empty());
    let revision_before_edit = app.snapshot().revision();
    app.apply_transaction(Transaction::new(
        "add overlay track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3"),
        }],
    ))?;
    let changed_revision = app.snapshot().revision();
    assert_eq!(changed_revision, revision_before_edit + 1);
    let undo_after_edit = app.engine.undo_depth();
    assert!(app.preview_override().is_none());
    assert!(app.active_interactive_edit().is_none());
    let refreshed_widget = TimelineWidget::new(timeline_program(&app, &cache));
    let stale_redraw = widget_event(
        &refreshed_widget,
        &mut harness.state,
        &redraw_event(),
        bounds,
        mouse::Cursor::Available(moved_point),
        &mut harness.messages,
    );
    assert!(!stale_redraw.captured);
    assert!(harness.messages.is_empty());
    assert!(!harness.state.has_clip_drag());
    let _ = widget_event(
        &refreshed_widget,
        &mut harness.state,
        &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(moved_point),
        &mut harness.messages,
    );
    assert!(harness.messages.is_empty());
    assert_eq!(app.snapshot().revision(), changed_revision);
    assert_eq!(app.engine.undo_depth(), undo_after_edit);
    Ok(())
}

#[test]
fn widget_move_late_results_do_not_clobber_newer_gesture() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, _renderer, _log) = move_widget_app()?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let old_press = Point::new(bounds.x + viewport.time_to_x(1_100_000), bounds.y + 106.0);
    let old_moved = Point::new(bounds.x + viewport.time_to_x(2_200_000), bounds.y + 106.0);
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut old_harness = WidgetHarness::new(widget, &mut app)?;
    let _ = old_harness.press(old_press);
    let _ = old_harness.move_to(old_moved);
    let _ = old_harness.redraw_at(old_moved);
    let old_token = app
        .active_interactive_edit()
        .ok_or("active edit before snapshot change")?;
    let old_preview = app
        .preview_override()
        .ok_or("active preview before change")?;
    app.apply_transaction(Transaction::new(
        "add overlay track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3"),
        }],
    ))?;
    let press_point = Point::new(old_press.x, old_press.y + 56.);
    let moved_point = Point::new(old_moved.x, old_moved.y + 56.);
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut harness = WidgetHarness::new(widget, &mut app)?;
    let press = harness.press(press_point);
    assert!(press.captured);
    let moved = harness.move_to(moved_point);
    assert!(moved.captured);
    let redraw = harness.redraw_at(moved_point);
    assert!(!redraw.captured);
    assert!(harness.messages.is_empty());
    let new_preview = app.preview_override().ok_or("newer override")?;
    app.preview_controller
        .move_preview(old_token, Some(old_preview));
    app.preview_controller.finish_move_edit(old_token, true);
    assert_eq!(app.preview_override(), Some(new_preview));
    assert!(app.active_interactive_edit().is_some());
    let escape = harness.send(&escape_key_event(), mouse::Cursor::Unavailable);
    assert!(escape.captured);
    assert!(harness.messages.is_empty());
    assert!(app.preview_override().is_none());
    assert!(app.active_interactive_edit().is_none());
    assert!(!harness.state.has_clip_drag());
    Ok(())
}
