use super::support::*;
use crate::test_support::pause;

#[test]
fn preview_override_changes_view_and_frame_hash_without_touching_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let snapshot = snapshot(project_with_canvas(16, 16));
    let base = request(&snapshot, 0, PreviewScale::Full);
    let moved_override = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("c1"),
        source_start: 0,
        target_track_id: TrackId::from("t2"),
        timeline_start: 100_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let mut moved = base.clone();
    moved.preview_override = Some(moved_override.clone());
    let mut moved_further = base.clone();
    moved_further.preview_override = Some(PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        timeline_start: 200_000,
        ..moved_override.clone()
    });
    assert_ne!(base.view_key(), moved.view_key());
    assert_ne!(base.root_node_hash(), moved.root_node_hash());
    assert_ne!(moved.view_key(), moved_further.view_key());
    assert_ne!(moved.root_node_hash(), moved_further.root_node_hash());
    assert_eq!(
        moved.with_playhead(500_000).preview_override,
        Some(moved_override)
    );
    assert_eq!(snapshot.revision(), 1);
    assert!(snapshot.project().timeline.tracks.is_empty());
    Ok(())
}

#[test]
fn nested_group_override_changes_view_and_frame_hash() {
    let snapshot = snapshot(project_with_canvas(16, 16));
    let base = request(&snapshot, 0, PreviewScale::Full);
    let nested_override = PreviewOverride {
        video_fade: None,
        group: vec![PreviewOverride {
            video_fade: None,
            group: vec![PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                trim: None,
                clip_id: ClipId::from("nested"),
                source_start: 0,
                target_track_id: TrackId::from("t3"),
                timeline_start: 100_000,
                position: None,
                scale: None,
                rotation: None,
                crop: None,
                fit: None,
            }],
            trim: None,
            clip_id: ClipId::from("sibling"),
            source_start: 0,
            target_track_id: TrackId::from("t2"),
            timeline_start: 100_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        }],
        trim: None,
        clip_id: ClipId::from("root"),
        source_start: 0,
        target_track_id: TrackId::from("t1"),
        timeline_start: 100_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let mut nested = base.clone();
    nested.preview_override = Some(nested_override.clone());
    let mut changed = base.clone();
    changed.preview_override = Some(PreviewOverride {
        group: vec![PreviewOverride {
            group: vec![PreviewOverride {
                timeline_start: 200_000,
                ..nested_override.group[0].group[0].clone()
            }],
            ..nested_override.group[0].clone()
        }],
        ..nested_override
    });
    assert_ne!(base.view_key(), nested.view_key());
    assert_ne!(base.root_node_hash(), nested.root_node_hash());
    assert_ne!(nested.view_key(), changed.view_key());
    assert_ne!(nested.root_node_hash(), changed.root_node_hash());
}

#[test]
fn bypass_all_fx_and_geometry_override_enter_view_and_root_hashes() {
    let snapshot = snapshot(project_with_canvas(16, 16));
    let base = request(&snapshot, 0, PreviewScale::Full);
    let bypass = PreviewRequest {
        bypass_all_fx: true,
        scrub_min_scale: PreviewScale::Eighth,
        ..base.clone()
    };
    assert_ne!(base.view_key(), bypass.view_key());
    assert_ne!(base.root_node_hash(), bypass.root_node_hash());

    let mut with_geometry = base.clone();
    with_geometry.preview_override = Some(PreviewOverride {
        trim: None,
        clip_id: ClipId::from("c1"),
        source_start: 0,
        target_track_id: TrackId::from("t1"),
        timeline_start: 0,
        video_fade: None,
        group: Vec::new(),
        position: Some(kerframe_core::Vec2::new(0.25, -0.5)),
        scale: Some(1.5),
        rotation: Some(30.0),
        crop: Some(kerframe_core::Crop {
            left: 0.1,
            right: 0.2,
            top: 0.0,
            bottom: 0.1,
        }),
        fit: Some(kerframe_core::FitMode::Cover),
    });
    assert_ne!(base.view_key(), with_geometry.view_key());
    assert_ne!(base.root_node_hash(), with_geometry.root_node_hash());
    let mut moved = with_geometry.clone();
    if let Some(override_value) = moved.preview_override.as_mut() {
        override_value.rotation = Some(31.0);
    }
    assert_ne!(with_geometry.root_node_hash(), moved.root_node_hash());
}

