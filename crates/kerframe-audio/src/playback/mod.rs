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
mod test_tone;

pub use audio_io::{AudioDeviceInfo, AudioHostInfo, AudioOutputConfig, enumerate_audio_outputs};
use audio_io::{open_output, resolve_host, same_output_device};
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
    telemetry: OnceLock<Arc<kerframe_core::TelemetryStore>>,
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

struct CommandQueue {
    state: Mutex<CommandQueueState>,
    ready: Condvar,
}

struct CommandQueueState {
    pending: VecDeque<QueuedCommand>,
    closed: bool,
}

#[derive(Clone, Copy)]
enum StartMode {
    Exact,
    Follow(Instant),
}

impl StartMode {
    fn position(self, base: TimeUs, now: Instant) -> TimeUs {
        match self {
            Self::Exact => base,
            Self::Follow(origin) => Self::advance(base, now.saturating_duration_since(origin)),
        }
    }

    fn advance(base: TimeUs, elapsed: Duration) -> TimeUs {
        let elapsed = elapsed.as_micros();
        base.saturating_add(TimeUs::try_from(elapsed).unwrap_or(TimeUs::MAX))
    }
}

#[derive(Clone)]
struct QueuedCommand {
    command: PlaybackCommand,
    command_id: u64,
    start: StartMode,
}

struct CommandSender {
    queue: Arc<CommandQueue>,
}

struct CommandReceiver {
    queue: Arc<CommandQueue>,
}

impl CommandQueue {
    fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closed = true;
        self.ready.notify_all();
    }
}

impl Drop for CommandReceiver {
    fn drop(&mut self) {
        self.queue.close();
    }
}

impl Drop for CommandSender {
    fn drop(&mut self) {
        self.queue.close();
    }
}

fn coalesce_commands(older: &PlaybackCommand, newer: PlaybackCommand) -> PlaybackCommand {
    match newer {
        PlaybackCommand::Locate { timeline_us, rate } => {
            PlaybackCommand::Locate { timeline_us, rate }
        }
        PlaybackCommand::Pause => match older {
            PlaybackCommand::Locate { timeline_us, .. } => PlaybackCommand::Locate {
                timeline_us: *timeline_us,
                rate: ShuttleRate::PAUSED,
            },
            _ => PlaybackCommand::Pause,
        },
        other => other,
    }
}

fn is_coalescible(command: &PlaybackCommand) -> bool {
    matches!(
        command,
        PlaybackCommand::Locate { .. } | PlaybackCommand::Pause
    )
}

impl CommandSender {
    fn close(&self) {
        self.queue.close();
    }

    fn try_send(
        &self,
        command: PlaybackCommand,
        command_id: u64,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        self.enqueue(QueuedCommand {
            command,
            command_id,
            start: StartMode::Exact,
        })
    }

    fn enqueue(&self, incoming: QueuedCommand) -> Result<(), TrySendError<PlaybackCommand>> {
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return Err(TrySendError::Disconnected(incoming.command));
        }
        if let Some(older) = state.pending.back_mut()
            && is_coalescible(&older.command)
            && is_coalescible(&incoming.command)
        {
            let older_command = std::mem::replace(&mut older.command, PlaybackCommand::Pause);
            older.command = coalesce_commands(&older_command, incoming.command);
            older.command_id = incoming.command_id;
            older.start = incoming.start;
        } else if state.pending.len() < MAX_QUEUED_COMMANDS {
            state.pending.push_back(incoming);
        } else {
            return Err(TrySendError::Full(incoming.command));
        }
        self.queue.ready.notify_one();
        Ok(())
    }
}

impl CommandReceiver {
    fn try_recv(&self) -> Result<QueuedCommand, TryRecvError> {
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(command) = state.pending.pop_front() {
            return Ok(command);
        }
        if state.closed {
            return Err(TryRecvError::Disconnected);
        }
        Err(TryRecvError::Empty)
    }

    fn recv_timeout(&self, timeout: Duration) -> Result<QueuedCommand, RecvTimeoutError> {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(command) = state.pending.pop_front() {
                return Ok(command);
            }
            if state.closed {
                return Err(RecvTimeoutError::Disconnected);
            }
            let wait = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => timeout,
            };
            if wait.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            let (next, _) = self
                .queue
                .ready
                .wait_timeout(state, wait)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
        }
    }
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
        // Close the event channel before waking subscribers so they observe the disconnect.
        let _ = self.sender.take();
        self.shared.worker_exited.store(true, Ordering::Release);
        self.shared.notify_events();
    }
}

