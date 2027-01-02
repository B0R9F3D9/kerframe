use super::*;
use crate::test_support::pause;

#[test]
fn editor_options_connect_engine_transport_scales_and_reset_on_seek()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    let mut overlay = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    overlay.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("title"),
        0,
        2_000_000,
    )));
    project.push_track(overlay);
    let mut app = test_app_with_project(project)?;
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
    assert!(!app.transport().has_playback());
    assert!(
        app.transport()
            .status_text()
            .contains("test audio disabled")
    );
    let outcome = app.apply_transaction(Transaction::new(
        "add audio lane",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio 1"),
        }],
    ))?;
    assert_eq!(outcome.revision, 1);
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.transport().end_us(), 2_000_000);
    let rejected = app.apply_transaction(Transaction::new(
        "empty transaction",
        EditSource::Human,
        Vec::new(),
    ));
    assert!(rejected.is_err());
    assert_eq!(app.snapshot().revision(), 1);

    let _ = app.update(Message::SetPreviewScale(PreviewScale::Half));
    assert_eq!(app.preview_scale(), PreviewScale::Half);
    assert_eq!(scale_label(app.preview_scale()), "1/2");
    let _ = app.update(Message::SetPreviewScale(PreviewScale::Quarter));
    assert_eq!(app.preview_scale(), PreviewScale::Quarter);
    let _ = app.update(Message::Seek(750_000));
    assert_eq!(app.transport().playhead_us(), 750_000);
    let _ = app.update(Message::StepFrame(1));
    assert_eq!(app.transport().playhead_us(), 766_667);
    assert!(!app.transport().is_playing());
    Ok(())
}

#[test]
fn step_frame_walks_rounded_boundaries_in_both_directions() -> Result<(), Box<dyn std::error::Error>>
{
    for fps in [
        Rational::new(30, 1),
        Rational::new(60, 1),
        Rational::new(30_000, 1_001),
    ] {
        let mut project = Project::new(CanvasSettings {
            fps,
            ..CanvasSettings::default()
        });
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            TextClipData::plain("title"),
            0,
            5_000_000,
        )));
        project.push_track(track);
        let mut app = test_app_with_project(project)?;
        let _ = app.update(Message::Seek(fps.frame_to_us_round(5)));
        assert_eq!(app.transport().playhead_us(), fps.frame_to_us_round(5));
        for frame in 6..=60 {
            let _ = app.update(Message::StepFrame(1));
            assert_eq!(
                app.transport().playhead_us(),
                fps.frame_to_us_round(frame),
                "fps={fps:?} forward frame={frame}"
            );
        }
        for frame in (5..60).rev() {
            let _ = app.update(Message::StepFrame(-1));
            assert_eq!(
                app.transport().playhead_us(),
                fps.frame_to_us_round(frame),
                "fps={fps:?} backward frame={frame}"
            );
        }
        let _ = app.update(Message::Seek(0));
        for frame in 1..=60 {
            let _ = app.update(Message::StepFrame(1));
            assert_eq!(
                app.transport().playhead_us(),
                fps.frame_to_us_round(frame),
                "fps={fps:?} from zero frame={frame}"
            );
        }
        for _ in 0..3 {
            let _ = app.update(Message::StepFrame(-1));
        }
        assert_eq!(app.transport().playhead_us(), fps.frame_to_us_round(57));
        let _ = app.update(Message::Seek(0));
        let _ = app.update(Message::StepFrame(-1));
        assert_eq!(app.transport().playhead_us(), 0);
    }
    Ok(())
}

#[test]
fn recovery_snapshot_slot_tracks_apply_undo_redo_and_project_load_revisions()
-> Result<(), Box<dyn std::error::Error>> {
    let slot: Arc<ArcSwapOption<ProjectSnapshot>> = Arc::new(ArcSwapOption::empty());
    let mut app = App::try_from_editor_options_with_init(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
        None,
        Some(Arc::clone(&slot)),
    )?;
    let initial = slot.load_full().ok_or("initial recovery snapshot")?;
    assert_eq!(initial.revision(), 0);
    let outcome = app.apply_transaction(Transaction::new(
        "add recovery track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("recovery"), TrackKind::Video, "Recovery"),
        }],
    ))?;
    let after_apply = slot.load_full().ok_or("apply recovery snapshot")?;
    assert_eq!(after_apply.revision(), outcome.revision);
    assert_eq!(after_apply.revision(), 1);
    assert_eq!(after_apply.project().timeline.tracks.len(), 1);
    let undone = app.undo()?;
    let after_undo = slot.load_full().ok_or("undo recovery snapshot")?;
    assert_eq!(after_undo.revision(), undone.revision);
    assert_eq!(after_undo.revision(), 2);
    assert!(after_undo.project().timeline.tracks.is_empty());
    let redone = app.redo()?;
    let after_redo = slot.load_full().ok_or("redo recovery snapshot")?;
    assert_eq!(after_redo.revision(), redone.revision);
    assert_eq!(after_redo.revision(), 3);
    assert_eq!(after_redo.project().timeline.tracks.len(), 1);
    let mut replacement = Project::new(CanvasSettings::default());
    replacement.metadata.name = "replacement".to_owned();
    let loaded = app.load_project(replacement)?;
    let after_load = slot.load_full().ok_or("load recovery snapshot")?;
    assert_eq!(after_load.revision(), loaded.revision());
    assert_eq!(after_load.project().metadata.name, "replacement");
    Ok(())
}