#[test]
fn preview_scale_rounds_viewport_and_never_produces_zero() {
    assert_eq!(PreviewScale::Full.scaled(1920, 1080), (1920, 1080));
    assert_eq!(PreviewScale::Half.scaled(1920, 1080), (960, 540));
    assert_eq!(PreviewScale::Quarter.scaled(1, 1), (1, 1));
    assert_eq!(PreviewScale::Eighth.scaled(1920, 1080), (240, 135));
    assert_eq!(PreviewScale::Full.scaled(16, 9), (16, 9));
    assert_eq!(PreviewScale::Quarter.scaled(16, 9), (4, 2));
    assert_eq!(PreviewScale::Eighth.scaled(16, 9), (2, 1));
    assert_eq!(PREVIEW_RING_SLOTS, 4);
    assert_eq!(PREVIEW_QUEUE_DEPTH, 3);
    assert_eq!(PREVIEW_GPU_QUEUE_DEPTH, 2);
}

#[test]
fn interactive_scrub_downscales_effective_scale_dims_and_hashes()
-> Result<(), Box<dyn std::error::Error>> {
    let project = snapshot(project_with_canvas(16, 16));
    let base = request(&project, 0, PreviewScale::Full);
    let mut scrub = base.clone();
    scrub.interactive_scrub = true;
    assert_eq!(base.effective_scale(), PreviewScale::Full);
    assert_eq!(scrub.effective_scale(), PreviewScale::Quarter);
    assert_eq!(base.render_dimensions(), (16, 16));
    assert_eq!(scrub.render_dimensions(), (4, 4));
    assert_ne!(base.view_key(), scrub.view_key());
    assert_ne!(base.root_node_hash(), scrub.root_node_hash());
    assert_eq!(
        scrub.root_node_hash(),
        scrub.with_playhead(0).root_node_hash()
    );
    for (scale, effective, dims) in [
        (PreviewScale::Half, PreviewScale::Quarter, (4, 4)),
        (PreviewScale::Quarter, PreviewScale::Eighth, (2, 2)),
        (PreviewScale::Eighth, PreviewScale::Eighth, (2, 2)),
    ] {
        let mut req = request(&project, 0, scale);
        req.interactive_scrub = true;
        assert_eq!(req.effective_scale(), effective);
        assert_eq!(req.render_dimensions(), dims);
        let non_scrub = request(&project, 0, scale);
        assert_eq!(non_scrub.render_dimensions(), scale.scaled(16, 16));
        assert_ne!(req.view_key(), non_scrub.view_key());
    }
    Ok(())
}

#[test]
fn interactive_scrub_min_scale_floor_clamps_downscale_but_never_upscales_base()
-> Result<(), Box<dyn std::error::Error>> {
    let project = snapshot(project_with_canvas(16, 16));
    for (base, min, expected) in [
        (PreviewScale::Full, PreviewScale::Half, PreviewScale::Half),
        (
            PreviewScale::Full,
            PreviewScale::Quarter,
            PreviewScale::Quarter,
        ),
        (PreviewScale::Half, PreviewScale::Half, PreviewScale::Half),
        (
            PreviewScale::Half,
            PreviewScale::Eighth,
            PreviewScale::Quarter,
        ),
        (
            PreviewScale::Quarter,
            PreviewScale::Half,
            PreviewScale::Quarter,
        ),
        (
            PreviewScale::Eighth,
            PreviewScale::Half,
            PreviewScale::Eighth,
        ),
    ] {
        let mut request = request(&project, 0, base);
        request.interactive_scrub = true;
        request.scrub_min_scale = min;
        assert_eq!(request.effective_scale(), expected);
        assert_eq!(request.render_dimensions(), expected.scaled(16, 16));
    }
    Ok(())
}

