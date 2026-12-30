use super::support::*;

#[test]
fn master_clock_schedules_ahead_keeps_30fps_dedup_and_pauses_latest_wins()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let seen = Arc::new(Mutex::new(VecDeque::new()));
    let seen_worker = Arc::clone(&seen);
    let clock_handle = Arc::clone(&clock);
    let clock_trait: Arc<dyn MasterClock> = clock_handle;
    let renderer = PreviewRenderer::spawn_with_config(
        move |request: &PreviewRequest| {
            if let Ok(mut log) = seen_worker.lock() {
                log.push_back(request.playhead_us);
            }
            raster(request)
        },
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(5),
        },
    )?;
    let initial = request(&project, 0, PreviewScale::Full);
    renderer.request(initial);
    let first = renderer
        .wait_rendered(1, Duration::from_secs(2))
        .ok_or("initial playback frame")?;
    assert_eq!(first.pts_us, 0);
    let initial_count = renderer.rendered_count();
    crate::test_support::pause(Duration::from_millis(35));
    assert_eq!(
        renderer.rendered_count(),
        initial_count,
        "a 30 FPS frame must not be re-rendered on every wake-up"
    );

    clock.set(40_000, true);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if let Some(frame) = renderer.frame_for_current(40_000)
            && frame.pts_us == 33_333
        {
            break;
        }
        if deadline.expired() {
            return Err("worker did not render the next 30 FPS frame ahead of time".into());
        }
        crate::test_support::pause(Duration::from_millis(5));
    }
    {
        let log = seen.lock().map_err(|_| "seen lock poisoned")?;
        assert!(log.contains(&0));
        assert!(
            log.contains(&33_333),
            "next-vsync look-ahead must render 33.3ms: {log:?}"
        );
        assert!(!log.contains(&66_667), "unexpected render beyond one vsync");
    }
    clock.set(70_000, true);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if let Some(frame) = renderer.frame_for_current(70_000)
            && frame.pts_us == 66_667
        {
            break;
        }
        if deadline.expired() {
            let log = seen.lock().map(|log| log.clone()).unwrap_or_default();
            return Err(format!("worker did not render 66.6ms ahead of 70ms: seen={log:?}").into());
        }
        crate::test_support::pause(Duration::from_millis(5));
    }
    let before_paused = renderer.rendered_count();
    crate::test_support::pause(Duration::from_millis(25));
    assert!(renderer.rendered_count() >= before_paused);
    assert!(renderer.frame_for_current(40_000).is_some());

    clock.set(33_333, false);
    let paused = request(&project, 33_333, PreviewScale::Full);
    renderer.request(paused.clone());
    let paused_frame = renderer
        .wait_for_request(&paused, Duration::from_secs(2))
        .ok_or("paused exact frame")?;
    assert_eq!(paused_frame.pts_us, 33_333);
    let paused_count = renderer.rendered_count();
    for _ in 0..4 {
        renderer.request(paused.clone());
    }
    crate::test_support::pause(Duration::from_millis(25));
    assert_eq!(renderer.rendered_count(), paused_count);
    assert_eq!(
        renderer
            .frame_for_current(33_333)
            .ok_or("paused frame")?
            .pts_us,
        33_333
    );
    Ok(())
}

