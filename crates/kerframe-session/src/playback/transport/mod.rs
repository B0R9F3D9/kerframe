//! Editor transport state bridging `DevicePlayback` and the audio-independent preview clock.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::TrySendError;
use std::time::Instant;

use crate::{ClockSample, MasterClock};
use arc_swap::{ArcSwap, ArcSwapOption};
use kerframe_audio::{
    AudioOutputConfig, DevicePlayback, LiveAudioOverride, PlaybackCommand, PlaybackEvent,
    PlaybackEventEnvelope, PlaybackMeters, PlaybackSync, ShuttleRate,
};
use kerframe_core::{
    ClipId, ProjectAudioUpdateKind, ProjectSnapshot, TimeUs, TrackId, classify_project_audio_update,
};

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

const fn pack_rate(rate: ShuttleRate) -> u64 {
    ((rate.numerator() as u32 as u64) << 32) | rate.denominator() as u64
}

fn unpack_rate(bits: u64) -> ShuttleRate {
    let numerator = (bits >> 32) as u32 as i32;
    let denominator = bits as u32;
    ShuttleRate::new(numerator, denominator).unwrap_or(ShuttleRate::PAUSED)
}

// Keep the last displayed position local to the command. During output latency
// the first audible sample may still be behind the silent playhead.
struct SilentClock {
    command_id: u64,
    anchor_us: TimeUs,
    origin_ns: u64,
    rate: ShuttleRate,
    last_us: AtomicI64,
    confirmed: AtomicBool,
}

impl SilentClock {
    fn running(&self) -> bool {
        !self.confirmed.load(Ordering::Acquire)
    }

    fn position(&self) -> TimeUs {
        self.position_at(transport_now_ns())
    }