#[test]
fn device_lost_message_invokes_composition_handler_once_and_acknowledges_monitor()
-> Result<(), Box<dyn std::error::Error>> {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_handler = Arc::clone(&calls);
    let handler: DeviceLostHandler = Arc::new(move |info| {
        if let Ok(mut calls) = calls_handler.lock() {
            calls.push(info.clone());
        }
    });
    let monitor = Arc::new(DeviceLostMonitor::new());
    let mut app = App::try_from_editor_options_with_runtime(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
        None,
        None,
        Arc::new(GpuContextSlot::new()),
        Arc::clone(&monitor),
        Some(handler),
    )?;
    let info = DeviceLostInfo {
        reason: "Lost".to_owned(),
        message: "simulated UI GPU loss".to_owned(),
    };
    monitor.report(info.reason.clone(), info.message.clone());
    let pending = monitor.pending().ok_or("monitor stored device lost")?;
    assert_eq!(pending, info);
    let _task = app.update(Message::DeviceLost(pending.clone()));
    assert!(
        monitor.pending().is_none(),
        "UI must acknowledge the report"
    );
    // Duplicate messages/callbacks for the same loss never invoke the handler twice.
    let _task = app.update(Message::DeviceLost(pending));
    let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
    assert_eq!(calls.as_slice(), &[info]);
    assert!(
        app.preview_error()
            .is_some_and(|error| error.contains("simulated UI GPU loss"))
    );
    Ok(())
}

#[tokio::test]
async fn device_lost_subscription_yields_once_until_acknowledged_and_keeps_late_subscriber()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::futures::StreamExt;
    let monitor = Arc::new(DeviceLostMonitor::new());
    let key = DeviceLostSubscriptionKey(Arc::clone(&monitor));
    let mut stream = device_lost_event_stream(&key);
    assert!(iced::futures::poll!(stream.next()).is_pending());
    monitor.report("Lost".to_owned(), "wake".to_owned());
    let info = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .map_err(|_| "device lost stream timed out")?
        .ok_or("device lost stream ended")?;
    assert_eq!(info.message, "wake");
    // The subscription does not spam the same report while the UI handles it.
    assert!(iced::futures::poll!(stream.next()).is_pending());
    assert_eq!(monitor.pending(), Some(info.clone()));
    // A late subscriber still sees the unhandled report and yields it once.
    let late_key = DeviceLostSubscriptionKey(Arc::clone(&monitor));
    let mut late = device_lost_event_stream(&late_key);
    let late_info = tokio::time::timeout(Duration::from_secs(2), late.next())
        .await
        .map_err(|_| "late device lost stream timed out")?
        .ok_or("late device lost stream ended")?;
    assert_eq!(late_info, info);
    assert!(iced::futures::poll!(late.next()).is_pending());
    monitor.acknowledge(&info);
    assert!(monitor.pending().is_none());
    assert!(iced::futures::poll!(stream.next()).is_pending());
    Ok(())
}

#[tokio::test]
async fn early_run_exit_still_processes_unhandled_device_lost_once()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::futures::StreamExt;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_handler = Arc::clone(&calls);
    let handler: DeviceLostHandler = Arc::new(move |info| {
        if let Ok(mut calls) = calls_handler.lock() {
            calls.push(info.clone());
        }
    });
    let monitor = Arc::new(DeviceLostMonitor::new());
    let slot = Arc::new(GpuContextSlot::new());
    let key = DeviceLostSubscriptionKey(Arc::clone(&monitor));
    let mut stream = device_lost_event_stream(&key);
    monitor.report("Lost".to_owned(), "lost before UI message".to_owned());
    // Simulate the subscription reading the event while application.run() exits with an
    // error before Message::DeviceLost is delivered/handled.
    let read = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .map_err(|_| "device lost stream timed out")?
        .ok_or("device lost stream ended")?;
    assert_eq!(read.message, "lost before UI message");
    finish_application_run(&slot, &monitor, Some(&handler));
    finish_application_run(&slot, &monitor, Some(&handler));
    let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].message, "lost before UI message");
    assert!(monitor.pending().is_none());
    Ok(())
}

