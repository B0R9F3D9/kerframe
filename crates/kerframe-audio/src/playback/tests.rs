use std::collections::VecDeque;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use super::{
    AudioOutputConfig, CommandQueue, CommandQueueState, CommandReceiver, CommandSender,
    DevicePlayback, PlaybackCommand, PlaybackEvent, coalesce_commands,
};

static PLAYBACK_TEST_LOCK: Mutex<()> = Mutex::new(());

fn playback_test_guard() -> std::sync::MutexGuard<'static, ()> {
    PLAYBACK_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}
use crate::{AudioError, PlaybackSource, ShuttleRate};
use kerframe_core::TimeUs;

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

fn command_queue() -> (CommandSender, CommandReceiver) {
    let queue = Arc::new(CommandQueue {
        state: Mutex::new(CommandQueueState {
            pending: VecDeque::new(),
            closed: false,
        }),
        ready: Condvar::new(),
    });
    (
        CommandSender {
            queue: Arc::clone(&queue),
        },
        CommandReceiver { queue },
    )
}

#[test]
fn arm_and_start_armed_preserve_order_across_locate_coalescing()
-> Result<(), Box<dyn std::error::Error>> {
    let (sender, receiver) = command_queue();
    assert!(
        sender
            .try_send(
                PlaybackCommand::Locate {
                    timeline_us: 100,
                    rate: ShuttleRate::NORMAL,
                },
                1,
            )
            .is_ok()
    );
    assert!(
        sender
            .try_send(
                PlaybackCommand::Locate {
                    timeline_us: 200,
                    rate: ShuttleRate::NORMAL,
                },
                2,
            )
            .is_ok()
    );
    assert!(
        sender
            .try_send(
                PlaybackCommand::Arm {
                    timeline_us: 300,
                    rate: ShuttleRate::NORMAL,
                    token: 7,
                },
                3,
            )
            .is_ok()
    );
    assert!(
        sender
            .try_send(PlaybackCommand::StartArmed { token: 7 }, 4)
            .is_ok()
    );
    assert!(
        sender
            .try_send(
                PlaybackCommand::Arm {
                    timeline_us: 400,
                    rate: ShuttleRate::NORMAL,
                    token: 8,
                },
                5,
            )
            .is_ok()
    );
    assert!(
        sender
            .try_send(PlaybackCommand::StartArmed { token: 7 }, 6)
            .is_ok()
    );
    assert!(
        sender
            .try_send(
                PlaybackCommand::Locate {
                    timeline_us: 500,
                    rate: ShuttleRate::NORMAL,
                },
                7,
            )
            .is_ok()
    );
    assert!(sender.try_send(PlaybackCommand::Pause, 8).is_ok());
    drop(sender);
    let mut received = Vec::new();
    while let Ok(command) = receiver.try_recv() {
        received.push(command);
    }
    let summary: Vec<(u64, PlaybackCommand)> = received
        .into_iter()
        .map(|queued| (queued.command_id, queued.command))
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                2,
                PlaybackCommand::Locate {
                    timeline_us: 200,
                    rate: ShuttleRate::NORMAL,
                }
            ),
            (
                3,
                PlaybackCommand::Arm {
                    timeline_us: 300,
                    rate: ShuttleRate::NORMAL,
                    token: 7,
                }
            ),
            (4, PlaybackCommand::StartArmed { token: 7 }),
            (
                5,
                PlaybackCommand::Arm {
                    timeline_us: 400,
                    rate: ShuttleRate::NORMAL,
                    token: 8,
                }
            ),
            (6, PlaybackCommand::StartArmed { token: 7 }),
            (
                8,
                PlaybackCommand::Locate {
                    timeline_us: 500,
                    rate: ShuttleRate::PAUSED,
                }
            ),
        ]
    );
    Ok(())
}

#[test]
fn stopped_worker_rejects_new_commands() {
    let (sender, receiver) = command_queue();
    drop(receiver);
    assert!(matches!(
        sender.try_send(PlaybackCommand::Pause, 1),
        Err(mpsc::TrySendError::Disconnected(PlaybackCommand::Pause))
    ));
}

