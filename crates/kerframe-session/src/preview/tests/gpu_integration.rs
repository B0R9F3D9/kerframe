//! GPU preview worker integration tests on the shared `GpuContext`.

use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::{
    ClockSample, MasterClock, PreviewRenderer, PreviewRendererConfig, PreviewRequest, PreviewScale,
};
use kerframe_core::settings::{HardwareSettings, ThreadLimit};
use kerframe_core::{
    CanvasSettings, Clip, ClipId, Project, ProjectSnapshot, Rational, Track, TrackId, TrackKind,
};
use kerframe_render::GpuContext;

#[test]
fn spawn_gpu_activity_idle_and_error_do_not_block_background_jobs()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let mut project = Project::new(CanvasSettings {
        width: 32,
        height: 18,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        kerframe_core::TextClipData::plain("pacing"),
        0,
        1_000_000,
    )));
    project.push_track(track);
    let snapshot = Arc::new(ProjectSnapshot::new(1, project));
    let renderer = PreviewRenderer::spawn_gpu(
        &context,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let req = PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        playhead_us: 0,
        preview_scale: PreviewScale::Full,
        viewport_width: 32,
        viewport_height: 18,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    renderer.request(req);
    if renderer.wait_rendered(1, Duration::from_secs(5)).is_none() {
        return Err("spawn_gpu did not render initial frame".into());
    }
    let (tx, rx) = mpsc::channel();
    let job_context = Arc::clone(&context);
    let handle = std::thread::spawn(move || {
        job_context.run_background_job(|| {
            let _ = tx.send(());
        })
    });
    rx.recv_timeout(Duration::from_secs(2))
        .map_err(|_| "idle preview blocked background job")?;
    assert_eq!(handle.join().map_err(|_| "job panicked")?, Some(()));

    // Invalid preview target causes a render error; activity must return to idle and
    // background jobs must not be left waiting on a credit.
    let invalid_snapshot = Arc::new(ProjectSnapshot::new(
        2,
        Project::new(CanvasSettings {
            width: 0,
            height: 0,
            ..CanvasSettings::default()
        }),
    ));
    let bad_req = PreviewRequest {
        snapshot: invalid_snapshot,
        playhead_us: 0,
        preview_scale: PreviewScale::Full,
        viewport_width: 32,
        viewport_height: 18,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    renderer.request(bad_req);
    let deadline = crate::test_support::deadline(Duration::from_secs(3));
    while renderer.current_error().is_none() {
        if deadline.expired() {
            return Err("invalid preview request did not fail".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    let (tx, rx) = mpsc::channel();
    let job_context = Arc::clone(&context);
    let handle = std::thread::spawn(move || {
        job_context.run_background_job(|| {
            let _ = tx.send(());
        })
    });
    rx.recv_timeout(Duration::from_secs(2))
        .map_err(|_| "failed preview left background job blocked")?;
    assert_eq!(handle.join().map_err(|_| "job panicked")?, Some(()));
    drop(renderer);
    Ok(())
}

struct ManualPreviewClock {
    playhead: std::sync::atomic::AtomicI64,
    playing: std::sync::atomic::AtomicBool,
}

impl ManualPreviewClock {
    fn new(playhead_us: i64, playing: bool) -> Self {
        Self {
            playhead: std::sync::atomic::AtomicI64::new(playhead_us),
            playing: std::sync::atomic::AtomicBool::new(playing),
        }
    }

    fn set(&self, playhead_us: i64, playing: bool) {
        self.playhead.store(playhead_us, Ordering::Release);
        self.playing.store(playing, Ordering::Release);
    }
}

impl MasterClock for ManualPreviewClock {
    fn snapshot(&self) -> Option<ClockSample> {
        Some(ClockSample {
            playhead_us: self.playhead.load(Ordering::Acquire),
            playing: self.playing.load(Ordering::Acquire),
            speed_num: 1,
            speed_den: 1,
        })
    }
}

fn pacing_test_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        width: 32,
        height: 18,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        kerframe_core::TextClipData::plain("pacing"),
        0,
        2_000_000,
    )));
    project.push_track(track);
    project
}

fn pacing_request(snapshot: Arc<ProjectSnapshot>, playhead_us: i64) -> PreviewRequest {
    PreviewRequest {
        snapshot,
        playhead_us,
        preview_scale: PreviewScale::Full,
        viewport_width: 32,
        viewport_height: 18,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    }
}