#[test]
fn boot_fallback_keeps_runtime_objects_handler_and_empty_recovery_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let slot = Arc::new(GpuContextSlot::new());
    let monitor = Arc::new(DeviceLostMonitor::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_handler = Arc::clone(&calls);
    let handler: DeviceLostHandler = Arc::new(move |info| {
        if let Ok(mut calls) = calls_handler.lock() {
            calls.push(info.clone());
        }
    });
    let recovery_slot = Arc::new(ArcSwapOption::<ProjectSnapshot>::empty());
    let invalid_project = Project::new(CanvasSettings {
        width: 0,
        height: 0,
        ..CanvasSettings::default()
    });
    let mut app = boot_editor_or_fallback(
        EditorOptions {
            project: invalid_project,
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        None,
        Some(Arc::clone(&recovery_slot)),
        Settings::default(),
        ThemeRegistry::builtin(),
        Arc::clone(&slot),
        Arc::clone(&monitor),
        Some(handler),
    );
    assert!(
        Arc::ptr_eq(&app.gpu_slot, &slot),
        "fallback must keep the original GPU context slot"
    );
    assert!(
        Arc::ptr_eq(&app.device_lost_monitor, &monitor),
        "fallback must keep the original device-lost monitor"
    );
    let initial = recovery_slot
        .load_full()
        .ok_or("fallback stores an empty recovery project snapshot")?;
    assert_eq!(initial.revision(), 0);
    assert!(initial.project().timeline.tracks.is_empty());
    assert_eq!(initial.project().canvas, CanvasSettings::default());

    monitor.report("Lost".to_owned(), "fallback loss".to_owned());
    let info = monitor.pending().ok_or("monitor retains report")?;
    let _ = app.update(Message::DeviceLost(info));
    let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
    assert_eq!(calls.len(), 1, "fallback retains the composition handler");
    assert_eq!(calls[0].message, "fallback loss");
    Ok(())
}

#[test]
fn deferred_playback_error_keeps_current_snapshot_and_silent_position()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.transport().update_end_us(1_000_000);
    let _ = app.update(Message::Seek(400_000));
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    pause(Duration::from_millis(15));
    let before = app.transport().playhead_us();
    let snapshot_before = app.snapshot();
    *app.playback_slot
        .lock()
        .map_err(|_| "playback slot poisoned")? =
        Some(Err("deferred device unavailable".to_owned()));
    let _ = app.update(Message::PlaybackInitialized);
    assert!(app.transport().is_playing());
    assert!(app.transport().playhead_us() >= before);
    assert_eq!(app.snapshot().revision(), snapshot_before.revision());
    assert_eq!(app.snapshot().identity(), snapshot_before.identity());
    assert!(
        app.transport()
            .status_text()
            .contains("Audio unavailable: deferred device unavailable")
    );
    assert!(
        app.transport()
            .apply_playback_event(kerframe_session::audio::PlaybackEvent::EndOfInput)
    );
    assert_eq!(app.transport().status_text(), "End of input");
    app.transport().seek(100_000);
    assert!(
        app.transport()
            .status_text()
            .contains("Audio unavailable: deferred device unavailable"),
        "seek back must restore the unavailable status, not a generic ready fallback"
    );
    Ok(())
}

#[tokio::test]
async fn event_stream_wakes_for_silent_end_without_polling_and_ends_cleanly()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::futures::StreamExt;
    let transport = Arc::new(Transport::new(None, None, 10_000));
    let key = TransportSubscriptionKey(Arc::clone(&transport));
    let mut stream = transport_event_stream(&key);
    transport.play();
    let item = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .map_err(|_| "silent end event stream timed out")?
        .ok_or("silent end stream ended unexpectedly")?;
    let TransportStreamEvent::Playback(item) = item else {
        return Err("expected playback event".into());
    };
    assert!(item.silent);
    assert_eq!(
        item.event,
        kerframe_session::audio::PlaybackEvent::EndOfInput
    );
    assert_eq!(transport.status_text(), "End of input");
    assert!(!transport.status_text().contains("Audio"));
    assert!(!transport.is_playing());
    // Dropping the transport makes the weak stream complete cleanly with no task leak.
    let transport = Arc::new(Transport::new(None, None, 1_000_000));
    let key = TransportSubscriptionKey(Arc::clone(&transport));
    let mut stream = transport_event_stream(&key);
    assert!(iced::futures::poll!(stream.next()).is_pending());
    drop(transport);
    drop(key);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .map_err(|_| "stream did not complete after transport drop")?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn paused_timeline_media_results_wake_app_and_render_gpu_frame_without_tick()
