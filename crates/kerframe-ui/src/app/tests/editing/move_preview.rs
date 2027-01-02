use super::*;
use crate::test_support::pause;

fn move_override(
    clip_id: &str,
    source_start: TimeUs,
    target_track_id: &str,
    timeline_start: TimeUs,
) -> PreviewOverride {
    PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from(clip_id),
        source_start,
        target_track_id: TrackId::from(target_track_id),
        timeline_start,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    }
}

#[test]
fn zoom_scroll_wheel_and_fit_do_not_rerender_preview_or_change_playhead()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 5_000_000)]);
    let mut app = test_app_with_project(project)?;
    let (renderer, _log) = spawn_test_preview(&mut app)?;
    let _ = app.update(Message::Seek(1_000_000));
    let expected = paused_preview_request(&app, 1_000_000, None);
    let frame = renderer
        .wait_for_request(&expected, Duration::from_secs(2))
        .ok_or("initial preview render")?;
    assert_eq!(frame.pts_us, 1_000_000);
    let rendered = renderer.rendered_count();
    let view_key = renderer.current_view_key();
    let revision = app.snapshot().revision();
    let playhead = app.transport().playhead_us();

    assert!(app.zoom_timeline(2.0));
    assert_ne!(app.timeline_view(), TimelineView::fit(10_000_000));
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.transport().playhead_us(), playhead);
    assert!(app.action_error().is_none());

    let bounds = Rectangle {
        x: 40.0,
        y: 20.0,
        width: 1_000.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let mut state = TimelineState::default();
    assert!(app.set_timeline_view(TimelineView {
        start_us: 1_000_000,
        span_us: 4_000_000
    }));
    let manual = app.timeline_view();
    let program = timeline_program(&app, &cache);
    let center = Point::new(bounds.x + 500.0, bounds.y + 50.0);
    let (message, status) = timeline_wheel(
        &program,
        &mut state,
        bounds,
        mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
        center,
    )
    .ok_or("vertical wheel")?;
    assert_eq!(status, iced::event::Status::Captured);
    let zoom = message.ok_or("missing wheel zoom")?;
    let _ = app.update(zoom.clone());
    assert_eq!(app.timeline_view().span_us, 3_200_000);
    assert_eq!(app.timeline_view().start_us, 1_400_000);
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.transport().playhead_us(), playhead);

    assert!(app.set_timeline_view(manual));
    let program = timeline_program(&app, &cache);
    let (message, _) = timeline_wheel(
        &program,
        &mut state,
        bounds,
        mouse::ScrollDelta::Pixels { x: -100.0, y: 3.0 },
        center,
    )
    .ok_or("horizontal wheel")?;
    let _ = app.update(message.ok_or("missing horizontal wheel pan")?);
    assert_eq!(
        app.timeline_view(),
        TimelineView {
            start_us: 1_400_000,
            span_us: 4_000_000
        }
    );
    let _ = app.update(Message::TimelineZoomIn);
    assert!(app.timeline_view().span_us < 4_000_000);
    let _ = app.update(Message::TimelineZoomOut);
    let _ = app.update(Message::TimelineFit);
    assert_eq!(app.timeline_view(), TimelineView::fit(10_000_000));
    let _ = app.update(zoom.clone());
    let _ = app.update(zoom);
    assert_eq!(app.timeline_view().span_us, 6_400_000);
    app.set_timeline_view(TimelineView {
        start_us: i64::MAX,
        span_us: 10,
    });
    let normalized = app.timeline_view();
    assert_eq!(normalized.span_us, MIN_VIEW_SPAN_US);
    assert!(normalized.end_us() <= timeline_bound_us(app.snapshot().project()));
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.transport().playhead_us(), playhead);
    pause(Duration::from_millis(25));
    assert_eq!(renderer.rendered_count(), rendered);
    assert_eq!(renderer.current_view_key(), view_key);
    Ok(())
}