#[test]
fn latest_wins_and_slot_ring_cycles_in_worker() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let renderer = PreviewRenderer::spawn(raster)?;
    let mut seen = std::collections::BTreeSet::new();
    for (index, playhead_us) in [0_i64, 40_000, 80_000].into_iter().enumerate() {
        renderer.request(request(&project, playhead_us, PreviewScale::Half));
        let Some(frame) = renderer.wait_rendered(u64::try_from(index)? + 1, Duration::from_secs(2))
        else {
            return Err("preview worker did not publish a frame".into());
        };
        assert_eq!(frame.dimensions(), (8, 8));
        seen.insert(frame.slot);
    }
    assert_eq!(seen, std::collections::BTreeSet::from([0, 1, 2]));
    assert_eq!(PREVIEW_RING_SLOTS, 4);
    assert!(renderer.frame_for(100_000).is_some());
    Ok(())
}

#[test]
fn frame_for_prefers_latest_pts_not_latest_completion_after_reverse_scrub()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let renderer = PreviewRenderer::spawn(raster)?;
    renderer.request(request(&project, 1_000_000, PreviewScale::Full));
    assert!(renderer.wait_rendered(1, Duration::from_secs(2)).is_some());
    renderer.request(request(&project, 500_000, PreviewScale::Full));
    let last = renderer
        .wait_rendered(2, Duration::from_secs(2))
        .ok_or("second frame")?;
    assert_eq!(last.pts_us, 500_000);
    let chosen = renderer.frame_for(1_500_000).ok_or("frame for 1.5s")?;
    assert_eq!(
        chosen.pts_us, 500_000,
        "old epoch frame must be released and never returned"
    );
    let before = renderer.frame_for(750_000).ok_or("frame for 0.75s")?;
    assert_eq!(before.pts_us, 500_000);
    assert!(
        renderer.frame_for(100_000).is_none(),
        "public frame_for must not return a future PTS"
    );
    let hash = |playhead_us| request(&project, playhead_us, PreviewScale::Full).root_node_hash();
    assert_eq!(hash(0), hash(10_000));
    assert_ne!(hash(0), hash(40_000));
    Ok(())
}

#[test]
fn worker_renders_quantized_playhead_matching_root_node_hash()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let render_seen = Arc::clone(&seen);
    let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
        render_seen
            .lock()
            .map_err(|_| RenderError::Validation("seen lock poisoned".to_owned()))?
            .push(request.playhead_us);
        raster(request)
    })?;
    let request = request(&project, 40_000, PreviewScale::Full);
    let expected_playhead = request.render_playhead_us();
    let expected_hash = request.root_node_hash();
    let expected_at_quantized = request.with_playhead(expected_playhead).root_node_hash();
    assert_eq!(expected_hash, expected_at_quantized);
    assert_eq!(expected_playhead, 33_333);
    let boundary_request = request.with_playhead(33_333);
    assert_eq!(boundary_request.render_playhead_us(), 33_333);
    renderer.request(request);
    let frame = renderer
        .wait_rendered(1, Duration::from_secs(2))
        .ok_or("quantized frame")?;
    assert_eq!(frame.pts_us, expected_playhead);
    assert_eq!(frame.root_node_hash, expected_hash);
    assert_eq!(
        seen.lock().map_err(|_| "seen lock poisoned")?.as_slice(),
        &[expected_playhead]
    );
    Ok(())
}