-> Result<(), Box<dyn std::error::Error>> {
    use super::{TimelineMediaSubscriptionKey, timeline_media_event_stream};
    use iced::futures::StreamExt as _;
    use kerframe_core::{AssetId, AssetStatus};
    use kerframe_session::media::{asset_from_probe, probe_file};

    let dir = tempfile::tempdir()?;
    let wav = dir.path().join("tone.wav");
    write_test_wav(&wav)?;
    let probe = probe_file(&wav)?;
    let mut asset = asset_from_probe(AssetId::from("tone"), &wav, dir.path(), &probe);
    asset.status = AssetStatus::Online;
    let mut project = Project::new(CanvasSettings::default());
    project
        .assets
        .insert(asset.id.clone(), Arc::new(asset.clone()));
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    track.push_clip(Clip::new_media(
        ClipId::from("tone-clip"),
        asset.id.clone(),
        0,
        0,
        500_000,
    ));
    project.push_track(track);
    let mut app = App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir: Some(dir.path().to_path_buf()),
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    app.timeline_media = Arc::new(TimelineMediaService::with_cache_root(
        dir.path().join("cache"),
        app.project_generation,
    ));
    assert!(!app.transport().is_playing());
    let key = TimelineMediaSubscriptionKey(Arc::clone(&app.timeline_media));
    let mut stream = timeline_media_event_stream(&key);
    let _ = app.update(Message::TimelineBounds {
        width: 800.0,
        height: 300.0,
    });
    assert!(app.timeline_media.pending_counts().0 > 0);
    let ready = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let Some(()) = stream.next().await else {
                break false;
            };
            let _ = app.update(Message::TimelineMediaReady);
            let frame = app.timeline_media.build_gpu_frame(
                &app.snapshot,
                &app.tokens,
                &app.timeline_view.viewport(800.0),
                800.0,
                300.0,
            );
            if frame.peaks.as_ref().is_some_and(|peaks| peaks.count() > 0) {
                break true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        ready,
        "paused app must process media readiness and draw waveforms"
    );
    assert!(!app.transport().is_playing());

    // Loading a project with the same AssetId/clip IDs must reset media session and stale
    // results; the new project is scheduled afresh.
    let replacement = {
        let mut project = Project::new(CanvasSettings::default());
        let mut missing = asset.clone();
        missing.status = AssetStatus::MissingMedia;
        project.assets.insert(missing.id.clone(), Arc::new(missing));
        let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        track.push_clip(Clip::new_media(
            ClipId::from("tone-clip"),
            AssetId::from("tone"),
            0,
            0,
            500_000,
        ));
        project.push_track(track);
        project
    };
    app.load_project(replacement)?;
    assert_eq!(app.timeline_media.session(), app.project_generation);
    assert_eq!(app.timeline_media.pending_counts(), (0, 0));
    let frame = app.timeline_media.build_gpu_frame(
        &app.snapshot,
        &app.tokens,
        &app.timeline_view.viewport(800.0),
        800.0,
        300.0,
    );
    assert!(frame.peaks.is_none());
    Ok(())
}

#[test]
fn runtime_event_message_ignores_captured_text_input_shortcuts() {
    use iced::keyboard::key::{Code, Physical};
    use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
    let space = iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Named(iced::keyboard::key::Named::Space),
        modified_key: Key::Named(iced::keyboard::key::Named::Space),
        physical_key: Physical::Code(Code::Space),
        location: Location::Standard,
        modifiers: Modifiers::empty(),
        text: Some(" ".into()),
        repeat: false,
    });
    let window = iced::window::Id::unique();
    assert!(
        runtime_event_message(space.clone(), iced::event::Status::Captured, window).is_none(),
        "shortcuts must not fire while a text input captures the key"
    );
    assert_eq!(
        runtime_event_message(space, iced::event::Status::Ignored, window),
        Some(Message::TogglePlayback)
    );
}