#[test]
fn stale_move_preview_and_commit_before_switching_tools_are_ignored()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    app.set_timeline_tool(TimelineTool::Move);
    let snapshot_id = app.snapshot.identity();
    let placement = PreviewOverride {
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
    };
    let token = begin_move_preview(&app, placement.clone());
    assert_eq!(app.preview_override(), Some(placement.clone()));
    assert_eq!(app.active_interactive_edit(), Some(token));
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    assert!(app.preview_override().is_none());
    assert!(app.active_interactive_edit().is_none());
    app.preview_controller
        .move_preview(token, Some(placement.clone()));
    assert!(
        app.preview_override().is_none(),
        "stale preview results must not restore an override after tool switch"
    );
    let _ = app.update(Message::MoveClip {
        snapshot_id,
        clip_id: placement.clip_id,
        target_track_id: placement.target_track_id,
        timeline_start: placement.timeline_start,
    });
    assert_eq!(app.snapshot().identity(), snapshot_id);
    assert!(!app.can_undo());
    Ok(())
}

#[test]
fn move_preview_skips_audio_and_offscreen_moves_and_restores_base_frame()
-> Result<(), Box<dyn std::error::Error>> {
    let project = audio_move_project();
    let mut app = test_app_with_project(project)?;
    // Switch tools before attaching the preview backend so no playhead-zero request can
    // race the first seek and clear its queued frame in a newer epoch.
    app.set_timeline_tool(TimelineTool::Move);
    let renderer = Arc::new(PreviewRenderer::spawn(|_| {
        Ok(kerframe_render::RgbaFrame {
            width: 1,
            height: 1,
            data: vec![0; 4],
        })
    })?);
    let backend = test_preview_backend(&renderer);
    app.preview = Some(Arc::clone(&backend));
    app.preview_controller.set_backend(Some(backend));
    let _ = app.update(Message::Seek(50_000));
    let base_request = paused_preview_request(&app, 50_000, None);
    let base = renderer
        .wait_for_request(&base_request, Duration::from_secs(2))
        .ok_or("base")?;
    assert_eq!(base.pts_us, 33_333);
    let base_key = renderer.current_view_key();
    let id = app.snapshot().identity();
    let base_rendered = renderer.rendered_count();
    let token = app.preview_controller.begin_interactive_edit(
        InteractiveEditKind::MoveClip,
        id,
        app.snapshot().revision(),
    );
    let audio_override = move_override("sound-clip", 0, "audio", 10_000);
    assert!(!audio_override.affects_preview(app.snapshot.project(), Some(33_333)));
    assert!(
        move_override("a", 1_000_000, "t2", 4_000_000)
            .affects_preview(app.snapshot.project(), None)
    );
    for placement in [
        audio_override,
        move_override("a", 1_000_000, "t2", 4_000_000),
        move_override("a", 1_000_000, "t2", 33_334),
    ] {
        app.preview_controller.move_preview(token, Some(placement));
        assert_eq!(renderer.current_view_key(), base_key);
    }
    assert_eq!(renderer.rendered_count(), base_rendered);

    app.preview_controller
        .move_preview(token, Some(move_override("a", 1_000_000, "t2", 33_333)));
    let visible_request = paused_preview_request(
        &app,
        50_000,
        Some(move_override("a", 1_000_000, "t2", 33_333)),
    );
    let visible = renderer
        .wait_for_request(&visible_request, Duration::from_secs(2))
        .ok_or("visible drop")?;
    assert_ne!(visible.root_node_hash, base.root_node_hash);
    assert_ne!(renderer.current_view_key(), base_key);

    app.preview_controller
        .move_preview(token, Some(move_override("a", 1_000_000, "t2", 4_000_000)));
    let restored = renderer
        .wait_for_request(&base_request, Duration::from_secs(2))
        .ok_or("restore")?;
    assert_eq!(restored.root_node_hash, base.root_node_hash);
    assert_eq!(restored.pts_us, base.pts_us);

    app.preview_controller.reset_scrub();
    let _ = app.update(Message::Seek(1_000_000));
    let seek_source_request = paused_preview_request(
        &app,
        1_000_000,
        Some(move_override("a", 1_000_000, "t2", 4_000_000)),
    );
    renderer
        .wait_for_request(&seek_source_request, Duration::from_secs(2))
        .ok_or("source seek")?;
    assert_ne!(renderer.current_view_key(), base_key);

    app.preview_controller.reset_scrub();
    let _ = app.update(Message::Seek(3_000_000));
    let seek_gap_request = paused_preview_request(&app, 3_000_000, None);
    renderer
        .wait_for_request(&seek_gap_request, Duration::from_secs(2))
        .ok_or("gap seek")?;
    assert_eq!(renderer.current_view_key(), base_key);

    app.preview_controller.reset_scrub();
    let _ = app.update(Message::Seek(4_000_000));
    let seek_target_request = paused_preview_request(
        &app,
        4_000_000,
        Some(move_override("a", 1_000_000, "t2", 4_000_000)),
    );
    renderer
        .wait_for_request(&seek_target_request, Duration::from_secs(2))
        .ok_or("target seek")?;
    assert_ne!(renderer.current_view_key(), base_key);

    app.preview_controller.move_preview(token, None);
    let cleared_request = paused_preview_request(&app, 4_000_000, None);
    renderer
        .wait_for_request(&cleared_request, Duration::from_secs(2))
        .ok_or("cleared override")?;
    assert_eq!(renderer.current_view_key(), base_key);
    app.preview_controller.finish_move_edit(token, false);
    Ok(())
}

