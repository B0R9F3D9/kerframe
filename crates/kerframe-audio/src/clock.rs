//! Device-frame timeline mapping and a lock-free clock snapshot.

use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering, fence};

use kerframe_core::TimeUs;

const MICROS_PER_SEC: i128 = 1_000_000;
pub(crate) const NANOS_PER_SEC: i128 = 1_000_000_000;

/// Signed mapping from playback time to timeline time. Zero is paused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShuttleRate {
    numerator: i32,
    denominator: u32,
}

impl ShuttleRate {
    pub const NORMAL: Self = Self {
        numerator: 1,
        denominator: 1,
    };
    pub const PAUSED: Self = Self {
        numerator: 0,
        denominator: 1,
    };

    /// Rates are restricted to the range supported by interactive shuttle.
    /// Fractions are reduced so equal rates compare equal.
    #[must_use]
    pub const fn new(numerator: i32, denominator: u32) -> Option<Self> {
        if denominator == 0
            || denominator > 1024
            || numerator.unsigned_abs() > 8 * denominator
            || (numerator != 0 && numerator.unsigned_abs() * 8 < denominator)
        {
            None
        } else if numerator == 0 {
            Some(Self::PAUSED)
        } else {
            let mut left = numerator.unsigned_abs();
            let mut right = denominator;
            while right != 0 {
                let rest = left % right;
                left = right;
                right = rest;
            }
            Some(Self {
                numerator: numerator / left as i32,
                denominator: denominator / left,
            })
        }
    }

    #[must_use]
    pub const fn numerator(self) -> i32 {
        self.numerator
    }

    #[must_use]
    pub const fn denominator(self) -> u32 {
        self.denominator
    }
}

/// One publication at a device-buffer boundary. Only queued media frames count
/// toward the clock; underrun silence is not advance on the timeline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockState {
    pub anchor_timeline_us: TimeUs,
    pub anchor_samples: u64,
    pub played_samples: u64,
    /// Lower bound for `heard_since_anchor` within the current anchor.
    pub heard_floor_samples: u64,
    pub callback_monotonic_ns: u64,
    pub output_latency_samples: u64,
    pub device_rate: u32,
    pub speed: ShuttleRate,
    /// Interpolation horizon. Includes output latency so the audible position
    /// can drain to the last delivered frame while the device plays silence.
    pub callback_period_ns: u64,
}

impl ClockState {
    pub const STOPPED: Self = Self {
        anchor_timeline_us: 0,
        anchor_samples: 0,
        played_samples: 0,
        heard_floor_samples: 0,
        callback_monotonic_ns: 0,
        output_latency_samples: 0,
        device_rate: 0,
        speed: ShuttleRate::PAUSED,
        callback_period_ns: 0,
    };

    pub(crate) fn heard_since_anchor_samples(self, now_ns: u64) -> i128 {
        if self.device_rate == 0 || self.speed.numerator == 0 {
            return 0;
        }
        let delta_ns = now_ns
            .saturating_sub(self.callback_monotonic_ns)
            .min(self.callback_period_ns);
        let sample_rate = i128::from(self.device_rate);
        let estimated =
            i128::from(self.played_samples) + i128::from(delta_ns) * sample_rate / NANOS_PER_SEC;
        (estimated - i128::from(self.output_latency_samples) - i128::from(self.anchor_samples))
            .max(i128::from(self.heard_floor_samples))
    }

    /// Audible timeline position on the same monotonic timebase as the callback.
    #[must_use]
    pub fn playhead_us(self, now_ns: u64) -> TimeUs {
        if self.device_rate == 0 || self.speed.numerator == 0 {
            return self.anchor_timeline_us.max(0);
        }
        let sample_rate = i128::from(self.device_rate);
        let heard_since_anchor = self.heard_since_anchor_samples(now_ns);
        let delta_us = heard_since_anchor * MICROS_PER_SEC * i128::from(self.speed.numerator)
            / (sample_rate * i128::from(self.speed.denominator));
        (i128::from(self.anchor_timeline_us) + delta_us).clamp(0, i128::from(TimeUs::MAX)) as TimeUs
    }
}