#[test]
fn coalescing_preserves_latest_locate_and_pause_intent() {
    assert_eq!(
        coalesce_commands(
            &PlaybackCommand::Locate {
                timeline_us: 100,
                rate: ShuttleRate::NORMAL,
            },
            PlaybackCommand::Locate {
                timeline_us: 200,
                rate: ShuttleRate::NORMAL,
            },
        ),
        PlaybackCommand::Locate {
            timeline_us: 200,
            rate: ShuttleRate::NORMAL,
        }
    );
    assert_eq!(
        coalesce_commands(
            &PlaybackCommand::Locate {
                timeline_us: 100,
                rate: ShuttleRate::NORMAL,
            },
            PlaybackCommand::Pause,
        ),
        PlaybackCommand::Locate {
            timeline_us: 100,
            rate: ShuttleRate::PAUSED,
        }
    );
    assert_eq!(
        coalesce_commands(
            &PlaybackCommand::Pause,
            PlaybackCommand::Locate {
                timeline_us: 300,
                rate: ShuttleRate::NORMAL,
            },
        ),
        PlaybackCommand::Locate {
            timeline_us: 300,
            rate: ShuttleRate::NORMAL,
        }
    );
    assert_eq!(
        coalesce_commands(&PlaybackCommand::Pause, PlaybackCommand::Pause),
        PlaybackCommand::Pause
    );
}

#[test]
fn single_pending_coalescing_replaces_intent_and_keeps_disconnected_and_final_command()
-> Result<(), Box<dyn std::error::Error>> {
    let (sender, receiver) = command_queue();
    assert!(
        sender
            .try_send(
                PlaybackCommand::Locate {
                    timeline_us: 100,
                    rate: ShuttleRate::NORMAL,
                },
                1
            )
            .is_ok()
    );
    assert!(
        sender
            .try_send(
                PlaybackCommand::Locate {
                    timeline_us: 900_000,
                    rate: ShuttleRate::NORMAL,
                },
                2
            )
            .is_ok()
    );
    assert!(
        sender
            .try_send(
                PlaybackCommand::Locate {
                    timeline_us: 777_000,
                    rate: ShuttleRate::NORMAL,
                },
                3
            )
            .is_ok()
    );
    assert!(sender.try_send(PlaybackCommand::Pause, 4).is_ok());
    drop(sender);
    let final_command = receiver.try_recv()?;
    assert_eq!(final_command.command_id, 4);
    assert_eq!(
        final_command.command,
        PlaybackCommand::Locate {
            timeline_us: 777_000,
            rate: ShuttleRate::PAUSED,
        }
    );
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    Ok(())
}

#[test]
fn playback_command_disconnect_and_coalesced_final_pause_without_audio_device()
-> Result<(), Box<dyn std::error::Error>> {
    let _test_guard = playback_test_guard();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_worker = Arc::clone(&gate);
    let playback = DevicePlayback::spawn(move || {
        let (lock, ready) = &*gate_worker;
        let mut released = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !*released {
            released = ready.wait(released).unwrap_or_else(PoisonError::into_inner);
        }
        Ok(SilentSource)
    })?;
    let session_id = playback.session_id();
    let mut accepted = true;
    for index in 0..64_i64 {
        accepted &= playback
            .try_command_with_id(
                PlaybackCommand::Locate {
                    timeline_us: index + 1,
                    rate: ShuttleRate::PAUSED,
                },
                index as u64 + 1,
            )
            .is_ok();
    }
    accepted &= playback
        .try_command_with_id(
            PlaybackCommand::Locate {
                timeline_us: 777_000,
                rate: ShuttleRate::NORMAL,
            },
            100,
        )
        .is_ok();
    accepted &= playback
        .try_command_with_id(PlaybackCommand::Pause, 101)
        .is_ok();
    {
        let (lock, ready) = &*gate;
        let mut released = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *released = true;
        ready.notify_all();
    }
    assert!(accepted, "nonblocking command delivery rejected a command");
    let snapshot = playback
        .wait_for_clock_snapshot(Duration::from_secs(2), |snapshot| {
            snapshot.session_id == session_id
                && snapshot.state.anchor_timeline_us == 777_000
                && snapshot.state.speed == ShuttleRate::PAUSED
                && snapshot.command_id == 101
        })
        .ok_or("final coalesced Locate/Pause was not delivered")?;
    assert_eq!(snapshot.command_id, 101);
    assert!(playback.try_tagged_event().is_none());
    drop(playback);
    Ok(())
}

#[test]
fn only_a_running_timeline_advances_during_device_startup() {
    let ready_after = Duration::from_millis(250);
    assert_eq!(super::StartMode::advance(0, ready_after), 250_000);
    assert_eq!(super::StartMode::advance(123_000, ready_after), 373_000);
    assert_eq!(
        super::StartMode::advance(TimeUs::MAX, ready_after),
        TimeUs::MAX
    );
}

