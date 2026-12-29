use std::time::Duration;

use super::{Transport, TransportPlaybackEvent};
use kerframe_audio::{AudioError, DevicePlayback, PlaybackEvent, PlaybackSource, ShuttleRate};
use kerframe_render::MasterClock;

static PLAYBACK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn loop_reanchors_silent_transport() {
    let t = Transport::new(None, None, 1000000);
    t.work_area.store(Some(std::sync::Arc::new((10000, 11000))));
    t.toggle_loop();
    t.play();
    assert_eq!(t.anchor_us(), 10000);
    crate::test_support::pause(Duration::from_millis(4));
    assert_eq!(t.playhead_us(), 10000);
    assert!(t.is_playing());
}
#[test]
fn update_project_loads_initial_work_area_even_beyond_last_clip() {
    use kerframe_core::{
        CanvasSettings, Clip, ClipId, Project, ProjectSnapshot, TextClipData, Track, TrackId,
        TrackKind,
    };
    use std::sync::Arc;
    let mut project = Project::new(CanvasSettings::default());
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    track.push_clip(Clip::new_text(
        ClipId::from("a"),
        TextClipData::plain("a"),
        0,
        100_000,
    ));
    project.push_track(track);
    project.timeline.work_area = Some((2_000_000, 2_100_000));
    let snapshot = Arc::new(ProjectSnapshot::new(0, project));
    let transport = Transport::new(None, None, 0);
    transport.update_project(Arc::clone(&snapshot));
    assert_eq!(transport.end_us(), 2_100_000);
    transport.toggle_loop();
    assert_eq!(
        transport.loop_range(),
        Some((2_000_000, 2_100_000)),
        "work area beyond the last clip must remain loopable"
    );
    transport.play();
    assert_eq!(transport.anchor_us(), 2_000_000);
    assert!(transport.is_playing());
    transport.pause();
}

#[test]
fn loop_wrap_pending_guard_prevents_command_spam() {
    use std::sync::atomic::Ordering;
    let transport = Transport::new(None, None, 1_000_000);
    transport
        .work_area
        .store(Some(std::sync::Arc::new((10_000, 30_000))));
    transport.toggle_loop();
    transport.play();
    crate::test_support::pause(Duration::from_millis(35));
    assert_eq!(transport.player_position(), 10_000);
    let wrapped_command = transport.expected_command_id.load(Ordering::Acquire);
    assert_eq!(
        transport.loop_wrap_command.load(Ordering::Acquire),
        wrapped_command
    );
    for _ in 0..32 {
        let _ = transport.player_position();
    }
    assert_eq!(
        transport.expected_command_id.load(Ordering::Acquire),
        wrapped_command,
        "pending loop wrap must not enqueue repeated Locate commands"
    );
    transport.pause();
}

struct SilentSource;

impl PlaybackSource for SilentSource {
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn total_frames(&self) -> i64 {
        0
    }
    fn read_frames(
        &mut self,
        _start: i64,
        _left: &mut [f32],
        _right: &mut [f32],
    ) -> Result<usize, AudioError> {
        Ok(0)
    }
}

#[test]
fn seek_clamps_and_play_pause_end_events_update_anchor_and_status() {
    let transport = Transport::new(None, None, 2_000_000);
    assert_eq!(transport.playhead_us(), 0);
    transport.seek(5_000_000);
    assert_eq!(transport.anchor_us(), 2_000_000);
    transport.seek(-500_000);
    assert_eq!(transport.anchor_us(), 0);
    transport.seek(500_000);
    assert_eq!(transport.anchor_us(), 500_000);
    transport.play();
    assert!(transport.is_playing());
    let sample = transport.snapshot();
    assert!(sample.is_some_and(|sample| sample.playing));
    crate::test_support::pause(Duration::from_millis(12));
    transport.pause();
    assert!(!transport.is_playing());
    assert!(transport.anchor_us() >= 500_000);
    assert!(!transport.apply_playback_event(PlaybackEvent::WaitingForDevice));
    assert!(transport.status_text().contains("waiting"));
    assert!(transport.apply_playback_event(PlaybackEvent::EndOfInput));
    assert!(!transport.is_playing());
    assert!(transport.anchor_us() >= 500_000);
    assert!(transport.apply_playback_event(PlaybackEvent::Fault("lost".to_owned())));
    assert!(transport.status_text().contains("lost"));
}

