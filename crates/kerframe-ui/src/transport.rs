//! Editor transport state bridging `DevicePlayback` and the audio-independent preview clock.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::TrySendError;
use std::time::Instant;

use arc_swap::{ArcSwap, ArcSwapOption};
use kerframe_audio::{
    DevicePlayback, LiveAudioOverride, PlaybackCommand, PlaybackEvent, PlaybackEventEnvelope,
    PlaybackMeters, PlaybackSync, ShuttleRate,
};
use kerframe_core::{
    ClipId, ProjectAudioUpdateKind, ProjectSnapshot, TimeUs, TrackId, classify_project_audio_update,
};
use kerframe_render::{ClockSample, MasterClock};

/// UI-facing playback event with result/session metadata and silent-clock origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportPlaybackEvent {
    pub event: PlaybackEvent,
    pub session_id: u64,
    pub command_id: u64,
    pub silent: bool,
    pub worker_stopped: bool,
}

impl TransportPlaybackEvent {
    #[must_use]
    pub fn from_envelope(envelope: PlaybackEventEnvelope) -> Self {
        Self {
            event: envelope.event,
            session_id: envelope.session_id,
            command_id: envelope.command_id,
            silent: false,
            worker_stopped: false,
        }
    }
}

static TRANSPORT_MONOTONIC_START: OnceLock<Instant> = OnceLock::new();

fn transport_now_ns() -> u64 {
    TRANSPORT_MONOTONIC_START
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos()
        .try_into()
        .unwrap_or(u64::MAX)
}

/// Returns monotonic nanoseconds on the transport's timebase for event-stream timers.
#[must_use]
pub fn transport_monotonic_ns() -> u64 {
    transport_now_ns()
}

// Keep the last displayed position local to the command. During output latency
// the first audible sample may still be behind the silent playhead.
struct SilentClock {
    command_id: u64,
    anchor_us: TimeUs,
    origin_ns: u64,
    last_us: AtomicI64,
    confirmed: AtomicBool,
}

impl SilentClock {
    fn running(&self) -> bool {
        !self.confirmed.load(Ordering::Acquire)
    }

    fn position(&self) -> TimeUs {
        let elapsed = transport_now_ns().saturating_sub(self.origin_ns) / 1_000;
        let position = self.anchor_us.saturating_add(elapsed as TimeUs);
        if self.running() {
            self.last_us
                .fetch_max(position, Ordering::AcqRel)
                .max(position)
        } else {
            self.last_us.load(Ordering::Acquire)
        }
    }
}

#[derive(Default)]
struct Control {
    // The device opens under the command that reported WaitingForDevice, while
    // clock readers already expect the reserved recovery command.
    recovery: Option<(u64, u64)>,
}

/// Shared transport for the timeline, meters, player and preview worker.
pub struct Transport {
    loop_enabled: AtomicBool,
    work_area: ArcSwapOption<(TimeUs, TimeUs)>,
    base_snapshot: ArcSwapOption<ProjectSnapshot>,
    audio_base_revision: AtomicU64,
    live_audio: ArcSwap<LiveAudioOverride>,
    loop_wrap_command: AtomicU64,
    sync: ArcSwapOption<PlaybackSync>,
    playback: Mutex<Option<DevicePlayback>>,
    control: Mutex<Control>,
    anchor_us: AtomicI64,
    playing: AtomicBool,
    end_us: AtomicI64,
    expected_command_id: AtomicU64,
    next_command_id: AtomicU64,
    preroll_token: AtomicU64,
    preroll_anchor_us: AtomicI64,
    #[cfg(test)]
    command_log: Mutex<Vec<PlaybackCommand>>,
    silent: ArcSwapOption<SilentClock>,
    device_unavailable: AtomicBool,
    silent_end_pending: AtomicBool,
    worker_fault_reported: AtomicBool,
    worker_stop_handled: AtomicBool,
    worker_stop_event_sent: AtomicBool,
    status: Mutex<String>,
    default_status: Mutex<String>,
    last_device_status: Mutex<Option<String>>,
    status_generation: AtomicU64,
    notify: Arc<tokio::sync::Notify>,
}

