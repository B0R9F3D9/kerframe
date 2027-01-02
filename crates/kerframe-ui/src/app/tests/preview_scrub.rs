use super::*;
use crate::app::EditorOptions;
use crate::test_support::pause;
use kerframe_core::settings::{HardwareSettings, PreviewScale as CorePreviewScale};
use kerframe_core::{
    CanvasSettings, Clip, ClipId, Rational, TextClipData, Track, TrackId, TrackKind,
};

#[test]
fn deferred_preview_ready_uses_current_snapshot_and_playhead_without_gpu_workers()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("title"),
        0,
        2_000_000,
    )));
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    // Arithmetic tests construct App without starting background GPU/audio workers.
    assert!(app.preview.is_none());
    assert!(!app.transport().has_playback());
    // Edit and seek while initialization is still pending.
    app.apply_transaction(Transaction::new(
        "add lane",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio"),
        }],
    ))?;
    let _ = app.update(Message::Seek(500_000));
    let current_snapshot = app.snapshot();
    let current_revision = current_snapshot.revision();
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_session::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    let preview_for_wait = Arc::clone(&renderer);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);
    assert!(app.preview.is_some());
    let expected = kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&current_snapshot),
        playhead_us: 500_000,
        preview_scale: app.preview_scale(),
        viewport_width: app.snapshot().project().canvas.width,
        viewport_height: app.snapshot().project().canvas.height,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let frame = preview_for_wait
        .wait_for_request(&expected, Duration::from_secs(2))
        .ok_or("deferred preview request with current snapshot/playhead")?;
    assert_eq!(frame.pts_us, 500_000);
    assert_eq!(current_snapshot.revision(), current_revision);
    Ok(())
}

#[test]
fn seek_single_click_is_exact_and_series_uses_single_debounce_downscale()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.clips.push(text_clip("title", 0, 5_000_000));
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_session::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    let backend = test_preview_backend(&renderer);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(backend));
    let _ = app.update(Message::PreviewInitialized);

    // A single isolated click renders the exact selected scale immediately.
    let _ = app.update(Message::Seek(1_000_000));
    assert!(!app.preview_controller.is_interactive_scrub());
    let exact_request = kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: app.transport().playhead_us(),
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let exact_frame = renderer
        .wait_for_request(&exact_request, Duration::from_secs(2))
        .ok_or("single click exact preview frame")?;
    assert_eq!(exact_frame.dimensions(), (64, 36));

    // A rapid series enters interactive scrub with downscaled preview requests.
    let first_generation = app.preview_controller.scrub_generation();
    let _ = app.update(Message::Seek(2_000_000));
    let second_generation = app.preview_controller.scrub_generation();
    assert_ne!(first_generation, second_generation);
    assert!(app.preview_controller.is_interactive_scrub());
    let scrub_request = kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: app.transport().playhead_us(),
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: true,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let scrub_frame = renderer
        .wait_for_request(&scrub_request, Duration::from_secs(2))
        .ok_or("interactive scrub preview frame")?;
    assert_eq!(
        scrub_frame.dimensions(),
        (16, 9),
        "Full scrubbing must downscale to Quarter resolution"
    );

    // A further rapid seek reschedules the single debounce timer and invalidates the old one.
    let _ = app.update(Message::Seek(2_500_000));
    let latest_generation = app.preview_controller.scrub_generation();
    assert_ne!(second_generation, latest_generation);
    assert!(app.preview_controller.has_pending_scrub_debounce());
    let final_request = kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: app.transport().playhead_us(),
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let final_frame = renderer
        .wait_for_request(&final_request, Duration::from_secs(2))
        .ok_or("final full-quality preview frame")?;
    assert_eq!(final_frame.dimensions(), (64, 36));
    assert_ne!(scrub_frame.root_node_hash, final_frame.root_node_hash);
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    Ok(())
}