fn spawn_pacing_gpu_renderer(
    context: &Arc<GpuContext>,
    clock: Arc<ManualPreviewClock>,
) -> Result<PreviewRenderer, Box<dyn std::error::Error>> {
    let clock_trait: Arc<dyn MasterClock> = clock;
    Ok(PreviewRenderer::spawn_gpu(
        context,
        None,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(40),
        },
    )?)
}

#[test]
fn preview_worker_credits_background_job_once_per_rendered_frame()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let valid = Arc::new(ProjectSnapshot::new(1, pacing_test_project()));
    let clock = Arc::new(ManualPreviewClock::new(0, true));
    let renderer = spawn_pacing_gpu_renderer(&context, Arc::clone(&clock))?;
    renderer.request(pacing_request(Arc::clone(&valid), 0));
    if renderer.wait_rendered(2, Duration::from_secs(5)).is_none() {
        return Err("initial playback current+lookahead frames did not render".into());
    }
    let (active, credit) = context.background_pacing_state();
    assert!(active, "active playback must hold foreground pacing");
    assert!(
        credit,
        "a successful preview submission credits one background job"
    );

    // One foreground submission grants one job; the boolean credit does not accumulate.
    assert_eq!(context.run_background_job(|| 1), Some(1));
    let (active, credit) = context.background_pacing_state();
    assert!(active);
    assert!(!credit, "the consumed credit must be cleared");
    let (blocked_tx, blocked_rx) = mpsc::channel();
    let job_context = Arc::clone(&context);
    let blocked_job = std::thread::spawn(move || {
        job_context.run_background_job(|| {
            let _ = blocked_tx.send(1);
        })
    });
    assert!(
        blocked_rx.recv_timeout(Duration::from_millis(60)).is_err(),
        "active playback without new GPU submits must not grant extra credits"
    );

    // Next foreground frame completes and unblocks exactly that pending background job.
    clock.set(100_000, true);
    renderer.wake();
    blocked_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "next foreground preview frame did not grant a credit")?;
    assert_eq!(
        blocked_job.join().map_err(|_| "blocked job panicked")?,
        Some(())
    );
    // Wait for the lookahead submission of this clock sample so its credit is settled.
    if renderer.wait_rendered(4, Duration::from_secs(5)).is_none() {
        return Err("playback lookahead after clock advance did not render".into());
    }
    // On a fast backend frame #4 can coalesce its boolean credit with #3 before the
    // blocked job wakes, so only consume a credit that is actually still pending.
    let (active, credit) = context.background_pacing_state();
    assert!(active);
    if credit {
        assert_eq!(context.run_background_job(|| 2), Some(2));
    }
    // Verify another job blocks once no rendered-frame credit remains.
    let (blocked_tx, blocked_rx) = mpsc::channel();
    let job_context = Arc::clone(&context);
    let blocked_job = std::thread::spawn(move || {
        job_context.run_background_job(|| {
            let _ = blocked_tx.send(2);
        })
    });
    assert!(
        blocked_rx.recv_timeout(Duration::from_millis(60)).is_err(),
        "settled playback must block background jobs without a new foreground frame"
    );
    drop(renderer);
    context.close();
    let _ = blocked_job.join();
    Ok(())
}