#[test]
fn move_tool_drag_previews_without_engine_churn() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let (renderer, _log) = spawn_test_preview(&mut app)?;
    let _ = app.update(Message::Seek(1_500_000));
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
    assert_eq!(app.timeline_tool(), TimelineTool::Move);
    let bounds = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1_000.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let mut state = TimelineState::default();
    let press_point = Point::new(bounds.x + 120.0, bounds.y + 106.0);
    let moved_point = Point::new(bounds.x + 310.0, bounds.y + 106.0);
    let program = timeline_program(&app, &cache);
    seed_timeline_geometry(&program, &mut state, bounds, moved_point);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, press_point).ok_or("move press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let (message, status) = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(moved_point),
        bounds,
        moved_point,
    )
    .ok_or("move drag")?;
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        message, None,
        "drag movement is coalesced until RedrawRequested"
    );
    let (message, status) =
        timeline_redraw(&program, &mut state, bounds, moved_point).ok_or("move redraw")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    let preview_override = move_override("a", 1_000_000, "t1", 2_900_000);
    let snapshot_before = app.snapshot();
    let identity_before = snapshot_before.identity();
    let revision_before = snapshot_before.revision();
    let undo_before = app.engine.undo_depth();
    let playhead_before = app.transport().playhead_us();
    assert_eq!(app.snapshot().identity(), identity_before);
    assert_eq!(app.snapshot().revision(), revision_before);
    assert_eq!(app.engine.undo_depth(), undo_before);
    assert_eq!(app.transport().playhead_us(), playhead_before);
    assert_eq!(app.preview_override(), Some(preview_override.clone()));
    let expected_preview = kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: app.transport().playhead_us(),
        preview_scale: app.preview_scale(),
        viewport_width: app.snapshot().project().canvas.width,
        viewport_height: app.snapshot().project().canvas.height,
        preview_override: Some(preview_override),
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    assert!(
        renderer
            .wait_for_request(&expected_preview, Duration::from_secs(2))
            .is_some(),
        "preview renderer must receive the transient override"
    );
    Ok(())
}