impl Transport {
    #[must_use]
    pub fn new(
        playback: Option<DevicePlayback>,
        playback_error: Option<String>,
        end_us: TimeUs,
    ) -> Self {
        let notify = Arc::new(tokio::sync::Notify::new());
        let status = if let Some(error) = playback_error {
            format!("Audio unavailable: {error}")
        } else if playback.is_some() {
            "Audio: ready".to_owned()
        } else {
            "Audio: no playback device".to_owned()
        };
        let transport = Self {
            loop_enabled: AtomicBool::new(false),
            work_area: ArcSwapOption::empty(),
            base_snapshot: ArcSwapOption::empty(),
            audio_base_revision: AtomicU64::new(0),
            live_audio: ArcSwap::from_pointee(LiveAudioOverride::new()),
            loop_wrap_command: AtomicU64::new(0),
            sync: ArcSwapOption::empty(),
            playback: Mutex::new(None),
            control: Mutex::new(Control::default()),
            anchor_us: AtomicI64::new(0),
            playing: AtomicBool::new(false),
            end_us: AtomicI64::new(end_us.max(0)),
            expected_command_id: AtomicU64::new(0),
            next_command_id: AtomicU64::new(1),
            preroll_token: AtomicU64::new(0),
            preroll_anchor_us: AtomicI64::new(0),
            #[cfg(test)]
            command_log: Mutex::new(Vec::new()),
            silent: ArcSwapOption::empty(),
            device_unavailable: AtomicBool::new(false),
            silent_end_pending: AtomicBool::new(false),
            worker_fault_reported: AtomicBool::new(false),
            worker_stop_handled: AtomicBool::new(false),
            worker_stop_event_sent: AtomicBool::new(false),
            status: Mutex::new(status.clone()),
            default_status: Mutex::new(status),
            last_device_status: Mutex::new(None),
            status_generation: AtomicU64::new(0),
            notify,
        };
        if let Some(playback) = playback {
            transport.install_playback(playback);
        }
        transport
    }

    fn install_playback(&self, playback: DevicePlayback) {
        let sync = playback.sync_handle();
        let live = playback.live_audio_override();
        live.copy_from(&self.live_audio.load());
        self.live_audio.store(Arc::new(live));
        let notify = Arc::clone(&self.notify);
        playback.set_event_waker(Arc::new(move || notify.notify_one()));
        self.worker_stop_handled.store(false, Ordering::Release);
        self.worker_stop_event_sent.store(false, Ordering::Release);
        self.worker_fault_reported.store(false, Ordering::Release);
        *self.playback.lock().unwrap_or_else(PoisonError::into_inner) = Some(playback);
        if let Some(snapshot) = self.base_snapshot.load_full() {
            self.audio_base_revision
                .store(snapshot.revision(), Ordering::Release);
        }
        self.sync.store(Some(Arc::new(sync)));
    }

    /// Attaches a playback worker created after the first window was shown, aligning an
    /// already-running silent transport with the newly available output.
    pub fn attach_playback(&self, playback: DevicePlayback) {
        {
            let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
            self.install_playback(playback);
            *self
                .default_status
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = "Audio: ready".to_owned();
            let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
            if *status == "Audio: starting" {
                *status = "Audio: ready".to_owned();
            }
            if self.playing.load(Ordering::Acquire) {
                let preroll = self.preroll_token.load(Ordering::Acquire);
                if preroll != 0 {
                    let position =
                        self.clamp_playhead(self.preroll_anchor_us.load(Ordering::Acquire));
                    let id = self.alloc_command_id();
                    self.expected_command_id.store(id, Ordering::Release);
                    if let Some(sync) = self.sync.load_full() {
                        let _ = self.send_command_locked(
                            &sync,
                            PlaybackCommand::Arm {
                                timeline_us: position,
                                rate: ShuttleRate::NORMAL,
                                token: preroll,
                            },
                            id,
                        );
                    }
                } else {
                    let id = self.reserve_recovery_token_locked();
                    if let Some(sync) = self.sync.load_full() {
                        let _ = self.send_command_locked(
                            &sync,
                            PlaybackCommand::Locate {
                                timeline_us: self.current_position(),
                                rate: ShuttleRate::NORMAL,
                            },
                            id,
                        );
                    }
                }
            }
        }
        self.notify.notify_one();
    }

