//! Native output transport. Device recovery and rendering never run in a callback.

use cpal::SampleFormat;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use kerframe_core::{ProjectSnapshot, TimeUs};
use thiserror::Error;

use crate::clock::ClockTag;
use crate::meters::MeterSeqlock;
use crate::{
    AudioDeviceReader, AudioDeviceWriter, AudioError, ClockSeqlock, ClockSnapshot, ClockState,
    DeviceRenderer, DeviceTiming, LiveAudioOverride, LoudnessMeter, LoudnessReading,
    PlaybackMeters, PlaybackSource, ProjectUpdate, ShuttleRate, device_audio_ring,
};

const BLOCK: usize = 1024;
const RING_FRAMES: usize = 8192;
const MAX_RING_FRAMES: usize = 65_536;
const POLL: Duration = Duration::from_millis(3);
const PAUSE_DROP_DELAY: Duration = Duration::from_millis(20);
const MAX_QUEUED_COMMANDS: usize = 128;
const DEVICE_POLL: Duration = Duration::from_millis(500);
const FIRST_RETRY: Duration = Duration::from_millis(50);
const MAX_RETRY: Duration = Duration::from_secs(2);
const VU_RELEASE_SECONDS: f32 = 0.3;

static CLOCK: ClockSeqlock = ClockSeqlock::new(ClockState::STOPPED);
static MONOTONIC_START: OnceLock<Instant> = OnceLock::new();
static OWNED: AtomicBool = AtomicBool::new(false);
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

mod audio_io;
mod commands;
mod test_tone;

pub use audio_io::{AudioDeviceInfo, AudioHostInfo, AudioOutputConfig, enumerate_audio_outputs};
use audio_io::{open_output, resolve_host, same_output_device};
#[cfg(test)]
use commands::coalesce_commands;
use commands::{
    CommandQueue, CommandQueueState, CommandReceiver, CommandSender, QueuedCommand, StartMode,
};
use test_tone::{TestTone, disable_test_tone, fill_test_tone};

#[derive(Clone, Debug, PartialEq)]
pub enum PlaybackCommand {
    /// Play, seek or change shuttle speed at an absolute timeline timestamp.
    Locate {
        timeline_us: TimeUs,
        rate: ShuttleRate,
    },
    Pause,
    /// Prefill output from `timeline_us` while holding the device gate closed until the
    /// matching [`Self::StartArmed`] token or a newer arm replaces it.
    Arm {
        timeline_us: TimeUs,
        rate: ShuttleRate,
        token: u64,
    },
    /// Opens a previously armed gate if `token` still matches the active arm.
    StartArmed {
        token: u64,
    },
    /// Pauses, preserves the audible position and reopens the existing worker stream under
    /// the supplied device configuration without creating a second `DevicePlayback`.
    ReconfigureAudio(AudioOutputConfig),
    /// Pauses the timeline and renders a deterministic calibration sine through the same
    /// `DevicePlayback` output ring.
    PlayTestTone {
        frequency_hz: f32,
        level_dbfs: f32,
    },
    /// Stops the calibration tone and leaves the transport paused.
    StopTestTone,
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

/// Event tagged with the audio session and command that produced it so the UI can discard
/// delayed events from an earlier command or session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaybackEventEnvelope {
    pub event: PlaybackEvent,
    pub session_id: u64,
    pub command_id: u64,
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

struct PlaybackShared {
    telemetry: OnceLock<Arc<kerframe_core::telemetry::TelemetryStore>>,
    commands: CommandSender,
    session_id: u64,
    next_command_id: AtomicU64,
    meters: Arc<MeterSeqlock>,
    project: Arc<ArcSwapOption<ProjectSnapshot>>,
    live_audio: LiveAudioOverride,
    event_waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    worker_exited: AtomicBool,
    state_generation: Mutex<u64>,
    state_ready: Condvar,
}

impl PlaybackShared {
    fn try_command_with_id(
        &self,
        command: PlaybackCommand,
        command_id: u64,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        self.commands.try_send(command, command_id)
    }

    fn try_command(&self, command: PlaybackCommand) -> Result<(), TrySendError<PlaybackCommand>> {
        let command_id = self.next_command_id.fetch_add(1, Ordering::Relaxed);
        self.try_command_with_id(command, command_id)
    }

    fn notify_events(&self) {
        let waker = self
            .event_waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(waker) = waker {
            waker();
        }
        self.notify_state_change();
    }

    fn notify_state_change(&self) {
        let mut generation = self
            .state_generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *generation = generation.wrapping_add(1);
        self.state_ready.notify_all();
    }

    fn publish_paused(&self, timeline_us: TimeUs, command_id: u64) {
        publish_paused_at(timeline_us, self.session_id, command_id);
        self.notify_state_change();
    }

    #[cfg(test)]
    fn wait_for_clock_snapshot(
        &self,
        timeout: Duration,
        mut predicate: impl FnMut(&ClockSnapshot) -> bool,
    ) -> Option<ClockSnapshot> {
        let mut remaining = timeout;
        let mut generation = self
            .state_generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            let snapshot = CLOCK.snapshot_full();
            if snapshot.session_id == self.session_id && predicate(&snapshot) {
                return Some(snapshot);
            }
            if remaining.is_zero() {
                return None;
            }
            let slice = remaining.min(Duration::from_millis(25));
            let (next, outcome) = self
                .state_ready
                .wait_timeout(generation, slice)
                .unwrap_or_else(PoisonError::into_inner);
            generation = next;
            if outcome.timed_out() {
                remaining = remaining.saturating_sub(slice);
            }
        }
    }
}

/// Cloneable, `Sync` access to clocks, meters, commands and project snapshots, decoupled from
/// the event receiver owned by [`DevicePlayback`].
#[derive(Clone)]
pub struct PlaybackSync {
    shared: Arc<PlaybackShared>,
}

impl std::fmt::Debug for PlaybackSync {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PlaybackSync")
            .field("session_id", &self.shared.session_id)
            .finish()
    }
}

impl PlaybackSync {
    #[must_use]
    pub fn session_id(&self) -> u64 {
        self.shared.session_id
    }

    pub fn try_command_with_id(
        &self,
        command: PlaybackCommand,
        command_id: u64,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        self.shared.try_command_with_id(command, command_id)
    }

    /// Joins a timeline already running at normal speed while output was unavailable.
    pub fn try_follow_timeline(
        &self,
        timeline_us: TimeUs,
        command_id: u64,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        self.shared.commands.enqueue(QueuedCommand {
            command: PlaybackCommand::Locate {
                timeline_us,
                rate: ShuttleRate::NORMAL,
            },
            command_id,
            start: StartMode::Follow(Instant::now()),
        })
    }