#[test]
fn move_tool_release_commits_single_move_transaction() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let _ = app.update(Message::Seek(1_500_000));
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
    let bounds = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1_000.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let mut state = TimelineState::default();
    let press_point = Point::new(bounds.x + 120.0, bounds.y + 106.0);
    let moved_point = Point::new(bounds.x + 310.0, bounds.y + 106.0);
    let program = timeline_program(&app, &cache);
    seed_timeline_geometry(&program, &mut state, bounds, moved_point);
    let _ = timeline_press(&program, &mut state, bounds, press_point).ok_or("move press")?;
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(moved_point),
        bounds,
        moved_point,
    )
    .ok_or("move drag")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved_point).ok_or("move redraw")?;
    let revision_before = app.snapshot().revision();
    let program = timeline_program(&app, &cache);
    let (message, status) =
        timeline_release(&program, &mut state, bounds, moved_point).ok_or("move release")?;
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        message,
        Some(Message::MoveClip {
            snapshot_id: app.snapshot().identity(),
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 2_900_000,
        })
    );
    assert!(
        app.preview_override().is_none(),
        "release finishes the transient edit before the commit message applies"
    );
    let _ = app.update(message.ok_or("move commit message")?);
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Move clip"));
    assert!(app.preview_override().is_none());
    assert!(app.action_error().is_none());
    let committed_snapshot = app.snapshot();
    let moved_clip = committed_snapshot
        .project()
        .find_clip(&ClipId::from("a"))
        .ok_or("moved clip")?
        .2;
    assert_eq!(moved_clip.timeline_start, 2_900_000);
    assert_eq!(revision_before, 0);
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
    assert!(app.can_redo());
    let _ = app.update(Message::Redo);
    assert_eq!(app.snapshot().revision(), 3);
    assert_eq!(
        app.snapshot()
            .project()
            .find_clip(&ClipId::from("a"))
            .ok_or("redone clip")?
            .2
            .timeline_start,
        2_900_000
    );
    assert_eq!(app.engine.undo_depth(), 1);
    Ok(())
}

#[test]
fn move_commit_guards_ignore_locked_noop_and_surface_invalid_transactions()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    push_text_track(
        &mut project,
        "t1",
        &[("a", 1_000_000, 2_000_000), ("b", 4_000_000, 1_000_000)],
    );
    push_text_track(&mut project, "t2", &[]);
    project.push_track(Track::new(TrackId::from("v1"), TrackKind::Video, "Video"));
    let mut app = test_app_with_project(project)?;
    app.set_timeline_tool(TimelineTool::Move);
    let preview = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("a"),
        source_start: 1_000_000,
        target_track_id: TrackId::from("t2"),
        timeline_start: 5_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };

    app.set_track_locked(TrackId::from("t2"), true);
    let _ = begin_move_preview(&app, preview.clone());
    let _ = app.update(Message::MoveClip {
        snapshot_id: app.snapshot.identity(),
        clip_id: ClipId::from("a"),
        target_track_id: TrackId::from("t2"),
        timeline_start: 5_000_000,
    });
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(app.preview_override().is_none());
    assert!(app.active_interactive_edit().is_none());
    app.set_track_locked(TrackId::from("t2"), false);

    let _ = app.update(Message::MoveClip {
        snapshot_id: app.snapshot.identity(),
        clip_id: ClipId::from("a"),
        target_track_id: TrackId::from("t1"),
        timeline_start: 1_000_000,
    });
    assert_eq!(
        app.snapshot().revision(),
        2,
        "no-op move creates no transaction"
    );
    assert_eq!(app.engine.undo_depth(), 2);

    app.set_track_locked(TrackId::from("t1"), true);
    let _ = app.update(Message::MoveClip {
        snapshot_id: app.snapshot.identity(),
        clip_id: ClipId::from("a"),
        target_track_id: TrackId::from("t2"),
        timeline_start: 5_000_000,
    });
    assert_eq!(app.snapshot().revision(), 3);
    assert_eq!(app.engine.undo_depth(), 3);
    app.set_track_locked(TrackId::from("t1"), false);

    let _ = begin_move_preview(&app, preview.clone());
    assert!(app.preview_override().is_some());
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    assert!(app.preview_override().is_none());
    assert_eq!(app.timeline_tool(), TimelineTool::Razor);
    app.set_timeline_tool(TimelineTool::Move);

    let _ = app.update(Message::MoveClip {
        snapshot_id: app.snapshot.identity(),
        clip_id: ClipId::from("a"),
        target_track_id: TrackId::from("v1"),
        timeline_start: 1_000_000,
    });
    assert_eq!(app.snapshot().revision(), 4);
    assert_eq!(app.engine.undo_depth(), 4);
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Edit rejected"))
    );
    let _ = app.update(Message::DismissActionError);

    let _ = begin_move_preview(&app, preview);
    let _ = app.update(Message::MoveClip {
        snapshot_id: app.snapshot.identity(),
        clip_id: ClipId::from("a"),
        target_track_id: TrackId::from("t1"),
        timeline_start: 3_000_000,
    });
    assert_eq!(app.snapshot().revision(), 4);
    assert_eq!(app.engine.undo_depth(), 4);
    assert!(app.preview_override().is_none());
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Edit rejected"))
    );
    Ok(())
}