/// Coherent clock snapshot including publication identity; every field is read under one
/// seqlock sequence so readers never mix an anchor from one writer/session/command with the
/// payload of another.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockSnapshot {
    pub state: ClockState,
    pub session_id: u64,
    pub command_id: u64,
    pub writer_id: u64,
    pub anchor_generation: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ClockTag {
    pub session_id: u64,
    pub command_id: u64,
    pub writer_id: u64,
    pub anchor_generation: u64,
}

const PUBLISHER_ANY: u8 = 0;
const PUBLISHER_NONE: u8 = 1;
const PUBLISHER_ANCHOR: u8 = 2;

/// A seqlock with atomic fields so contested reads remain defined in Rust.
/// Transport can suspend callback publications when it publishes a paused
/// state, then grant the next anchor generation after queueing a fresh anchor.
pub struct ClockSeqlock {
    sequence: AtomicU64,
    anchor_timeline_us: AtomicI64,
    anchor_samples: AtomicU64,
    played_samples: AtomicU64,
    callback_monotonic_ns: AtomicU64,
    output_latency_samples: AtomicU64,
    device_rate: AtomicU32,
    speed_num: AtomicI32,
    speed_den: AtomicU32,
    callback_period_ns: AtomicU64,
    heard_floor_samples: AtomicU64,
    anchor_generation: AtomicU64,
    session_id: AtomicU64,
    command_id: AtomicU64,
    writer_id: AtomicU64,
    publisher_role: AtomicU8,
    publisher_writer_id: AtomicU64,
    publisher_generation: AtomicU64,
}

impl ClockSeqlock {
    #[must_use]
    pub const fn new(state: ClockState) -> Self {
        Self {
            sequence: AtomicU64::new(0),
            anchor_timeline_us: AtomicI64::new(state.anchor_timeline_us),
            anchor_samples: AtomicU64::new(state.anchor_samples),
            played_samples: AtomicU64::new(state.played_samples),
            callback_monotonic_ns: AtomicU64::new(state.callback_monotonic_ns),
            output_latency_samples: AtomicU64::new(state.output_latency_samples),
            device_rate: AtomicU32::new(state.device_rate),
            speed_num: AtomicI32::new(state.speed.numerator),
            speed_den: AtomicU32::new(state.speed.denominator),
            callback_period_ns: AtomicU64::new(state.callback_period_ns),
            heard_floor_samples: AtomicU64::new(state.heard_floor_samples),
            anchor_generation: AtomicU64::new(0),
            session_id: AtomicU64::new(0),
            command_id: AtomicU64::new(0),
            writer_id: AtomicU64::new(0),
            publisher_role: AtomicU8::new(PUBLISHER_ANY),
            publisher_writer_id: AtomicU64::new(0),
            publisher_generation: AtomicU64::new(0),
        }
    }

    /// The caller can retain its previous snapshot if a callback is publishing.
    #[must_use]
    pub fn try_snapshot_full(&self) -> Option<ClockSnapshot> {
        let before = self.sequence.load(Ordering::Acquire);
        if before & 1 != 0 {
            return None;
        }
        let state = ClockState {
            anchor_timeline_us: self.anchor_timeline_us.load(Ordering::Relaxed),
            anchor_samples: self.anchor_samples.load(Ordering::Relaxed),
            played_samples: self.played_samples.load(Ordering::Relaxed),
            heard_floor_samples: self.heard_floor_samples.load(Ordering::Relaxed),
            callback_monotonic_ns: self.callback_monotonic_ns.load(Ordering::Relaxed),
            output_latency_samples: self.output_latency_samples.load(Ordering::Relaxed),
            device_rate: self.device_rate.load(Ordering::Relaxed),
            speed: ShuttleRate {
                numerator: self.speed_num.load(Ordering::Relaxed),
                denominator: self.speed_den.load(Ordering::Relaxed),
            },
            callback_period_ns: self.callback_period_ns.load(Ordering::Relaxed),
        };
        let snapshot = ClockSnapshot {
            state,
            session_id: self.session_id.load(Ordering::Relaxed),
            command_id: self.command_id.load(Ordering::Relaxed),
            writer_id: self.writer_id.load(Ordering::Relaxed),
            anchor_generation: self.anchor_generation.load(Ordering::Relaxed),
        };
        fence(Ordering::Acquire);
        (before == self.sequence.load(Ordering::Relaxed)).then_some(snapshot)
    }