#[test]
fn preview_worker_error_releases_activity_without_credit() -> Result<(), Box<dyn std::error::Error>>
{
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let valid = Arc::new(ProjectSnapshot::new(1, pacing_test_project()));
    let invalid = Arc::new(ProjectSnapshot::new(
        2,
        Project::new(CanvasSettings {
            width: 0,
            height: 0,
            ..CanvasSettings::default()
        }),
    ));
    let clock = Arc::new(ManualPreviewClock::new(0, true));
    let renderer = spawn_pacing_gpu_renderer(&context, Arc::clone(&clock))?;
    renderer.request(pacing_request(Arc::clone(&valid), 0));
    if renderer.wait_rendered(2, Duration::from_secs(5)).is_none() {
        return Err("initial playback current+lookahead frames did not render".into());
    }
    assert_eq!(context.run_background_job(|| 1), Some(1));

    let (blocked_tx, blocked_rx) = mpsc::channel();
    let job_context = Arc::clone(&context);
    let blocked_job = std::thread::spawn(move || {
        job_context.run_background_job(|| {
            let _ = blocked_tx.send(1);
        })
    });
    assert!(
        blocked_rx.recv_timeout(Duration::from_millis(60)).is_err(),
        "active playback without new GPU submits must not grant extra credits"
    );

    // A failed foreground render releases background waiters without granting credit.
    let rendered_before_error = renderer.rendered_count();
    clock.set(100_000, false);
    renderer.request(pacing_request(Arc::clone(&invalid), 100_000));
    blocked_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "preview render error left background job blocked")?;
    assert_eq!(
        blocked_job.join().map_err(|_| "blocked job panicked")?,
        Some(())
    );
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while renderer.current_error().is_none() {
        if deadline.expired() {
            return Err("invalid preview request did not surface an error".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while context.background_pacing_state().0 {
        if deadline.expired() {
            return Err("worker error did not release foreground activity".into());
        }
        crate::test_support::pause(Duration::from_millis(1));
    }
    let (active, credit) = context.background_pacing_state();
    assert!(!active, "worker error must release foreground activity");
    assert!(!credit, "failed foreground render must not grant credit");
    assert_eq!(renderer.rendered_count(), rendered_before_error);
    Ok(())
}

#[test]
fn preview_worker_recovered_playback_restores_pacing_and_drop_releases()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let valid = Arc::new(ProjectSnapshot::new(1, pacing_test_project()));
    let invalid = Arc::new(ProjectSnapshot::new(
        2,
        Project::new(CanvasSettings {
            width: 0,
            height: 0,
            ..CanvasSettings::default()
        }),
    ));
    let recovered = Arc::new(ProjectSnapshot::new(3, pacing_test_project()));
    let clock = Arc::new(ManualPreviewClock::new(0, true));
    let renderer = spawn_pacing_gpu_renderer(&context, Arc::clone(&clock))?;
    renderer.request(pacing_request(Arc::clone(&valid), 0));
    if renderer.wait_rendered(2, Duration::from_secs(5)).is_none() {
        return Err("initial playback current+lookahead frames did not render".into());
    }
    let rendered_before_error = renderer.rendered_count();
    clock.set(100_000, false);
    renderer.request(pacing_request(Arc::clone(&invalid), 100_000));
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while renderer.current_error().is_none() || context.background_pacing_state().0 {
        if deadline.expired() {
            return Err("invalid preview request did not surface an error".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }

    // A subsequent valid request restores active playback pacing and credits one job.
    clock.set(100_000, true);
    renderer.request(pacing_request(Arc::clone(&recovered), 100_000));
    if renderer
        .wait_rendered(rendered_before_error + 2, Duration::from_secs(5))
        .is_none()
    {
        return Err("recovered playback frames did not render".into());
    }
    let (active, credit) = context.background_pacing_state();
    assert!(
        active,
        "valid playback after an error must restore foreground activity"
    );
    assert!(credit);
    assert_eq!(context.run_background_job(|| 3), Some(3));
    let (blocked_tx, blocked_rx) = mpsc::channel();
    let job_context = Arc::clone(&context);
    let blocked_job = std::thread::spawn(move || {
        job_context.run_background_job(|| {
            let _ = blocked_tx.send(3);
        })
    });
    assert!(
        blocked_rx.recv_timeout(Duration::from_millis(60)).is_err(),
        "recovered playback must pace background jobs again"
    );
    clock.set(200_000, true);
    renderer.wake();
    blocked_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "recovered playback frame did not grant a credit")?;
    assert_eq!(
        blocked_job.join().map_err(|_| "blocked job panicked")?,
        Some(())
    );
    drop(renderer);
    let (active, credit) = context.background_pacing_state();
    assert!(!active, "dropping the preview worker releases activity");
    assert!(!credit);
    Ok(())
}

#[test]
fn preview_backend_update_hardware_rebuilds_worker_scheduler_without_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let project = Project::new(CanvasSettings {
        width: 16,
        height: 8,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let snapshot = Arc::new(ProjectSnapshot::new(1, project));
    let renderer = PreviewRenderer::spawn_gpu_with_resources(
        &context,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
        HardwareSettings::default(),
    )?;
    let request = PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        playhead_us: 0,
        preview_scale: PreviewScale::Full,
        viewport_width: 16,
        viewport_height: 8,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    renderer.request(request.clone());
    if renderer.wait_rendered(1, Duration::from_secs(5)).is_none() {
        return Err("initial preview did not render".into());
    }
    renderer.update_hardware(HardwareSettings {
        cpu_decode_threads: ThreadLimit::Manual(2),
        ..HardwareSettings::default()
    });
    let mut second = request;
    second.snapshot = Arc::new(ProjectSnapshot::new(2, snapshot.project().clone()));
    second.playhead_us = 1;
    renderer.request(second);
    if renderer.wait_rendered(2, Duration::from_secs(5)).is_none() {
        return Err("preview did not render after hardware update".into());
    }
    Ok(())
}