#[test]
fn render_playhead_is_idempotent_on_rounded_frame_boundaries()
-> Result<(), Box<dyn std::error::Error>> {
    for fps in [Rational::new(30, 1), Rational::new(30_000, 1_001)] {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = fps;
        let project = snapshot(project);
        for frame_index in 0..120 {
            let boundary = fps.frame_to_us_round(frame_index);
            let request = request(&project, boundary, PreviewScale::Full);
            assert_eq!(
                request.render_playhead_us(),
                boundary,
                "fps={fps:?} frame={frame_index}"
            );
        }
    }
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let request = request(&project, 40_000, PreviewScale::Full);
    assert_eq!(request.render_playhead_us(), 33_333);
    Ok(())
}

#[test]
fn paused_requests_are_latest_wins_deduplicated_and_never_return_stale_frames()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let renders = Arc::new(Mutex::new(Vec::new()));
    let render_log = Arc::clone(&renders);
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let started_worker = Arc::clone(&started);
    let release_worker = Arc::clone(&release);
    let blocker = Arc::new(AtomicBool::new(true));
    let blocker_worker = Arc::clone(&blocker);
    let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
        if let Ok(mut log) = render_log.lock() {
            log.push(request.playhead_us);
        }
        if blocker_worker.load(Ordering::Acquire) {
            let (lock, ready) = &*started_worker;
            if let Ok(mut state) = lock.lock() {
                *state = true;
                ready.notify_all();
            }
            let (lock, ready) = &*release_worker;
            if let Ok(mut state) = lock.lock() {
                while !*state {
                    state = ready
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        }
        raster(request)
    })?;
    let first = request(&project, 1_000_000, PreviewScale::Full);
    let second = request(&project, 500_000, PreviewScale::Full);
    renderer.request(first);
    {
        let (lock, ready) = &*started;
        let mut state = lock.lock().map_err(|_| "started lock poisoned")?;
        while !*state {
            state = ready
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
    renderer.request(second.clone());
    // The first render finishes after a newer request arrived; it must be discarded.
    {
        let (lock, ready) = &*release;
        let mut state = lock.lock().map_err(|_| "release lock poisoned")?;
        *state = true;
        ready.notify_all();
    }
    let selected = renderer
        .wait_for_request(&second, Duration::from_secs(2))
        .ok_or("second request frame")?;
    assert_eq!(selected.pts_us, 500_000);
    assert_eq!(
        renderer
            .frame_for_current(750_000)
            .ok_or("current frame")?
            .pts_us,
        500_000
    );
    assert!(
        renderer.frame_for_current(1_500_000).is_some(),
        "the current 500ms frame remains selected until the next request"
    );
    blocker.store(false, Ordering::Release);
    let before = renderer.rendered_count();
    let log_before = renders.lock().map_err(|_| "renders lock poisoned")?.len();
    for _ in 0..8 {
        renderer.request(second.clone());
    }
    pause(Duration::from_millis(40));
    assert_eq!(renderer.rendered_count(), before);
    assert_eq!(
        renders.lock().map_err(|_| "renders lock poisoned")?.len(),
        log_before
    );

    // Seeking forward bumps the epoch; old queued frames are never shown as current.
    let third = request(&project, 1_000_000, PreviewScale::Full);
    renderer.request(third.clone());
    assert!(
        renderer
            .frame_for_current(1_500_000)
            .is_none_or(|frame| frame.pts_us == 1_000_000)
    );
    let selected_third = renderer
        .wait_for_request(&third, Duration::from_secs(2))
        .ok_or("third request frame")?;
    assert_eq!(selected_third.pts_us, 1_000_000);
    assert_eq!(
        renderer
            .frame_for_current(1_500_000)
            .ok_or("third current frame")?
            .pts_us,
        1_000_000
    );
    Ok(())
}

#[test]
fn scale_change_invalidates_old_frames_and_keeps_requested_dimensions()
-> Result<(), Box<dyn std::error::Error>> {
    let project = snapshot(project_with_canvas(16, 16));
    let renderer = PreviewRenderer::spawn(raster)?;
    let full = request(&project, 0, PreviewScale::Full);
    renderer.request(full.clone());
    let full_frame = renderer
        .wait_for_request(&full, Duration::from_secs(2))
        .ok_or("full frame")?;
    assert_eq!(full_frame.dimensions(), (16, 16));
    assert_eq!(
        renderer
            .frame_for_current(0)
            .map(|frame| frame.dimensions()),
        Some((16, 16))
    );

    for (scale, expected) in [
        (PreviewScale::Half, (8, 8)),
        (PreviewScale::Quarter, (4, 4)),
        (PreviewScale::Eighth, (2, 2)),
    ] {
        let changed = request(&project, 0, scale);
        renderer.request(changed.clone());
        assert!(
            renderer
                .frame_for_current(0)
                .is_none_or(|frame| frame.dimensions() == expected),
            "old scale frame must not be shown after switching to {scale:?}"
        );
        let frame = renderer
            .wait_for_request(&changed, Duration::from_secs(2))
            .ok_or("scaled frame")?;
        assert_eq!(frame.dimensions(), expected);
        assert_eq!(
            renderer
                .frame_for_current(0)
                .map(|frame| frame.dimensions()),
            Some(expected)
        );
    }
    Ok(())
}

#[test]
fn worker_wakes_for_request_submitted_between_take_and_wait()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(GateClock::new(
        ClockSample {
            playhead_us: 0,
            playing: false,
            speed_num: 1,
            speed_den: 1,
        },
        &[1],
    ));
    let clock_handle = Arc::clone(&clock);
    let clock_trait: Arc<dyn MasterClock> = clock_handle;
    let renderer = PreviewRenderer::spawn_with_config(
        raster,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(5),
        },
    )?;
    assert!(
        clock.wait_entered(1, Duration::from_secs(2)),
        "worker did not reach the master clock snapshot"
    );
    let first = request(&project, 0, PreviewScale::Full);
    renderer.request(first.clone());
    clock.release(1);
    let frame = renderer
        .wait_for_request(&first, Duration::from_secs(2))
        .ok_or("request submitted before wait_worker was lost")?;
    assert_eq!(frame.pts_us, 0);
    Ok(())
}