    /// The caller can retain its previous snapshot if a callback is publishing.
    #[must_use]
    pub fn try_snapshot(&self) -> Option<ClockState> {
        self.try_snapshot_full().map(|snapshot| snapshot.state)
    }

    /// Retries until a coherent snapshot is not being published.
    #[must_use]
    pub fn snapshot_full(&self) -> ClockSnapshot {
        loop {
            if let Some(snapshot) = self.try_snapshot_full() {
                return snapshot;
            }
            std::hint::spin_loop();
        }
    }

    /// Retries until a publication is not in progress.
    #[must_use]
    pub fn snapshot(&self) -> ClockState {
        self.snapshot_full().state
    }

    /// Anchor generation currently published by the device callback.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn try_anchor_generation(&self) -> Option<u64> {
        self.try_snapshot_full()
            .map(|snapshot| snapshot.anchor_generation)
    }

    #[cfg(test)]
    pub(crate) fn publish(&self, state: ClockState) {
        self.publish_tagged(state, ClockTag::default());
    }

    #[cfg(test)]
    pub(crate) fn publish_with_generation(&self, state: ClockState, generation: u64) {
        self.publish_tagged(
            state,
            ClockTag {
                anchor_generation: generation,
                ..ClockTag::default()
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn publish_tagged(&self, state: ClockState, tag: ClockTag) {
        let sequence = self.begin_write();
        self.write_payload(state, tag);
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::Release);
    }

    /// Publishes transport-owned paused state and blocks callback publications until the
    /// transport grants the next anchor generation.
    pub(crate) fn publish_paused_tagged(&self, state: ClockState, tag: ClockTag) {
        let sequence = self.begin_write();
        self.publisher_role.store(PUBLISHER_NONE, Ordering::Relaxed);
        self.write_payload(state, tag);
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::Release);
    }

    /// Allows callback publications only for the queued anchor `(writer_id, generation)`.
    pub(crate) fn grant_publisher(&self, writer_id: u64, generation: u64) {
        let sequence = self.begin_write();
        self.publisher_writer_id.store(writer_id, Ordering::Relaxed);
        self.publisher_generation
            .store(generation, Ordering::Relaxed);
        self.publisher_role
            .store(PUBLISHER_ANCHOR, Ordering::Relaxed);
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::Release);
    }

    fn begin_write(&self) -> u64 {
        loop {
            let sequence = self.sequence.load(Ordering::Relaxed);
            if sequence & 1 == 0
                && self
                    .sequence
                    .compare_exchange(
                        sequence,
                        sequence.wrapping_add(1),
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                return sequence;
            }
            std::hint::spin_loop();
        }
    }

    fn write_payload(&self, state: ClockState, tag: ClockTag) {
        fence(Ordering::Release);
        self.anchor_timeline_us
            .store(state.anchor_timeline_us, Ordering::Relaxed);
        self.anchor_samples
            .store(state.anchor_samples, Ordering::Relaxed);
        self.played_samples
            .store(state.played_samples, Ordering::Relaxed);
        self.heard_floor_samples
            .store(state.heard_floor_samples, Ordering::Relaxed);
        self.callback_monotonic_ns
            .store(state.callback_monotonic_ns, Ordering::Relaxed);
        self.output_latency_samples
            .store(state.output_latency_samples, Ordering::Relaxed);
        self.device_rate.store(state.device_rate, Ordering::Relaxed);
        self.speed_num
            .store(state.speed.numerator, Ordering::Relaxed);
        self.speed_den
            .store(state.speed.denominator, Ordering::Relaxed);
        self.callback_period_ns
            .store(state.callback_period_ns, Ordering::Relaxed);
        self.anchor_generation
            .store(tag.anchor_generation, Ordering::Relaxed);
        self.session_id.store(tag.session_id, Ordering::Relaxed);
        self.command_id.store(tag.command_id, Ordering::Relaxed);
        self.writer_id.store(tag.writer_id, Ordering::Relaxed);
    }

    /// The callback skips one clock update if transport is publishing or has suspended it.
    #[must_use]
    pub(crate) fn try_publish_tagged(&self, state: ClockState, tag: ClockTag) -> bool {
        let sequence = self.sequence.load(Ordering::Relaxed);
        if sequence & 1 != 0
            || self
                .sequence
                .compare_exchange(
                    sequence,
                    sequence.wrapping_add(1),
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_err()
        {
            return false;
        }
        let allowed = match self.publisher_role.load(Ordering::Relaxed) {
            PUBLISHER_ANY => true,
            PUBLISHER_ANCHOR => {
                self.publisher_writer_id.load(Ordering::Relaxed) == tag.writer_id
                    && self.publisher_generation.load(Ordering::Relaxed) == tag.anchor_generation
            }
            _ => false,
        };
        if !allowed {
            self.sequence
                .store(sequence.wrapping_add(2), Ordering::Release);
            return false;
        }
        self.write_payload(state, tag);
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::Release);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{ClockSeqlock, ClockState, ClockTag, ShuttleRate};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    #[test]
    fn audible_position_clamps_interpolation_subtracts_latency_and_reverses()
    -> Result<(), &'static str> {
        let reverse = ShuttleRate::new(-2, 1).ok_or("reverse")?;
        let mut state = ClockState {
            anchor_timeline_us: 8_000_000,
            anchor_samples: 24_000,
            played_samples: 72_000,
            heard_floor_samples: 0,
            callback_monotonic_ns: 2_000_000_000,
            output_latency_samples: 480,
            device_rate: 48_000,
            speed: reverse,
            callback_period_ns: 20_000_000,
        };
        assert_eq!(state.playhead_us(1_000_000_000), 6_020_000);
        assert_eq!(state.playhead_us(2_010_000_000), 6_000_000);
        assert_eq!(state.playhead_us(3_000_000_000), 5_980_000);
        state.played_samples = state.anchor_samples;
        assert_eq!(state.playhead_us(2_000_000_000), 8_000_000);
        state.speed = ShuttleRate::PAUSED;
        assert_eq!(state.playhead_us(u64::MAX), 8_000_000);
        Ok(())
    }

    #[test]
    fn shuttle_rates_reduce_fractions_and_reject_out_of_range_values() {
        assert_eq!(ShuttleRate::new(2, 2), Some(ShuttleRate::NORMAL));
        assert_eq!(
            ShuttleRate::new(-4, 2),
            ShuttleRate::new(-2, 1),
            "equal fractions reduce to equal values"
        );
        assert_eq!(ShuttleRate::new(0, 8), Some(ShuttleRate::PAUSED));
        assert_eq!(ShuttleRate::new(1, 0), None);
        assert_eq!(ShuttleRate::new(9, 1), None);
        assert_eq!(ShuttleRate::new(1, 9), None);
    }

    #[test]
    fn anchor_generation_tracks_device_publications_and_resets_while_paused() {
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        clock.publish_with_generation(ClockState::STOPPED, 3);
        assert_eq!(clock.try_anchor_generation(), Some(3));
        clock.publish(ClockState::STOPPED);
        assert_eq!(clock.try_anchor_generation(), Some(0));
    }

    #[test]
    fn callback_skips_a_busy_writer_and_resumes_after_sequence_wrap() {
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        let state = ClockState {
            played_samples: 42,
            ..ClockState::STOPPED
        };
        clock.sequence.store(u64::MAX, Ordering::Relaxed);

        assert!(!clock.try_publish_tagged(state, ClockTag::default()));
        assert!(clock.try_snapshot().is_none());
        assert_eq!(clock.played_samples.load(Ordering::Relaxed), 0);

        clock.sequence.store(0, Ordering::Release);
        assert!(clock.try_publish_tagged(state, ClockTag::default()));
        assert_eq!(clock.try_snapshot(), Some(state));
    }

    #[test]
    fn paused_publication_suspends_stale_callback_until_anchor_grant() {
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        let playing = ClockState {
            anchor_timeline_us: 1_000_000,
            played_samples: 480,
            speed: ShuttleRate::NORMAL,
            ..ClockState::STOPPED
        };
        let old_tag = ClockTag {
            session_id: 5,
            command_id: 1,
            writer_id: 7,
            anchor_generation: 1,
        };
        assert!(clock.try_publish_tagged(playing, old_tag));

        clock.publish_paused_tagged(
            ClockState {
                anchor_timeline_us: 900_000,
                ..ClockState::STOPPED
            },
            ClockTag {
                session_id: 5,
                command_id: 2,
                ..ClockTag::default()
            },
        );
        assert!(!clock.try_publish_tagged(playing, old_tag));
        assert_eq!(clock.snapshot().anchor_timeline_us, 900_000);

        clock.grant_publisher(7, 2);
        assert!(!clock.try_publish_tagged(playing, old_tag));
        let paused = ClockState {
            anchor_timeline_us: 900_000,
            ..ClockState::STOPPED
        };
        let new_tag = ClockTag {
            writer_id: 7,
            anchor_generation: 2,
            ..old_tag
        };
        assert!(clock.try_publish_tagged(paused, new_tag));
        assert_eq!(clock.snapshot().anchor_timeline_us, 900_000);
        assert_eq!(clock.snapshot_full().anchor_generation, 2);
    }

    #[test]
    fn pause_and_callback_publish_coherent_snapshots() {
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        let publish = |id| {
            let state = ClockState {
                played_samples: id,
                ..ClockState::STOPPED
            };
            let tag = ClockTag {
                command_id: id,
                ..ClockTag::default()
            };
            (state, tag)
        };
        thread::scope(|scope| {
            scope.spawn(|| {
                for id in 1..=128 {
                    let (state, tag) = publish(id);
                    clock.publish_tagged(state, tag);
                }
            });
            for id in 129..=256 {
                let (state, tag) = publish(id);
                let _ = clock.try_publish_tagged(state, tag);
                if let Some(snapshot) = clock.try_snapshot_full() {
                    assert_eq!(snapshot.state.played_samples, snapshot.command_id);
                }
            }
        });
        let snapshot = clock.snapshot_full();
        assert_eq!(snapshot.state.played_samples, snapshot.command_id);
    }

    #[test]
    fn no_mixed_payload_is_observable_across_callback_publications() {
        let snapshot = |tag: u64| ClockState {
            played_samples: tag,
            anchor_samples: tag / 2,
            anchor_timeline_us: tag as i64,
            callback_monotonic_ns: tag * 100,
            ..ClockState::STOPPED
        };
        let clock = ClockSeqlock::new(snapshot(0));
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                for tag in 1..50_000 {
                    clock.publish(snapshot(tag));
                }
                done.store(true, Ordering::Release);
            });
            while !done.load(Ordering::Acquire) {
                if let Some(state) = clock.try_snapshot() {
                    assert_eq!(state, snapshot(state.played_samples));
                }
            }
        });
        assert_eq!(clock.try_snapshot(), Some(snapshot(49_999)));
    }
}