    pub fn try_command(
        &self,
        command: PlaybackCommand,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        self.shared.try_command(command)
    }

    pub fn update_project(&self, snapshot: Arc<ProjectSnapshot>) {
        self.shared.project.store(Some(snapshot));
    }

    /// Shared lock-free live mix override handle read by the playback worker.
    #[must_use]
    pub fn live_audio_override(&self) -> LiveAudioOverride {
        self.shared.live_audio.clone()
    }

    #[must_use]
    pub fn try_meters(&self) -> Option<PlaybackMeters> {
        self.shared.meters.try_snapshot()
    }

    #[must_use]
    pub fn try_loudness(&self) -> Option<LoudnessReading> {
        self.try_meters().map(|meters| meters.loudness)
    }

    /// True once the audio worker thread has closed its event channel/exited.
    #[must_use]
    pub fn is_worker_exited(&self) -> bool {
        self.shared.worker_exited.load(Ordering::Acquire)
    }

    /// Coherent clock snapshot filtered to this playback session; never returns data left in
    /// the global seqlock by a previous session.
    #[must_use]
    pub fn try_clock_snapshot(&self) -> Option<ClockSnapshot> {
        let snapshot = CLOCK.try_snapshot_full()?;
        (snapshot.session_id == self.shared.session_id).then_some(snapshot)
    }

    /// Coherent clock snapshot retrying during a concurrent callback publication, filtered to
    /// this playback session.
    #[must_use]
    pub fn clock_snapshot(&self) -> Option<ClockSnapshot> {
        let snapshot = CLOCK.snapshot_full();
        (snapshot.session_id == self.shared.session_id).then_some(snapshot)
    }

    /// Interpolates `snapshot` on the audio callback monotonic timebase.
    #[must_use]
    pub fn playhead_us_of(&self, snapshot: &ClockSnapshot) -> TimeUs {
        snapshot.state.playhead_us(monotonic_ns())
    }

    #[must_use]
    pub fn try_clock(&self) -> Option<ClockState> {
        self.try_clock_snapshot().map(|snapshot| snapshot.state)
    }

    #[must_use]
    pub fn try_playhead_us(&self) -> Option<TimeUs> {
        let snapshot = self.try_clock_snapshot()?;
        Some(self.playhead_us_of(&snapshot))
    }

    #[must_use]
    pub fn try_active_playhead_us(&self) -> Option<TimeUs> {
        let snapshot = self.try_clock_snapshot()?;
        if snapshot.state.speed == ShuttleRate::PAUSED || snapshot.state.device_rate == 0 {
            return None;
        }
        Some(self.playhead_us_of(&snapshot))
    }
}

/// Nonblocking transport handle. Its worker exclusively owns the CPAL stream.
pub struct DevicePlayback {
    shared: Arc<PlaybackShared>,
    events: Receiver<PlaybackEventEnvelope>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

struct Lease;
impl Drop for Lease {
    fn drop(&mut self) {
        OWNED.store(false, Ordering::Release);
    }
}

struct EventSink {
    shared: Arc<PlaybackShared>,
    sender: Option<Sender<PlaybackEventEnvelope>>,
}

impl EventSink {
    fn new(shared: Arc<PlaybackShared>, sender: Sender<PlaybackEventEnvelope>) -> Self {
        Self {
            shared,
            sender: Some(sender),
        }
    }

    fn send(&self, session_id: u64, command_id: u64, event: PlaybackEvent) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(PlaybackEventEnvelope {
                event,
                session_id,
                command_id,
            });
        }
        self.shared.notify_events();
    }
}

impl Drop for EventSink {
    fn drop(&mut self) {
        // Publish the exited flag before closing the channel so a receiver woken by the
        // disconnect cannot observe worker_exited == false.
        self.shared.worker_exited.store(true, Ordering::Release);
        let _ = self.sender.take();
        self.shared.notify_events();
    }
}