#[test]
fn paused_worker_sleeps_without_vsync_polling_but_honors_wake()
-> Result<(), Box<dyn std::error::Error>> {
    let project = snapshot(project_with_canvas(16, 16));
    let clock = Arc::new(CountingClock {
        sample: Mutex::new(ClockSample {
            playhead_us: 0,
            playing: false,
            speed_num: 1,
            speed_den: 1,
        }),
        calls: AtomicUsize::new(0),
    });
    let clock_handle = Arc::clone(&clock);
    let clock_trait: Arc<dyn MasterClock> = clock_handle;
    let renderer = PreviewRenderer::spawn_with_config(
        raster,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(5),
        },
    )?;
    let paused = request(&project, 0, PreviewScale::Full);
    renderer.request(paused.clone());
    assert!(
        renderer
            .wait_for_request(&paused, Duration::from_secs(2))
            .is_some()
    );
    let calls = clock.calls.load(Ordering::Acquire);
    crate::test_support::pause(Duration::from_millis(30));
    assert_eq!(
        clock.calls.load(Ordering::Acquire),
        calls,
        "paused worker must not wake on the playback vsync interval"
    );
    renderer.wake();
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while clock.calls.load(Ordering::Acquire) <= calls {
        if deadline.expired() {
            return Err("wake did not reach the paused worker".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    Ok(())
}

#[test]
fn playback_clock_jump_invalidates_old_epoch_and_renders_new_target()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let clock_handle = Arc::clone(&clock);
    let clock_trait: Arc<dyn MasterClock> = clock_handle;
    let renderer = PreviewRenderer::spawn_with_config(
        raster,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(5),
        },
    )?;
    let initial = request(&project, 0, PreviewScale::Full);
    renderer.request(initial);
    let first = renderer
        .wait_rendered(1, Duration::from_secs(2))
        .ok_or("initial playback frame")?;
    assert_eq!(first.pts_us, 0);

    clock.set(1_000_000, true);
    renderer.wake();
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if let Some(frame) = renderer.frame_for_current(1_000_000)
            && frame.pts_us == 1_000_000
        {
            break;
        }
        if deadline.expired() {
            return Err("clock jump target was not published in the new epoch".into());
        }
        crate::test_support::pause(Duration::from_millis(5));
    }
    Ok(())
}