#[test]
fn seek_same_view_request_taken_before_epoch_change_is_discarded()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(GateClock::new(
        ClockSample {
            playhead_us: 0,
            playing: false,
            speed_num: 1,
            speed_den: 1,
        },
        &[1, 2],
    ));
    let renders = Arc::new(Mutex::new(Vec::new()));
    let renders_worker = Arc::clone(&renders);
    let clock_handle = Arc::clone(&clock);
    let clock_trait: Arc<dyn MasterClock> = clock_handle;
    let renderer = PreviewRenderer::spawn_with_config(
        move |request: &PreviewRequest| {
            renders_worker
                .lock()
                .map_err(|_| RenderError::Validation("renders lock poisoned".to_owned()))?
                .push(request.playhead_us);
            raster(request)
        },
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(5),
        },
    )?;
    assert!(clock.wait_entered(1, Duration::from_secs(2)));
    let first = request(&project, 1_000_000, PreviewScale::Full);
    renderer.request(first.clone());
    clock.release(1);
    assert!(
        clock.wait_entered(2, Duration::from_secs(2)),
        "worker did not take the first request before the second snapshot"
    );
    assert!(
        renders
            .lock()
            .map_err(|_| "renders lock poisoned")?
            .is_empty()
    );
    let second = request(&project, 500_000, PreviewScale::Full);
    assert_eq!(first.view_key(), second.view_key());
    assert_ne!(first.root_node_hash(), second.root_node_hash());
    renderer.request(second.clone());
    clock.release(2);
    let frame = renderer
        .wait_for_request(&second, Duration::from_secs(2))
        .ok_or("second same-view request was not rendered")?;
    assert_eq!(frame.pts_us, 500_000);
    assert_eq!(
        renders
            .lock()
            .map_err(|_| "renders lock poisoned")?
            .as_slice(),
        &[500_000],
        "a request from the old epoch must never render under the new epoch"
    );
    assert_eq!(
        renderer
            .frame_for_current(500_000)
            .ok_or("current second frame")?
            .pts_us,
        500_000
    );
    Ok(())
}