impl DevicePlayback {
    pub fn attach_telemetry(&self, t: Arc<kerframe_core::telemetry::TelemetryStore>) {
        let _ = self.shared.telemetry.set(t);
    }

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
        let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        publish_paused_at(0, session_id, 0);
        MONOTONIC_START.get_or_init(Instant::now);
        let queue = Arc::new(CommandQueue {
            state: Mutex::new(CommandQueueState {
                pending: VecDeque::new(),
                closed: false,
            }),
            ready: Condvar::new(),
        });
        let commands = CommandSender { queue };
        let command_rx = CommandReceiver {
            queue: Arc::clone(&commands.queue),
        };
        let (event_tx, events) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let meters = Arc::new(MeterSeqlock::new());
        let project = Arc::new(ArcSwapOption::<ProjectSnapshot>::empty());
        let shared = Arc::new(PlaybackShared {
            telemetry: Default::default(),
            commands,
            session_id,
            next_command_id: AtomicU64::new(1),
            meters,
            project,
            live_audio: LiveAudioOverride::new(),
            event_waker: Mutex::new(None),
            worker_exited: AtomicBool::new(false),
            state_generation: Mutex::new(0),
            state_ready: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("kerframe-audio-out".to_owned())
            .spawn(move || {
                let _lease = lease;
                let sink = EventSink::new(Arc::clone(&worker_shared), event_tx);
                let result = match source() {
                    Ok(mut source) => run(
                        &mut source,
                        &command_rx,
                        &sink,
                        &worker_shutdown,
                        &worker_shared,
                    ),
                    Err(error) => {
                        worker_shared.publish_paused(0, 0);
                        Err(PlaybackError::from(error))
                    }
                };
                if let Err(error) = result {
                    sink.send(session_id, 0, PlaybackEvent::Fault(error.to_string()));
                }
            })?;
        Ok(Self {
            shared,
            events,
            shutdown,
            worker: Some(worker),
        })
    }

    /// Cloneable lock-free access to clocks, meters, commands and project snapshots.
    #[must_use]
    pub fn sync_handle(&self) -> PlaybackSync {
        PlaybackSync {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Registers a callback invoked whenever the worker enqueues an event or exits.
    pub fn set_event_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        *self
            .shared
            .event_waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(waker);
    }

    /// Queues a command without blocking; only the latest unprocessed intent is retained and
    /// coalesced with newer commands.
    pub fn try_command(
        &self,
        command: PlaybackCommand,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        self.shared.try_command(command)
    }

    /// Queues a command with a caller-assigned identifier (created before enqueueing) that the
    /// worker echoes in clock snapshots and events.
    pub fn try_command_with_id(
        &self,
        command: PlaybackCommand,
        command_id: u64,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        self.shared.try_command_with_id(command, command_id)
    }

    #[must_use]
    pub fn session_id(&self) -> u64 {
        self.shared.session_id
    }

    #[must_use]
    pub fn try_event(&self) -> Option<PlaybackEvent> {
        self.try_tagged_event().map(|envelope| envelope.event)
    }

    #[must_use]
    pub fn try_tagged_event(&self) -> Option<PlaybackEventEnvelope> {
        self.events.try_recv().ok()
    }

    #[must_use]
    pub fn is_worker_exited(&self) -> bool {
        self.shared.worker_exited.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn event_channel_disconnected(&self) -> bool {
        matches!(self.events.try_recv(), Err(TryRecvError::Disconnected))
    }

    /// Publishes a newer immutable project snapshot to the running worker
    /// without reopening the CPAL stream.
    pub fn update_project(&self, snapshot: Arc<ProjectSnapshot>) {
        self.shared.project.store(Some(snapshot));
    }

    /// Shared lock-free live mix override handle read by the playback worker.
    #[must_use]
    pub fn live_audio_override(&self) -> LiveAudioOverride {
        self.shared.live_audio.clone()
    }

    /// Lock-free VU + EBU R128 snapshot published by the audio worker.
    #[must_use]
    pub fn try_meters(&self) -> Option<PlaybackMeters> {
        self.shared.meters.try_snapshot()
    }

    /// Last worker-side EBU R128 reading. The CPAL callback never locks or meters.
    #[must_use]
    pub fn try_loudness(&self) -> Option<LoudnessReading> {
        self.try_meters().map(|meters| meters.loudness)
    }

    #[must_use]
    pub fn try_clock_snapshot(&self) -> Option<ClockSnapshot> {
        self.sync_handle().try_clock_snapshot()
    }

    #[must_use]
    pub fn clock_snapshot(&self) -> Option<ClockSnapshot> {
        self.sync_handle().clock_snapshot()
    }

    #[cfg(test)]
    pub(crate) fn wait_for_clock_snapshot(
        &self,
        timeout: Duration,
        predicate: impl FnMut(&ClockSnapshot) -> bool,
    ) -> Option<ClockSnapshot> {
        self.shared.wait_for_clock_snapshot(timeout, predicate)
    }

    #[must_use]
    pub fn try_clock(&self) -> Option<ClockState> {
        self.sync_handle().try_clock()
    }

    #[must_use]
    pub fn try_playhead_us(&self) -> Option<TimeUs> {
        self.sync_handle().try_playhead_us()
    }

    /// Audible playhead derived from one clock snapshot while the device clock is actively
    /// advancing. Returns `None` while paused or when the seqlock is being written.
    #[must_use]
    pub fn try_active_playhead_us(&self) -> Option<TimeUs> {
        self.sync_handle().try_active_playhead_us()
    }
}

impl Drop for DevicePlayback {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.shared.commands.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Outlet {
    telemetry: Option<Arc<kerframe_core::telemetry::TelemetryStore>>,
    // Drop the stream (and its consumer) before the producer.
    stream: cpal::Stream,
    writer: AudioDeviceWriter,
    failed: Arc<AtomicBool>,
    id: Option<cpal::DeviceId>,
    rate: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AnchorToken {
    writer_id: u64,
    generation: u64,
}

#[derive(Clone, Copy)]
struct Drain {
    target_us: TimeUs,
    forward: bool,
    token: AnchorToken,
}

#[derive(Clone, PartialEq)]
struct DeviceInfo {
    host: cpal::HostId,
    buffer: cpal::BufferSize,
    ring_frames: usize,
    name: String,
    sample_rate: u32,
    channels: u16,
}

#[derive(Default)]
struct StreamDiagnostics {
    previous: Option<DeviceInfo>,
    underruns: u64,
}

impl StreamDiagnostics {
    fn forget_device(&mut self) {
        self.previous = None;
    }

    fn opened(&mut self, info: &DeviceInfo) {
        if self.previous.as_ref() == Some(info) {
            tracing::debug!(device = ?info.name, "audio_stream_resumed");
            return;
        }
        tracing::info!(
            host = ?info.host, device = ?info.name, rate_hz = info.sample_rate,
            channels = info.channels, buffer = ?info.buffer, ring_frames = info.ring_frames,
            "audio_stream_opened"
        );
        self.previous = Some(info.clone());
    }

    fn report(&mut self, writer: &AudioDeviceWriter, reason: &'static str) {
        let delta = writer.take_underruns();
        if delta > 0 {
            self.underruns = self.underruns.saturating_add(delta);
            tracing::warn!(
                delta,
                total = self.underruns,
                reason,
                source = "pcm_ring",
                "audio_underruns"
            );
        }
    }

    fn close(&mut self, outlet: &mut Option<Outlet>, reason: &'static str) {
        if let Some(output) = outlet.take() {
            // Stop the callback before draining its final counter.
            drop(output.stream);
            if let Some(t) = output.telemetry {
                t.report_output(0, Some(0));
            }
            self.report(&output.writer, reason);
        }
    }
}

fn close_outlet(
    diagnostics: &mut StreamDiagnostics,
    outlet: &mut Option<Outlet>,
    end_of_stream_pending: &mut bool,
    reason: &'static str,
) {
    *end_of_stream_pending = false;
    diagnostics.close(outlet, reason);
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

fn refresh_awaiting(awaiting: &mut Option<AnchorToken>, session_id: u64) {
    let Some(token) = *awaiting else {
        return;
    };
    let Some(snapshot) = CLOCK.try_snapshot_full() else {
        return;
    };
    if snapshot.session_id == session_id
        && snapshot.writer_id == token.writer_id
        && snapshot.anchor_generation == token.generation
    {
        *awaiting = None;
    }
}

fn last_playhead(session_id: u64) -> Option<TimeUs> {
    let snapshot = CLOCK.try_snapshot_full()?;
    (snapshot.session_id == session_id).then(|| snapshot.state.playhead_us(monotonic_ns()))
}

fn paused_position(
    pending: Option<StartMode>,
    awaiting: &mut Option<AnchorToken>,
    retired: TimeUs,
    session_id: u64,
) -> TimeUs {
    refresh_awaiting(awaiting, session_id);
    if pending.is_some() || awaiting.is_some() {
        retired
    } else {
        last_playhead(session_id).unwrap_or(retired)
    }
}

fn publish_paused_at(timeline_us: TimeUs, session_id: u64, command_id: u64) {
    CLOCK.publish_paused_tagged(
        ClockState {
            anchor_timeline_us: timeline_us,
            ..ClockState::STOPPED
        },
        ClockTag {
            session_id,
            command_id,
            writer_id: 0,
            anchor_generation: 0,
        },
    );
}

enum CommandPoll {
    Command(QueuedCommand),
    Idle,
    Disconnected,
}

enum RenderOutcome {
    Continue,
    Stop,
    Error(AudioError),
}

struct Worker<'a, S: PlaybackSource> {
    source: &'a mut S,
    commands: &'a CommandReceiver,
    sink: &'a EventSink,
    shutdown: &'a AtomicBool,
    shared: &'a PlaybackShared,
    session_id: u64,
    output_config: AudioOutputConfig,
    host: cpal::Host,
    outlet: Option<Outlet>,
    renderer: Option<DeviceRenderer>,
    meter: Option<LoudnessMeter>,
    meter_due: Instant,
    inbox: Option<QueuedCommand>,
    pending: Option<StartMode>,
    awaiting: Option<AnchorToken>,
    retired: TimeUs,
    speed: ShuttleRate,
    anchor_us: TimeUs,
    command_id: u64,
    active_generation: AnchorToken,
    rendered_frames: i64,
    draining: Option<Drain>,
    end_of_stream_pending: bool,
    probe_due: Instant,
    retry_due: Instant,
    audio_report_due: Instant,
    diagnostics: StreamDiagnostics,
    retry: Duration,
    awaiting_notice: bool,
    pending_arm: Option<u64>,
    deferred_start_armed: Option<u64>,
    pause_drop_due: Option<Instant>,
    left: [f32; BLOCK],
    right: [f32; BLOCK],
    meter_state: PlaybackMeters,
    applied_snapshot: Option<Arc<ProjectSnapshot>>,
    test_tone: Option<TestTone>,
    open_requested: bool,
}

impl<'a, S: PlaybackSource> Worker<'a, S> {
    fn new(
        source: &'a mut S,
        commands: &'a CommandReceiver,
        sink: &'a EventSink,
        shutdown: &'a AtomicBool,
        shared: &'a PlaybackShared,
    ) -> Self {
        let session_id = shared.session_id;
        source.set_live_audio_override(shared.live_audio.clone());
        let output_config = AudioOutputConfig::default();
        let host = resolve_host(&output_config.host);
        let now = Instant::now();
        Self {
            source,
            commands,
            sink,
            shutdown,
            shared,
            session_id,
            output_config,
            host,
            outlet: None,
            renderer: None,
            meter: None,
            meter_due: now,
            inbox: None,
            pending: None,
            awaiting: None,
            retired: 0,
            speed: ShuttleRate::PAUSED,
            anchor_us: 0,
            command_id: 0,
            active_generation: AnchorToken {
                writer_id: 0,
                generation: 0,
            },
            rendered_frames: 0,
            draining: None,
            end_of_stream_pending: false,
            probe_due: now,
            retry_due: now,
            audio_report_due: now + Duration::from_secs(3),
            diagnostics: StreamDiagnostics::default(),
            retry: FIRST_RETRY,
            awaiting_notice: false,
            pending_arm: None,
            deferred_start_armed: None,
            pause_drop_due: None,
            left: [0.0; BLOCK],
            right: [0.0; BLOCK],
            meter_state: PlaybackMeters::default(),
            applied_snapshot: None,
            test_tone: None,
            open_requested: false,
        }
    }

    fn run(&mut self) -> Result<(), PlaybackError> {
        self.shared.publish_paused(0, 0);
        while !self.shutdown.load(Ordering::Acquire) {
            if !self.step() {
                break;
            }
        }
        let position = paused_position(
            self.pending,
            &mut self.awaiting,
            self.retired,
            self.session_id,
        );
        close_outlet(
            &mut self.diagnostics,
            &mut self.outlet,
            &mut self.end_of_stream_pending,
            "shutdown",
        );
        self.shared.publish_paused(position, self.command_id);
        Ok(())
    }

    fn step(&mut self) -> bool {
        refresh_awaiting(&mut self.awaiting, self.session_id);
        self.poll_stream_state();
        self.expire_pause_drop();
        self.poll_drain();
        let mut queued = match self.poll_initial_command() {
            CommandPoll::Command(command) => Some(command),
            CommandPoll::Idle => None,
            CommandPoll::Disconnected => return false,
        };
        while let Some(current) = queued.take() {
            self.command_id = current.command_id;
            self.apply_command(current);
            queued = self.commands.try_recv().ok();
        }
        if self.shutdown.load(Ordering::Acquire) {
            return false;
        }
        if !self.apply_project_update() {
            return true;
        }
        if self.speed == ShuttleRate::PAUSED && self.test_tone.is_none() && !self.open_requested {
            return true;
        }
        let now = Instant::now();
        self.report_audio(now);
        self.handle_device_change(now);
        if self.outlet.is_none()
            && now >= self.retry_due
            && (self.output_config.reconnects() || self.open_requested)
            && !self.try_open_output(now)
        {
            return true;
        }
        if self.outlet.is_none() {
            return true;
        }
        self.fill_test_tone();
        match self.commands.try_recv() {
            Ok(next) => {
                self.inbox = Some(next);
                return true;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return false,
        }
        if !self.start_pending(now) {
            return true;
        }
        self.render_blocks(now);
        true
    }

    fn poll_stream_state(&mut self) {
        if self.end_of_stream_pending
            && let Some(output) = self.outlet.as_mut()
            && output.writer.try_end_of_stream()
        {
            self.end_of_stream_pending = false;
        }
    }

    fn expire_pause_drop(&mut self) {
        if self.pause_drop_due.is_some_and(|due| Instant::now() >= due) {
            self.pause_drop_due = None;
            close_outlet(
                &mut self.diagnostics,
                &mut self.outlet,
                &mut self.end_of_stream_pending,
                "pause",
            );
        }
    }

    fn poll_drain(&mut self) {
        if let Some(drain) = self.draining
            && let Some(snapshot) = CLOCK.try_snapshot_full()
            && snapshot.session_id == self.session_id
            && snapshot.writer_id == drain.token.writer_id
            && snapshot.anchor_generation == drain.token.generation
        {
            self.awaiting = None;
            let playhead = snapshot.state.playhead_us(monotonic_ns());
            let reached = if drain.forward {
                playhead >= drain.target_us
            } else {
                playhead <= drain.target_us
            };
            if reached {
                self.draining = None;
                close_outlet(
                    &mut self.diagnostics,
                    &mut self.outlet,
                    &mut self.end_of_stream_pending,
                    "end_of_input",
                );
                self.renderer = None;
                self.pending = None;
                self.awaiting = None;
                self.speed = ShuttleRate::PAUSED;
                self.retired = drain.target_us;
                self.shared.publish_paused(drain.target_us, self.command_id);
                self.sink
                    .send(self.session_id, self.command_id, PlaybackEvent::EndOfInput);
            }
        }
    }

    fn poll_initial_command(&mut self) -> CommandPoll {
        if let Some(command) = self.inbox.take() {
            return CommandPoll::Command(command);
        }
        let can_fill = self
            .outlet
            .as_ref()
            .is_some_and(|output| output.writer.free_frames() > 0)
            && self.renderer.is_some()
            && self.speed != ShuttleRate::PAUSED;
        if can_fill {
            match self.commands.try_recv() {
                Ok(command) => CommandPoll::Command(command),
                Err(TryRecvError::Empty) => CommandPoll::Idle,
                Err(TryRecvError::Disconnected) => CommandPoll::Disconnected,
            }
        } else {
            match self.commands.recv_timeout(POLL) {
                Ok(command) => CommandPoll::Command(command),
                Err(RecvTimeoutError::Timeout) => CommandPoll::Idle,
                Err(RecvTimeoutError::Disconnected) => CommandPoll::Disconnected,
            }
        }
    }

    fn apply_command(&mut self, queued: QueuedCommand) {
        match queued.command {
            PlaybackCommand::Pause => self.pause_command(),
            PlaybackCommand::Locate { timeline_us, rate } => {
                self.locate_command(timeline_us, rate, queued.start);
            }
            PlaybackCommand::Arm {
                timeline_us,
                rate,
                token,
            } => self.arm_command(timeline_us, rate, token, queued.start),
            PlaybackCommand::StartArmed { token } => self.start_armed_command(token),
            PlaybackCommand::ReconfigureAudio(new_config) => self.reconfigure_command(new_config),
            PlaybackCommand::PlayTestTone {
                frequency_hz,
                level_dbfs,
            } => self.test_tone_command(frequency_hz, level_dbfs),
            PlaybackCommand::StopTestTone => self.stop_test_tone_command(),
        }
    }

    fn fade_or_close_on_pause(&mut self, position: TimeUs, was_active: bool) {
        let mut fading = false;
        if was_active
            && let Some(output) = self.outlet.as_mut()
            && output.writer.has_anchor_slot()
            && output.writer.try_set_anchor_tagged(
                position,
                ShuttleRate::PAUSED,
                self.session_id,
                self.command_id,
            )
        {
            fading = true;
        }
        if fading {
            self.pause_drop_due = Some(Instant::now() + PAUSE_DROP_DELAY);
            self.end_of_stream_pending = !self
                .outlet
                .as_mut()
                .is_some_and(|output| output.writer.try_end_of_stream());
        } else {
            self.pause_drop_due = None;
            close_outlet(
                &mut self.diagnostics,
                &mut self.outlet,
                &mut self.end_of_stream_pending,
                "pause",
            );
        }
    }

    fn pause_command(&mut self) {
        self.test_tone = None;
        disable_test_tone(&mut self.outlet);
        let position = paused_position(
            self.pending,
            &mut self.awaiting,
            self.retired,
            self.session_id,
        );
        let was_active = self.speed != ShuttleRate::PAUSED && self.renderer.is_some();
        self.fade_or_close_on_pause(position, was_active);
        self.renderer = None;
        self.meter = None;
        reset_meters(&self.shared.meters, &mut self.meter_state);
        self.draining = None;
        self.pending = None;
        self.pending_arm = None;
        self.deferred_start_armed = None;
        self.awaiting = None;
        self.active_generation = AnchorToken {
            writer_id: 0,
            generation: 0,
        };
        self.rendered_frames = 0;
        self.speed = ShuttleRate::PAUSED;
        self.retired = position;
        self.retry = FIRST_RETRY;
        self.awaiting_notice = false;
        self.shared.publish_paused(position, self.command_id);
    }

    fn locate_command(&mut self, timeline_us: TimeUs, rate: ShuttleRate, start: StartMode) {
        self.test_tone = None;
        disable_test_tone(&mut self.outlet);
        let position = timeline_us.max(0);
        let was_active = self.speed != ShuttleRate::PAUSED && self.renderer.is_some();
        self.retired = position;
        self.speed = rate;
        self.renderer = None;
        self.draining = None;
        self.end_of_stream_pending = false;
        self.awaiting = None;
        self.pending_arm = None;
        self.deferred_start_armed = None;
        self.active_generation = AnchorToken {
            writer_id: 0,
            generation: 0,
        };
        self.rendered_frames = 0;
        self.retry = FIRST_RETRY;
        self.awaiting_notice = false;
        if rate == ShuttleRate::PAUSED {
            self.fade_or_close_on_pause(position, was_active);
            self.meter = None;
            reset_meters(&self.shared.meters, &mut self.meter_state);
            self.pending = None;
            self.shared.publish_paused(self.retired, self.command_id);
        } else {
            self.pause_drop_due = None;
            self.pending = Some(start);
            if self.outlet.is_none() {
                self.shared.publish_paused(self.retired, self.command_id);
            }
            self.retry_due = Instant::now();
        }
    }

    fn arm_command(
        &mut self,
        timeline_us: TimeUs,
        rate: ShuttleRate,
        token: u64,
        start: StartMode,
    ) {
        self.test_tone = None;
        disable_test_tone(&mut self.outlet);
        let position = timeline_us.max(0);
        self.retired = position;
        self.speed = rate;
        self.renderer = None;
        self.draining = None;
        self.end_of_stream_pending = false;
        self.awaiting = None;
        self.active_generation = AnchorToken {
            writer_id: 0,
            generation: 0,
        };
        self.rendered_frames = 0;
        self.retry = FIRST_RETRY;
        self.awaiting_notice = false;
        self.pause_drop_due = None;
        self.deferred_start_armed = None;
        if rate == ShuttleRate::PAUSED || token == 0 {
            self.pending_arm = None;
            self.pending = None;
            self.speed = ShuttleRate::PAUSED;
            close_outlet(
                &mut self.diagnostics,
                &mut self.outlet,
                &mut self.end_of_stream_pending,
                "disarm",
            );
            self.meter = None;
            reset_meters(&self.shared.meters, &mut self.meter_state);
            self.shared.publish_paused(self.retired, self.command_id);
        } else {
            self.pending_arm = Some(token);
            self.pending = Some(start);
            if self.outlet.is_none() {
                self.shared.publish_paused(self.retired, self.command_id);
            }
            self.retry_due = Instant::now();
        }
    }

    fn start_armed_command(&mut self, token: u64) {
        let started = self
            .outlet
            .as_mut()
            .is_some_and(|output| output.writer.try_start_armed(token));
        if !started && self.pending_arm == Some(token) {
            self.deferred_start_armed = Some(token);
        }
    }

    fn reconfigure_command(&mut self, new_config: AudioOutputConfig) {
        let position = paused_position(
            self.pending,
            &mut self.awaiting,
            self.retired,
            self.session_id,
        );
        self.test_tone = None;
        disable_test_tone(&mut self.outlet);
        close_outlet(
            &mut self.diagnostics,
            &mut self.outlet,
            &mut self.end_of_stream_pending,
            "reconfigure",
        );
        self.renderer = None;
        self.meter = None;
        reset_meters(&self.shared.meters, &mut self.meter_state);
        self.draining = None;
        self.pending = None;
        self.pending_arm = None;
        self.deferred_start_armed = None;
        self.pause_drop_due = None;
        self.awaiting = None;
        self.active_generation = AnchorToken {
            writer_id: 0,
            generation: 0,
        };
        self.rendered_frames = 0;
        self.speed = ShuttleRate::PAUSED;
        self.retired = position.max(0);
        self.retry = FIRST_RETRY;
        self.awaiting_notice = false;
        self.output_config = new_config;
        self.host = resolve_host(&self.output_config.host);
        self.retry_due = Instant::now();
        self.open_requested = true;
        self.shared.publish_paused(self.retired, self.command_id);
    }

    fn test_tone_command(&mut self, frequency_hz: f32, level_dbfs: f32) {
        let position = paused_position(
            self.pending,
            &mut self.awaiting,
            self.retired,
            self.session_id,
        );
        let mut kept_outlet = false;
        if let Some(output) = self.outlet.as_mut()
            && output.writer.has_anchor_slot()
            && output.writer.try_set_anchor_tagged(
                position,
                ShuttleRate::PAUSED,
                self.session_id,
                self.command_id,
            )
            && output.writer.try_set_test_tone(true)
        {
            kept_outlet = true;
        }
        if !kept_outlet {
            close_outlet(
                &mut self.diagnostics,
                &mut self.outlet,
                &mut self.end_of_stream_pending,
                "test_tone",
            );
            self.open_requested = true;
            self.retry_due = Instant::now();
        }
        self.renderer = None;
        self.meter = None;
        reset_meters(&self.shared.meters, &mut self.meter_state);
        self.draining = None;
        self.pending = None;
        self.pending_arm = None;
        self.deferred_start_armed = None;
        self.pause_drop_due = None;
        self.awaiting = None;
        self.active_generation = AnchorToken {
            writer_id: 0,
            generation: 0,
        };
        self.rendered_frames = 0;
        self.speed = ShuttleRate::PAUSED;
        self.retired = position.max(0);
        self.retry = FIRST_RETRY;
        self.awaiting_notice = false;
        self.test_tone = Some(TestTone::new(frequency_hz, level_dbfs));
        self.shared.publish_paused(self.retired, self.command_id);
    }

    fn stop_test_tone_command(&mut self) {
        self.test_tone = None;
        disable_test_tone(&mut self.outlet);
    }

    fn fault_with_snapshot(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
        error: &AudioError,
        position: TimeUs,
    ) -> bool {
        self.applied_snapshot = Some(snapshot);
        self.sink.send(
            self.session_id,
            self.command_id,
            PlaybackEvent::Fault(error.to_string()),
        );
        close_outlet(
            &mut self.diagnostics,
            &mut self.outlet,
            &mut self.end_of_stream_pending,
            "fault",
        );
        self.renderer = None;
        self.draining = None;
        self.pending = None;
        self.awaiting = None;
        self.speed = ShuttleRate::PAUSED;
        self.retired = position;
        self.shared.publish_paused(position, self.command_id);
        false
    }

    fn apply_project_update(&mut self) -> bool {
        let observed_snapshot = self.shared.project.load_full();
        let Some(snapshot) = observed_snapshot.filter(|snapshot| {
            self.applied_snapshot
                .as_ref()
                .is_none_or(|previous| !Arc::ptr_eq(previous, snapshot))
        }) else {
            return true;
        };
        let playing = self.speed != ShuttleRate::PAUSED && self.renderer.is_some();
        let kind = self.source.project_update_kind(&snapshot);
        match kind {
            ProjectUpdate::VisualOnly => {
                match self.source.apply_visual_only(Arc::clone(&snapshot)) {
                    Ok(()) => {
                        self.applied_snapshot = Some(snapshot);
                        true
                    }
                    Err(error) => self.fault_with_snapshot(snapshot, &error, self.retired),
                }
            }
            ProjectUpdate::AudioParamsOnly => self.apply_live_snapshot(snapshot),
            ProjectUpdate::StructuralAudio if playing => self.apply_structural_snapshot(snapshot),
            ProjectUpdate::StructuralAudio => self.apply_live_snapshot(snapshot),
        }
    }

    fn apply_live_snapshot(&mut self, snapshot: Arc<ProjectSnapshot>) -> bool {
        match self.source.update_project_live(Arc::clone(&snapshot)) {
            Ok(_) => {
                self.applied_snapshot = Some(snapshot);
                true
            }
            Err(error) => self.fault_with_snapshot(snapshot, &error, self.retired),
        }
    }

    fn apply_structural_snapshot(&mut self, snapshot: Arc<ProjectSnapshot>) -> bool {
        let position = last_playhead(self.session_id)
            .unwrap_or(self.retired)
            .max(0);
        match self
            .source
            .update_project_smooth(Arc::clone(&snapshot), position)
        {
            Ok(true) => {
                self.applied_snapshot = Some(snapshot);
                true
            }
            Ok(false) => self.reanchor_after_smooth(snapshot, position),
            Err(error) => self.fault_with_snapshot(snapshot, &error, self.retired),
        }
    }

    fn reanchor_after_smooth(&mut self, snapshot: Arc<ProjectSnapshot>, position: TimeUs) -> bool {
        let can_reanchor = self
            .outlet
            .as_ref()
            .is_some_and(|output| output.writer.has_anchor_slot());
        if !can_reanchor {
            return true;
        }
        if let Err(error) = self.source.update_project_live(Arc::clone(&snapshot)) {
            return self.fault_with_snapshot(snapshot, &error, self.retired);
        }
        let Some(output) = self.outlet.as_mut() else {
            return false;
        };
        let rate = output.rate;
        let anchor_set = output.writer.try_set_anchor_tagged(
            position,
            self.speed,
            self.session_id,
            self.command_id,
        );
        if !anchor_set {
            return true;
        }
        let token = AnchorToken {
            writer_id: output.writer.writer_id(),
            generation: output.writer.generation(),
        };
        CLOCK.grant_publisher(token.writer_id, token.generation);
        let renderer = match DeviceRenderer::new(self.source, position, rate, self.speed) {
            Ok(renderer) => renderer,
            Err(error) => return self.fault_with_snapshot(snapshot, &error, position),
        };
        self.renderer = Some(renderer);
        self.meter = match LoudnessMeter::new(rate) {
            Ok(new_meter) => Some(new_meter),
            Err(error) => {
                tracing::warn!(%error, "playback loudness meter disabled");
                None
            }
        };
        reset_meters(&self.shared.meters, &mut self.meter_state);
        self.meter_due = Instant::now();
        self.anchor_us = position;
        self.retired = position;
        self.active_generation = token;
        self.rendered_frames = 0;
        self.awaiting = Some(token);
        self.draining = None;
        self.end_of_stream_pending = false;
        self.pending = None;
        self.applied_snapshot = Some(snapshot);
        true
    }

    fn report_audio(&mut self, now: Instant) {
        if now >= self.audio_report_due {
            self.audio_report_due = now + Duration::from_secs(3);
            if let Some(output) = self.outlet.as_ref() {
                self.diagnostics.report(&output.writer, "interval");
            }
        }
    }

    fn handle_device_change(&mut self, now: Instant) {
        let device_changed = if now >= self.probe_due {
            self.probe_due = now + DEVICE_POLL;
            self.outlet
                .as_ref()
                .is_some_and(|old| !same_output_device(&self.host, &self.output_config, old))
        } else {
            false
        };
        if device_changed
            || self
                .outlet
                .as_ref()
                .is_some_and(|output| output.failed.load(Ordering::Acquire))
        {
            self.reconnect(now, device_changed);
        }
    }

    fn reconnect(&mut self, now: Instant, device_changed: bool) {
        self.diagnostics.forget_device();
        tracing::warn!(device_changed, "audio_device_reconnect");
        let position = paused_position(
            self.pending,
            &mut self.awaiting,
            self.retired,
            self.session_id,
        );
        close_outlet(
            &mut self.diagnostics,
            &mut self.outlet,
            &mut self.end_of_stream_pending,
            "reconnect",
        );
        self.renderer = None;
        self.draining = None;
        self.awaiting = None;
        self.pending_arm = None;
        self.deferred_start_armed = None;
        self.pause_drop_due = None;
        self.active_generation = AnchorToken {
            writer_id: 0,
            generation: 0,
        };
        self.rendered_frames = 0;
        self.retired = position.max(0);
        self.shared.publish_paused(self.retired, self.command_id);
        if self.output_config.reconnects() {
            self.pending = Some(StartMode::Exact);
            self.retry_due = now;
        } else {
            self.pending = None;
            self.pending_arm = None;
            self.deferred_start_armed = None;
            self.speed = ShuttleRate::PAUSED;
            self.test_tone = None;
            disable_test_tone(&mut self.outlet);
            self.open_requested = false;
            self.sink.send(
                self.session_id,
                self.command_id,
                PlaybackEvent::WaitingForDevice,
            );
        }
    }

    fn try_open_output(&mut self, now: Instant) -> bool {
        match open_output(
            self.shared.telemetry.get().cloned(),
            &self.host,
            &self.output_config,
            self.retired,
            self.session_id,
            self.command_id,
        ) {
            Ok((mut open, info)) => {
                self.diagnostics.opened(&info);

                if let Some(t) = self.shared.telemetry.get() {
                    t.audio_device(
                        info.sample_rate,
                        match info.buffer {
                            cpal::BufferSize::Fixed(n) => {
                                1000. * n as f32 / info.sample_rate as f32
                            }
                            _ => 0.,
                        },
                    );
                    t.update_meta(|m| {
                        m.device_name = info.name.as_str().into();
                        m.host = info.host.name().into()
                    });
                }

                if self.test_tone.is_some() {
                    let _ = open.writer.try_set_test_tone(true);
                }
                self.outlet = Some(open);
                self.open_requested = false;
                if self.pending.is_none() && self.speed != ShuttleRate::PAUSED {
                    self.pending = Some(StartMode::Exact);
                }
                self.retry = FIRST_RETRY;
                self.awaiting_notice = false;
                self.sink.send(
                    self.session_id,
                    self.command_id,
                    PlaybackEvent::Device {
                        name: info.name,
                        sample_rate: info.sample_rate,
                        channels: info.channels,
                    },
                );
                true
            }
            Err(error @ (PlaybackError::SampleFormat(_) | PlaybackError::Config(_))) => {
                self.sink.send(
                    self.session_id,
                    self.command_id,
                    PlaybackEvent::Fault(error.to_string()),
                );
                close_outlet(
                    &mut self.diagnostics,
                    &mut self.outlet,
                    &mut self.end_of_stream_pending,
                    "fault",
                );
                self.renderer = None;
                self.draining = None;
                self.pending = None;
                self.pending_arm = None;
                self.deferred_start_armed = None;
                self.awaiting = None;
                self.active_generation = AnchorToken {
                    writer_id: 0,
                    generation: 0,
                };
                self.rendered_frames = 0;
                self.speed = ShuttleRate::PAUSED;
                self.test_tone = None;
                self.open_requested = false;
                self.shared.publish_paused(self.retired, self.command_id);
                false
            }
            Err(error) => {
                self.diagnostics.forget_device();
                if !self.awaiting_notice {
                    tracing::warn!(%error,retry_ms=self.retry.as_millis(),"audio_waiting_for_device");
                    self.sink.send(
                        self.session_id,
                        self.command_id,
                        PlaybackEvent::WaitingForDevice,
                    );
                    self.awaiting_notice = true;
                }
                if self.output_config.reconnects() {
                    self.retry_due = now + self.retry;
                    self.retry = (self.retry * 2).min(MAX_RETRY);
                } else {
                    self.open_requested = false;
                    self.test_tone = None;
                    self.speed = ShuttleRate::PAUSED;
                }
                true
            }
        }
    }

    fn fill_test_tone(&mut self) {
        if let Some(tone) = self.test_tone.as_mut()
            && let Some(output) = self.outlet.as_mut()
        {
            fill_test_tone(
                &mut output.writer,
                output.rate,
                tone,
                &mut self.left,
                &mut self.right,
            );
        }
    }

    fn start_pending(&mut self, now: Instant) -> bool {
        let Some(start) = self.pending else {
            return true;
        };
        let mut renderer_error = None;
        let mut anchor_set = false;
        if let Some(output) = self.outlet.as_mut() {
            if !output.writer.has_anchor_slot() {
                return false;
            }
            let position = start.position(self.retired, Instant::now());
            match DeviceRenderer::new(self.source, position, output.rate, self.speed) {
                Ok(new_renderer) => {
                    let arm_token = self.pending_arm;
                    let anchored = match arm_token {
                        Some(token) => output.writer.try_arm_tagged(
                            position,
                            self.speed,
                            self.session_id,
                            self.command_id,
                            token,
                        ),
                        None => output.writer.try_set_anchor_tagged(
                            position,
                            self.speed,
                            self.session_id,
                            self.command_id,
                        ),
                    };
                    if anchored {
                        let token = AnchorToken {
                            writer_id: output.writer.writer_id(),
                            generation: output.writer.generation(),
                        };
                        CLOCK.grant_publisher(token.writer_id, token.generation);
                        self.renderer = Some(new_renderer);
                        self.meter = match LoudnessMeter::new(output.rate) {
                            Ok(new_meter) => Some(new_meter),
                            Err(error) => {
                                tracing::warn!(%error, "playback loudness meter disabled");
                                None
                            }
                        };
                        reset_meters(&self.shared.meters, &mut self.meter_state);
                        self.meter_due = now;
                        self.anchor_us = position;
                        self.retired = position;
                        self.active_generation = token;
                        self.rendered_frames = 0;
                        self.awaiting = Some(token);
                        self.pending = None;
                        self.pending_arm = None;
                        anchor_set = true;
                        if let Some(requested) = self.deferred_start_armed.take()
                            && arm_token == Some(requested)
                        {
                            let _ = output.writer.try_start_armed(requested);
                        }
                    }
                }
                Err(error) => renderer_error = Some(error),
            }
        }
        if let Some(error) = renderer_error {
            self.sink.send(
                self.session_id,
                self.command_id,
                PlaybackEvent::Fault(error.to_string()),
            );
            close_outlet(
                &mut self.diagnostics,
                &mut self.outlet,
                &mut self.end_of_stream_pending,
                "fault",
            );
            self.renderer = None;
            self.draining = None;
            self.pending = None;
            self.pending_arm = None;
            self.deferred_start_armed = None;
            self.awaiting = None;
            self.active_generation = AnchorToken {
                writer_id: 0,
                generation: 0,
            };
            self.rendered_frames = 0;
            self.speed = ShuttleRate::PAUSED;
            self.shared.publish_paused(self.retired, self.command_id);
            return false;
        }
        anchor_set
    }

    fn render_once(&mut self, now: Instant) -> RenderOutcome {
        match self.commands.try_recv() {
            Ok(next) => {
                self.inbox = Some(next);
                return RenderOutcome::Stop;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return RenderOutcome::Stop,
        }
        let Some(output) = self.outlet.as_mut() else {
            return RenderOutcome::Stop;
        };
        let Some(active) = self.renderer.as_mut() else {
            return RenderOutcome::Stop;
        };
        let space = output.writer.free_frames().min(BLOCK);
        if space == 0 {
            return RenderOutcome::Stop;
        }
        let count = match active.render(
            self.source,
            &mut self.left[..space],
            &mut self.right[..space],
        ) {
            Ok(count) => count,
            Err(error) => return RenderOutcome::Error(error),
        };
        if count == 0 {
            let num = i128::from(self.speed.numerator());
            let den = i128::from(output.rate) * i128::from(self.speed.denominator());
            let delta_us = if den == 0 {
                0
            } else {
                i128::from(self.rendered_frames) * 1_000_000 * num / den
            };
            let target_us =
                (i128::from(self.anchor_us) + delta_us).clamp(0, i128::from(TimeUs::MAX)) as TimeUs;
            self.draining = Some(Drain {
                target_us,
                forward: self.speed.numerator() > 0,
                token: self.active_generation,
            });
            self.end_of_stream_pending = !output.writer.try_end_of_stream();
            self.renderer = None;
            return RenderOutcome::Stop;
        }
        let written = output
            .writer
            .push_planar(&self.left[..count], &self.right[..count]);
        debug_assert_eq!(written, count, "reader only frees space");
        update_vu(
            &mut self.meter_state,
            &self.left[..written],
            &self.right[..written],
            output.rate,
        );
        let mut meter_error = false;
        if let Some(active_meter) = &mut self.meter {
            if let Err(error) = active_meter.push(&self.left[..written], &self.right[..written]) {
                tracing::warn!(%error, "playback loudness meter disabled");
                meter_error = true;
            } else if now >= self.meter_due {
                match active_meter.reading() {
                    Ok(reading) => {
                        self.meter_state.loudness = reading;
                        self.meter_due = now + Duration::from_millis(100);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "playback loudness meter disabled");
                        meter_error = true;
                    }
                }
            }
        }
        if meter_error {
            self.meter = None;
            reset_meters(&self.shared.meters, &mut self.meter_state);
        } else {
            self.shared.meters.publish(self.meter_state);
        }
        self.rendered_frames = self.rendered_frames.saturating_add(written as i64);
        RenderOutcome::Continue
    }

    fn render_blocks(&mut self, now: Instant) {
        let mut render_error = None;
        loop {
            if self.shutdown.load(Ordering::Acquire) {
                break;
            }
            match self.render_once(now) {
                RenderOutcome::Continue => {}
                RenderOutcome::Stop => break,
                RenderOutcome::Error(error) => {
                    render_error = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = render_error {
            let position = paused_position(
                self.pending,
                &mut self.awaiting,
                self.retired,
                self.session_id,
            );
            self.sink.send(
                self.session_id,
                self.command_id,
                PlaybackEvent::Fault(error.to_string()),
            );
            close_outlet(
                &mut self.diagnostics,
                &mut self.outlet,
                &mut self.end_of_stream_pending,
                "fault",
            );
            self.renderer = None;
            self.draining = None;
            self.pending = None;
            self.awaiting = None;
            self.active_generation = AnchorToken {
                writer_id: 0,
                generation: 0,
            };
            self.rendered_frames = 0;
            self.speed = ShuttleRate::PAUSED;
            self.retired = position;
            self.shared.publish_paused(position, self.command_id);
        }
    }
}

fn run(
    source: &mut impl PlaybackSource,
    commands: &CommandReceiver,
    sink: &EventSink,
    shutdown: &AtomicBool,
    shared: &PlaybackShared,
) -> Result<(), PlaybackError> {
    Worker::new(source, commands, sink, shutdown, shared).run()
}

fn monotonic_ns() -> u64 {
    MONOTONIC_START
        .get()
        .and_then(|start| u64::try_from(start.elapsed().as_nanos()).ok())
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
