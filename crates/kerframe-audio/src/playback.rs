//! Native output transport. Device recovery and rendering never run in a callback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use kerframe_core::{ProjectSnapshot, TimeUs};
use thiserror::Error;

use crate::meters::MeterSeqlock;
use crate::{
    AudioDeviceReader, AudioDeviceWriter, AudioError, ClockSeqlock, ClockState, DeviceRenderer,
    DeviceTiming, LoudnessMeter, LoudnessReading, PlaybackMeters, PlaybackSource, ShuttleRate,
    device_audio_ring,
};

const BLOCK: usize = 1024;
const RING_FRAMES: usize = 8192;
const MAX_RING_FRAMES: usize = 65_536;
const POLL: Duration = Duration::from_millis(3);
const DEVICE_POLL: Duration = Duration::from_millis(500);
const FIRST_RETRY: Duration = Duration::from_millis(50);
const MAX_RETRY: Duration = Duration::from_secs(2);
const VU_RELEASE_SECONDS: f32 = 0.3;

static CLOCK: ClockSeqlock = ClockSeqlock::new(ClockState::STOPPED);
static MONOTONIC_START: OnceLock<Instant> = OnceLock::new();
static OWNED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaybackCommand {
    /// Play, seek or change shuttle speed at an absolute timeline timestamp.
    Locate {
        timeline_us: TimeUs,
        rate: ShuttleRate,
    },
    Pause,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaybackEvent {
    Device {
        name: String,
        sample_rate: u32,
        channels: u16,
    },
    WaitingForDevice,
    EndOfInput,
    Fault(String),
}

#[derive(Debug, Error)]
pub enum PlaybackError {
    #[error("the audio device already has a Kerframe playback owner")]
    InUse,
    #[error("cannot start the audio worker: {0}")]
    Worker(#[from] std::io::Error),
    #[error("no usable output audio device")]
    MissingOutput,
    #[error("unsupported audio device format: {0:?}")]
    SampleFormat(SampleFormat),
    #[error("invalid audio output configuration: {0}")]
    Config(&'static str),
    #[error("audio device: {0}")]
    Device(#[from] cpal::Error),
    #[error(transparent)]
    Source(#[from] AudioError),
}

/// Nonblocking transport handle. Its worker exclusively owns the CPAL stream.
pub struct DevicePlayback {
    commands: Option<SyncSender<PlaybackCommand>>,
    events: Receiver<PlaybackEvent>,
    shutdown: Arc<AtomicBool>,
    meters: Arc<MeterSeqlock>,
    project: Arc<ArcSwapOption<ProjectSnapshot>>,
    worker: Option<JoinHandle<()>>,
}

struct Lease;
impl Drop for Lease {
    fn drop(&mut self) {
        OWNED.store(false, Ordering::Release);
    }
}

impl DevicePlayback {
    /// Starts paused. Constructing the source on the worker also supports media
    /// adapters whose decoder contexts must stay on their owning thread.
    pub fn spawn<S: PlaybackSource + 'static>(
        source: impl FnOnce() -> Result<S, AudioError> + Send + 'static,
    ) -> Result<Self, PlaybackError> {
        if OWNED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PlaybackError::InUse);
        }
        let lease = Lease;
        publish_paused(0);
        MONOTONIC_START.get_or_init(Instant::now);
        let (commands, command_rx) = mpsc::sync_channel(16);
        let (event_tx, events) = mpsc::sync_channel(16);
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let meters = Arc::new(MeterSeqlock::new());
        let shared_meters = Arc::clone(&meters);
        let project = Arc::new(ArcSwapOption::<ProjectSnapshot>::empty());
        let worker_project = Arc::clone(&project);
        let worker = thread::Builder::new()
            .name("kerframe-audio-out".to_owned())
            .spawn(move || {
                let _lease = lease;
                let result = match source() {
                    Ok(mut source) => run(
                        &mut source,
                        &command_rx,
                        &event_tx,
                        &worker_shutdown,
                        &shared_meters,
                        &worker_project,
                    ),
                    Err(error) => {
                        publish_paused(0);
                        Err(PlaybackError::from(error))
                    }
                };
                if let Err(error) = result {
                    let _ = event_tx.try_send(PlaybackEvent::Fault(error.to_string()));
                }
            })?;
        Ok(Self {
            commands: Some(commands),
            events,
            shutdown,
            meters,
            project,
            worker: Some(worker),
        })
    }

    /// The caller can coalesce a newer locate if the command queue is full.
    pub fn try_command(
        &self,
        command: PlaybackCommand,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        let Some(commands) = &self.commands else {
            return Err(TrySendError::Disconnected(command));
        };
        commands.try_send(command)
    }

    #[must_use]
    pub fn try_event(&self) -> Option<PlaybackEvent> {
        self.events.try_recv().ok()
    }

    /// Publishes a newer immutable project snapshot to the running worker
    /// without reopening the CPAL stream.
    pub fn update_project(&self, snapshot: Arc<ProjectSnapshot>) {
        self.project.store(Some(snapshot));
    }

    /// Lock-free VU + EBU R128 snapshot published by the audio worker.
    #[must_use]
    pub fn try_meters(&self) -> Option<PlaybackMeters> {
        self.meters.try_snapshot()
    }

    /// Last worker-side EBU R128 reading. The CPAL callback never locks or meters.
    #[must_use]
    pub fn try_loudness(&self) -> Option<LoudnessReading> {
        self.try_meters().map(|meters| meters.loudness)
    }

    #[must_use]
    pub fn try_clock(&self) -> Option<ClockState> {
        CLOCK.try_snapshot()
    }

    #[must_use]
    pub fn try_playhead_us(&self) -> Option<TimeUs> {
        self.try_clock()
            .map(|state| state.playhead_us(monotonic_ns()))
    }
}

impl Drop for DevicePlayback {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        drop(self.commands.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Outlet {
    // Drop the stream (and its consumer) before the producer.
    _stream: cpal::Stream,
    writer: AudioDeviceWriter,
    failed: Arc<AtomicBool>,
    id: Option<cpal::DeviceId>,
    rate: u32,
}

#[derive(Clone, Copy)]
struct Drain {
    target_us: TimeUs,
    forward: bool,
    generation: u64,
}

fn reset_meters(meters: &MeterSeqlock, state: &mut PlaybackMeters) {
    *state = PlaybackMeters::default();
    meters.reset();
}

fn update_vu(state: &mut PlaybackMeters, left: &[f32], right: &[f32], rate: u32) {
    let peak = |samples: &[f32]| {
        samples
            .iter()
            .fold(0.0f32, |max, &sample| max.max(sample.abs()))
    };
    let peak_left = peak(left);
    let peak_right = peak(right);
    let decay = if rate == 0 || left.is_empty() {
        1.0
    } else {
        (-(left.len() as f32) / (rate as f32 * VU_RELEASE_SECONDS)).exp()
    };
    state.vu_left = peak_left.max(state.vu_left * decay);
    state.vu_right = peak_right.max(state.vu_right * decay);
}

fn refresh_awaiting(awaiting: &mut Option<u64>) {
    let Some(generation) = *awaiting else {
        return;
    };
    if CLOCK.try_anchor_generation() == Some(generation) {
        *awaiting = None;
    }
}

fn paused_position(pending: Option<TimeUs>, awaiting: &mut Option<u64>, retired: TimeUs) -> TimeUs {
    refresh_awaiting(awaiting);
    if pending.is_some() || awaiting.is_some() {
        retired
    } else {
        last_playhead()
    }
}

fn run(
    source: &mut impl PlaybackSource,
    commands: &Receiver<PlaybackCommand>,
    events: &SyncSender<PlaybackEvent>,
    shutdown: &AtomicBool,
    meters: &MeterSeqlock,
    project_snapshots: &ArcSwapOption<ProjectSnapshot>,
) -> Result<(), PlaybackError> {
    let host = cpal::default_host();
    let mut outlet: Option<Outlet> = None;
    let mut renderer: Option<DeviceRenderer> = None;
    let mut meter: Option<LoudnessMeter> = None;
    let mut meter_due = Instant::now();
    let mut inbox: Option<PlaybackCommand> = None;
    let mut pending: Option<TimeUs> = None;
    let mut awaiting: Option<u64> = None;
    let mut retired: TimeUs = 0;
    let mut speed = ShuttleRate::PAUSED;
    let mut anchor_us: TimeUs = 0;
    let mut active_generation: u64 = 0;
    let mut rendered_frames: i64 = 0;
    let mut draining: Option<Drain> = None;
    let mut probe_due = Instant::now();
    let mut retry_due = Instant::now();
    let mut retry = FIRST_RETRY;
    let mut awaiting_notice = false;
    let mut left = [0.0; BLOCK];
    let mut right = [0.0; BLOCK];
    let mut meter_state = PlaybackMeters::default();
    let mut applied_snapshot: Option<Arc<ProjectSnapshot>> = None;
    publish_paused(0);

    while !shutdown.load(Ordering::Acquire) {
        refresh_awaiting(&mut awaiting);
        if let Some(drain) = draining
            && CLOCK.try_anchor_generation() == Some(drain.generation)
        {
            awaiting = None;
            let playhead = CLOCK.snapshot().playhead_us(monotonic_ns());
            let reached = if drain.forward {
                playhead >= drain.target_us
            } else {
                playhead <= drain.target_us
            };
            if reached {
                draining = None;
                outlet = None;
                renderer = None;
                pending = None;
                speed = ShuttleRate::PAUSED;
                retired = drain.target_us;
                publish_paused(drain.target_us);
                let _ = events.try_send(PlaybackEvent::EndOfInput);
            }
        }
        let observed_snapshot = project_snapshots.load_full();
        if let Some(snapshot) = observed_snapshot.filter(|snapshot| {
            applied_snapshot
                .as_ref()
                .is_none_or(|previous| !Arc::ptr_eq(previous, snapshot))
        }) {
            let playing = speed != ShuttleRate::PAUSED && renderer.is_some();
            let can_reanchor = !playing
                || outlet
                    .as_ref()
                    .is_some_and(|output| output.writer.has_anchor_slot());
            if can_reanchor {
                match source.update_project(Arc::clone(&snapshot)) {
                    Ok(()) => {
                        if playing {
                            let position = CLOCK.snapshot().playhead_us(monotonic_ns()).max(0);
                            let Some(output) = outlet.as_mut() else {
                                continue;
                            };
                            if output.writer.try_set_anchor(position, speed) {
                                let generation = output.writer.generation();
                                match DeviceRenderer::new(source, position, output.rate, speed) {
                                    Ok(new_renderer) => {
                                        renderer = Some(new_renderer);
                                        meter = match LoudnessMeter::new(output.rate) {
                                            Ok(new_meter) => Some(new_meter),
                                            Err(error) => {
                                                tracing::warn!(
                                                    %error,
                                                    "playback loudness meter disabled"
                                                );
                                                None
                                            }
                                        };
                                        reset_meters(meters, &mut meter_state);
                                        meter_due = Instant::now();
                                        anchor_us = position;
                                        active_generation = generation;
                                        rendered_frames = 0;
                                        awaiting = Some(generation);
                                        draining = None;
                                        pending = None;
                                    }
                                    Err(error) => {
                                        applied_snapshot = Some(snapshot);
                                        let _ = events
                                            .try_send(PlaybackEvent::Fault(error.to_string()));
                                        outlet = None;
                                        renderer = None;
                                        draining = None;
                                        pending = None;
                                        awaiting = None;
                                        speed = ShuttleRate::PAUSED;
                                        retired = position;
                                        publish_paused(position);
                                        continue;
                                    }
                                }
                            }
                        }
                        applied_snapshot = Some(snapshot);
                    }
                    Err(error) => {
                        applied_snapshot = Some(snapshot);
                        let _ = events.try_send(PlaybackEvent::Fault(error.to_string()));
                        outlet = None;
                        renderer = None;
                        draining = None;
                        pending = None;
                        awaiting = None;
                        speed = ShuttleRate::PAUSED;
                        publish_paused(retired);
                        continue;
                    }
                }
            }
        }
        let can_fill = outlet
            .as_ref()
            .is_some_and(|output| output.writer.free_frames() > 0)
            && renderer.is_some()
            && speed != ShuttleRate::PAUSED;
        let mut command = if let Some(command) = inbox.take() {
            Some(command)
        } else if can_fill {
            match commands.try_recv() {
                Ok(command) => Some(command),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => break,
            }
        } else {
            match commands.recv_timeout(POLL) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };
        while let Some(current) = command.take() {
            match current {
                PlaybackCommand::Pause => {
                    outlet = None;
                    renderer = None;
                    meter = None;
                    reset_meters(meters, &mut meter_state);
                    draining = None;
                    let position = paused_position(pending, &mut awaiting, retired);
                    pending = None;
                    awaiting = None;
                    speed = ShuttleRate::PAUSED;
                    retired = position;
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                    publish_paused(position);
                }
                PlaybackCommand::Locate { timeline_us, rate } => {
                    retired = timeline_us.max(0);
                    speed = rate;
                    renderer = None;
                    draining = None;
                    awaiting = None;
                    active_generation = 0;
                    rendered_frames = 0;
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                    if rate == ShuttleRate::PAUSED {
                        outlet = None;
                        meter = None;
                        reset_meters(meters, &mut meter_state);
                        pending = None;
                        publish_paused(retired);
                    } else {
                        pending = Some(retired);
                        if outlet.is_none() {
                            publish_paused(retired);
                        }
                        retry_due = Instant::now();
                    }
                }
            }
            command = match commands.try_recv() {
                Ok(next) => Some(next),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => break,
            };
        }
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if speed == ShuttleRate::PAUSED {
            continue;
        }
        let now = Instant::now();
        let device_changed = if now >= probe_due {
            probe_due = now + DEVICE_POLL;
            outlet
                .as_ref()
                .is_some_and(|old| host.default_output_device().and_then(|x| x.id().ok()) != old.id)
        } else {
            false
        };
        if device_changed
            || outlet
                .as_ref()
                .is_some_and(|output| output.failed.load(Ordering::Acquire))
        {
            outlet = None;
            renderer = None;
            draining = None;
            let position = paused_position(pending, &mut awaiting, retired);
            retired = position;
            pending = Some(retired);
            awaiting = None;
            publish_paused(retired);
            retry_due = now;
        }
        if outlet.is_none() && now >= retry_due {
            match open_output(&host, retired, events) {
                Ok(open) => {
                    outlet = Some(open);
                    pending.get_or_insert(retired);
                    awaiting = None;
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                }
                Err(error @ (PlaybackError::SampleFormat(_) | PlaybackError::Config(_))) => {
                    let _ = events.try_send(PlaybackEvent::Fault(error.to_string()));
                    outlet = None;
                    renderer = None;
                    draining = None;
                    pending = None;
                    awaiting = None;
                    speed = ShuttleRate::PAUSED;
                    publish_paused(retired);
                    continue;
                }
                Err(_) => {
                    if !awaiting_notice {
                        let _ = events.try_send(PlaybackEvent::WaitingForDevice);
                        awaiting_notice = true;
                    }
                    retry_due = now + retry;
                    retry = (retry * 2).min(MAX_RETRY);
                }
            }
        }
        if outlet.is_none() {
            continue;
        }
        if let Some(position) = pending {
            let mut renderer_error = None;
            let mut anchor_set = false;
            if let Some(output) = outlet.as_mut() {
                if !output.writer.has_anchor_slot() {
                    continue;
                }
                match DeviceRenderer::new(source, position, output.rate, speed) {
                    Ok(new_renderer) => {
                        if output.writer.try_set_anchor(position, speed) {
                            let generation = output.writer.generation();
                            renderer = Some(new_renderer);
                            meter = match LoudnessMeter::new(output.rate) {
                                Ok(new_meter) => Some(new_meter),
                                Err(error) => {
                                    tracing::warn!(%error, "playback loudness meter disabled");
                                    None
                                }
                            };
                            reset_meters(meters, &mut meter_state);
                            meter_due = now;
                            anchor_us = position;
                            active_generation = generation;
                            rendered_frames = 0;
                            awaiting = Some(generation);
                            pending = None;
                            anchor_set = true;
                        }
                    }
                    Err(error) => renderer_error = Some(error),
                }
            }
            if let Some(error) = renderer_error {
                let _ = events.try_send(PlaybackEvent::Fault(error.to_string()));
                outlet = None;
                renderer = None;
                draining = None;
                pending = None;
                awaiting = None;
                speed = ShuttleRate::PAUSED;
                retired = position;
                publish_paused(position);
                continue;
            }
            if !anchor_set {
                continue;
            }
        }
        let mut render_error = None;
        loop {
            if shutdown.load(Ordering::Acquire) {
                break;
            }
            if let Ok(command) = commands.try_recv() {
                inbox = Some(command);
                break;
            }
            let Some(output) = outlet.as_mut() else {
                break;
            };
            let Some(active) = renderer.as_mut() else {
                break;
            };
            let space = output.writer.free_frames().min(BLOCK);
            if space == 0 {
                break;
            }
            let count = match active.render(source, &mut left[..space], &mut right[..space]) {
                Ok(count) => count,
                Err(error) => {
                    render_error = Some(error);
                    break;
                }
            };
            if count == 0 {
                let num = i128::from(speed.numerator());
                let den = i128::from(output.rate) * i128::from(speed.denominator());
                let delta_us = if den == 0 {
                    0
                } else {
                    i128::from(rendered_frames) * 1_000_000 * num / den
                };
                let target_us =
                    (i128::from(anchor_us) + delta_us).clamp(0, i128::from(TimeUs::MAX)) as TimeUs;
                draining = Some(Drain {
                    target_us,
                    forward: speed.numerator() > 0,
                    generation: active_generation,
                });
                renderer = None;
                break;
            }
            let written = output.writer.push_planar(&left[..count], &right[..count]);
            debug_assert_eq!(written, count, "reader only frees space");
            update_vu(
                &mut meter_state,
                &left[..written],
                &right[..written],
                output.rate,
            );
            let mut meter_error = false;
            if let Some(active_meter) = &mut meter {
                if let Err(error) = active_meter.push(&left[..written], &right[..written]) {
                    tracing::warn!(%error, "playback loudness meter disabled");
                    meter_error = true;
                } else if now >= meter_due {
                    match active_meter.reading() {
                        Ok(reading) => {
                            meter_state.loudness = reading;
                            meter_due = now + Duration::from_millis(100);
                        }
                        Err(error) => {
                            tracing::warn!(%error, "playback loudness meter disabled");
                            meter_error = true;
                        }
                    }
                }
            }
            if meter_error {
                meter = None;
                reset_meters(meters, &mut meter_state);
            } else {
                meters.publish(meter_state);
            }
            rendered_frames = rendered_frames.saturating_add(written as i64);
        }
        if let Some(error) = render_error {
            let _ = events.try_send(PlaybackEvent::Fault(error.to_string()));
            outlet = None;
            renderer = None;
            draining = None;
            let position = paused_position(pending, &mut awaiting, retired);
            pending = None;
            awaiting = None;
            speed = ShuttleRate::PAUSED;
            retired = position;
            publish_paused(position);
        }
    }
    drop(outlet);
    let position = paused_position(pending, &mut awaiting, retired);
    publish_paused(position);
    Ok(())
}

fn open_output(
    host: &cpal::Host,
    position: TimeUs,
    events: &SyncSender<PlaybackEvent>,
) -> Result<Outlet, PlaybackError> {
    let device = host
        .default_output_device()
        .ok_or(PlaybackError::MissingOutput)?;
    let id = device.id().ok();
    let preferred = device.default_output_config()?;
    let format = preferred.sample_format();
    let config = preferred.config();
    if config.channels == 0 {
        return Err(PlaybackError::Config("output has no channels"));
    }
    let sample_rate = preferred.sample_rate();
    let ring_frames = (sample_rate as usize / 10).clamp(RING_FRAMES, MAX_RING_FRAMES);
    let (mut writer, reader) = device_audio_ring(ring_frames)?;
    // Seed the paused position before the stream can invoke its first callback.
    if !writer.try_set_anchor(position, ShuttleRate::PAUSED) {
        return Err(PlaybackError::Config(
            "cannot seed the initial output anchor",
        ));
    }
    publish_paused(position);
    let failed = Arc::new(AtomicBool::new(false));
    let stream = match format {
        SampleFormat::I8 => build::<i8>(&device, config, reader, &failed),
        SampleFormat::I16 => build::<i16>(&device, config, reader, &failed),
        SampleFormat::I24 => build::<cpal::I24>(&device, config, reader, &failed),
        SampleFormat::I32 => build::<i32>(&device, config, reader, &failed),
        SampleFormat::I64 => build::<i64>(&device, config, reader, &failed),
        SampleFormat::U8 => build::<u8>(&device, config, reader, &failed),
        SampleFormat::U16 => build::<u16>(&device, config, reader, &failed),
        SampleFormat::U24 => build::<cpal::U24>(&device, config, reader, &failed),
        SampleFormat::U32 => build::<u32>(&device, config, reader, &failed),
        SampleFormat::U64 => build::<u64>(&device, config, reader, &failed),
        SampleFormat::F32 => build::<f32>(&device, config, reader, &failed),
        SampleFormat::F64 => build::<f64>(&device, config, reader, &failed),
        _ => return Err(PlaybackError::SampleFormat(format)),
    }?;
    stream.play()?;
    let channels = preferred.channels();
    let name = device
        .description()
        .map_or_else(|_| "Default output".to_owned(), |d| d.name().to_owned());
    let _ = events.try_send(PlaybackEvent::Device {
        name,
        sample_rate,
        channels,
    });
    Ok(Outlet {
        _stream: stream,
        writer,
        failed,
        id,
        rate: sample_rate,
    })
}

fn build<T: SizedSample + FromSample<f32> + Copy>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut reader: AudioDeviceReader,
    failed: &Arc<AtomicBool>,
) -> Result<cpal::Stream, PlaybackError> {
    let rate = config.sample_rate;
    let channels = usize::from(config.channels);
    let flag = Arc::clone(failed);
    Ok(device.build_output_stream(
        config,
        move |output: &mut [T], info| {
            let timestamp = info.timestamp();
            let elapsed = timestamp
                .playback
                .saturating_duration_since(timestamp.callback);
            let latency_frames = elapsed.as_nanos() * u128::from(rate) / 1_000_000_000;
            reader.render(
                output,
                channels,
                DeviceTiming {
                    device_rate: rate,
                    callback_monotonic_ns: monotonic_ns(),
                    output_latency_samples: u64::try_from(latency_frames).unwrap_or(u64::MAX),
                },
                &CLOCK,
                T::from_sample,
            );
        },
        move |_| flag.store(true, Ordering::Release),
        Some(Duration::from_secs(2)),
    )?)
}

fn monotonic_ns() -> u64 {
    MONOTONIC_START
        .get()
        .and_then(|start| u64::try_from(start.elapsed().as_nanos()).ok())
        .unwrap_or(u64::MAX)
}

fn last_playhead() -> TimeUs {
    CLOCK.snapshot().playhead_us(monotonic_ns())
}

fn publish_paused(timeline_us: TimeUs) {
    CLOCK.publish(ClockState {
        anchor_timeline_us: timeline_us,
        ..ClockState::STOPPED
    });
}