#[test]
fn empty_timeline_does_not_start_playback_and_missing_handle_sets_status() {
    let transport = Transport::new(None, Some("no device".to_owned()), 0);
    assert!(transport.status_text().contains("no device"));
    transport.play();
    assert!(!transport.is_playing());
    assert!(transport.status_text().contains("empty"));
    assert!(!transport.has_playback());
}

#[test]
fn silent_playback_reaches_timeline_end_and_reports_end_once() {
    let transport = Transport::new(None, None, 2_000);
    transport.play();
    assert!(transport.is_playing());
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while transport.is_playing() {
        let _ = transport.playhead_us();
        if deadline.expired() {
            break;
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    assert!(!transport.is_playing());
    assert_eq!(transport.anchor_us(), 2_000);
    assert_eq!(transport.playhead_us(), 2_000);
    assert!(transport.take_silent_end());
    assert!(!transport.take_silent_end());
    assert_eq!(transport.status_text(), "End of input");
    assert!(transport.apply_playback_event(PlaybackEvent::EndOfInput));
    assert_eq!(transport.anchor_us(), 2_000);
    assert_eq!(transport.playhead_us(), 2_000);
    assert_eq!(transport.status_text(), "End of input");
    transport.play();
    assert!(transport.is_playing());
    assert_eq!(transport.anchor_us(), 0);
}

#[test]
fn stale_session_and_command_events_are_ignored() {
    let transport = Transport::new(None, None, 2_000_000);
    transport.seek(100_000);
    transport.play();
    let stale = TransportPlaybackEvent {
        event: PlaybackEvent::Fault("stale".to_owned()),
        session_id: 999,
        command_id: 0,
        silent: false,
        worker_stopped: false,
    };
    assert!(!transport.apply_transport_event(stale));
    assert!(transport.is_playing());
    assert!(!transport.status_text().contains("stale"));
}

#[test]
fn waiting_is_remembered_while_paused_repeated_waiting_keeps_silent_time_and_device_recovers()
-> Result<(), Box<dyn std::error::Error>> {
    let transport = Transport::new(None, None, 2_000_000);
    transport.seek(300_000);
    // WaitingForDevice in pause must be remembered without starting playback.
    assert!(!transport.apply_playback_event(PlaybackEvent::WaitingForDevice));
    assert!(!transport.is_playing());
    assert!(
        transport
            .device_unavailable
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(transport.status_text().contains("waiting"));
    // Playback starts a silent clock from the new anchor and current Instant.
    transport.play();
    assert!(transport.is_playing());
    crate::test_support::pause(Duration::from_millis(25));
    let before_waiting = transport.playhead_us();
    assert!(before_waiting >= 300_000);
    // Repeated Waiting does not reset or rewind the silent timeline.
    assert!(!transport.apply_playback_event(PlaybackEvent::WaitingForDevice));
    let after_waiting = transport.playhead_us();
    assert!(
        after_waiting >= before_waiting,
        "repeated Waiting must not reset silent time"
    );
    crate::test_support::pause(Duration::from_millis(15));
    assert!(transport.playhead_us() > after_waiting);
    // Device becoming available while playing updates status without jumping time backwards
    // or clearing playback.
    let before_device = transport.playhead_us();
    assert!(!transport.apply_playback_event(PlaybackEvent::Device {
        name: "Test DAC".to_owned(),
        sample_rate: 48_000,
        channels: 2,
    }));
    assert!(transport.is_playing());
    assert!(
        !transport
            .device_unavailable
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(transport.playhead_us() >= before_device);
    assert!(transport.status_text().contains("Test DAC"));
    // Pausing keeps position published before `playing=false`.
    let before_pause = transport.playhead_us();
    transport.pause();
    assert!(!transport.is_playing());
    assert!(transport.anchor_us() >= before_pause);
    // A paused transport recovers device availability from Device event too.
    assert!(!transport.apply_playback_event(PlaybackEvent::WaitingForDevice));
    assert!(
        transport
            .device_unavailable
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(!transport.apply_playback_event(PlaybackEvent::Device {
        name: "Paused DAC".to_owned(),
        sample_rate: 44_100,
        channels: 1,
    }));
    assert!(
        !transport
            .device_unavailable
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(transport.status_text().contains("Paused DAC"));
    Ok(())
}

#[test]
fn old_command_and_session_events_cannot_override_new_seek_play_or_same_position_restart() {
    let transport = Transport::new(None, None, 2_000_000);
    transport.seek(400_000);
    let seek_command = transport
        .expected_command_id
        .load(std::sync::atomic::Ordering::Acquire);
    transport.play();
    let first_play = transport
        .expected_command_id
        .load(std::sync::atomic::Ordering::Acquire);
    assert_ne!(first_play, seek_command);
    let stale_end = TransportPlaybackEvent {
        event: PlaybackEvent::EndOfInput,
        session_id: 0,
        command_id: seek_command,
        silent: false,
        worker_stopped: false,
    };
    assert!(!transport.apply_transport_event(stale_end));
    assert!(transport.is_playing());
    let stale_fault = TransportPlaybackEvent {
        event: PlaybackEvent::Fault("stale fault".to_owned()),
        session_id: 0,
        command_id: seek_command,
        silent: false,
        worker_stopped: false,
    };
    assert!(!transport.apply_transport_event(stale_fault));
    assert!(transport.is_playing());
    assert!(!transport.status_text().contains("stale fault"));
    // Pause then restart at the same position: the new command id rejects old events.
    transport.pause();
    transport.seek(400_000);
    transport.play();
    let second_play = transport
        .expected_command_id
        .load(std::sync::atomic::Ordering::Acquire);
    assert_ne!(second_play, first_play);
    let first_play_end = TransportPlaybackEvent {
        event: PlaybackEvent::EndOfInput,
        session_id: 0,
        command_id: first_play,
        silent: false,
        worker_stopped: false,
    };
    assert!(!transport.apply_transport_event(first_play_end));
    assert!(transport.is_playing());
    // A fresh event with the current command id is accepted and publishes position first.
    let current_end = TransportPlaybackEvent {
        event: PlaybackEvent::EndOfInput,
        session_id: 0,
        command_id: second_play,
        silent: false,
        worker_stopped: false,
    };
    assert!(transport.apply_transport_event(current_end));
    assert!(!transport.is_playing());
    assert_eq!(transport.status_text(), "End of input");
    assert!(transport.anchor_us() >= 400_000);
}

#[test]
fn worker_disconnect_keeps_playback_on_silent_clock_without_resetting_time() {
    let transport = Transport::new(None, None, 2_000_000);
    transport.seek(100_000);
    transport.play();
    crate::test_support::pause(Duration::from_millis(20));
    let before = transport.playhead_us();
    let command = transport
        .expected_command_id
        .load(std::sync::atomic::Ordering::Acquire);
    let stopped = TransportPlaybackEvent {
        event: PlaybackEvent::Fault("audio worker stopped".to_owned()),
        session_id: 0,
        command_id: command,
        silent: false,
        worker_stopped: true,
    };
    assert!(!transport.apply_transport_event(stopped));
    assert!(transport.is_playing());
    assert!(transport.status_text().contains("Audio worker stopped"));
    assert!(
        transport
            .device_unavailable
            .load(std::sync::atomic::Ordering::Acquire)
    );
    let after = transport.playhead_us();
    assert!(
        after >= before,
        "disconnect must not rewind silent playback"
    );
    crate::test_support::pause(Duration::from_millis(15));
    assert!(transport.playhead_us() > after);
}

#[test]
fn silent_end_event_wakes_without_playhead_polling_and_uses_unified_status()
-> Result<(), Box<dyn std::error::Error>> {
    let transport = Transport::new(None, None, 15_000);
    transport.play();
    let deadline = transport.silent_end_deadline_ns();
    assert!(deadline.is_some());
    // Drive the same code path the event stream timer uses; no playhead polling occurs.
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        let now = super::transport_monotonic_ns();
        if transport
            .silent_end_deadline_ns()
            .is_some_and(|value| value <= now)
        {
            let _ = transport.finish_silent_end_if_due();
            break;
        }
        if deadline.expired() {
            return Err("silent end deadline did not fire".into());
        }
        crate::test_support::pause(Duration::from_millis(1));
    }
    assert!(!transport.is_playing());
    let event = transport
        .take_silent_end_event()
        .ok_or("silent end event")?;
    assert!(event.silent);
    assert_eq!(event.event, PlaybackEvent::EndOfInput);
    assert_eq!(transport.status_text(), "End of input");
    assert!(!transport.status_text().contains("Audio"));
    assert!(transport.apply_transport_event(event));
    assert!(!transport.is_playing());
    Ok(())
}

#[test]
fn source_fault_and_worker_stop_events_are_tagged_and_do_not_overwrite_fault_status()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = PLAYBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let playback = DevicePlayback::spawn::<SilentSource>(|| {
        Err(AudioError::InvalidPcm("test source failure"))
    })?;
    let session_id = playback.session_id();
    let transport = Transport::new(Some(playback), None, 1_000_000);
    transport.seek(375_000);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    let fault = loop {
        if let Some(envelope) = transport.try_tagged_playback_event()
            && let PlaybackEvent::Fault(_) = envelope.event
        {
            break envelope;
        }
        if deadline.expired() {
            return Err("source failure Fault event was not delivered".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    };
    assert_eq!(fault.session_id, session_id);
    let item = TransportPlaybackEvent::from_envelope(fault);
    assert!(transport.apply_transport_event(item));
    assert!(!transport.is_playing());
    assert!(transport.status_text().contains("Audio fault:"));
    assert!(transport.status_text().contains("test source failure"));
    assert_eq!(transport.playhead_us(), 375_000);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    // Stale synthetic silent/worker-stop events from another session or command must not
    // mutate this session's status/playback state.
    let stale_silent = TransportPlaybackEvent {
        event: PlaybackEvent::EndOfInput,
        session_id: session_id.wrapping_add(1),
        command_id: 0,
        silent: true,
        worker_stopped: false,
    };
    assert!(!transport.apply_transport_event(stale_silent));
    assert!(transport.status_text().contains("Audio fault:"));
    let stale_stopped = TransportPlaybackEvent {
        event: PlaybackEvent::Fault("stale stopped".to_owned()),
        session_id: session_id.wrapping_add(1),
        command_id: 0,
        silent: false,
        worker_stopped: true,
    };
    assert!(!transport.apply_transport_event(stale_stopped));
    assert!(transport.status_text().contains("Audio fault:"));
    let stopped = loop {
        if let Some(event) = transport.take_worker_stopped_event() {
            break event;
        }
        if deadline.expired() {
            return Err("worker-stopped event was not produced".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    };
    assert!(stopped.worker_stopped);
    assert!(!transport.apply_transport_event(stopped));
    assert!(
        transport.status_text().contains("Audio fault:"),
        "worker stop after Fault must keep the fault status"
    );
    Ok(())
}

#[test]
fn audio_handoff_holds_last_displayed_position_until_output_catches_up() {
    let transport = Transport::new(None, None, 10_000_000);
    transport.seek(500_000);
    transport.play();
    let command = transport
        .expected_command_id
        .load(std::sync::atomic::Ordering::Acquire);
    let displayed = transport.playhead_us();
    assert_eq!(
        transport.confirm_active_clock(command, displayed - 24_000),
        displayed
    );
    assert!(transport.silent_end_deadline_ns().is_none());
    assert_eq!(
        transport.confirm_active_clock(command, displayed - 5_000),
        displayed
    );
    assert_eq!(
        transport.confirm_active_clock(command, displayed + 5_000),
        displayed + 5_000
    );
    transport.seek(0);
    assert_eq!(transport.playhead_us(), 0);
}

#[test]
fn deferred_audio_attaches_once_and_only_the_matching_clock_cancels_silent_time()
-> Result<(), Box<dyn std::error::Error>> {
    use std::sync::atomic::Ordering;
    let _guard = PLAYBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (release, gate) = std::sync::mpsc::channel();
    let playback = DevicePlayback::spawn(move || {
        gate.recv_timeout(Duration::from_secs(3))
            .map_err(|_| AudioError::InvalidPcm("source gate timed out"))?;
        Ok(SilentSource)
    })?;
    let transport = Transport::new(None, None, 10_000_000);
    transport.set_status("Audio: starting");
    transport.play();
    let silent = transport.expected_command_id.load(Ordering::Acquire);
    transport.attach_playback(playback);
    assert_eq!(transport.status_text(), "Audio: ready");
    let attached = transport.expected_command_id.load(Ordering::Acquire);
    assert_ne!(attached, silent);
    let device = PlaybackEvent::Device {
        name: "DAC".to_owned(),
        sample_rate: 48_000,
        channels: 2,
    };
    transport.apply_playback_event(device.clone());
    assert_eq!(
        transport.expected_command_id.load(Ordering::Acquire),
        attached
    );
    assert!(transport.silent_end_deadline_ns().is_some());
    transport.confirm_active_clock(silent, 0);
    assert!(transport.silent_end_deadline_ns().is_some());
    transport.confirm_active_clock(attached, 0);
    assert!(transport.silent_end_deadline_ns().is_none());

    transport.apply_playback_event(PlaybackEvent::WaitingForDevice);
    let recovery = transport.expected_command_id.load(Ordering::Acquire);
    assert_ne!(recovery, attached);
    let notice = TransportPlaybackEvent {
        event: device,
        session_id: transport
            .sync
            .load_full()
            .ok_or("missing playback")?
            .session_id(),
        command_id: attached,
        silent: false,
        worker_stopped: false,
    };
    transport.apply_transport_event(notice.clone());
    assert!(transport.status_text().contains("DAC"));
    transport.set_status("playing");
    transport.apply_transport_event(notice);
    assert_eq!(transport.status_text(), "playing");
    transport.confirm_active_clock(attached, 0);
    assert!(transport.silent_end_deadline_ns().is_some());
    transport.confirm_active_clock(recovery, 0);
    assert!(transport.silent_end_deadline_ns().is_none());
    transport.pause();
    release.send(())?;
    Ok(())
}

#[test]
fn silent_end_cancels_pending_audio_and_rejects_late_device_notice()
-> Result<(), Box<dyn std::error::Error>> {
    use std::sync::atomic::Ordering;
    let _guard = PLAYBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Keep the worker away from CPAL until both play and EOF have been queued.
    let (release, gate) = std::sync::mpsc::channel();
    let playback = DevicePlayback::spawn(move || {
        gate.recv_timeout(Duration::from_secs(5))
            .map_err(|_| AudioError::InvalidPcm("source gate timed out"))?;
        Ok(SilentSource)
    })?;
    let sync = playback.sync_handle();
    let transport = Transport::new(Some(playback), None, 1_000_000);
    transport.seek(250_000);
    transport.apply_playback_event(PlaybackEvent::WaitingForDevice);
    transport.play();
    let playing_id = transport.expected_command_id.load(Ordering::Acquire);
    transport.update_end_us(250_000);
    assert_eq!(transport.finish_silent_end_if_due(), 250_000);
    let stopped_id = transport.expected_command_id.load(Ordering::Acquire);
    release.send(())?;
    assert_ne!(playing_id, stopped_id);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    loop {
        if let Some(snapshot) = sync.try_clock_snapshot()
            && snapshot.command_id == stopped_id
        {
            assert_eq!(snapshot.state.speed, ShuttleRate::PAUSED);
            assert_eq!(snapshot.state.anchor_timeline_us, 250_000);
            break;
        }
        if deadline.expired() {
            return Err("worker did not acknowledge silent EOF".into());
        }
        crate::test_support::pause(Duration::from_millis(2));
    }
    transport.apply_transport_event(TransportPlaybackEvent {
        event: PlaybackEvent::Device {
            name: "Late DAC".to_owned(),
            channels: 2,
            sample_rate: 48_000,
        },
        session_id: sync.session_id(),
        command_id: playing_id,
        silent: false,
        worker_stopped: false,
    });
    assert!(!transport.is_playing());
    assert_eq!(transport.status_text(), "End of input");
    Ok(())
}

#[test]
fn seek_back_after_end_restores_device_status() {
    let transport = Transport::new(None, None, 2_000_000);
    assert_eq!(transport.status_text(), "Audio: no playback device");
    assert!(!transport.apply_playback_event(PlaybackEvent::Device {
        name: "Test DAC".to_owned(),
        sample_rate: 48_000,
        channels: 2,
    }));
    assert!(transport.status_text().contains("Test DAC"));
    assert!(transport.apply_playback_event(PlaybackEvent::EndOfInput));
    assert_eq!(transport.status_text(), "End of input");
    transport.seek(500_000);
    assert!(
        transport.status_text().contains("Test DAC"),
        "seek back restores remembered device status: {}",
        transport.status_text()
    );
    assert!(transport.apply_playback_event(PlaybackEvent::EndOfInput));
    transport.seek_preserving_playback(250_000);
    assert!(transport.status_text().contains("Test DAC"));

    let silent = Transport::new(None, None, 2_000_000);
    assert!(silent.apply_playback_event(PlaybackEvent::EndOfInput));
    assert_eq!(silent.status_text(), "End of input");
    silent.seek(100_000);
    assert_eq!(silent.status_text(), "Audio: no playback device");
}

#[test]
fn seek_keeps_fault_and_unavailable_device_status() {
    let faulty = Transport::new(None, None, 2_000_000);
    assert!(faulty.apply_playback_event(PlaybackEvent::Fault("boom".to_owned())));
    assert!(faulty.status_text().contains("Audio fault: boom"));
    faulty.seek(100_000);
    assert!(
        faulty.status_text().contains("Audio fault: boom"),
        "seek must not overwrite error status: {}",
        faulty.status_text()
    );

    let unavailable = Transport::new(None, Some("no device".to_owned()), 2_000_000);
    unavailable.seek(100_000);
    assert!(unavailable.status_text().contains("no device"));
    assert!(unavailable.apply_playback_event(PlaybackEvent::EndOfInput));
    assert_eq!(unavailable.status_text(), "End of input");
    unavailable.seek(100_000);
    assert_eq!(unavailable.status_text(), "Audio unavailable: no device");
}

#[test]
fn dropped_device_and_seek_bump_status_generation() {
    let dropped = Transport::new(None, None, 2_000_000);
    assert!(!dropped.apply_playback_event(PlaybackEvent::Device {
        name: "Old DAC".to_owned(),
        sample_rate: 48_000,
        channels: 2,
    }));
    assert!(dropped.status_text().contains("Old DAC"));
    assert!(!dropped.apply_playback_event(PlaybackEvent::WaitingForDevice));
    assert!(dropped.apply_playback_event(PlaybackEvent::EndOfInput));
    dropped.seek(100_000);
    assert_eq!(dropped.status_text(), "Audio: no playback device");

    let transport = Transport::new(None, None, 2_000_000);
    assert!(!transport.apply_playback_event(PlaybackEvent::Device {
        name: "Test DAC".to_owned(),
        sample_rate: 48_000,
        channels: 2,
    }));
    let generation = transport.status_generation();
    assert!(transport.apply_playback_event(PlaybackEvent::EndOfInput));
    assert_eq!(
        transport.status_generation(),
        generation,
        "playback-event status is rendered by the TransportEvent update itself"
    );
    transport.seek(250_000);
    assert!(transport.status_generation() > generation);
}

#[test]
fn consecutive_seeks_to_same_position_get_distinct_command_ids() {
    let transport = Transport::new(None, None, 1_000_000);
    transport.seek(250_000);
    let first = transport
        .expected_command_id
        .load(std::sync::atomic::Ordering::Acquire);
    transport.seek(250_000);
    let second = transport
        .expected_command_id
        .load(std::sync::atomic::Ordering::Acquire);
    assert!(
        second > first,
        "every Locate requires a new command identifier"
    );
}

#[test]
fn silent_clock_applies_signed_shuttle_rates_without_wall_clock() {
    let clock = |rate: ShuttleRate| super::SilentClock {
        command_id: 1,
        anchor_us: 5_000_000,
        origin_ns: 1_000_000_000,
        rate,
        last_us: std::sync::atomic::AtomicI64::new(5_000_000),
        confirmed: std::sync::atomic::AtomicBool::new(false),
    };
    let forward = clock(ShuttleRate::new(2, 1).unwrap());
    assert_eq!(forward.position_at(2_000_000_000), 7_000_000);
    let reverse = clock(ShuttleRate::new(-2, 1).unwrap());
    assert_eq!(reverse.position_at(2_000_000_000), 3_000_000);
    assert_eq!(reverse.position_at(10_000_000_000), 0);
    let paused = clock(ShuttleRate::PAUSED);
    assert_eq!(paused.position_at(9_000_000_000), 5_000_000);
}

fn make_silent_clock(anchor_us: i64, rate: ShuttleRate) -> super::SilentClock {
    super::SilentClock {
        command_id: 0,
        anchor_us,
        origin_ns: super::transport_now_ns(),
        rate,
        last_us: std::sync::atomic::AtomicI64::new(anchor_us),
        confirmed: std::sync::atomic::AtomicBool::new(false),
    }
}

#[test]
fn loop_wraps_repeatedly_forward_and_reverse_and_clears_pending_guard() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    for reverse in [false, true] {
        let transport = Transport::new(None, None, 2_000_000);
        transport.toggle_loop();
        transport.playing.store(true, Ordering::Release);
        let rate = if reverse {
            ShuttleRate::new(-1, 1).unwrap()
        } else {
            ShuttleRate::NORMAL
        };
        transport.set_stored_rate(rate);
        let boundary = if reverse { 0 } else { 2_000_000 };
        let target = if reverse { 2_000_000 } else { 0 };
        transport.anchor_us.store(boundary, Ordering::Release);
        let id = transport.alloc_command_id();
        transport.expected_command_id.store(id, Ordering::Release);
        transport
            .silent
            .store(Some(Arc::new(make_silent_clock(boundary, rate))));
        assert_eq!(transport.player_position(), target);
        let wrapped_id = transport.expected_command_id.load(Ordering::Acquire);
        assert_eq!(
            transport.loop_wrap_command.load(Ordering::Acquire),
            wrapped_id
        );
        let inside = transport.player_position();
        assert!(inside == target || inside.abs_diff(target) < 5_000);
        assert_eq!(transport.loop_wrap_command.load(Ordering::Acquire), 0);
        transport.anchor_us.store(boundary, Ordering::Release);
        transport
            .silent
            .store(Some(Arc::new(make_silent_clock(boundary, rate))));
        assert_eq!(transport.player_position(), target);
    }
}

#[test]
fn arm_preroll_reverse_handles_zero_end_and_loop_work_area() {
    use std::sync::Arc;
    let reverse = ShuttleRate::new(-1, 1).unwrap();
    let at_end = Transport::new(None, None, 1_000_000);
    at_end.seek(1_000_000);
    assert_eq!(at_end.arm_preroll(reverse, 1), Some(1_000_000));
    let at_zero = Transport::new(None, None, 1_000_000);
    assert_eq!(at_zero.arm_preroll(reverse, 1), Some(1_000_000));
    let looped = Transport::new(None, None, 1_000_000);
    looped.work_area.store(Some(Arc::new((100_000, 500_000))));
    looped.toggle_loop();
    looped.seek(0);
    assert_eq!(looped.arm_preroll(reverse, 1), Some(500_000));
    let forward = Transport::new(None, None, 1_000_000);
    forward.work_area.store(Some(Arc::new((100_000, 500_000))));
    forward.toggle_loop();
    assert_eq!(forward.arm_preroll(ShuttleRate::NORMAL, 1), Some(100_000));
}

#[test]
fn reverse_play_with_work_area_starting_at_zero_uses_loop_end() {
    use std::sync::Arc;
    let reverse = ShuttleRate::new(-1, 1).unwrap();
    let transport = Transport::new(None, None, 1_000_000);
    transport.work_area.store(Some(Arc::new((0, 500_000))));
    transport.toggle_loop();
    transport.seek(0);
    transport.shuttle(reverse);
    assert!(transport.is_playing());
    assert_eq!(transport.anchor_us(), 500_000);
    assert_eq!(transport.playback_rate(), reverse);
}

#[test]
fn silent_reverse_respects_work_area_left_bound_and_deadline() {
    use std::sync::Arc;
    let reverse = ShuttleRate::new(-1, 1).unwrap();
    let transport = Transport::new(None, None, 1_000_000);
    transport
        .work_area
        .store(Some(Arc::new((200_000, 800_000))));
    transport.toggle_loop();
    transport.seek(500_000);
    transport.shuttle(reverse);
    let clock = transport.silent.load_full().expect("silent clock");
    assert_eq!(
        transport.silent_end_deadline_ns(),
        Some(clock.origin_ns + (500_000 - 200_000) * 1_000)
    );
    transport
        .silent
        .store(Some(Arc::new(make_silent_clock(150_000, reverse))));
    assert_eq!(transport.finish_silent_end_if_due(), 800_000);
    assert_eq!(transport.anchor_us(), 800_000);
    assert_eq!(transport.playback_rate(), reverse);
}

#[test]
fn seek_preserving_playback_keeps_shuttle_rate_and_clock_sample_reports_it() {
    let reverse = ShuttleRate::new(-2, 1).unwrap();
    let transport = Transport::new(None, None, 2_000_000);
    transport.seek(500_000);
    transport.shuttle(reverse);
    let sample = transport.clock_sample();
    assert_eq!((sample.speed_num, sample.speed_den), (-2, 1));
    transport.seek_preserving_playback(600_000);
    assert_eq!(transport.anchor_us(), 600_000);
    assert_eq!(transport.playback_rate(), reverse);
    transport.pause();
    let paused = transport.clock_sample();
    assert_eq!((paused.speed_num, paused.speed_den), (0, 1));
}

#[test]
fn seek_preserving_playback_falls_back_to_normal_when_stored_rate_is_paused() {
    use std::sync::atomic::Ordering;
    let transport = Transport::new(None, None, 2_000_000);
    transport.seek(500_000);
    transport.shuttle(ShuttleRate::NORMAL);
    assert!(transport.is_playing());
    transport
        .rate
        .store(super::pack_rate(ShuttleRate::PAUSED), Ordering::Release);
    transport.seek_preserving_playback(250_000);
    assert!(transport.is_playing());
    assert_eq!(
        transport.playback_rate(),
        ShuttleRate::NORMAL,
        "playing with a stored PAUSED rate must resume at NORMAL, not zero speed"
    );
    assert_eq!(transport.anchor_us(), 250_000);
}

#[test]
fn packed_shuttle_rate_roundtrips_fractional_values() {
    for rate in [
        ShuttleRate::PAUSED,
        ShuttleRate::NORMAL,
        ShuttleRate::new(3, 2).unwrap(),
        ShuttleRate::new(-8, 1).unwrap(),
    ] {
        assert_eq!(super::unpack_rate(super::pack_rate(rate)), rate);
    }
}

#[test]
fn stale_test_tone_stop_cannot_invalidate_active_playback_clock() {
    use std::sync::atomic::Ordering;

    let transport = Transport::new(None, None, 2_000_000);
    transport.seek(250_000);
    transport.play();
    let active_command = transport.expected_command_id.load(Ordering::Acquire);
    let _ = transport.take_test_command_log();

    transport.stop_test_tone();

    assert_eq!(
        transport.expected_command_id.load(Ordering::Acquire),
        active_command,
        "active playback clock must keep its command id"
    );
    assert!(
        transport.take_test_command_log().is_empty(),
        "playing timeline must not receive StopTestTone"
    );
    assert!(transport.is_playing());

    let before = transport.playhead_us();
    crate::test_support::pause(Duration::from_millis(5));
    assert!(transport.playhead_us() > before);
}
