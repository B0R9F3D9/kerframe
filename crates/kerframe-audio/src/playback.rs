//! Native output transport. Device recovery and rendering never run in a callback.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
    commands: CommandSender,
    session_id: u64,
    next_command_id: AtomicU64,
    meters: Arc<MeterSeqlock>,
    project: Arc<ArcSwapOption<ProjectSnapshot>>,
    live_audio: LiveAudioOverride,
    event_waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    worker_exited: AtomicBool,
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
            Self::Follow(origin) => {
                let elapsed = now.saturating_duration_since(origin).as_micros();
                base.saturating_add(TimeUs::try_from(elapsed).unwrap_or(TimeUs::MAX))
            }
        }
    }
}

#[derive(Clone, Copy)]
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

fn coalesce_commands(older: PlaybackCommand, newer: PlaybackCommand) -> PlaybackCommand {
    match newer {
        PlaybackCommand::Locate { timeline_us, rate } => {
            PlaybackCommand::Locate { timeline_us, rate }
        }
        PlaybackCommand::Pause => match older {
            PlaybackCommand::Locate { timeline_us, .. } => PlaybackCommand::Locate {
                timeline_us,
                rate: ShuttleRate::PAUSED,
            },
            PlaybackCommand::Pause
            | PlaybackCommand::Arm { .. }
            | PlaybackCommand::StartArmed { .. } => PlaybackCommand::Pause,
        },
        PlaybackCommand::Arm { .. } | PlaybackCommand::StartArmed { .. } => newer,
    }
}

fn is_coalescible(command: &PlaybackCommand) -> bool {
    matches!(
        command,
        PlaybackCommand::Locate { .. } | PlaybackCommand::Pause
    )
}