#[test]
fn playback_revision_change_keeps_displayed_frame_until_successor_renders()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let first_snapshot = snapshot(project.clone());
    let second_snapshot = Arc::new(ProjectSnapshot::new(2, project));

    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let release_worker = Arc::clone(&release);
    let renderer = PreviewRenderer::spawn_with_config(
        move |request: &PreviewRequest| {
            if request.snapshot.revision() == 2 {
                let (lock, wake) = &*release_worker;
                let mut released = lock
                    .lock()
                    .map_err(|_| RenderError::Validation("release lock poisoned".to_owned()))?;
                while !*released {
                    released = wake
                        .wait(released)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
            raster(request)
        },
        PreviewRendererConfig {
            clock: Some(Arc::new(TestClock::new(0, true))),
            vsync_interval: Duration::from_millis(5),
        },
    )?;
    let first_request = request(&first_snapshot, 0, PreviewScale::Full);
    renderer.request(first_request.clone());
    let first = renderer
        .wait_for_request(&first_request, Duration::from_secs(2))
        .ok_or("first playback frame")?;

    let second_request = request(&second_snapshot, 0, PreviewScale::Full);
    renderer.request(second_request.clone());
    let displayed = renderer
        .frame_for_current(0)
        .ok_or("displayed frame must survive a revision change")?;
    assert!(
        Arc::ptr_eq(&first, &displayed),
        "playback must keep showing the previous frame while the new epoch renders"
    );

    {
        let (lock, wake) = &*release;
        *lock.lock().map_err(|_| "release lock poisoned")? = true;
        wake.notify_all();
    }
    let second = renderer
        .wait_for_request(&second_request, Duration::from_secs(2))
        .ok_or("second playback frame")?;
    let displayed = renderer.frame_for_current(0).ok_or("successor frame")?;
    assert!(Arc::ptr_eq(&second, &displayed));
    assert!(!Arc::ptr_eq(&first, &second));
    Ok(())
}

#[test]
fn equal_revisions_in_different_projects_cannot_share_a_preview()
-> Result<(), Box<dyn std::error::Error>> {
    let project_a = snapshot(project_with_canvas(16, 16));
    let mut next = project_with_canvas(16, 16);
    next.metadata.name = "Second project".to_owned();
    let project_b = snapshot(next);
    let first = request(&project_a, 0, PreviewScale::Full);
    let second = request(&project_b, 0, PreviewScale::Full);
    assert_eq!(project_a.revision(), project_b.revision());
    assert_ne!(first.view_key(), second.view_key());
    assert_ne!(first.root_node_hash(), second.root_node_hash());

    let renderer = PreviewRenderer::spawn(raster)?;
    let timeout = Duration::from_secs(2);
    renderer.request(first.clone());
    let initial = renderer
        .wait_for_request(&first, timeout)
        .ok_or("missing first frame")?;
    renderer.request(second.clone());
    let replacement = renderer
        .wait_for_request(&second, timeout)
        .ok_or("missing second frame")?;
    assert!(!Arc::ptr_eq(&initial, &replacement));
    assert_eq!(renderer.rendered_count(), 2);
    renderer.clear();
    assert!(renderer.frame_for(0).is_none());
    assert!(renderer.is_current_complete());
    Ok(())
}

#[test]
fn playback_skips_a_failed_frame_and_resumes_without_a_new_request()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let attempts = Arc::new(AtomicUsize::new(0));
    let failures = Arc::clone(&attempts);
    let renderer = PreviewRenderer::spawn_with_config(
        move |request| {
            if request.playhead_us == 0 {
                failures.fetch_add(1, Ordering::Relaxed);
                return Err(RenderError::Validation("damaged frame".into()));
            }
            raster(request)
        },
        PreviewRendererConfig {
            clock: Some(Arc::<TestClock>::clone(&clock)),
            vsync_interval: Duration::from_millis(5),
        },
    )?;
    let first = request(&project, 0, PreviewScale::Full);
    renderer.request(first.clone());
    let timeout = Duration::from_secs(2);
    assert!(renderer.wait_for_request(&first, timeout).is_none());
    assert!(renderer.current_error().is_some());
    clock.set(40_000, true);
    renderer.wake();
    let next = renderer
        .wait_rendered(1, timeout)
        .ok_or("playback stalled")?;
    assert_eq!(next.pts_us, 33_333);
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
    assert!(renderer.last_error().is_none());
    Ok(())
}