    #[must_use]
    pub(crate) fn subscribe_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.notify)
    }

    #[must_use]
    pub fn has_playback(&self) -> bool {
        self.sync.load().is_some()
    }

    #[must_use]
    pub fn status_text(&self) -> String {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_status(&self, status: impl Into<String>) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status.into();
    }

    pub fn set_default_status(&self, status: impl Into<String>) {
        *self
            .default_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = status.into();
    }

    pub fn set_audio_status(&self, status: impl Into<String>) {
        let status = status.into();
        self.set_default_status(status.clone());
        self.set_status(status);
    }

    #[must_use]
    pub fn status_generation(&self) -> u64 {
        self.status_generation.load(Ordering::Acquire)
    }

    fn restore_status_after_seek(&self, position: TimeUs) {
        let end = self.end_us.load(Ordering::Acquire);
        if end > 0 && position >= end {
            return;
        }
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if *status != "End of input" {
            return;
        }
        let fallback = self
            .last_device_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| {
                self.default_status
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            });
        if *status != fallback {
            *status = fallback;
            self.status_generation.fetch_add(1, Ordering::AcqRel);
            self.notify.notify_one();
        }
    }

    #[must_use]
    pub fn anchor_us(&self) -> TimeUs {
        self.anchor_us.load(Ordering::Acquire).max(0)
    }

    #[must_use]
    pub fn end_us(&self) -> TimeUs {
        self.end_us.load(Ordering::Acquire).max(0)
    }

    pub fn update_end_us(&self, end_us: TimeUs) {
        self.end_us.store(end_us.max(0), Ordering::Release);
        self.notify.notify_one();
    }

    #[must_use]
    fn clamp_playhead(&self, playhead_us: TimeUs) -> TimeUs {
        let end = self.end_us.load(Ordering::Acquire);
        playhead_us.max(0).min(end.max(0))
    }

    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    fn alloc_command_id(&self) -> u64 {
        let id = self.next_command_id.fetch_add(1, Ordering::AcqRel);
        if id == 0 {
            self.next_command_id.fetch_add(1, Ordering::AcqRel)
        } else {
            id
        }
    }

    fn record_command(&self, command: PlaybackCommand) {
        #[cfg(test)]
        self.command_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(command);
        #[cfg(not(test))]
        let _ = (self, command);
    }

    #[cfg(test)]
    pub(crate) fn take_test_command_log(&self) -> Vec<PlaybackCommand> {
        std::mem::take(
            &mut *self
                .command_log
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Active preroll token while a start gate is waiting for its first frame, zero otherwise.
    #[must_use]
    pub fn active_preroll_token(&self) -> u64 {
        self.preroll_token.load(Ordering::Acquire)
    }

    /// Arms the audio worker at the playback start position while keeping output gated and the
    /// playhead frozen. Returns the exact anchored timeline position.
    pub fn arm_preroll(&self, rate: ShuttleRate, token: u64) -> Option<TimeUs> {
        if token == 0 {
            return None;
        }
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        self.loop_wrap_command.store(0, Ordering::Release);
        let end = self.end_us.load(Ordering::Acquire);
        if end <= 0 {
            self.set_status("Timeline is empty");
            return None;
        }
        let mut start = self.clamp_playhead(self.anchor_us.load(Ordering::Acquire));
        if let Some((a, b)) = self.loop_range()
            && !(a..b).contains(&start)
        {
            start = a;
        }
        if start >= end {
            start = 0;
            self.anchor_us.store(start, Ordering::Release);
        }
        self.restore_status_after_seek(start);
        self.silent_end_pending.store(false, Ordering::Release);
        let sync = self.sync.load_full();
        if let (Some(sync), Some(snapshot)) = (sync.as_ref(), self.base_snapshot.load_full()) {
            let revision = snapshot.revision();
            if revision != self.audio_base_revision.load(Ordering::Acquire) {
                sync.update_project(snapshot);
                self.audio_base_revision.store(revision, Ordering::Release);
            }
        }
        let id = self.alloc_command_id();
        self.anchor_us.store(start, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        self.preroll_anchor_us.store(start, Ordering::Release);
        self.preroll_token.store(token, Ordering::Release);
        self.silent.store(None);
        self.record_command(PlaybackCommand::Arm {
            timeline_us: start,
            rate,
            token,
        });
        if let Some(sync) = sync.as_ref() {
            let _ = self.send_command_locked(
                sync,
                PlaybackCommand::Arm {
                    timeline_us: start,
                    rate,
                    token,
                },
                id,
            );
        }
        self.playing.store(true, Ordering::Release);
        self.notify.notify_one();
        Some(start)
    }

    /// Opens a matching armed gate. Stale tokens leave transport state unchanged.
    pub fn start_armed(&self, token: u64) -> bool {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        if token == 0 || self.preroll_token.load(Ordering::Acquire) != token {
            return false;
        }
        let start = self.preroll_anchor_us.load(Ordering::Acquire).max(0);
        self.preroll_token.store(0, Ordering::Release);
        self.record_command(PlaybackCommand::StartArmed { token });
        let sync = self.sync.load_full();
        let unavailable = self.device_unavailable.load(Ordering::Acquire);
        let mut sent = false;
        if let Some(sync) = sync.as_ref()
            && !unavailable
        {
            let id = self.expected_command_id.load(Ordering::Acquire);
            sent = self.send_command_locked(sync, PlaybackCommand::StartArmed { token }, id);
        }
        if !sent && !self.silent_running() {
            self.start_silent_locked(start, transport_now_ns());
        }
        self.notify.notify_one();
        true
    }

    /// Reads one coherent seqlock snapshot for this playback session, verifies the currently
    /// expected command identifier and returns the audible position computed on the audio
    /// callback monotonic timebase.
    #[must_use]
    fn device_position(&self, require_active: bool) -> Option<TimeUs> {
        let sync = self.sync.load_full()?;
        let snapshot = sync.clock_snapshot()?;
        if snapshot.command_id != self.expected_command_id.load(Ordering::Acquire) {
            return None;
        }
        let position = sync.playhead_us_of(&snapshot);
        if snapshot.state.speed == ShuttleRate::PAUSED || snapshot.state.device_rate == 0 {
            return (!require_active).then_some(position);
        }
        Some(self.confirm_active_clock(snapshot.command_id, position))
    }

    fn last_valid_position_locked(&self) -> TimeUs {
        if let Some(position) = self.device_position(false) {
            return self.clamp_playhead(position);
        }
        self.clamp_playhead(self.anchor_us())
    }

    fn silent_running(&self) -> bool {
        self.silent
            .load()
            .as_ref()
            .is_some_and(|clock| clock.running())
    }

    fn confirm_active_clock(&self, command_id: u64, position: TimeUs) -> TimeUs {
        let silent = self.silent.load();
        let Some(clock) = silent
            .as_ref()
            .filter(|clock| clock.command_id == command_id)
        else {
            return position;
        };
        if clock.running() && !clock.confirmed.swap(true, Ordering::AcqRel) {
            self.notify.notify_one();
        }
        position.max(clock.last_us.load(Ordering::Acquire))
    }

    fn start_silent_locked(&self, position: TimeUs, origin_ns: u64) {
        let position = self.clamp_playhead(position);
        self.anchor_us.store(position, Ordering::Release);
        self.silent.store(Some(Arc::new(SilentClock {
            command_id: self.expected_command_id.load(Ordering::Acquire),
            origin_ns,
            anchor_us: position,
            last_us: AtomicI64::new(position),
            confirmed: AtomicBool::new(false),
        })));
    }

    fn reserve_recovery_token_locked(&self) -> u64 {
        let position = self.current_position();
        let id = self.alloc_command_id();
        self.expected_command_id.store(id, Ordering::Release);
        self.start_silent_locked(position, transport_now_ns());
        id
    }

    fn current_position(&self) -> TimeUs {
        if self.preroll_token.load(Ordering::Acquire) != 0 {
            return self.clamp_playhead(self.preroll_anchor_us.load(Ordering::Acquire));
        }
        if !self.is_playing() {
            return self.clamp_playhead(self.anchor_us());
        }
        let device = self.device_position(false);
        if let Some(clock) = self.silent.load().as_ref().filter(|clock| clock.running()) {
            return self.clamp_playhead(clock.position().max(device.unwrap_or(0)));
        }
        self.clamp_playhead(device.unwrap_or_else(|| self.anchor_us()))
    }

    fn finish_silent_end_locked(&self) -> TimeUs {
        let end = self.end_us.load(Ordering::Acquire);
        if !self.playing.load(Ordering::Acquire) {
            return self.clamp_playhead(self.anchor_us());
        }
        if let Some(position) = self.device_position(true) {
            return self.clamp_playhead(position);
        }
        let Some(clock) = self
            .silent
            .load_full()
            .filter(|clock| clock.running() && end > 0)
        else {
            return self.clamp_playhead(self.anchor_us());
        };
        let position = clock.position();
        if position < end {
            return self.clamp_playhead(position);
        }
        if let Some((a, _)) = self.loop_range() {
            self.restart_locked(a);
            return a;
        }
        // A worker still retrying the device must not resume audio after silent EOF.
        self.seek_locked(end);
        self.silent_end_pending.store(true, Ordering::Release);
        self.set_status("End of input");
        self.notify.notify_one();
        end
    }

    #[must_use]
    pub fn finish_silent_end_if_due(&self) -> TimeUs {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        self.finish_silent_end_locked()
    }

    #[must_use]
    pub fn silent_end_deadline_ns(&self) -> Option<u64> {
        let silent = self.silent.load();
        let clock = silent.as_ref()?;
        let end = self.end_us();
        if !self.is_playing() || !clock.running() || end <= 0 {
            return None;
        }
        let offset_us = end.saturating_sub(clock.anchor_us).max(0) as u64;
        Some(
            clock
                .origin_ns
                .saturating_add(offset_us.saturating_mul(1_000)),
        )
    }

    #[must_use]
    pub fn player_position(&self) -> TimeUs {
        let position = self.current_position();
        if self.is_playing()
            && let Some((a, b)) = self.loop_range()
        {
            let expected = self.expected_command_id.load(Ordering::Acquire);
            let pending = self.loop_wrap_command.load(Ordering::Acquire);
            if pending != 0 && pending == expected {
                if position < b {
                    self.loop_wrap_command.store(0, Ordering::Release);
                } else {
                    return position;
                }
            } else if position >= b {
                let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
                let expected = self.expected_command_id.load(Ordering::Acquire);
                let pending = self.loop_wrap_command.load(Ordering::Acquire);
                if self.is_playing()
                    && self.current_position() >= b
                    && (pending == 0 || pending != expected)
                {
                    self.restart_locked(a);
                    return a;
                }
                return self.current_position();
            }
        }
        let end = self.end_us();
        if end > 0 && position >= end && self.silent_running() {
            return self.finish_silent_end_if_due();
        }
        position
    }

    #[must_use]
    pub fn playhead_us(&self) -> TimeUs {
        self.player_position()
    }

    /// Returns true once after silent playback (no output device) reached the timeline end.
    pub fn take_silent_end(&self) -> bool {
        self.silent_end_pending.swap(false, Ordering::AcqRel)
    }

    #[must_use]
    pub fn take_silent_end_event(&self) -> Option<TransportPlaybackEvent> {
        if !self.take_silent_end() {
            return None;
        }
        let session_id = self.sync.load_full().map_or(0, |sync| sync.session_id());
        Some(TransportPlaybackEvent {
            event: PlaybackEvent::EndOfInput,
            session_id,
            command_id: self.expected_command_id.load(Ordering::Acquire),
            silent: true,
            worker_stopped: false,
        })
    }

    #[must_use]
    pub fn clock_sample(&self) -> ClockSample {
        ClockSample {
            playhead_us: self.playhead_us(),
            playing: self.is_playing(),
        }
    }

    fn send_command_locked(&self, sync: &PlaybackSync, command: PlaybackCommand, id: u64) -> bool {
        let sent = match command {
            PlaybackCommand::Locate { timeline_us, rate }
                if rate == ShuttleRate::NORMAL && self.silent_running() =>
            {
                sync.try_follow_timeline(timeline_us, id)
            }
            _ => sync.try_command_with_id(command, id),
        };
        match sent {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                tracing::warn!("audio command queue unexpectedly full");
                true
            }
            Err(TrySendError::Disconnected(_)) => {
                self.device_unavailable.store(true, Ordering::Release);
                self.set_status("Audio worker stopped");
                false
            }
        }
    }

    /// Seeks to an absolute timeline position and leaves the transport paused.
    pub fn seek(&self, timeline_us: TimeUs) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        self.seek_locked(self.clamp_playhead(timeline_us));
        self.notify.notify_one();
    }

    /// Moves the playhead immediately without stopping active playback.
    pub fn seek_preserving_playback(&self, timeline_us: TimeUs) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        let was_playing = self.is_playing();
        let position = self.clamp_playhead(timeline_us);
        self.preroll_token.store(0, Ordering::Release);
        if !was_playing {
            self.seek_locked(position);
            self.notify.notify_one();
            return;
        }
        self.restore_status_after_seek(position);
        self.loop_wrap_command.store(0, Ordering::Release);
        let id = self.alloc_command_id();
        self.anchor_us.store(position, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        let sync = self.sync.load_full();
        let unavailable = self.device_unavailable.load(Ordering::Acquire);
        if sync.is_none() || unavailable {
            self.start_silent_locked(position, transport_now_ns());
        }
        let command = PlaybackCommand::Locate {
            timeline_us: position,
            rate: ShuttleRate::NORMAL,
        };
        self.record_command(command);
        if let Some(sync) = sync.as_ref() {
            let sent = self.send_command_locked(sync, command, id);
            if !sent && !self.silent_running() {
                self.start_silent_locked(position, transport_now_ns());
            }
        }
        self.playing.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    fn seek_locked(&self, position: TimeUs) {
        self.preroll_token.store(0, Ordering::Release);
        self.record_command(PlaybackCommand::Locate {
            timeline_us: position,
            rate: ShuttleRate::PAUSED,
        });
        self.restore_status_after_seek(position);
        self.loop_wrap_command.store(0, Ordering::Release);
        let id = self.alloc_command_id();
        self.anchor_us.store(position, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        if let Some(sync) = self.sync.load_full() {
            let _ = self.send_command_locked(
                &sync,
                PlaybackCommand::Locate {
                    timeline_us: position,
                    rate: ShuttleRate::PAUSED,
                },
                id,
            );
        }
        self.playing.store(false, Ordering::Release);
    }

    /// Moves the paused playhead locally without sending audio commands. Scrub gestures call
    /// this only after pausing playback; the next Arm positions the audio worker at the release
    /// point directly.
    pub fn scrub_seek(&self, timeline_us: TimeUs) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        let position = self.clamp_playhead(timeline_us);
        self.preroll_token.store(0, Ordering::Release);
        self.restore_status_after_seek(position);
        self.loop_wrap_command.store(0, Ordering::Release);
        self.anchor_us.store(position, Ordering::Release);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        self.notify.notify_one();
    }

    pub fn play(&self) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        self.play_locked();
    }
    fn play_locked(&self) {
        if self.playing.load(Ordering::Acquire) {
            return;
        }
        self.loop_wrap_command.store(0, Ordering::Release);
        let end = self.end_us.load(Ordering::Acquire);
        if end <= 0 {
            self.set_status("Timeline is empty");
            return;
        }
        let mut start = self.clamp_playhead(self.anchor_us());
        if let Some((a, b)) = self.loop_range()
            && !(a..b).contains(&start)
        {
            start = a;
        }
        if start >= end {
            start = 0;
            self.anchor_us.store(start, Ordering::Release);
        }
        self.restore_status_after_seek(start);
        self.silent_end_pending.store(false, Ordering::Release);
        let sync = self.sync.load_full();
        if let (Some(sync), Some(snapshot)) = (sync.as_ref(), self.base_snapshot.load_full()) {
            let revision = snapshot.revision();
            if revision != self.audio_base_revision.load(Ordering::Acquire) {
                sync.update_project(snapshot);
                self.audio_base_revision.store(revision, Ordering::Release);
            }
        }
        let unavailable = self.device_unavailable.load(Ordering::Acquire);
        let id = self.alloc_command_id();
        self.preroll_token.store(0, Ordering::Release);
        self.anchor_us.store(start, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        let command = PlaybackCommand::Locate {
            timeline_us: start,
            rate: ShuttleRate::NORMAL,
        };
        self.record_command(command);
        if sync.is_none() || unavailable {
            self.start_silent_locked(start, transport_now_ns());
        }
        if let Some(sync) = sync.as_ref() {
            let sent = self.send_command_locked(sync, command, id);
            if !sent && !self.silent_running() {
                self.start_silent_locked(start, transport_now_ns());
            }
        }
        self.playing.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    pub fn pause(&self) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        self.loop_wrap_command.store(0, Ordering::Release);
        let position = self.clamp_playhead(self.current_position());
        self.preroll_token.store(0, Ordering::Release);
        self.record_command(PlaybackCommand::Pause);
        let id = self.alloc_command_id();
        self.anchor_us.store(position, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        if let Some(sync) = self.sync.load_full() {
            let _ = self.send_command_locked(&sync, PlaybackCommand::Pause, id);
        }
        self.playing.store(false, Ordering::Release);
        self.notify.notify_one();
    }

    pub fn toggle_play(&self) {
        if self.is_playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn loop_enabled(&self) -> bool {
        self.loop_enabled.load(Ordering::Acquire)
    }
    pub fn toggle_loop(&self) {
        self.loop_enabled.fetch_xor(true, Ordering::AcqRel);
    }
    fn loop_range(&self) -> Option<(TimeUs, TimeUs)> {
        if !self.loop_enabled() {
            return None;
        }
        if let Some((a, b)) = self
            .work_area
            .load_full()
            .as_deref()
            .copied()
            .filter(|(a, b)| *a >= 0 && *a < *b)
        {
            return Some((a, b));
        }
        let end = self.end_us();
        (end > 0).then_some((0, end))
    }
    fn restart_locked(&self, start: TimeUs) {
        self.playing.store(false, Ordering::Release);
        self.silent.store(None);
        self.anchor_us.store(start, Ordering::Release);
        self.play_locked();
        self.loop_wrap_command.store(
            self.expected_command_id.load(Ordering::Acquire),
            Ordering::Release,
        );
    }
    pub fn update_project(&self, snapshot: Arc<ProjectSnapshot>) {
        let project = snapshot.project();
        let clip_end = project
            .timeline
            .tracks
            .iter()
            .filter_map(|track| track.clips.last())
            .map(|clip| clip.timeline_end())
            .max()
            .unwrap_or(0);
        let work_end = project.timeline.work_area.map_or(0, |(_, end)| end);
        self.update_end_us(clip_end.max(work_end));
        self.work_area
            .store(project.timeline.work_area.map(Arc::new));
        let previous = self.base_snapshot.load_full();
        let kind = match previous.as_ref() {
            Some(previous) if snapshot.revision() > previous.revision() => {
                classify_project_audio_update(previous.project(), project)
            }
            _ => ProjectAudioUpdateKind::StructuralAudio,
        };
        if kind == ProjectAudioUpdateKind::StructuralAudio {
            self.live_audio.load().clear_all();
        }
        self.base_snapshot.store(Some(Arc::clone(&snapshot)));
        match self.sync.load_full() {
            Some(sync) => {
                // Visual-only edits never wake the audio worker; its source still renders the
                // same audio tracks. The latest snapshot is published before the next Locate.
                if kind != ProjectAudioUpdateKind::VisualOnly {
                    sync.update_project(snapshot);
                    self.audio_base_revision
                        .store(self.base_revision_from_latest(), Ordering::Release);
                }
            }
            None => {
                // A deferred playback worker receives the latest snapshot when it attaches.
                self.audio_base_revision
                    .store(self.base_revision_from_latest(), Ordering::Release);
            }
        }
    }

    fn base_revision_from_latest(&self) -> u64 {
        self.base_snapshot
            .load()
            .as_ref()
            .map_or(0, |snapshot| snapshot.revision())
    }

    /// Shared lock-free live audio override read by the playback worker.
    #[must_use]
    pub fn live_audio_override(&self) -> LiveAudioOverride {
        self.live_audio.load_full().as_ref().clone()
    }

    fn base_revision(&self) -> u64 {
        self.audio_base_revision.load(Ordering::Acquire)
    }

    /// Applies a transient track-gain value without creating a transaction, snapshot or
    /// re-anchoring the audio worker.
    pub fn preview_track_gain(&self, track_id: &TrackId, gain_db: f32) {
        let live = self.live_audio.load_full();
        live.set_track_gain_db(track_id.clone(), gain_db, self.base_revision());
    }

    /// Clears a transient track-gain drag (cancel or rejected commit).
    pub fn clear_track_gain_preview(&self) {
        let live = self.live_audio.load_full();
        live.clear_track_gains();
    }

    /// Applies a transient clip volume value without creating a transaction or snapshot.
    pub fn preview_clip_volume(&self, clip_id: &ClipId, volume: f32) {
        let live = self.live_audio.load_full();
        live.set_clip_volume(clip_id.clone(), volume, self.base_revision());
    }

    /// Clears a transient clip-volume drag (cancel or rejected commit).
    pub fn clear_clip_volume_preview(&self, clip_id: &ClipId) {
        let live = self.live_audio.load_full();
        live.clear_clip_volume(clip_id);
    }

    #[must_use]
    pub fn try_meters(&self) -> Option<PlaybackMeters> {
        self.sync.load_full().and_then(|sync| sync.try_meters())
    }

    #[must_use]
    pub fn try_playback_event(&self) -> Option<PlaybackEvent> {
        self.try_tagged_playback_event()
            .map(|envelope| envelope.event)
    }

    #[must_use]
    pub fn try_tagged_playback_event(&self) -> Option<PlaybackEventEnvelope> {
        let lock = self.playback.lock().unwrap_or_else(PoisonError::into_inner);
        lock.as_ref().and_then(DevicePlayback::try_tagged_event)
    }

    #[must_use]
    pub fn worker_channel_disconnected(&self) -> bool {
        let lock = self.playback.lock().unwrap_or_else(PoisonError::into_inner);
        lock.as_ref()
            .is_some_and(DevicePlayback::event_channel_disconnected)
    }

    /// Creates the one-shot synthetic worker-stopped event consumed by the UI event stream.
    #[must_use]
    pub fn take_worker_stopped_event(&self) -> Option<TransportPlaybackEvent> {
        if !self.worker_channel_disconnected() {
            return None;
        }
        if self.worker_stop_event_sent.swap(true, Ordering::AcqRel) {
            return None;
        }
        let session_id = self.sync.load_full().map_or(0, |sync| sync.session_id());
        Some(TransportPlaybackEvent {
            event: PlaybackEvent::Fault("audio worker stopped".to_owned()),
            session_id,
            command_id: self.expected_command_id.load(Ordering::Acquire),
            silent: false,
            worker_stopped: true,
        })
    }

    fn apply_worker_stopped(&self) -> bool {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        if self.worker_stop_handled.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.device_unavailable.store(true, Ordering::Release);
        if self.is_playing() {
            self.reserve_recovery_token_locked();
        }
        if !self.worker_fault_reported.load(Ordering::Acquire) {
            self.set_status("Audio worker stopped");
        }
        self.notify.notify_one();
        false
    }

    /// Applies a transport event to the shared state; returns true when the paused preview
    /// position changed and the UI should submit a fresh request.
    pub fn apply_playback_event(&self, event: PlaybackEvent) -> bool {
        let session_id = self.sync.load_full().map_or(0, |sync| sync.session_id());
        self.apply_transport_event(TransportPlaybackEvent {
            event,
            session_id,
            command_id: self.expected_command_id.load(Ordering::Acquire),
            silent: false,
            worker_stopped: false,
        })
    }

    /// Applies a session/command-tagged event, discarding delayed events from earlier commands
    /// or sessions without touching transport state or caches.
    pub fn apply_transport_event(&self, event: TransportPlaybackEvent) -> bool {
        let session_id = self
            .sync
            .load()
            .as_ref()
            .map_or(0, |sync| sync.session_id());
        if event.session_id != session_id {
            return false;
        }
        if event.silent {
            if !matches!(event.event, PlaybackEvent::EndOfInput)
                || event.command_id != self.expected_command_id.load(Ordering::Acquire)
            {
                return false;
            }
            self.set_status("End of input");
            return true;
        }
        if event.worker_stopped {
            if event.command_id != self.expected_command_id.load(Ordering::Acquire) {
                return false;
            }
            return self.apply_worker_stopped();
        }
        let mut control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        let expected = self.expected_command_id.load(Ordering::Acquire);
        match event.event {
            PlaybackEvent::Device {
                name,
                sample_rate,
                channels,
            } => {
                if event.command_id != expected {
                    if control.recovery != Some((event.command_id, expected))
                        || !self.is_playing()
                        || !self.silent_running()
                    {
                        return false;
                    }
                    control.recovery = None;
                    if let Some(sync) = self.sync.load_full()
                        && !self.send_command_locked(
                            &sync,
                            PlaybackCommand::Locate {
                                timeline_us: self.current_position(),
                                rate: ShuttleRate::NORMAL,
                            },
                            expected,
                        )
                    {
                        return false;
                    }
                }
                self.device_unavailable.store(false, Ordering::Release);
                let _ = channels;
                let status = format!(
                    "Audio: {name} {}",
                    crate::format::sample_rate_khz(sample_rate)
                );
                self.set_status(status.clone());
                *self
                    .last_device_status
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(status);
                self.notify.notify_one();
                false
            }
            PlaybackEvent::WaitingForDevice => {
                if event.command_id != expected {
                    return false;
                }
                self.device_unavailable.store(true, Ordering::Release);
                *self
                    .last_device_status
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                if self.is_playing() && self.preroll_token.load(Ordering::Acquire) == 0 {
                    let reserved = self.reserve_recovery_token_locked();
                    control.recovery = Some((event.command_id, reserved));
                }
                self.set_status("Audio: waiting for output device");
                self.notify.notify_one();
                false
            }
            PlaybackEvent::EndOfInput => {
                if event.command_id != expected {
                    return false;
                }
                let position = self.last_valid_position_locked();
                self.anchor_us.store(position, Ordering::Release);
                if self.is_playing()
                    && let Some((a, _)) = self.loop_range()
                {
                    self.restart_locked(a);
                    return true;
                }
                let was_playing = self.playing.load(Ordering::Acquire);
                self.silent.store(None);
                self.silent_end_pending.store(false, Ordering::Release);
                if was_playing {
                    self.playing.store(false, Ordering::Release);
                }
                self.set_status("End of input");
                self.notify.notify_one();
                true
            }
            PlaybackEvent::Fault(message) => {
                // Source construction can fail before the worker receives its first command.
                if event.command_id != 0 && event.command_id != expected {
                    return false;
                }
                let position = self.last_valid_position_locked();
                self.anchor_us.store(position, Ordering::Release);
                self.silent.store(None);
                self.silent_end_pending.store(false, Ordering::Release);
                self.playing.store(false, Ordering::Release);
                self.worker_fault_reported.store(true, Ordering::Release);
                *self
                    .last_device_status
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                tracing::warn!(%message, "audio transport fault; paused");
                self.set_status(format!("Audio fault: {message}"));
                self.notify.notify_one();
                true
            }
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.notify.notify_waiters();
    }
}

impl MasterClock for Transport {
    fn snapshot(&self) -> Option<ClockSample> {
        Some(self.clock_sample())
    }
}

#[cfg(test)]
mod tests {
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
    fn seek_back_after_end_restores_device_status_and_keeps_errors() {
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
}