fn coalesce_queued(older: QueuedCommand, newer: QueuedCommand) -> QueuedCommand {
    QueuedCommand {
        command: coalesce_commands(older.command, newer.command),
        ..newer
    }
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
            *older = coalesce_queued(*older, incoming);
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
            commands,
            session_id,
            next_command_id: AtomicU64::new(1),
            meters,
            project,
            live_audio: LiveAudioOverride::new(),
            event_waker: Mutex::new(None),
            worker_exited: AtomicBool::new(false),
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
                        publish_paused_at(0, session_id, 0);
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
    // Drop the stream (and its consumer) before the producer.
    _stream: cpal::Stream,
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

struct DeviceInfo {
    name: String,
    sample_rate: u32,
    channels: u16,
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
    let host = cpal::default_host();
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
    let mut probe_due = Instant::now();
    let mut retry_due = Instant::now();
    let mut retry = FIRST_RETRY;
    let mut awaiting_notice = false;
    let mut pending_arm: Option<u64> = None;
    let mut deferred_start_armed: Option<u64> = None;
    let mut pause_drop_due: Option<Instant> = None;
    let mut left = [0.0; BLOCK];
    let mut right = [0.0; BLOCK];
    let mut meter_state = PlaybackMeters::default();
    let mut applied_snapshot: Option<Arc<ProjectSnapshot>> = None;
    publish_paused_at(0, session_id, 0);

    while !shutdown.load(Ordering::Acquire) {
        refresh_awaiting(&mut awaiting, session_id);
        if pause_drop_due.is_some_and(|due| Instant::now() >= due) {
            pause_drop_due = None;
            drop(outlet.take());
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
                drop(outlet.take());
                renderer = None;
                pending = None;
                awaiting = None;
                speed = ShuttleRate::PAUSED;
                retired = drain.target_us;
                publish_paused_at(drain.target_us, session_id, command_id);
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
                    } else {
                        pause_drop_due = None;
                        drop(outlet.take());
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
                    publish_paused_at(position, session_id, command_id);
                }
                PlaybackCommand::Locate { timeline_us, rate } => {
                    let position = timeline_us.max(0);
                    let was_active = speed != ShuttleRate::PAUSED && renderer.is_some();
                    retired = position;
                    speed = rate;
                    renderer = None;
                    draining = None;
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
                        } else {
                            pause_drop_due = None;
                            drop(outlet.take());
                        }
                        meter = None;
                        reset_meters(&shared.meters, &mut meter_state);
                        pending = None;
                        publish_paused_at(retired, session_id, command_id);
                    } else {
                        pause_drop_due = None;
                        pending = Some(current.start);
                        if outlet.is_none() {
                            publish_paused_at(retired, session_id, command_id);
                        }
                        retry_due = Instant::now();
                    }
                }
                PlaybackCommand::Arm {
                    timeline_us,
                    rate,
                    token,
                } => {
                    let position = timeline_us.max(0);
                    retired = position;
                    speed = rate;
                    renderer = None;
                    draining = None;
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
                        drop(outlet.take());
                        meter = None;
                        reset_meters(&shared.meters, &mut meter_state);
                        publish_paused_at(retired, session_id, command_id);
                    } else {
                        pending_arm = Some(token);
                        pending = Some(current.start);
                        if outlet.is_none() {
                            publish_paused_at(retired, session_id, command_id);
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
                            drop(outlet.take());
                            renderer = None;
                            draining = None;
                            pending = None;
                            awaiting = None;
                            speed = ShuttleRate::PAUSED;
                            publish_paused_at(retired, session_id, command_id);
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
                            drop(outlet.take());
                            renderer = None;
                            draining = None;
                            pending = None;
                            awaiting = None;
                            speed = ShuttleRate::PAUSED;
                            publish_paused_at(retired, session_id, command_id);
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
                                                    drop(outlet.take());
                                                    renderer = None;
                                                    draining = None;
                                                    pending = None;
                                                    awaiting = None;
                                                    speed = ShuttleRate::PAUSED;
                                                    retired = position;
                                                    publish_paused_at(
                                                        position, session_id, command_id,
                                                    );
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
                                        drop(outlet.take());
                                        renderer = None;
                                        draining = None;
                                        pending = None;
                                        awaiting = None;
                                        speed = ShuttleRate::PAUSED;
                                        publish_paused_at(retired, session_id, command_id);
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
                            drop(outlet.take());
                            renderer = None;
                            draining = None;
                            pending = None;
                            awaiting = None;
                            speed = ShuttleRate::PAUSED;
                            publish_paused_at(retired, session_id, command_id);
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
                            drop(outlet.take());
                            renderer = None;
                            draining = None;
                            pending = None;
                            awaiting = None;
                            speed = ShuttleRate::PAUSED;
                            publish_paused_at(retired, session_id, command_id);
                            continue;
                        }
                    }
                }
            }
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
            let position = paused_position(pending, &mut awaiting, retired, session_id);
            drop(outlet.take());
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
            pending = Some(StartMode::Exact);
            publish_paused_at(retired, session_id, command_id);
            retry_due = now;
        }
        if outlet.is_none() && now >= retry_due {
            match open_output(&host, retired, session_id, command_id) {
                Ok((open, info)) => {
                    outlet = Some(open);
                    if pending.is_none() {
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
                    drop(outlet.take());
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
                    publish_paused_at(retired, session_id, command_id);
                    continue;
                }
                Err(_) => {
                    if !awaiting_notice {
                        sink.send(session_id, command_id, PlaybackEvent::WaitingForDevice);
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
                drop(outlet.take());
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
                publish_paused_at(retired, session_id, command_id);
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
            drop(outlet.take());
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
            publish_paused_at(position, session_id, command_id);
        }
    }
    let position = paused_position(pending, &mut awaiting, retired, session_id);
    drop(outlet.take());
    publish_paused_at(position, session_id, command_id);
    Ok(())
}

fn open_output(
    host: &cpal::Host,
    position: TimeUs,
    session_id: u64,
    command_id: u64,
) -> Result<(Outlet, DeviceInfo), PlaybackError> {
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
    if !writer.try_set_anchor_tagged(position, ShuttleRate::PAUSED, session_id, command_id) {
        return Err(PlaybackError::Config(
            "cannot seed the initial output anchor",
        ));
    }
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
    Ok((
        Outlet {
            _stream: stream,
            writer,
            failed,
            id,
            rate: sample_rate,
        },
        DeviceInfo {
            name,
            sample_rate,
            channels,
        },
    ))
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{
        CommandQueue, CommandQueueState, CommandReceiver, CommandSender, DevicePlayback,
        PlaybackCommand, PlaybackEvent, coalesce_commands,
    };

    static PLAYBACK_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn playback_test_guard() -> std::sync::MutexGuard<'static, ()> {
        PLAYBACK_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
    use crate::{AudioError, PlaybackSource, ShuttleRate};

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
            Err(std::sync::mpsc::TrySendError::Disconnected(
                PlaybackCommand::Pause
            ))
        ));
    }

    #[test]
    fn coalescing_preserves_latest_locate_and_pause_intent() {
        assert_eq!(
            coalesce_commands(
                PlaybackCommand::Locate {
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
                PlaybackCommand::Locate {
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
                PlaybackCommand::Pause,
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
            coalesce_commands(PlaybackCommand::Pause, PlaybackCommand::Pause),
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
            Err(std::sync::mpsc::TryRecvError::Disconnected)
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
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(snapshot) = playback.try_clock_snapshot()
                && snapshot.session_id == session_id
                && snapshot.state.anchor_timeline_us == 777_000
                && snapshot.state.speed == ShuttleRate::PAUSED
                && snapshot.command_id == 101
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err("final coalesced Locate/Pause was not delivered".into());
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(playback.try_tagged_event().is_none());
        drop(playback);
        Ok(())
    }

    #[test]
    fn only_a_running_timeline_advances_during_device_startup() {
        let sent = Instant::now();
        let ready = sent + Duration::from_millis(250);
        assert_eq!(super::StartMode::Exact.position(0, ready), 0);
        assert_eq!(super::StartMode::Exact.position(123_000, ready), 123_000);
        assert_eq!(
            super::StartMode::Follow(sent).position(123_000, ready),
            373_000
        );
    }

    #[test]
    fn opening_output_does_not_advance_the_requested_start()
    -> Result<(), Box<dyn std::error::Error>> {
        let _test_guard = playback_test_guard();
        let playback = DevicePlayback::spawn(|| Ok(SilentSource))?;
        // Device notification runs on the worker between opening the stream and
        // committing the first playing anchor. Hold it there for a known delay.
        playback.set_event_waker(Arc::new(|| thread::sleep(Duration::from_millis(40))));
        playback.try_command(PlaybackCommand::Locate {
            timeline_us: 0,
            rate: ShuttleRate::NORMAL,
        })?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(event) = playback.try_tagged_event() {
                match event.event {
                    PlaybackEvent::WaitingForDevice => return Ok(()),
                    PlaybackEvent::Device { .. } => {}
                    PlaybackEvent::Fault(error) => return Err(error.into()),
                    PlaybackEvent::EndOfInput => {
                        // A zero-length source drains at the first anchor.
                        let snapshot = playback.clock_snapshot().ok_or("missing clock")?;
                        assert_eq!(snapshot.command_id, event.command_id);
                        assert_eq!(snapshot.state.anchor_timeline_us, 0);
                        break;
                    }
                }
            }
            if Instant::now() >= deadline {
                return Err("worker did not drain the test source".into());
            }
            thread::sleep(Duration::from_millis(2));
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
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut waiting = None;
        while Instant::now() < deadline {
            if let Some(envelope) = first.try_tagged_event()
                && matches!(
                    envelope.event,
                    PlaybackEvent::WaitingForDevice | PlaybackEvent::Device { .. }
                )
            {
                waiting = Some(envelope);
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        let waiting = waiting.ok_or("no output device status event")?;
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
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(snapshot) = first.try_clock_snapshot()
                && snapshot.command_id == 9
                && snapshot.state.anchor_timeline_us == 500_000
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err("restarted same-position command was not published".into());
            }
            thread::sleep(Duration::from_millis(2));
        }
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
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut fault = None;
        while Instant::now() < deadline {
            if let Some(envelope) = playback.try_tagged_event()
                && let PlaybackEvent::Fault(message) = envelope.event
            {
                assert_eq!(envelope.session_id, session_id);
                assert!(message.contains("broken test source"));
                fault = Some(());
                break;
            }
            if playback.is_worker_exited() {
                while let Some(envelope) = playback.try_tagged_event() {
                    if let PlaybackEvent::Fault(message) = envelope.event {
                        assert_eq!(envelope.session_id, session_id);
                        assert!(message.contains("broken test source"));
                        fault = Some(());
                    }
                }
                if fault.is_some() {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(fault.is_some(), "source error must emit a Fault event");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !playback.event_channel_disconnected() {
            if Instant::now() >= deadline {
                return Err("worker exit did not close the event channel".into());
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(playback.is_worker_exited());
        Ok(())
    }
}