#[test]
fn stale_move_drag_after_edit_never_commits() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
    let bounds = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1_000.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let mut state = TimelineState::default();
    let press_point = Point::new(bounds.x + 120.0, bounds.y + 106.0);
    let moved_point = Point::new(bounds.x + 310.0, bounds.y + 106.0);
    let program = timeline_program(&app, &cache);
    seed_timeline_geometry(&program, &mut state, bounds, moved_point);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, press_point).ok_or("stale press")?;
    assert_eq!(message, None);
    let (message, status) =
        timeline_move_drag(&program, &mut state, bounds, moved_point).ok_or("stale drag move")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    let original_id = app.snapshot.identity();
    assert!(app.preview_override().is_some());
    app.apply_transaction(Transaction::new(
        "add overlay track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3"),
        }],
    ))?;
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(
        app.preview_override().is_none(),
        "project edits clear transient preview override"
    );
    assert!(app.active_interactive_edit().is_none());
    let program = timeline_program(&app, &cache);
    let (message, status) = timeline_move_drag(&program, &mut state, bounds, moved_point)
        .ok_or("stale cancel after edit")?;
    assert_eq!(status, iced::event::Status::Ignored);
    assert_eq!(message, None);
    assert!(app.preview_override().is_none());
    assert!(!state.has_clip_drag());
    let _ = app.update(Message::MoveClip {
        snapshot_id: original_id,
        clip_id: ClipId::from("a"),
        target_track_id: TrackId::from("t2"),
        timeline_start: 2_900_000,
    });
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(
        app.snapshot()
            .project()
            .find_clip(&ClipId::from("a"))
            .ok_or("clip after stale cancel")?
            .2
            .timeline_start,
        1_000_000
    );
    assert!(
        timeline_release(&program, &mut state, bounds, moved_point).is_none(),
        "release after stale cancel must not commit"
    );
    Ok(())
}

#[test]
fn stale_move_drag_after_project_load_never_commits() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
    app.apply_transaction(Transaction::new(
        "add overlay track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3"),
        }],
    ))?;
    let bounds = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1_000.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let mut state = TimelineState::default();
    let press_point = Point::new(bounds.x + 120.0, bounds.y + 162.0);
    let moved_point = Point::new(bounds.x + 310.0, bounds.y + 162.0);
    let program = timeline_program(&app, &cache);
    seed_timeline_geometry(&program, &mut state, bounds, moved_point);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, press_point).ok_or("load press")?;
    assert_eq!(message, None);
    let (message, status) =
        timeline_move_drag(&program, &mut state, bounds, moved_point).ok_or("load drag move")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(app.preview_override().is_some());
    app.load_project(move_test_project())?;
    assert!(app.preview_override().is_none());
    assert_eq!(app.timeline_tool(), TimelineTool::Move);
    let loaded_revision = app.snapshot().revision();
    assert_eq!(app.engine.undo_depth(), 0);
    let loaded_program = timeline_program(&app, &cache);
    assert!(
        timeline_move_drag(&loaded_program, &mut state, bounds, moved_point)
            .is_none_or(|(msg, _)| msg.is_none()),
        "project load invalidates the old drag instead of committing it"
    );
    assert!(!state.has_clip_drag());
    assert_eq!(app.snapshot().revision(), loaded_revision);
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}