#[test]
fn preview_controller_debounce_runs_without_app_messages_and_cancels_on_reset()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.clips.push(text_clip("title", 0, 5_000_000));
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_session::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);

    let _ = app.update(Message::Seek(1_000_000));
    let _ = app.update(Message::Seek(1_100_000));
    let stale_generation = app.preview_controller.scrub_generation();
    let _ = app.update(Message::Seek(1_250_000));
    assert_ne!(
        stale_generation,
        app.preview_controller.scrub_generation(),
        "new movement invalidates the previous timer generation"
    );
    assert!(app.preview_controller.has_pending_scrub_debounce());
    let final_request = kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: 1_250_000,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    assert!(
        renderer
            .wait_for_request(&final_request, Duration::from_secs(2))
            .is_some(),
        "the controller timer must submit the final exact frame without an App message"
    );
    assert!(!app.preview_controller.has_pending_scrub_debounce());

    // Cancelling a pending debounce leaves no timer and no late exact request.
    let _ = app.update(Message::Seek(2_000_000));
    let _ = app.update(Message::Seek(2_100_000));
    assert!(app.preview_controller.has_pending_scrub_debounce());
    let interactive_request = kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: 2_100_000,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: true,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    assert!(
        renderer
            .wait_for_request(&interactive_request, Duration::from_secs(2))
            .is_some(),
        "interactive downscaled frame is ready before cancellation"
    );
    app.preview_controller.reset_scrub();
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    assert!(!app.preview_controller.is_interactive_scrub());
    let rendered_before = renderer.rendered_count();
    pause(SCRUB_DEBOUNCE + Duration::from_millis(20));
    assert_eq!(
        renderer.rendered_count(),
        rendered_before,
        "cancelled timer must not render a stale final frame"
    );
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    Ok(())
}

#[test]
fn transitions_cancel_scrub_and_pending_debounce_including_immediate_play()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.clips.push(text_clip("title", 0, 5_000_000));
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_session::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);

    let enter_scrub = |app: &mut App| {
        app.preview_controller.reset_scrub();
        let _ = app.update(Message::Seek(1_000_000));
        let _ = app.update(Message::Seek(1_100_000));
        assert!(app.preview_controller.is_interactive_scrub());
        assert!(app.preview_controller.has_pending_scrub_debounce());
    };

    // Immediate Play cancels scrub and the pending debounce, rendering exact playback.
    enter_scrub(&mut app);
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    let _ = app.update(Message::TogglePlayback);

    // StepFrame cancels scrub.
    enter_scrub(&mut app);
    let _ = app.update(Message::StepFrame(1));
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());

    // Scale change cancels scrub and uses the new exact scale.
    enter_scrub(&mut app);
    let _ = app.update(Message::SetPreviewScale(PreviewScale::Half));
    assert!(!app.preview_controller.is_interactive_scrub());
    assert_eq!(app.preview_scale(), PreviewScale::Half);
    assert!(!app.preview_controller.has_pending_scrub_debounce());

    // Undo/Redo and MoveClip/engine changes cancel scrub.
    let _ = app.apply_transaction(Transaction::new(
        "add track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t2"), TrackKind::Video, "Video"),
        }],
    ))?;
    enter_scrub(&mut app);
    let _ = app.update(Message::Undo);
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    enter_scrub(&mut app);
    let _ = app.update(Message::Redo);
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());

    // A cancelled scrub leaves no timer behind.
    enter_scrub(&mut app);
    let _ = app.update(Message::TogglePlayback);
    let _ = app.update(Message::TogglePlayback);
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    assert!(!app.preview_controller.is_interactive_scrub());
    Ok(())
}