#[test]
fn opening_output_does_not_advance_the_requested_start() -> Result<(), Box<dyn std::error::Error>> {
    let _test_guard = playback_test_guard();
    let playback = DevicePlayback::spawn(|| Ok(SilentSource))?;
    // Device notification runs on the worker between opening the stream and
    // committing the first playing anchor. Hold it there until the test releases it.
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Mutex::new(entered_tx);
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    playback.set_event_waker(Arc::new(move || {
        let _ = entered_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send(());
        let _ = release_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv();
    }));
    playback.try_command(PlaybackCommand::Locate {
        timeline_us: 0,
        rate: ShuttleRate::NORMAL,
    })?;
    entered_rx.recv_timeout(Duration::from_secs(3))?;
    release_tx.send(())?;
    drop(release_tx);
    loop {
        let envelope = playback.events.recv_timeout(Duration::from_secs(3))?;
        match envelope.event {
            PlaybackEvent::WaitingForDevice => return Ok(()),
            PlaybackEvent::Device { .. } => {}
            PlaybackEvent::Fault(error) => return Err(error.into()),
            PlaybackEvent::EndOfInput => {
                // A zero-length source drains at the first anchor.
                let snapshot = playback.clock_snapshot().ok_or("missing clock")?;
                assert_eq!(snapshot.command_id, envelope.command_id);
                assert_eq!(snapshot.state.anchor_timeline_us, 0);
                break;
            }
        }
    }
    Ok(())
}

#[test]
fn worker_tags_output_events_and_rejects_stale_session_clocks()
-> Result<(), Box<dyn std::error::Error>> {
    let _test_guard = playback_test_guard();
    let first = DevicePlayback::spawn(|| Ok(SilentSource))?;
    let first_session = first.session_id();
    assert!(
        first
            .try_command_with_id(
                PlaybackCommand::Locate {
                    timeline_us: 500_000,
                    rate: ShuttleRate::NORMAL,
                },
                7
            )
            .is_ok()
    );
    let waiting = loop {
        let envelope = first.events.recv_timeout(Duration::from_secs(2))?;
        if matches!(
            envelope.event,
            PlaybackEvent::WaitingForDevice | PlaybackEvent::Device { .. }
        ) {
            break envelope;
        }
    };
    assert_eq!(waiting.session_id, first_session);
    assert_eq!(waiting.command_id, 7);
    // Pausing and restarting at the same position still gets a fresh command id.
    assert!(first.try_command_with_id(PlaybackCommand::Pause, 8).is_ok());
    assert!(
        first
            .try_command_with_id(
                PlaybackCommand::Locate {
                    timeline_us: 500_000,
                    rate: ShuttleRate::NORMAL,
                },
                9
            )
            .is_ok()
    );
    first
        .wait_for_clock_snapshot(Duration::from_secs(2), |snapshot| {
            snapshot.command_id == 9 && snapshot.state.anchor_timeline_us == 500_000
        })
        .ok_or("restarted same-position command was not published")?;
    let old_handle = first.sync_handle();
    drop(first);
    let second = DevicePlayback::spawn(|| Ok(SilentSource))?;
    assert_ne!(second.session_id(), first_session);
    let snapshot = second.clock_snapshot().ok_or("second session clock")?;
    assert_eq!(snapshot.session_id, second.session_id());
    assert_eq!(snapshot.command_id, 0);
    assert!(old_handle.clock_snapshot().is_none());
    assert!(old_handle.try_clock_snapshot().is_none());
    Ok(())
}

#[test]
fn worker_starts_paused_without_output_events() -> Result<(), Box<dyn std::error::Error>> {
    let _test_guard = playback_test_guard();
    let playback = DevicePlayback::spawn(|| Ok(SilentSource))?;
    let snapshot = playback.clock_snapshot().ok_or("initial session clock")?;
    assert_eq!(snapshot.state.speed, ShuttleRate::PAUSED);
    assert_eq!(snapshot.state.anchor_timeline_us, 0);
    assert!(playback.try_tagged_event().is_none());
    Ok(())
}