#[test]
fn series_of_seeks_during_blocked_render_cancels_old_work() -> Result<(), Box<dyn std::error::Error>>
{
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let started_worker = Arc::clone(&started);
    let release_worker = Arc::clone(&release);
    let renders = Arc::new(Mutex::new(Vec::new()));
    let render_log = Arc::clone(&renders);
    let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
        render_log
            .lock()
            .map_err(|_| RenderError::Validation("renders lock poisoned".to_owned()))?
            .push(request.playhead_us);
        let (lock, ready) = &*started_worker;
        if let Ok(mut state) = lock.lock() {
            *state = true;
            ready.notify_all();
        }
        let (lock, ready) = &*release_worker;
        if let Ok(mut state) = lock.lock() {
            while !*state {
                state = ready
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
        raster(request)
    })?;
    let first = request(&project, 0, PreviewScale::Full);
    renderer.request(first);
    {
        let (lock, ready) = &*started;
        let mut state = lock.lock().map_err(|_| "started lock poisoned")?;
        while !*state {
            state = ready
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
    let mut last = request(&project, 200_000, PreviewScale::Full);
    for playhead in [100_000, 300_000, 200_000] {
        last = request(&project, playhead, PreviewScale::Full);
        renderer.request(last.clone());
    }
    {
        let (lock, ready) = &*release;
        let mut state = lock.lock().map_err(|_| "release lock poisoned")?;
        *state = true;
        ready.notify_all();
    }
    let frame = renderer
        .wait_for_request(&last, Duration::from_secs(2))
        .ok_or("final seek frame")?;
    assert_eq!(frame.pts_us, 200_000);
    assert_eq!(
        renderer.rendered_count(),
        1,
        "only the final request may publish; blocked and intermediate seeks are stale"
    );
    let log = renders.lock().map_err(|_| "renders lock poisoned")?;
    assert_eq!(log.as_slice(), &[0, 200_000]);
    Ok(())
}

#[test]
fn preview_slot_wait_timeout_is_short_for_gpu_completion_and_long_only_when_all_leased() {
    use super::super::{GPU_COMPLETION_WAIT_TIMEOUT, LEASED_SLOT_WAIT_TIMEOUT, slot_wait_timeout};
    assert_eq!(
        slot_wait_timeout([1_usize, 1, 1, 1].into_iter()),
        LEASED_SLOT_WAIT_TIMEOUT
    );
    assert_eq!(
        slot_wait_timeout([0_usize, 1, 1, 1].into_iter()),
        GPU_COMPLETION_WAIT_TIMEOUT
    );
    assert_eq!(
        slot_wait_timeout([0_usize, 0, 0, 0].into_iter()),
        GPU_COMPLETION_WAIT_TIMEOUT
    );
    assert_eq!(
        slot_wait_timeout(std::iter::empty()),
        GPU_COMPLETION_WAIT_TIMEOUT
    );
    assert!(GPU_COMPLETION_WAIT_TIMEOUT >= Duration::from_millis(1));
    assert!(GPU_COMPLETION_WAIT_TIMEOUT <= Duration::from_millis(2));
    assert_eq!(LEASED_SLOT_WAIT_TIMEOUT, Duration::from_millis(20));
}
