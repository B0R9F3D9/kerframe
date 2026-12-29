//! Test group.

use super::*;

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

fn exact_scrub_request(app: &App, playhead_us: TimeUs) -> kerframe_render::PreviewRequest {
    kerframe_render::PreviewRequest {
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
    crate::test_support::pause(Duration::from_millis(25));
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
    let expected_preview = kerframe_render::PreviewRequest {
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