    fn position_at(&self, now_ns: u64) -> TimeUs {
        let numerator = i128::from(self.rate.numerator());
        let denominator = i128::from(self.rate.denominator()).max(1);
        let elapsed_ns = i128::from(now_ns.saturating_sub(self.origin_ns));
        let delta_us = elapsed_ns * numerator / (1_000 * denominator);
        let position =
            (i128::from(self.anchor_us) + delta_us).clamp(0, i128::from(TimeUs::MAX)) as TimeUs;
        if self.running() {
            if numerator < 0 {
                self.last_us
                    .fetch_min(position, Ordering::AcqRel)
                    .min(position)
            } else {
                self.last_us
                    .fetch_max(position, Ordering::AcqRel)
                    .max(position)
            }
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
    rate: AtomicU64,
    playing: AtomicBool,
    end_us: AtomicI64,
    expected_command_id: AtomicU64,
    next_command_id: AtomicU64,
    preroll_token: AtomicU64,
    preroll_anchor_us: AtomicI64,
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
            rate: AtomicU64::new(pack_rate(ShuttleRate::PAUSED)),
            playing: AtomicBool::new(false),
            end_us: AtomicI64::new(end_us.max(0)),
            expected_command_id: AtomicU64::new(0),
            next_command_id: AtomicU64::new(1),
            preroll_token: AtomicU64::new(0),
            preroll_anchor_us: AtomicI64::new(0),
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
                                rate: self.stored_rate(),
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
                                rate: self.stored_rate(),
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
    pub fn subscribe_notify(&self) -> Arc<tokio::sync::Notify> {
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

    fn set_stored_rate(&self, rate: ShuttleRate) {
        self.rate.store(pack_rate(rate), Ordering::Release);
    }

    fn stored_rate(&self) -> ShuttleRate {
        unpack_rate(self.rate.load(Ordering::Acquire))
    }

    /// Current signed J/K/L shuttle rate; paused when the transport is stopped.
    #[must_use]
    pub fn playback_rate(&self) -> ShuttleRate {
        if self.is_playing() {
            self.stored_rate()
        } else {
            ShuttleRate::PAUSED
        }
    }

    fn alloc_command_id(&self) -> u64 {
        let id = self.next_command_id.fetch_add(1, Ordering::AcqRel);
        if id == 0 {
            self.next_command_id.fetch_add(1, Ordering::AcqRel)
        } else {
            id
        }
    }

    fn record_command(&self, command: &PlaybackCommand) {
        self.command_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(command.clone());
        #[cfg(not(test))]
        let _ = (self, command);
    }

    pub fn take_test_command_log(&self) -> Vec<PlaybackCommand> {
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

    fn normalize_play_start(&self, start: TimeUs, end: TimeUs, rate: ShuttleRate) -> TimeUs {
        let reverse = rate.numerator() < 0;
        if let Some((a, b)) = self.loop_range() {
            let valid = if reverse {
                a < start && start <= b
            } else {
                a <= start && start < b
            };
            if valid {
                start
            } else if reverse {
                b
            } else {
                a
            }
        } else if reverse && start <= 0 {
            end
        } else if !reverse && start >= end {
            0
        } else {
            start
        }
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
        let start = self.clamp_playhead(self.anchor_us.load(Ordering::Acquire));
        let start = self.normalize_play_start(start, end, rate);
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
        self.set_stored_rate(rate);
        self.anchor_us.store(start, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        self.preroll_anchor_us.store(start, Ordering::Release);
        self.preroll_token.store(token, Ordering::Release);
        self.silent.store(None);
        self.record_command(&PlaybackCommand::Arm {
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
        self.record_command(&PlaybackCommand::StartArmed { token });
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
            self.start_silent_locked(start, transport_now_ns(), self.stored_rate());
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
        if clock.rate.numerator() < 0 {
            position.min(clock.last_us.load(Ordering::Acquire))
        } else {
            position.max(clock.last_us.load(Ordering::Acquire))
        }
    }

    fn start_silent_locked(&self, position: TimeUs, origin_ns: u64, rate: ShuttleRate) {
        let position = self.clamp_playhead(position);
        self.anchor_us.store(position, Ordering::Release);
        self.silent.store(Some(Arc::new(SilentClock {
            command_id: self.expected_command_id.load(Ordering::Acquire),
            origin_ns,
            anchor_us: position,
            rate,
            last_us: AtomicI64::new(position),
            confirmed: AtomicBool::new(false),
        })));
    }

    fn reserve_recovery_token_locked(&self) -> u64 {
        let position = self.current_position();
        let id = self.alloc_command_id();
        self.expected_command_id.store(id, Ordering::Release);
        self.start_silent_locked(position, transport_now_ns(), self.stored_rate());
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
            let position = match device {
                Some(device) if clock.rate.numerator() < 0 => clock.position().min(device),
                Some(device) => clock.position().max(device),
                None => clock.position(),
            };
            return self.clamp_playhead(position);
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
        let reverse = clock.rate.numerator() < 0;
        let loop_range = self.loop_range();
        let lower = loop_range.map_or(0, |(a, _)| a);
        let upper = loop_range.map_or(end, |(_, b)| b.min(end));
        let reached = if reverse {
            position <= lower
        } else {
            position >= upper
        };
        if !reached {
            return self.clamp_playhead(position);
        }
        if let Some((a, b)) = loop_range {
            let target = if reverse { b } else { a };
            let rate = self.stored_rate();
            self.restart_locked_with_rate(target, rate);
            return target;
        }
        // A worker still retrying the device must not resume audio after silent EOF.
        let target = if reverse { 0 } else { end };
        self.seek_locked(target);
        self.silent_end_pending.store(true, Ordering::Release);
        self.set_status("End of input");
        self.notify.notify_one();
        target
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
        let numerator = clock.rate.numerator();
        let magnitude = u64::from(numerator.unsigned_abs()).max(1);
        let denominator = u64::from(clock.rate.denominator()).max(1);
        let loop_range = self.loop_range();
        let endpoint = if numerator < 0 {
            loop_range.map_or(0, |(a, _)| a)
        } else {
            loop_range.map_or(end, |(_, b)| b.min(end))
        };
        let distance_us = if numerator < 0 {
            clock.anchor_us.saturating_sub(endpoint).max(0) as u64
        } else {
            endpoint.saturating_sub(clock.anchor_us).max(0) as u64
        };
        let scaled = distance_us
            .saturating_mul(1_000)
            .saturating_mul(denominator)
            / magnitude;
        Some(clock.origin_ns.saturating_add(scaled))
    }

    #[must_use]
    pub fn player_position(&self) -> TimeUs {
        let position = self.current_position();
        if self.is_playing()
            && let Some((a, b)) = self.loop_range()
        {
            let rate = self.stored_rate();
            let reverse = rate.numerator() < 0;
            let boundary_crossed = if reverse {
                position <= a
            } else {
                position >= b
            };
            let expected = self.expected_command_id.load(Ordering::Acquire);
            let pending = self.loop_wrap_command.load(Ordering::Acquire);
            if !boundary_crossed {
                if pending != 0 && pending == expected {
                    self.loop_wrap_command.store(0, Ordering::Release);
                }
            } else {
                if pending != 0 && pending == expected {
                    return position;
                }
                let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
                let expected = self.expected_command_id.load(Ordering::Acquire);
                let pending = self.loop_wrap_command.load(Ordering::Acquire);
                let rate = self.stored_rate();
                let reverse = rate.numerator() < 0;
                let now = self.current_position();
                let crossed = if reverse { now <= a } else { now >= b };
                if self.is_playing() && crossed && (pending == 0 || pending != expected) {
                    let target = if reverse { b } else { a };
                    self.restart_locked_with_rate(target, rate);
                    return target;
                }
                return self.current_position();
            }
        }
        let end = self.end_us();
        if end > 0 && self.silent_running() {
            let rate = self.stored_rate();
            let reverse = rate.numerator() < 0;
            let boundary = self
                .loop_range()
                .map_or(if reverse { 0 } else { end }, |(a, b)| {
                    if reverse { a } else { b.min(end) }
                });
            let reached = if reverse {
                position <= boundary
            } else {
                position >= boundary
            };
            if reached {
                return self.finish_silent_end_if_due();
            }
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
        // Read the playhead first: it may finish silent playback, and the subsequent single
        // `playing` read then drives both the state and the rate so the sample is consistent.
        let playhead_us = self.playhead_us();
        let playing = self.is_playing();
        let rate = if playing {
            self.stored_rate()
        } else {
            ShuttleRate::PAUSED
        };
        ClockSample {
            playhead_us,
            playing,
            speed_num: rate.numerator(),
            speed_den: rate.denominator(),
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
        let rate = match self.stored_rate() {
            ShuttleRate::PAUSED => ShuttleRate::NORMAL,
            rate => rate,
        };
        self.set_stored_rate(rate);
        self.anchor_us.store(position, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        let sync = self.sync.load_full();
        let unavailable = self.device_unavailable.load(Ordering::Acquire);
        if sync.is_none() || unavailable {
            self.start_silent_locked(position, transport_now_ns(), rate);
        }
        let command = PlaybackCommand::Locate {
            timeline_us: position,
            rate,
        };
        self.record_command(&command);
        if let Some(sync) = sync.as_ref() {
            let sent = self.send_command_locked(sync, command, id);
            if !sent && !self.silent_running() {
                self.start_silent_locked(position, transport_now_ns(), rate);
            }
        }
        self.playing.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    fn seek_locked(&self, position: TimeUs) {
        self.preroll_token.store(0, Ordering::Release);
        self.record_command(&PlaybackCommand::Locate {
            timeline_us: position,
            rate: ShuttleRate::PAUSED,
        });
        self.restore_status_after_seek(position);
        self.loop_wrap_command.store(0, Ordering::Release);
        let id = self.alloc_command_id();
        self.set_stored_rate(ShuttleRate::PAUSED);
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
        self.set_stored_rate(ShuttleRate::PAUSED);
        self.anchor_us.store(position, Ordering::Release);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        self.notify.notify_one();
    }

    /// Pauses at the current audible position and asks the existing worker to reopen its
    /// output stream with `config`; no second worker or `DevicePlayback` is created.
    pub fn reconfigure_audio(&self, config: AudioOutputConfig) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_playing() {
            self.pause_locked();
        }
        self.record_command(&PlaybackCommand::ReconfigureAudio(config.clone()));
        let id = self.alloc_command_id();
        self.expected_command_id.store(id, Ordering::Release);
        if let Some(sync) = self.sync.load_full() {
            let _ = self.send_command_locked(&sync, PlaybackCommand::ReconfigureAudio(config), id);
        }
        self.notify.notify_one();
    }

    /// Pauses timeline playback and renders a deterministic calibration tone through the
    /// existing output stream.
    pub fn play_test_tone(&self, frequency_hz: f32, level_dbfs: f32) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_playing() {
            self.pause_locked();
        }
        let command = PlaybackCommand::PlayTestTone {
            frequency_hz,
            level_dbfs,
        };
        self.record_command(&command);
        let id = self.alloc_command_id();
        self.expected_command_id.store(id, Ordering::Release);
        if let Some(sync) = self.sync.load_full() {
            let _ = self.send_command_locked(&sync, command, id);
        }
        self.notify.notify_one();
    }

    /// Disables the calibration tone while leaving transport playback paused.
    pub fn stop_test_tone(&self) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        // Test tones only play while the timeline is paused; a stale stop request during
        // playback must not replace the command id the active device clock is tagged with.
        if self.is_playing() {
            return;
        }
        self.record_command(&PlaybackCommand::StopTestTone);
        let id = self.alloc_command_id();
        self.expected_command_id.store(id, Ordering::Release);
        if let Some(sync) = self.sync.load_full() {
            let _ = self.send_command_locked(&sync, PlaybackCommand::StopTestTone, id);
        }
        self.notify.notify_one();
    }

    pub fn play(&self) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        self.play_locked();
    }
    fn play_locked(&self) {
        self.play_locked_with_rate(ShuttleRate::NORMAL);
    }
    fn play_locked_with_rate(&self, rate: ShuttleRate) {
        if rate == ShuttleRate::PAUSED || self.playing.load(Ordering::Acquire) {
            return;
        }
        self.loop_wrap_command.store(0, Ordering::Release);
        let end = self.end_us.load(Ordering::Acquire);
        if end <= 0 {
            self.set_status("Timeline is empty");
            return;
        }
        let start = self.clamp_playhead(self.anchor_us());
        let start = self.normalize_play_start(start, end, rate);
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
        self.set_stored_rate(rate);
        self.anchor_us.store(start, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        let command = PlaybackCommand::Locate {
            timeline_us: start,
            rate,
        };
        self.record_command(&command);
        if sync.is_none() || unavailable {
            self.start_silent_locked(start, transport_now_ns(), rate);
        }
        if let Some(sync) = sync.as_ref() {
            let sent = self.send_command_locked(sync, command, id);
            if !sent && !self.silent_running() {
                self.start_silent_locked(start, transport_now_ns(), rate);
            }
        }
        self.playing.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    /// Applies a J/K/L shuttle rate. Pausing fades out, resuming starts at the current
    /// position, and changing speed re-anchors the active clock without stopping the worker.
    pub fn shuttle(&self, rate: ShuttleRate) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        if rate == ShuttleRate::PAUSED {
            self.pause_locked();
            return;
        }
        if !self.is_playing() {
            self.play_locked_with_rate(rate);
            return;
        }
        if self.stored_rate() == rate {
            return;
        }
        let position = self.clamp_playhead(self.current_position());
        self.preroll_token.store(0, Ordering::Release);
        self.restore_status_after_seek(position);
        self.loop_wrap_command.store(0, Ordering::Release);
        let id = self.alloc_command_id();
        self.set_stored_rate(rate);
        self.anchor_us.store(position, Ordering::Release);
        self.expected_command_id.store(id, Ordering::Release);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        let sync = self.sync.load_full();
        let unavailable = self.device_unavailable.load(Ordering::Acquire);
        if sync.is_none() || unavailable {
            self.start_silent_locked(position, transport_now_ns(), rate);
        }
        let command = PlaybackCommand::Locate {
            timeline_us: position,
            rate,
        };
        self.record_command(&command);
        if let Some(sync) = sync.as_ref() {
            let sent = self.send_command_locked(sync, command, id);
            if !sent && !self.silent_running() {
                self.start_silent_locked(position, transport_now_ns(), rate);
            }
        }
        self.notify.notify_one();
    }

    pub fn pause(&self) {
        let _guard = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        self.pause_locked();
    }

    fn pause_locked(&self) {
        self.loop_wrap_command.store(0, Ordering::Release);
        let position = self.clamp_playhead(self.current_position());
        self.preroll_token.store(0, Ordering::Release);
        self.record_command(&PlaybackCommand::Pause);
        let id = self.alloc_command_id();
        self.set_stored_rate(ShuttleRate::PAUSED);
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
    fn restart_locked_with_rate(&self, start: TimeUs, rate: ShuttleRate) {
        self.playing.store(false, Ordering::Release);
        self.silent.store(None);
        self.anchor_us.store(start, Ordering::Release);
        self.play_locked_with_rate(rate);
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
        live.set_track_gain_db(track_id, gain_db, self.base_revision());
    }

    /// Clears a transient track-gain drag (cancel or rejected commit).
    pub fn clear_track_gain_preview(&self) {
        let live = self.live_audio.load_full();
        live.clear_track_gains();
    }

    /// Applies a transient clip volume value without creating a transaction or snapshot.
    pub fn preview_clip_volume(&self, clip_id: &ClipId, volume: f32) {
        let live = self.live_audio.load_full();
        live.set_clip_volume(clip_id, volume, self.base_revision());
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
            } => self.apply_device_event(
                &mut control,
                event.command_id,
                expected,
                &name,
                sample_rate,
                channels,
            ),
            PlaybackEvent::WaitingForDevice => {
                self.apply_waiting_for_device(&mut control, event.command_id, expected)
            }
            PlaybackEvent::EndOfInput => self.apply_end_of_input(event.command_id, expected),
            PlaybackEvent::Fault(message) => {
                self.apply_fault_event(event.command_id, expected, &message)
            }
        }
    }

    fn apply_device_event(
        &self,
        control: &mut Control,
        command_id: u64,
        expected: u64,
        name: &str,
        sample_rate: u32,
        channels: u16,
    ) -> bool {
        if command_id != expected {
            if control.recovery != Some((command_id, expected))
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
                        rate: self.stored_rate(),
                    },
                    expected,
                )
            {
                return false;
            }
        }
        self.device_unavailable.store(false, Ordering::Release);
        let _ = channels;
        let status = format!("Audio: {name} {}", sample_rate_khz(sample_rate));
        self.set_status(status.clone());
        *self
            .last_device_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(status);
        self.notify.notify_one();
        false
    }

    fn apply_waiting_for_device(
        &self,
        control: &mut Control,
        command_id: u64,
        expected: u64,
    ) -> bool {
        if command_id != expected {
            return false;
        }
        self.device_unavailable.store(true, Ordering::Release);
        *self
            .last_device_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        if self.is_playing() && self.preroll_token.load(Ordering::Acquire) == 0 {
            let reserved = self.reserve_recovery_token_locked();
            control.recovery = Some((command_id, reserved));
        }
        self.set_status("Audio: waiting for output device");
        self.notify.notify_one();
        false
    }

    fn apply_end_of_input(&self, command_id: u64, expected: u64) -> bool {
        if command_id != expected {
            return false;
        }
        let position = self.last_valid_position_locked();
        self.anchor_us.store(position, Ordering::Release);
        if self.is_playing()
            && let Some((a, b)) = self.loop_range()
        {
            let rate = self.stored_rate();
            let target = if rate.numerator() < 0 { b } else { a };
            self.restart_locked_with_rate(target, rate);
            return true;
        }
        let was_playing = self.playing.load(Ordering::Acquire);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        if was_playing {
            self.set_stored_rate(ShuttleRate::PAUSED);
            self.playing.store(false, Ordering::Release);
        }
        self.set_status("End of input");
        self.notify.notify_one();
        true
    }

    fn apply_fault_event(&self, command_id: u64, expected: u64, message: &str) -> bool {
        if command_id != 0 && command_id != expected {
            return false;
        }
        let position = self.last_valid_position_locked();
        self.anchor_us.store(position, Ordering::Release);
        self.silent.store(None);
        self.silent_end_pending.store(false, Ordering::Release);
        self.playing.store(false, Ordering::Release);
        self.worker_fault_reported.store(true, Ordering::Release);
        self.set_stored_rate(ShuttleRate::PAUSED);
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

#[must_use]
pub fn sample_rate_khz(sample_rate: u32) -> String {
    if sample_rate.is_multiple_of(1000) {
        format!("{} kHz", sample_rate / 1000)
    } else {
        let value = f64::from(sample_rate) / 1000.0;
        let formatted = format!("{value:.3}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed} kHz")
    }
}

#[cfg(test)]
mod tests;