#[test]
fn drag_preview_override_survives_scrub_and_final_debounce()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(&mut project, "t1", &[("a", 1_000_000, 2_000_000)]);
    push_text_track(&mut project, "t2", &[]);
    let mut app = test_app_with_project(project)?;
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_session::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);
    app.timeline_tool = TimelineTool::Move;
    let placement = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("a"),
        source_start: 1_000_000,
        target_track_id: TrackId::from("t2"),
        timeline_start: 2_200_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let snapshot = app.snapshot();
    let token = app.preview_controller.begin_interactive_edit(
        InteractiveEditKind::MoveClip,
        snapshot.identity(),
        snapshot.revision(),
    );
    app.preview_controller
        .move_preview(token, Some(placement.clone()));
    app.preview_controller.reset_scrub();
    let _ = app.update(Message::Seek(1_500_000));
    let _ = app.update(Message::Seek(1_600_000));
    assert!(app.preview_controller.is_interactive_scrub());
    let scrub_request = app.preview_request();
    assert_eq!(scrub_request.preview_override, Some(placement.clone()));
    assert!(scrub_request.interactive_scrub);
    let final_request = kerframe_session::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: 1_600_000,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: Some(placement),
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    assert!(
        renderer
            .wait_for_request(&final_request, Duration::from_secs(2))
            .is_some(),
        "final debounce request must preserve the transient override"
    );
    assert!(!app.preview_request().interactive_scrub);
    app.preview_controller.finish_move_edit(token, true);
    Ok(())
}

fn app_with_scrub_settings(hardware: HardwareSettings) -> Result<App, Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.push_clip(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("title"),
        0,
        5_000_000,
    ));
    project.push_track(track);
    let settings = Settings {
        hardware,
        ..Settings::default()
    };
    App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        settings,
        ThemeRegistry::builtin(),
    )
    .map_err(Into::into)
}

#[test]
fn hardware_scrub_settings_configure_controller_and_gate_downscale_flag()
-> Result<(), Box<dyn std::error::Error>> {
    let hardware = HardwareSettings {
        scrub_downscale_enabled: false,
        scrub_debounce_ms: 125,
        scrub_min_scale: CorePreviewScale::Half,
        ..HardwareSettings::default()
    };
    let app = app_with_scrub_settings(hardware)?;
    assert!(!app.preview_controller.scrub_downscale_enabled());
    assert_eq!(
        app.preview_controller.scrub_debounce(),
        Duration::from_millis(125)
    );
    assert_eq!(app.preview_controller.scrub_min_scale(), PreviewScale::Half);

    // With downscale disabled a rapid programmatic seek series submits exact frames
    // immediately, without arming the debounce timer or lowering resolution.
    app.preview_controller.programmatic_seek(1_000_000);
    app.preview_controller.programmatic_seek(1_100_000);
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    assert!(!app.preview_controller.is_interactive_scrub());
    let request = app.preview_controller.current_request();
    assert!(!request.interactive_scrub);
    assert_eq!(request.scrub_min_scale, PreviewScale::Half);
    assert_eq!(request.effective_scale(), request.preview_scale);
    app.preview_controller.finish_scrub_exact();
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    Ok(())
}

#[test]
fn enabled_scrub_settings_keep_interactive_request_and_custom_debounce()
-> Result<(), Box<dyn std::error::Error>> {
    let hardware = HardwareSettings {
        scrub_downscale_enabled: true,
        scrub_debounce_ms: 80,
        scrub_min_scale: CorePreviewScale::Quarter,
        ..HardwareSettings::default()
    };
    let app = app_with_scrub_settings(hardware)?;
    assert!(app.preview_controller.scrub_downscale_enabled());
    assert_eq!(
        app.preview_controller.scrub_debounce(),
        Duration::from_millis(80)
    );
    assert_eq!(
        app.preview_controller.scrub_min_scale(),
        PreviewScale::Quarter
    );
    // `App::from_settings` boot wiring also carries the configured scrub values.
    let settings = Settings {
        hardware: HardwareSettings {
            scrub_debounce_ms: 90,
            scrub_min_scale: CorePreviewScale::Half,
            ..HardwareSettings::default()
        },
        ..Settings::default()
    };
    let booted = App::from_settings(settings, ThemeRegistry::builtin());
    assert_eq!(
        booted.preview_controller.scrub_debounce(),
        Duration::from_millis(90)
    );
    assert_eq!(
        booted.preview_controller.scrub_min_scale(),
        PreviewScale::Half
    );
    Ok(())
}