#[test]
fn pause_after_playback_reuses_queued_frame_without_rerender()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let renders = Arc::new(Mutex::new(Vec::new()));
    let render_log = Arc::clone(&renders);
    let renderer = PreviewRenderer::spawn_with_config(
        move |request: &PreviewRequest| {
            render_log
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
    renderer.request(request(&project, 0, PreviewScale::Full));
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while renderer.rendered_count() < 1 {
        if deadline.expired() {
            return Err("initial frame not rendered".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    clock.set(40_000, true);
    renderer.wake();
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if renderer
            .frame_for_current(40_000)
            .is_some_and(|frame| frame.pts_us == 33_333)
        {
            break;
        }
        if deadline.expired() {
            return Err("look-ahead frame was not rendered".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    clock.set(40_000, false);
    let rendered_before = renderer.rendered_count();
    let calls_before = renders.lock().map_err(|_| "renders lock poisoned")?.len();
    let paused = request(&project, 40_000, PreviewScale::Full);
    renderer.request(paused.clone());
    assert!(
        renderer.is_current_complete(),
        "exact queued hit must complete the request immediately"
    );
    assert_eq!(
        renderer
            .frame_for_current(40_000)
            .ok_or("paused hit frame")?
            .pts_us,
        33_333
    );
    crate::test_support::pause(Duration::from_millis(30));
    assert_eq!(renderer.rendered_count(), rendered_before);
    assert_eq!(
        renders.lock().map_err(|_| "renders lock poisoned")?.len(),
        calls_before
    );
    // Same-pair repeated request also stays a cache hit.
    renderer.request(paused);
    crate::test_support::pause(Duration::from_millis(20));
    assert_eq!(renderer.rendered_count(), rendered_before);
    Ok(())
}

#[test]
fn epoch_change_releases_old_cpu_frames_and_preserves_exact_hit()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(60, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let renderer = PreviewRenderer::spawn_with_config(
        raster,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_nanos(16_666_667),
        },
    )?;
    renderer.request(request(&project, 0, PreviewScale::Full));
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if renderer.rendered_count() >= 2 {
            break;
        }
        if deadline.expired() {
            return Err("60fps current + lookahead were not rendered".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    // Snapshot both queued frames; 0ms will be dropped on epoch change, 16.667ms kept as hit.
    let first = renderer.frame_for_current(0).ok_or("first queued frame")?;
    let weak_first = Arc::downgrade(&first);
    drop(first);
    let second = renderer
        .frame_for_current(20_000)
        .ok_or("lookahead queued frame")?;
    assert_eq!(second.pts_us, 16_667);
    let weak_second = Arc::downgrade(&second);
    drop(second);
    clock.set(20_000, false);
    let paused = request(&project, 20_000, PreviewScale::Full);
    renderer.request(paused);
    assert!(renderer.is_current_complete());
    assert!(
        weak_first.upgrade().is_none(),
        "stale epoch CPU frame must be released"
    );
    assert!(
        weak_second.upgrade().is_some(),
        "exact requested hit must be preserved"
    );
    // Explicit clear releases every remaining queued CPU frame.
    renderer.clear();
    assert!(weak_second.upgrade().is_none());
    Ok(())
}

#[test]
fn sixty_fps_renders_current_then_lookahead_after_first_request_view_change_and_jump()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(60, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let renders = Arc::new(Mutex::new(Vec::new()));
    let render_log = Arc::clone(&renders);
    let renderer = PreviewRenderer::spawn_with_config(
        move |request: &PreviewRequest| {
            // Simulate a renderer slower than the 16.667 ms display interval.
            crate::test_support::pause(Duration::from_millis(20));
            render_log
                .lock()
                .map_err(|_| RenderError::Validation("renders lock poisoned".to_owned()))?
                .push((request.render_dimensions(), request.playhead_us));
            raster(request)
        },
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_nanos(16_666_667),
        },
    )?;
    renderer.request(request(&project, 0, PreviewScale::Full));
    let deadline = crate::test_support::deadline(Duration::from_secs(3));
    while renders.lock().map_err(|_| "renders lock poisoned")?.len() < 2 {
        if deadline.expired() {
            return Err("initial current + lookahead starved".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    {
        let log = renders.lock().map_err(|_| "renders lock poisoned")?;
        assert_eq!(
            &log[..2],
            &[((16, 16), 0), ((16, 16), 16_667)],
            "first request must deliver current N then lookahead N+1"
        );
    }
    // View change while playing: current first, then lookahead in the new view.
    renderer.request(request(&project, 0, PreviewScale::Half));
    let deadline = crate::test_support::deadline(Duration::from_secs(3));
    while renders.lock().map_err(|_| "renders lock poisoned")?.len() < 4 {
        if deadline.expired() {
            return Err("view-change current + lookahead starved".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    {
        let log = renders.lock().map_err(|_| "renders lock poisoned")?;
        assert_eq!(
            &log[2..4],
            &[((8, 8), 0), ((8, 8), 16_667)],
            "view change must deliver current then lookahead"
        );
    }
    // Clock jump: current frame at 1s first, then its lookahead at 1.016667s.
    clock.set(1_000_000, true);
    renderer.wake();
    let deadline = crate::test_support::deadline(Duration::from_secs(3));
    while renders.lock().map_err(|_| "renders lock poisoned")?.len() < 6 {
        if deadline.expired() {
            return Err("jump current + lookahead starved".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    {
        let log = renders.lock().map_err(|_| "renders lock poisoned")?;
        assert_eq!(
            &log[4..6],
            &[((8, 8), 1_000_000), ((8, 8), 1_016_667)],
            "clock jump must deliver current N <= playhead then N+1 lookahead"
        );
    }
    Ok(())
}

#[test]
fn clock_jitter_and_reverse_decreasing_steps_keep_epoch_while_big_jump_resets()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(60, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(105_000, true));
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let renderer = PreviewRenderer::spawn_with_config(
        raster,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_nanos(16_666_667),
        },
    )?;
    renderer.request(request(&project, 105_000, PreviewScale::Full));
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if renderer
            .frame_for_current(105_000)
            .is_some_and(|frame| frame.pts_us == 100_000)
        {
            break;
        }
        if deadline.expired() {
            return Err("initial frame not ready".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    renderer
        .wait_rendered(2, Duration::from_secs(2))
        .ok_or("missing first lookahead")?;
    let baseline = renderer.rendered_count();
    // Micro-jitter backwards within the same frame must not reset the epoch or purge frames.
    clock.set(104_500, true);
    renderer.wake();
    crate::test_support::pause(Duration::from_millis(25));
    assert!(
        renderer
            .frame_for_current(105_000)
            .is_some_and(|frame| frame.pts_us == 100_000)
    );
    assert_eq!(renderer.rendered_count(), baseline);
    // Ordinary reverse playback steps backwards without resetting the epoch.
    clock.set(88_334, true);
    renderer.wake();
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if let Some(frame) = renderer.frame_for_current(88_334)
            && frame.pts_us == 83_333
        {
            break;
        }
        if deadline.expired() {
            return Err("reverse frame not ready".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    assert!(
        renderer
            .frame_for_current(105_000)
            .is_some_and(|frame| frame.pts_us == 100_000),
        "reverse step must keep previous epochs' frames in the same current epoch"
    );
    // A large clock jump is a discontinuity and purges the old epoch.
    clock.set(2_000_000, true);
    renderer.wake();
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if let Some(frame) = renderer.frame_for_current(2_000_000)
            && frame.pts_us == 2_000_000
        {
            break;
        }
        if deadline.expired() {
            return Err("post-jump frame not ready".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    assert!(
        renderer.frame_for_current(105_000).is_none(),
        "large jump must purge old epoch frames"
    );
    Ok(())
}

fn wait_for_frame_pts(
    renderer: &PreviewRenderer<RgbaFrame>,
    pts: i64,
    missing: &'static str,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if renderer
            .frame_for_current(pts)
            .is_some_and(|frame| frame.pts_us == pts)
        {
            return Ok(());
        }
        if deadline.expired() {
            return Err(missing.into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
}

#[test]
fn reverse_playback_uses_floor_frame_and_evicts_high_pts() -> Result<(), Box<dyn std::error::Error>>
{
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(1_000_000, true));
    clock.set_with_speed(1_000_000, true, -1, 1);
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let renderer = PreviewRenderer::spawn_with_config(
        raster,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_nanos(16_666_667),
        },
    )?;
    renderer.request(request(&project, 1_000_000, PreviewScale::Full));
    if renderer.wait_rendered(2, Duration::from_secs(2)).is_none() {
        return Err("reverse current + lookahead frames did not publish".into());
    }
    {
        let state = renderer
            .shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pts: Vec<_> = state.frames.iter().map(|q| q.frame.pts_us).collect();
        assert_eq!(pts, vec![1_000_000, 966_667]);
        assert!(state.reverse);
    }
    // Reverse playback uses the same floor frame as a paused seek at the same playhead.
    assert_eq!(
        renderer
            .frame_for_current(983_334)
            .ok_or("reverse stepped frame")?
            .pts_us,
        966_667
    );
    assert_eq!(
        renderer
            .frame_for_current(966_667)
            .ok_or("reverse boundary frame")?
            .pts_us,
        966_667
    );

    clock.set_with_speed(966_667, true, -1, 1);
    renderer.wake();
    wait_for_frame_pts(
        &renderer,
        933_333,
        "reverse next lookahead frame was not published",
    )?;
    {
        let state = renderer
            .shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pts: Vec<_> = state.frames.iter().map(|q| q.frame.pts_us).collect();
        assert_eq!(pts, vec![1_000_000, 966_667, 933_333]);
    }
    clock.set_with_speed(933_333, true, -1, 1);
    renderer.wake();
    wait_for_frame_pts(
        &renderer,
        900_000,
        "reverse third lookahead frame was not published",
    )?;
    {
        let state = renderer
            .shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pts: Vec<_> = state.frames.iter().map(|q| q.frame.pts_us).collect();
        assert_eq!(
            pts,
            vec![966_667, 933_333, 900_000],
            "reverse eviction must drop the highest PTS frame first"
        );
    }
    assert_eq!(
        renderer
            .frame_for_current(983_334)
            .ok_or("reverse fallback frame")?
            .pts_us,
        966_667
    );
    Ok(())
}

#[test]
fn reverse_playback_pause_clears_stale_reverse_flag() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(1_000_000, true));
    clock.set_with_speed(1_000_000, true, -1, 1);
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let renderer = PreviewRenderer::spawn_with_config(
        raster,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_nanos(16_666_667),
        },
    )?;
    renderer.request(request(&project, 1_000_000, PreviewScale::Full));
    if renderer.wait_rendered(2, Duration::from_secs(2)).is_none() {
        return Err("reverse current + lookahead frames did not publish".into());
    }
    clock.set_with_speed(983_334, false, 0, 1);
    renderer.wake();
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        let reverse = renderer
            .shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reverse;
        if !reverse {
            break;
        }
        if deadline.expired() {
            return Err("pause did not clear the stale reverse flag".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    assert_eq!(
        renderer
            .frame_for_current(983_334)
            .ok_or("paused floor frame")?
            .pts_us,
        966_667,
        "paused frame selection must not keep the reverse direction"
    );
    Ok(())
}

#[test]
fn reverse_eviction_tie_breaker_drops_the_older_entry() {
    use super::super::{PreviewFrame, QueuedFrame, SharedState};
    let queued = |hash: u8| QueuedFrame {
        selected: false.into(),
        frame: Arc::new(PreviewFrame {
            pts_us: 100,
            root_node_hash: [hash; 32],
            slot: usize::from(hash),
            image: RgbaFrame {
                width: 1,
                height: 1,
                data: vec![0; 4],
            },
        }),
        view_key: [0; 32],
        epoch: 1,
    };
    let mut state = SharedState::<RgbaFrame>::new();
    state.frames.push_back(queued(1));
    state.frames.push_back(queued(2));
    state.reverse = true;
    assert_eq!(
        state.eviction_index(),
        Some(0),
        "equal PTS tie must evict the older reverse entry, not the newer one"
    );
    state.reverse = false;
    assert_eq!(state.eviction_index(), Some(0));
}

#[test]
fn worker_panic_sets_closed_wakes_waiters_and_reports_error()
-> Result<(), Box<dyn std::error::Error>> {
    let project = snapshot(project_with_canvas(16, 16));
    let renderer = PreviewRenderer::spawn(
        |_request: &PreviewRequest| -> Result<RgbaFrame, RenderError> {
            panic!("injected preview panic");
        },
    )?;
    let req = request(&project, 0, PreviewScale::Full);
    renderer.request(req.clone());
    let result = renderer.wait_for_request(&req, Duration::from_secs(5));
    assert!(result.is_none());
    assert!(renderer.is_current_complete());
    let error = renderer.current_error().ok_or("panic error")?;
    assert!(error.contains("injected preview panic"), "error={error}");
    assert!(
        renderer
            .wait_rendered(1, Duration::from_millis(100))
            .is_none()
    );
    Ok(())
}

fn lookahead_failing_renderer(
    clock: &Arc<TestClock>,
) -> Result<(PreviewRenderer<RgbaFrame>, Arc<Mutex<Vec<bool>>>), Box<dyn std::error::Error>> {
    let (transitions, hook) = recording_activity();
    let failed_renderer = Arc::new(AtomicBool::new(false));
    let clock_renderer = Arc::clone(clock);
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(clock);
    let renderer = PreviewRenderer::<RgbaFrame>::spawn_with_config_and_shutdown(
        move |request: &PreviewRequest| {
            if request.playhead_us == 33_333 && !failed_renderer.swap(true, Ordering::AcqRel) {
                clock_renderer.set(0, false);
                return Err(RenderError::Validation(
                    "injected lookahead failure".to_owned(),
                ));
            }
            raster(request)
        },
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(40),
        },
        Arc::new(AtomicBool::new(false)),
        Some(hook),
        None,
    )?;
    Ok((renderer, transitions))
}

fn lookahead_failure_project() -> Arc<ProjectSnapshot> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    snapshot(project)
}

#[test]
fn worker_lookahead_failure_preserves_current_and_clears_activity()
-> Result<(), Box<dyn std::error::Error>> {
    let project = lookahead_failure_project();
    let clock = Arc::new(TestClock::new(0, true));
    let (renderer, transitions) = lookahead_failing_renderer(&clock)?;
    let initial = request(&project, 0, PreviewScale::Full);
    renderer.request(initial);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while !renderer
        .last_error()
        .as_deref()
        .is_some_and(|error| error.contains("injected lookahead failure"))
    {
        if deadline.expired() {
            return Err("lookahead failure was not reported".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    let current = renderer
        .frame_for_current(0)
        .ok_or("current frame must remain published after lookahead failure")?;
    assert_eq!(current.pts_us, 0);
    assert!(
        renderer.current_error().is_none(),
        "lookahead failure must not fail the already published current request"
    );
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        let last = transitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last()
            .copied();
        if last == Some(false) {
            break;
        }
        if deadline.expired() {
            return Err("lookahead failure did not release foreground activity".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    let recorded = transitions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        recorded.windows(2).any(|pair| pair == [true, false]),
        "activity must transition true -> false on lookahead failure: {recorded:?}"
    );
    Ok(())
}

#[test]
fn worker_lookahead_failure_recovers_playback_without_new_request()
-> Result<(), Box<dyn std::error::Error>> {
    let project = lookahead_failure_project();
    let clock = Arc::new(TestClock::new(0, true));
    let (renderer, transitions) = lookahead_failing_renderer(&clock)?;
    let initial = request(&project, 0, PreviewScale::Full);
    renderer.request(initial);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while !renderer
        .last_error()
        .as_deref()
        .is_some_and(|error| error.contains("injected lookahead failure"))
    {
        if deadline.expired() {
            return Err("lookahead failure was not reported".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        let last = transitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last()
            .copied();
        if last == Some(false) {
            break;
        }
        if deadline.expired() {
            return Err("lookahead failure did not release foreground activity".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }

    // Active playback recovers on the next valid frame without a new request.
    clock.set(66_667, true);
    renderer.wake();
    if renderer.wait_rendered(2, Duration::from_secs(2)).is_none() {
        return Err("playback did not recover after lookahead failure".into());
    }
    let recovered = renderer
        .frame_for_current(66_667)
        .ok_or("recovered playback frame at 66_667us")?;
    assert_eq!(recovered.pts_us, 66_667);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        let recorded = transitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if recorded.last().copied() == Some(true) {
            assert!(
                recorded.windows(2).any(|pair| pair == [false, true]),
                "recovered playback must restore foreground activity: {recorded:?}"
            );
            break;
        }
        drop(recorded);
        if deadline.expired() {
            return Err("recovered playback did not restore foreground activity".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    drop(renderer);
    let recorded = transitions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        recorded.last().copied(),
        Some(false),
        "dropping the worker must release foreground activity"
    );
    Ok(())
}

#[test]
fn worker_lookahead_error_with_epoch_change_is_stale_and_keeps_activity()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let (transitions, hook) = recording_activity();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_renderer = Arc::clone(&calls);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let renderer = PreviewRenderer::<RgbaFrame>::spawn_with_config_and_shutdown(
        move |request: &PreviewRequest| {
            let call = calls_renderer.fetch_add(1, Ordering::AcqRel);
            if call == 1 {
                let _ = started_tx.send(request.playhead_us);
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                return Err(RenderError::Validation(
                    "injected stale lookahead error".to_owned(),
                ));
            }
            raster(request)
        },
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(40),
        },
        Arc::new(AtomicBool::new(false)),
        Some(hook),
        None,
    )?;
    let initial = request(&project, 0, PreviewScale::Full);
    renderer.request(initial);
    let blocked_playhead = started_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "lookahead render did not start")?;
    assert_eq!(
        blocked_playhead, 33_333,
        "second render must be the lookahead frame"
    );

    // Change the epoch while the lookahead render is blocked, then let it return an
    // error: render_and_publish must classify the result as Stale, not Failed.
    let recovered = request(&project, 500_000, PreviewScale::Full);
    renderer.request(recovered.clone());
    clock.set(500_000, true);
    let _ = release_tx.send(());
    let frame = renderer
        .wait_for_request(&recovered, Duration::from_secs(2))
        .ok_or("new epoch frame after stale lookahead error")?;
    assert_eq!(frame.pts_us, 500_000);
    assert!(renderer.current_error().is_none());
    {
        let recorded = transitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            *recorded,
            vec![true],
            "stale error must not release active foreground pacing or record a failure"
        );
    }
    drop(renderer);
    let recorded = transitions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(recorded.last().copied(), Some(false));
    Ok(())
}

type BlockGate = Arc<(Mutex<bool>, Condvar)>;

fn spawn_blocking_ring_renderer(
    clock_trait: Arc<dyn MasterClock>,
    gate: &BlockGate,
    started: &BlockGate,
    fail: &Arc<AtomicBool>,
) -> Result<(PreviewRenderer<RingTestImage>, Arc<AtomicUsize>), Box<dyn std::error::Error>> {
    let calls = Arc::new(AtomicUsize::new(0));
    let gate_worker = Arc::clone(gate);
    let started_worker = Arc::clone(started);
    let fail_worker = Arc::clone(fail);
    let calls_worker = Arc::clone(&calls);
    let renderer = PreviewRenderer::spawn_with_config(
        move |request: &PreviewRequest| {
            let call = calls_worker.fetch_add(1, Ordering::AcqRel);
            if call >= 2 {
                let (lock, ready) = &*started_worker;
                *lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                ready.notify_all();
                let (lock, ready) = &*gate_worker;
                let mut blocked = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while !*blocked {
                    blocked = ready
                        .wait(blocked)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                if fail_worker.load(Ordering::Acquire) {
                    return Err(RenderError::Validation("injected".to_owned()));
                }
            }
            Ok(RingTestImage {
                width: request.render_dimensions().0,
                height: request.render_dimensions().1,
                slot: call % 4,
            })
        },
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(40),
        },
    )?;
    Ok((renderer, calls))
}

fn wait_ring_render_started(started: &BlockGate) {
    let (lock, ready) = &**started;
    let mut state = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !*state {
        state = ready
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

fn release_ring_gate(gate: &BlockGate) {
    let (lock, ready) = &**gate;
    *lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    ready.notify_all();
}

#[test]
fn ring_image_keeps_two_ready_frames_during_blocked_render()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let gate: BlockGate = Arc::new((Mutex::new(false), Condvar::new()));
    let started: BlockGate = Arc::new((Mutex::new(false), Condvar::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let (renderer, _calls) = spawn_blocking_ring_renderer(clock_trait, &gate, &started, &fail)?;
    let initial = request(&project, 0, PreviewScale::Full);
    renderer.request(initial);
    if renderer.wait_rendered(2, Duration::from_secs(2)).is_none() {
        return Err("current + lookahead ring frames did not publish".into());
    }
    {
        let state = renderer
            .shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(state.frames.len(), 2);
    }
    // Advance playback so the worker starts a third render and blocks inside the closure.
    fail.store(true, Ordering::Release);
    clock.set(100_000, true);
    renderer.wake();
    wait_ring_render_started(&started);
    {
        let state = renderer
            .shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            state.frames.len(),
            2,
            "blocked render must not evict ready frames before publishing"
        );
    }
    fail.store(false, Ordering::Release);
    release_ring_gate(&gate);
    drop(renderer);
    Ok(())
}

#[test]
fn ring_image_preserves_ready_frames_on_render_error() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let gate: BlockGate = Arc::new((Mutex::new(false), Condvar::new()));
    let started: BlockGate = Arc::new((Mutex::new(false), Condvar::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let (renderer, _calls) = spawn_blocking_ring_renderer(clock_trait, &gate, &started, &fail)?;
    let initial = request(&project, 0, PreviewScale::Full);
    renderer.request(initial);
    if renderer.wait_rendered(2, Duration::from_secs(2)).is_none() {
        return Err("current + lookahead ring frames did not publish".into());
    }
    fail.store(true, Ordering::Release);
    clock.set(100_000, true);
    renderer.wake();
    wait_ring_render_started(&started);
    release_ring_gate(&gate);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if renderer
            .last_error()
            .as_deref()
            .is_some_and(|error| error.contains("injected"))
        {
            break;
        }
        if deadline.expired() {
            return Err("injected render error was not reported".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    let state = renderer
        .shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        state.frames.len(),
        2,
        "failed render must preserve previously ready frames"
    );
    Ok(())
}

#[test]
fn dropping_gpu_preview_renderer_wakes_slot_waiter_and_exits()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    let mut project = project_with_canvas(8, 8);
    let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("wait"),
        0,
        1_000_000,
    )));
    project.push_track(track);
    let snapshot = Arc::new(ProjectSnapshot::new(1, project));
    let renderer = PreviewRenderer::spawn_gpu(
        &gpu,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let mut held = Vec::new();
    for playhead in [0_i64, 40_000, 80_000, 120_000] {
        let req = request(&snapshot, playhead, PreviewScale::Full);
        renderer.request(req.clone());
        let frame = renderer
            .wait_for_request(&req, Duration::from_secs(5))
            .ok_or("held GPU preview frame")?;
        held.push(frame);
    }
    // All four slots are leased; the next request blocks in acquire_slot.
    let blocked = request(&snapshot, 160_000, PreviewScale::Full);
    renderer.request(blocked);
    crate::test_support::pause(Duration::from_millis(20));
    let (tx, rx) = std::sync::mpsc::channel();
    let joiner = std::thread::spawn(move || {
        drop(renderer);
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(3))
        .map_err(|_| "dropping preview renderer hung while waiting for slots")?;
    joiner.join().map_err(|_| "preview drop thread panicked")?;
    drop(held);
    Ok(())
}

#[test]
fn forward_prefetch_requires_active_forward_playback() {
    use super::super::prefetch_forward;
    let clock = TestClock::new(0, false);
    assert!(!prefetch_forward(false, None));
    assert!(!prefetch_forward(false, Some(&clock)));
    clock.set(0, true);
    assert!(prefetch_forward(false, Some(&clock)));
    assert!(!prefetch_forward(true, Some(&clock)));
    clock.set_with_speed(0, true, -1, 1);
    assert!(!prefetch_forward(false, Some(&clock)));
}

#[test]
fn paused_seek_preempts_prefetch_without_switching_to_keyframes() {
    use super::super::PreviewFrameProvider;
    use kerframe_media::{MediaDecodeMode, MediaPriority, MediaRequest, MediaScheduler};
    let scheduler = MediaScheduler::new();
    let mut provider = PreviewFrameProvider {
        scheduler: &scheduler,
        playing: false,
        interactive_scrub: false,
    };
    let asset = Asset::new(
        AssetId::from("a"),
        AssetKind::Video,
        "a.mp4",
        "",
        AssetMetadata::default(),
    );
    let frame = FrameRequest::new(&asset, 100_000);
    let (priority, mode) = provider.policy();
    assert_eq!(
        (priority, mode),
        (MediaPriority::ScrubCurrent, MediaDecodeMode::Exact)
    );
    assert!(MediaRequest::from_frame_request(&frame, priority, mode).latest_wins);
    provider.playing = true;
    let (priority, mode) = provider.policy();
    assert_eq!(
        (priority, mode),
        (MediaPriority::PlaybackCurrent, MediaDecodeMode::Exact)
    );
    assert!(!MediaRequest::from_frame_request(&frame, priority, mode).latest_wins);
}

#[test]
fn changing_display_rate_retargets_the_next_frame_at_a_fixed_clock()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(120, 1);
    let project = snapshot(project);
    let (tx, rx) = std::sync::mpsc::channel();
    let renderer = PreviewRenderer::spawn_with_config(
        move |request: &PreviewRequest| {
            let _ = tx.send(request.playhead_us);
            raster(request)
        },
        PreviewRendererConfig {
            clock: Some(Arc::new(TestClock::new(6_000, true))),
            vsync_interval: Duration::ZERO,
        },
    )?;
    let timeout = Duration::from_secs(2);

    renderer.request(request(&project, 0, PreviewScale::Full));

    assert_eq!(rx.recv_timeout(timeout)?, 0);
    assert_eq!(rx.recv_timeout(timeout)?, 16_667);

    renderer.set_vsync_interval(Duration::from_nanos(2_777_778));

    assert_eq!(rx.recv_timeout(timeout)?, 8_333);
    assert_eq!(renderer.vsync_interval(), Duration::from_nanos(2_777_778));

    Ok(())
}