#[test]
fn source_error_publishes_tagged_fault_closes_events_and_marks_worker_exited()
-> Result<(), Box<dyn std::error::Error>> {
    let _test_guard = playback_test_guard();
    let playback = DevicePlayback::spawn::<SilentSource>(|| {
        Err(AudioError::InvalidPcm("broken test source"))
    })?;
    let session_id = playback.session_id();
    loop {
        match playback.events.recv_timeout(Duration::from_secs(2)) {
            Ok(envelope) => {
                if let PlaybackEvent::Fault(message) = envelope.event {
                    assert_eq!(envelope.session_id, session_id);
                    assert!(message.contains("broken test source"));
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err("event channel closed before the source fault was delivered".into());
            }
            Err(error) => return Err(error.into()),
        }
    }
    loop {
        match playback.events.recv_timeout(Duration::from_secs(2)) {
            Ok(_) => {}
            Err(RecvTimeoutError::Disconnected) => break,
            Err(error) => return Err(error.into()),
        }
    }
    assert!(playback.is_worker_exited());
    Ok(())
}

#[test]
fn stream_reports_drain_partial_callbacks_across_reopens() -> Result<(), Box<dyn std::error::Error>>
{
    let mut diagnostics = super::StreamDiagnostics::default();
    let clock = crate::ClockSeqlock::new(crate::ClockState::STOPPED);
    let timing = crate::DeviceTiming {
        device_rate: 48000,
        callback_monotonic_ns: 0,
        output_latency_samples: 0,
    };
    for (index, reason) in ["pause", "end_of_input", "reconnect"]
        .into_iter()
        .enumerate()
    {
        let (mut writer, mut reader) = crate::device_audio_ring(8)?;
        let mut out = [0.0; 8];
        reader.render(&mut out, 2, timing, &clock, |v| v);
        assert_eq!(writer.take_underruns(), 0);
        assert!(writer.try_set_anchor(0, ShuttleRate::NORMAL));
        assert_eq!(writer.push_planar(&[0.0], &[0.0]), 1);
        reader.render(&mut out, 2, timing, &clock, |v| v);
        drop(reader);
        diagnostics.report(&writer, reason);
        diagnostics.report(&writer, "interval");
        assert_eq!(diagnostics.underruns, index as u64 + 1);
    }
    Ok(())
}

#[test]
fn audio_reconfigure_test_tone_commands_are_not_coalesced_and_apply_reconnect_policy()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::HardwareSettings;

    let config = AudioOutputConfig::from_hardware(&HardwareSettings {
        audio_host: Some("ALSA".to_owned()),
        audio_device: Some("Built-in Output".to_owned()),
        audio_sample_rate: Some(48_000),
        audio_buffer_frames: Some(256),
        audio_reconnect: false,
        ..HardwareSettings::default()
    });
    assert_eq!(config.host.as_deref(), Some("ALSA"));
    assert_eq!(config.device.as_deref(), Some("Built-in Output"));
    assert_eq!(config.sample_rate, Some(48_000));
    assert_eq!(config.buffer_frames, Some(256));
    assert!(!config.reconnects());

    let (sender, receiver) = command_queue();
    let commands = [
        PlaybackCommand::ReconfigureAudio(config),
        PlaybackCommand::PlayTestTone {
            frequency_hz: 440.0,
            level_dbfs: -18.0,
        },
        PlaybackCommand::StopTestTone,
    ];
    for (index, command) in commands.iter().cloned().enumerate() {
        assert!(sender.try_send(command, index as u64 + 1).is_ok());
    }
    drop(sender);
    let received: Vec<PlaybackCommand> = std::iter::from_fn(|| receiver.try_recv().ok())
        .map(|queued| queued.command)
        .collect();
    assert_eq!(received, commands);

    let _test_guard = playback_test_guard();
    let playback = DevicePlayback::spawn(|| Ok(SilentSource))?;
    playback.try_command_with_id(
        PlaybackCommand::PlayTestTone {
            frequency_hz: 440.0,
            level_dbfs: -18.0,
        },
        20,
    )?;
    playback.try_command_with_id(PlaybackCommand::StopTestTone, 21)?;
    playback.try_command_with_id(
        PlaybackCommand::ReconfigureAudio(AudioOutputConfig {
            reconnect: false,
            ..AudioOutputConfig::default()
        }),
        22,
    )?;
    playback
        .wait_for_clock_snapshot(Duration::from_secs(2), |snapshot| {
            snapshot.command_id == 22 && snapshot.state.speed == ShuttleRate::PAUSED
        })
        .ok_or("reconfigure command was not applied by the existing worker")?;
    assert!(!playback.is_worker_exited());
    Ok(())
}