impl DevicePlayback {
    pub fn attach_telemetry(&self, t: Arc<kerframe_core::TelemetryStore>) {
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
    telemetry: Option<Arc<kerframe_core::TelemetryStore>>,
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
    CLOCK.publish_tagged(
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

fn run(
    source: &mut impl PlaybackSource,
    commands: &CommandReceiver,
    sink: &EventSink,
    shutdown: &AtomicBool,
    shared: &PlaybackShared,
) -> Result<(), PlaybackError> {
    let session_id = shared.session_id;
    source.set_live_audio_override(shared.live_audio.clone());
    let mut output_config = AudioOutputConfig::default();
    let mut host = resolve_host(&output_config.host);
    let mut outlet: Option<Outlet> = None;
    let mut renderer: Option<DeviceRenderer> = None;
    let mut meter: Option<LoudnessMeter> = None;
    let mut meter_due = Instant::now();
    let mut inbox: Option<QueuedCommand> = None;
    let mut pending: Option<StartMode> = None;
    let mut awaiting: Option<AnchorToken> = None;
    let mut retired: TimeUs = 0;
    let mut speed = ShuttleRate::PAUSED;
    let mut anchor_us: TimeUs = 0;
    let mut command_id: u64 = 0;
    let mut active_generation = AnchorToken {
        writer_id: 0,
        generation: 0,
    };
    let mut rendered_frames: i64 = 0;
    let mut draining: Option<Drain> = None;
    let mut end_of_stream_pending = false;
    let mut probe_due = Instant::now();
    let mut retry_due = Instant::now();
    let mut audio_report_due = retry_due + Duration::from_secs(3);
    let mut diagnostics = StreamDiagnostics::default();
    let mut retry = FIRST_RETRY;
    let mut awaiting_notice = false;
    let mut pending_arm: Option<u64> = None;
    let mut deferred_start_armed: Option<u64> = None;
    let mut pause_drop_due: Option<Instant> = None;
    let mut left = [0.0; BLOCK];
    let mut right = [0.0; BLOCK];
    let mut meter_state = PlaybackMeters::default();
    let mut applied_snapshot: Option<Arc<ProjectSnapshot>> = None;
    let mut test_tone: Option<TestTone> = None;
    let mut open_requested = false;
    shared.publish_paused(0, 0);

    while !shutdown.load(Ordering::Acquire) {
        refresh_awaiting(&mut awaiting, session_id);
        if end_of_stream_pending
            && let Some(output) = outlet.as_mut()
            && output.writer.try_end_of_stream()
        {
            end_of_stream_pending = false;
        }
        if pause_drop_due.is_some_and(|due| Instant::now() >= due) {
            pause_drop_due = None;
            close_outlet(
                &mut diagnostics,
                &mut outlet,
                &mut end_of_stream_pending,
                "pause",
            );
        }
        if let Some(drain) = draining
            && let Some(snapshot) = CLOCK.try_snapshot_full()
            && snapshot.session_id == session_id
            && snapshot.writer_id == drain.token.writer_id
            && snapshot.anchor_generation == drain.token.generation
        {
            awaiting = None;
            let playhead = snapshot.state.playhead_us(monotonic_ns());
            let reached = if drain.forward {
                playhead >= drain.target_us
            } else {
                playhead <= drain.target_us
            };
            if reached {
                draining = None;
                close_outlet(
                    &mut diagnostics,
                    &mut outlet,
                    &mut end_of_stream_pending,
                    "end_of_input",
                );
                renderer = None;
                pending = None;
                awaiting = None;
                speed = ShuttleRate::PAUSED;
                retired = drain.target_us;
                shared.publish_paused(drain.target_us, command_id);
                sink.send(session_id, command_id, PlaybackEvent::EndOfInput);
            }
        }
        let can_fill = outlet
            .as_ref()
            .is_some_and(|output| output.writer.free_frames() > 0)
            && renderer.is_some()
            && speed != ShuttleRate::PAUSED;
        let mut queued = if let Some(command) = inbox.take() {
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
        while let Some(current) = queued.take() {
            command_id = current.command_id;
            match current.command {
                PlaybackCommand::Pause => {
                    test_tone = None;
                    disable_test_tone(&mut outlet);
                    let position = paused_position(pending, &mut awaiting, retired, session_id);
                    let was_active = speed != ShuttleRate::PAUSED && renderer.is_some();
                    let mut fading = false;
                    if was_active
                        && let Some(output) = outlet.as_mut()
                        && output.writer.has_anchor_slot()
                        && output.writer.try_set_anchor_tagged(
                            position,
                            ShuttleRate::PAUSED,
                            session_id,
                            command_id,
                        )
                    {
                        fading = true;
                    }
                    if fading {
                        pause_drop_due = Some(Instant::now() + PAUSE_DROP_DELAY);
                        end_of_stream_pending = !outlet
                            .as_mut()
                            .is_some_and(|output| output.writer.try_end_of_stream());
                    } else {
                        pause_drop_due = None;
                        close_outlet(
                            &mut diagnostics,
                            &mut outlet,
                            &mut end_of_stream_pending,
                            "pause",
                        );
                    }
                    renderer = None;
                    meter = None;
                    reset_meters(&shared.meters, &mut meter_state);
                    draining = None;
                    pending = None;
                    pending_arm = None;
                    deferred_start_armed = None;
                    awaiting = None;
                    active_generation = AnchorToken {
                        writer_id: 0,
                        generation: 0,
                    };
                    rendered_frames = 0;
                    speed = ShuttleRate::PAUSED;
                    retired = position;
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                    shared.publish_paused(position, command_id);
                }
                PlaybackCommand::Locate { timeline_us, rate } => {
                    test_tone = None;
                    disable_test_tone(&mut outlet);
                    let position = timeline_us.max(0);
                    let was_active = speed != ShuttleRate::PAUSED && renderer.is_some();
                    retired = position;
                    speed = rate;
                    renderer = None;
                    draining = None;
                    end_of_stream_pending = false;
                    awaiting = None;
                    pending_arm = None;
                    deferred_start_armed = None;
                    active_generation = AnchorToken {
                        writer_id: 0,
                        generation: 0,
                    };
                    rendered_frames = 0;
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                    if rate == ShuttleRate::PAUSED {
                        let mut fading = false;
                        if was_active
                            && let Some(output) = outlet.as_mut()
                            && output.writer.has_anchor_slot()
                            && output.writer.try_set_anchor_tagged(
                                position,
                                ShuttleRate::PAUSED,
                                session_id,
                                command_id,
                            )
                        {
                            fading = true;
                        }
                        if fading {
                            pause_drop_due = Some(Instant::now() + PAUSE_DROP_DELAY);
                            end_of_stream_pending = !outlet
                                .as_mut()
                                .is_some_and(|output| output.writer.try_end_of_stream());
                        } else {
                            pause_drop_due = None;
                            close_outlet(
                                &mut diagnostics,
                                &mut outlet,
                                &mut end_of_stream_pending,
                                "pause",
                            );
                        }
                        meter = None;
                        reset_meters(&shared.meters, &mut meter_state);
                        pending = None;
                        shared.publish_paused(retired, command_id);
                    } else {
                        pause_drop_due = None;
                        pending = Some(current.start);
                        if outlet.is_none() {
                            shared.publish_paused(retired, command_id);
                        }
                        retry_due = Instant::now();
                    }
                }
                PlaybackCommand::Arm {
                    timeline_us,
                    rate,
                    token,
                } => {
                    test_tone = None;
                    disable_test_tone(&mut outlet);
                    let position = timeline_us.max(0);
                    retired = position;
                    speed = rate;
                    renderer = None;
                    draining = None;
                    end_of_stream_pending = false;
                    awaiting = None;
                    active_generation = AnchorToken {
                        writer_id: 0,
                        generation: 0,
                    };
                    rendered_frames = 0;
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                    pause_drop_due = None;
                    deferred_start_armed = None;
                    if rate == ShuttleRate::PAUSED || token == 0 {
                        pending_arm = None;
                        pending = None;
                        speed = ShuttleRate::PAUSED;
                        close_outlet(
                            &mut diagnostics,
                            &mut outlet,
                            &mut end_of_stream_pending,
                            "disarm",
                        );
                        meter = None;
                        reset_meters(&shared.meters, &mut meter_state);
                        shared.publish_paused(retired, command_id);
                    } else {
                        pending_arm = Some(token);
                        pending = Some(current.start);
                        if outlet.is_none() {
                            shared.publish_paused(retired, command_id);
                        }
                        retry_due = Instant::now();
                    }
                }
                PlaybackCommand::StartArmed { token } => {
                    let started = outlet
                        .as_mut()
                        .is_some_and(|output| output.writer.try_start_armed(token));
                    if !started && pending_arm == Some(token) {
                        deferred_start_armed = Some(token);
                    }
                }
                PlaybackCommand::ReconfigureAudio(new_config) => {
                    let position = paused_position(pending, &mut awaiting, retired, session_id);
                    test_tone = None;
                    disable_test_tone(&mut outlet);
                    close_outlet(
                        &mut diagnostics,
                        &mut outlet,
                        &mut end_of_stream_pending,
                        "reconfigure",
                    );
                    renderer = None;
                    meter = None;
                    reset_meters(&shared.meters, &mut meter_state);
                    draining = None;
                    pending = None;
                    pending_arm = None;
                    deferred_start_armed = None;
                    pause_drop_due = None;
                    awaiting = None;
                    active_generation = AnchorToken {
                        writer_id: 0,
                        generation: 0,
                    };
                    rendered_frames = 0;
                    speed = ShuttleRate::PAUSED;
                    retired = position.max(0);
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                    output_config = new_config;
                    host = resolve_host(&output_config.host);
                    retry_due = Instant::now();
                    open_requested = true;
                    shared.publish_paused(retired, command_id);
                }
                PlaybackCommand::PlayTestTone {
                    frequency_hz,
                    level_dbfs,
                } => {
                    let position = paused_position(pending, &mut awaiting, retired, session_id);
                    let mut kept_outlet = false;
                    if let Some(output) = outlet.as_mut()
                        && output.writer.has_anchor_slot()
                        && output.writer.try_set_anchor_tagged(
                            position,
                            ShuttleRate::PAUSED,
                            session_id,
                            command_id,
                        )
                        && output.writer.try_set_test_tone(true)
                    {
                        kept_outlet = true;
                    }
                    if !kept_outlet {
                        close_outlet(
                            &mut diagnostics,
                            &mut outlet,
                            &mut end_of_stream_pending,
                            "test_tone",
                        );
                        open_requested = true;
                        retry_due = Instant::now();
                    }
                    renderer = None;
                    meter = None;
                    reset_meters(&shared.meters, &mut meter_state);
                    draining = None;
                    pending = None;
                    pending_arm = None;
                    deferred_start_armed = None;
                    pause_drop_due = None;
                    awaiting = None;
                    active_generation = AnchorToken {
                        writer_id: 0,
                        generation: 0,
                    };
                    rendered_frames = 0;
                    speed = ShuttleRate::PAUSED;
                    retired = position.max(0);
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                    test_tone = Some(TestTone::new(frequency_hz, level_dbfs));
                    shared.publish_paused(retired, command_id);
                }
                PlaybackCommand::StopTestTone => {
                    test_tone = None;
                    disable_test_tone(&mut outlet);
                }
            }
            queued = match commands.try_recv() {
                Ok(next) => Some(next),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => break,
            };
        }
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        // A project may have been published while recv_timeout was waiting for Locate.
        let observed_snapshot = shared.project.load_full();
        if let Some(snapshot) = observed_snapshot.filter(|snapshot| {
            applied_snapshot
                .as_ref()
                .is_none_or(|previous| !Arc::ptr_eq(previous, snapshot))
        }) {
            let playing = speed != ShuttleRate::PAUSED && renderer.is_some();
            let kind = source.project_update_kind(&snapshot);
            match kind {
                ProjectUpdate::VisualOnly => {
                    match source.apply_visual_only(Arc::clone(&snapshot)) {
                        Ok(()) => {
                            applied_snapshot = Some(snapshot);
                        }
                        Err(error) => {
                            applied_snapshot = Some(snapshot);
                            sink.send(
                                session_id,
                                command_id,
                                PlaybackEvent::Fault(error.to_string()),
                            );
                            close_outlet(
                                &mut diagnostics,
                                &mut outlet,
                                &mut end_of_stream_pending,
                                "fault",
                            );
                            renderer = None;
                            draining = None;
                            pending = None;
                            awaiting = None;
                            speed = ShuttleRate::PAUSED;
                            shared.publish_paused(retired, command_id);
                            continue;
                        }
                    }
                }
                ProjectUpdate::AudioParamsOnly => {
                    match source.update_project_live(Arc::clone(&snapshot)) {
                        Ok(_) => {
                            applied_snapshot = Some(snapshot);
                        }
                        Err(error) => {
                            applied_snapshot = Some(snapshot);
                            sink.send(
                                session_id,
                                command_id,
                                PlaybackEvent::Fault(error.to_string()),
                            );
                            close_outlet(
                                &mut diagnostics,
                                &mut outlet,
                                &mut end_of_stream_pending,
                                "fault",
                            );
                            renderer = None;
                            draining = None;
                            pending = None;
                            awaiting = None;
                            speed = ShuttleRate::PAUSED;
                            shared.publish_paused(retired, command_id);
                            continue;
                        }
                    }
                }
                ProjectUpdate::StructuralAudio if playing => {
                    let position = last_playhead(session_id).unwrap_or(retired).max(0);
                    match source.update_project_smooth(Arc::clone(&snapshot), position) {
                        Ok(true) => {
                            // The source swapped its snapshot at the next window boundary
                            // (with a short crossfade near the playhead). Keep the output
                            // stream, anchor clock and LUFS meter intact.
                            applied_snapshot = Some(snapshot);
                        }
                        Ok(false) => {
                            let can_reanchor = outlet
                                .as_ref()
                                .is_some_and(|output| output.writer.has_anchor_slot());
                            if can_reanchor {
                                match source.update_project_live(Arc::clone(&snapshot)) {
                                    Ok(_) => {
                                        let Some(output) = outlet.as_mut() else {
                                            continue;
                                        };
                                        let anchor_set = output.writer.try_set_anchor_tagged(
                                            position, speed, session_id, command_id,
                                        );
                                        if anchor_set {
                                            let token = AnchorToken {
                                                writer_id: output.writer.writer_id(),
                                                generation: output.writer.generation(),
                                            };
                                            match DeviceRenderer::new(
                                                source,
                                                position,
                                                output.rate,
                                                speed,
                                            ) {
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
                                                    reset_meters(&shared.meters, &mut meter_state);
                                                    meter_due = Instant::now();
                                                    anchor_us = position;
                                                    retired = position;
                                                    active_generation = token;
                                                    rendered_frames = 0;
                                                    awaiting = Some(token);
                                                    draining = None;
                                                    end_of_stream_pending = false;
                                                    pending = None;
                                                    applied_snapshot = Some(snapshot);
                                                }
                                                Err(error) => {
                                                    applied_snapshot = Some(snapshot);
                                                    sink.send(
                                                        session_id,
                                                        command_id,
                                                        PlaybackEvent::Fault(error.to_string()),
                                                    );
                                                    close_outlet(
                                                        &mut diagnostics,
                                                        &mut outlet,
                                                        &mut end_of_stream_pending,
                                                        "fault",
                                                    );
                                                    renderer = None;
                                                    draining = None;
                                                    pending = None;
                                                    awaiting = None;
                                                    speed = ShuttleRate::PAUSED;
                                                    retired = position;
                                                    shared.publish_paused(position, command_id);
                                                    continue;
                                                }
                                            }
                                        }
                                    }
                                    Err(error) => {
                                        applied_snapshot = Some(snapshot);
                                        sink.send(
                                            session_id,
                                            command_id,
                                            PlaybackEvent::Fault(error.to_string()),
                                        );
                                        close_outlet(
                                            &mut diagnostics,
                                            &mut outlet,
                                            &mut end_of_stream_pending,
                                            "fault",
                                        );
                                        renderer = None;
                                        draining = None;
                                        pending = None;
                                        awaiting = None;
                                        speed = ShuttleRate::PAUSED;
                                        shared.publish_paused(retired, command_id);
                                        continue;
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            applied_snapshot = Some(snapshot);
                            sink.send(
                                session_id,
                                command_id,
                                PlaybackEvent::Fault(error.to_string()),
                            );
                            close_outlet(
                                &mut diagnostics,
                                &mut outlet,
                                &mut end_of_stream_pending,
                                "fault",
                            );
                            renderer = None;
                            draining = None;
                            pending = None;
                            awaiting = None;
                            speed = ShuttleRate::PAUSED;
                            shared.publish_paused(retired, command_id);
                            continue;
                        }
                    }
                }
                ProjectUpdate::StructuralAudio => {
                    match source.update_project_live(Arc::clone(&snapshot)) {
                        Ok(_) => {
                            applied_snapshot = Some(snapshot);
                        }
                        Err(error) => {
                            applied_snapshot = Some(snapshot);
                            sink.send(
                                session_id,
                                command_id,
                                PlaybackEvent::Fault(error.to_string()),
                            );
                            close_outlet(
                                &mut diagnostics,
                                &mut outlet,
                                &mut end_of_stream_pending,
                                "fault",
                            );
                            renderer = None;
                            draining = None;
                            pending = None;
                            awaiting = None;
                            speed = ShuttleRate::PAUSED;
                            shared.publish_paused(retired, command_id);
                            continue;
                        }
                    }
                }
            }
        }
        if speed == ShuttleRate::PAUSED && test_tone.is_none() && !open_requested {
            continue;
        }
        let now = Instant::now();
        if now >= audio_report_due {
            audio_report_due = now + Duration::from_secs(3);
            if let Some(output) = outlet.as_ref() {
                diagnostics.report(&output.writer, "interval");
            }
        }
        let device_changed = if now >= probe_due {
            probe_due = now + DEVICE_POLL;
            outlet
                .as_ref()
                .is_some_and(|old| !same_output_device(&host, &output_config, old))
        } else {
            false
        };
        if device_changed
            || outlet
                .as_ref()
                .is_some_and(|output| output.failed.load(Ordering::Acquire))
        {
            diagnostics.previous = None;
            tracing::warn!(device_changed, "audio_device_reconnect");
            let position = paused_position(pending, &mut awaiting, retired, session_id);
            close_outlet(
                &mut diagnostics,
                &mut outlet,
                &mut end_of_stream_pending,
                "reconnect",
            );
            renderer = None;
            draining = None;
            awaiting = None;
            pending_arm = None;
            deferred_start_armed = None;
            pause_drop_due = None;
            active_generation = AnchorToken {
                writer_id: 0,
                generation: 0,
            };
            rendered_frames = 0;
            retired = position.max(0);
            shared.publish_paused(retired, command_id);
            if output_config.reconnects() {
                pending = Some(StartMode::Exact);
                retry_due = now;
            } else {
                pending = None;
                pending_arm = None;
                deferred_start_armed = None;
                speed = ShuttleRate::PAUSED;
                test_tone = None;
                disable_test_tone(&mut outlet);
                open_requested = false;
                sink.send(session_id, command_id, PlaybackEvent::WaitingForDevice);
            }
        }

        if outlet.is_none() && now >= retry_due && (output_config.reconnects() || open_requested) {
            match open_output(
                shared.telemetry.get().cloned(),
                &host,
                &output_config,
                retired,
                session_id,
                command_id,
            ) {
                Ok((mut open, info)) => {
                    diagnostics.opened(&info);

                    if let Some(t) = shared.telemetry.get() {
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

                    if test_tone.is_some() {
                        let _ = open.writer.try_set_test_tone(true);
                    }
                    outlet = Some(open);
                    open_requested = false;
                    if pending.is_none() && speed != ShuttleRate::PAUSED {
                        pending = Some(StartMode::Exact);
                    }
                    retry = FIRST_RETRY;
                    awaiting_notice = false;
                    sink.send(
                        session_id,
                        command_id,
                        PlaybackEvent::Device {
                            name: info.name,
                            sample_rate: info.sample_rate,
                            channels: info.channels,
                        },
                    );
                }
                Err(error @ (PlaybackError::SampleFormat(_) | PlaybackError::Config(_))) => {
                    sink.send(
                        session_id,
                        command_id,
                        PlaybackEvent::Fault(error.to_string()),
                    );
                    close_outlet(
                        &mut diagnostics,
                        &mut outlet,
                        &mut end_of_stream_pending,
                        "fault",
                    );
                    renderer = None;
                    draining = None;
                    pending = None;
                    pending_arm = None;
                    deferred_start_armed = None;
                    awaiting = None;
                    active_generation = AnchorToken {
                        writer_id: 0,
                        generation: 0,
                    };
                    rendered_frames = 0;
                    speed = ShuttleRate::PAUSED;
                    test_tone = None;
                    open_requested = false;
                    shared.publish_paused(retired, command_id);
                    continue;
                }
                Err(error) => {
                    diagnostics.previous = None;
                    if !awaiting_notice {
                        tracing::warn!(%error,retry_ms=retry.as_millis(),"audio_waiting_for_device");
                        sink.send(session_id, command_id, PlaybackEvent::WaitingForDevice);
                        awaiting_notice = true;
                    }
                    if output_config.reconnects() {
                        retry_due = now + retry;
                        retry = (retry * 2).min(MAX_RETRY);
                    } else {
                        open_requested = false;
                        test_tone = None;
                        speed = ShuttleRate::PAUSED;
                    }
                }
            }
        }
        if outlet.is_none() {
            continue;
        }
        if let Some(tone) = test_tone.as_mut()
            && let Some(output) = outlet.as_mut()
        {
            fill_test_tone(&mut output.writer, output.rate, tone, &mut left, &mut right);
        }
        match commands.try_recv() {
            Ok(next) => {
                inbox = Some(next);
                continue;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }
        if let Some(start) = pending {
            let mut renderer_error = None;
            let mut anchor_set = false;
            if let Some(output) = outlet.as_mut() {
                if !output.writer.has_anchor_slot() {
                    continue;
                }
                let position = start.position(retired, Instant::now());
                match DeviceRenderer::new(source, position, output.rate, speed) {
                    Ok(new_renderer) => {
                        let arm_token = pending_arm;
                        let anchored = match arm_token {
                            Some(token) => output
                                .writer
                                .try_arm_tagged(position, speed, session_id, command_id, token),
                            None => output
                                .writer
                                .try_set_anchor_tagged(position, speed, session_id, command_id),
                        };
                        if anchored {
                            let token = AnchorToken {
                                writer_id: output.writer.writer_id(),
                                generation: output.writer.generation(),
                            };
                            renderer = Some(new_renderer);
                            meter = match LoudnessMeter::new(output.rate) {
                                Ok(new_meter) => Some(new_meter),
                                Err(error) => {
                                    tracing::warn!(%error, "playback loudness meter disabled");
                                    None
                                }
                            };
                            reset_meters(&shared.meters, &mut meter_state);
                            meter_due = now;
                            anchor_us = position;
                            retired = position;
                            active_generation = token;
                            rendered_frames = 0;
                            awaiting = Some(token);
                            pending = None;
                            pending_arm = None;
                            anchor_set = true;
                            if let Some(requested) = deferred_start_armed.take()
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
                sink.send(
                    session_id,
                    command_id,
                    PlaybackEvent::Fault(error.to_string()),
                );
                close_outlet(
                    &mut diagnostics,
                    &mut outlet,
                    &mut end_of_stream_pending,
                    "fault",
                );
                renderer = None;
                draining = None;
                pending = None;
                pending_arm = None;
                deferred_start_armed = None;
                awaiting = None;
                active_generation = AnchorToken {
                    writer_id: 0,
                    generation: 0,
                };
                rendered_frames = 0;
                speed = ShuttleRate::PAUSED;
                shared.publish_paused(retired, command_id);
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
            match commands.try_recv() {
                Ok(next) => {
                    inbox = Some(next);
                    break;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => break,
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
                    token: active_generation,
                });
                end_of_stream_pending = !output.writer.try_end_of_stream();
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
                reset_meters(&shared.meters, &mut meter_state);
            } else {
                shared.meters.publish(meter_state);
            }
            rendered_frames = rendered_frames.saturating_add(written as i64);
        }
        if let Some(error) = render_error {
            let position = paused_position(pending, &mut awaiting, retired, session_id);
            sink.send(
                session_id,
                command_id,
                PlaybackEvent::Fault(error.to_string()),
            );
            close_outlet(
                &mut diagnostics,
                &mut outlet,
                &mut end_of_stream_pending,
                "fault",
            );
            renderer = None;
            draining = None;
            pending = None;
            awaiting = None;
            active_generation = AnchorToken {
                writer_id: 0,
                generation: 0,
            };
            rendered_frames = 0;
            speed = ShuttleRate::PAUSED;
            retired = position;
            shared.publish_paused(position, command_id);
        }
    }
    let position = paused_position(pending, &mut awaiting, retired, session_id);
    close_outlet(
        &mut diagnostics,
        &mut outlet,
        &mut end_of_stream_pending,
        "shutdown",
    );
    shared.publish_paused(position, command_id);
    Ok(())
}

fn monotonic_ns() -> u64 {
    MONOTONIC_START
        .get()
        .and_then(|start| u64::try_from(start.elapsed().as_nanos()).ok())
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
