//! Lock-free publication of live playback VU peaks and EBU R128 readings.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use crate::LoudnessReading;

/// Live meter snapshot read by the UI without blocking the audio worker.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlaybackMeters {
    /// Peak level since the last decay window, linear `0.0..=1.0`.
    pub vu_left: f32,
    /// Peak level since the last decay window, linear `0.0..=1.0`.
    pub vu_right: f32,
    /// Latest worker-side EBU R128 reading.
    pub loudness: LoudnessReading,
}

pub(crate) struct MeterSeqlock {
    sequence: AtomicU64,
    vu_left: AtomicU32,
    vu_right: AtomicU32,
    momentary_lufs: AtomicU64,
    short_term_lufs: AtomicU64,
    integrated_lufs: AtomicU64,
    true_peak_dbtp: AtomicU64,
}

impl MeterSeqlock {
    pub(crate) const fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
            vu_left: AtomicU32::new(0),
            vu_right: AtomicU32::new(0),
            momentary_lufs: AtomicU64::new(f64::NAN.to_bits()),
            short_term_lufs: AtomicU64::new(f64::NAN.to_bits()),
            integrated_lufs: AtomicU64::new(f64::NAN.to_bits()),
            true_peak_dbtp: AtomicU64::new(f64::NAN.to_bits()),
        }
    }

    pub(crate) fn reset(&self) {
        self.publish(PlaybackMeters::default());
    }

    pub(crate) fn publish(&self, meters: PlaybackMeters) {
        self.sequence.fetch_add(1, Ordering::Relaxed);
        fence(Ordering::Release);
        self.vu_left
            .store(meters.vu_left.to_bits(), Ordering::Relaxed);
        self.vu_right
            .store(meters.vu_right.to_bits(), Ordering::Relaxed);
        self.momentary_lufs.store(
            encode_level(meters.loudness.momentary_lufs),
            Ordering::Relaxed,
        );
        self.short_term_lufs.store(
            encode_level(meters.loudness.short_term_lufs),
            Ordering::Relaxed,
        );
        self.integrated_lufs.store(
            encode_level(meters.loudness.integrated_lufs),
            Ordering::Relaxed,
        );
        self.true_peak_dbtp.store(
            encode_level(meters.loudness.true_peak_dbtp),
            Ordering::Relaxed,
        );
        self.sequence.fetch_add(1, Ordering::Release);
    }

    /// Returns a coherent snapshot, or `None` while the worker is publishing.
    pub(crate) fn try_snapshot(&self) -> Option<PlaybackMeters> {
        let before = self.sequence.load(Ordering::Acquire);
        if before & 1 != 0 {
            return None;
        }
        let meters = PlaybackMeters {
            vu_left: f32::from_bits(self.vu_left.load(Ordering::Relaxed)),
            vu_right: f32::from_bits(self.vu_right.load(Ordering::Relaxed)),
            loudness: LoudnessReading {
                momentary_lufs: decode_level(self.momentary_lufs.load(Ordering::Relaxed)),
                short_term_lufs: decode_level(self.short_term_lufs.load(Ordering::Relaxed)),
                integrated_lufs: decode_level(self.integrated_lufs.load(Ordering::Relaxed)),
                true_peak_dbtp: decode_level(self.true_peak_dbtp.load(Ordering::Relaxed)),
            },
        };
        fence(Ordering::Acquire);
        (before == self.sequence.load(Ordering::Relaxed)).then_some(meters)
    }
}

fn encode_level(value: Option<f64>) -> u64 {
    match value {
        Some(level) if level.is_finite() => level.to_bits(),
        _ => f64::NAN.to_bits(),
    }
}

fn decode_level(bits: u64) -> Option<f64> {
    let value = f64::from_bits(bits);
    value.is_finite().then_some(value)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use super::{MeterSeqlock, PlaybackMeters};
    use crate::LoudnessReading;

    fn sample(tag: u64) -> PlaybackMeters {
        PlaybackMeters {
            vu_left: tag as f32 / 10_000.0,
            vu_right: -(tag as f32) / 10_000.0,
            loudness: LoudnessReading {
                momentary_lufs: Some(-20.0 + tag as f64 / 100.0),
                short_term_lufs: Some(-21.0 + tag as f64 / 100.0),
                integrated_lufs: Some(-14.0),
                true_peak_dbtp: Some(-1.0),
            },
        }
    }

    #[test]
    fn coherent_snapshots_are_observed_across_publications() {
        let lock = MeterSeqlock::new();
        lock.publish(sample(0));
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                for tag in 1..50_000u64 {
                    lock.publish(sample(tag));
                }
                done.store(true, Ordering::Release);
            });
            let mut last = 0u64;
            while !done.load(Ordering::Acquire) {
                if let Some(meters) = lock.try_snapshot() {
                    let tag = (meters.vu_left * 10_000.0).round() as u64;
                    assert!(tag >= last, "stale meter snapshot");
                    assert_eq!(
                        meters.loudness.momentary_lufs,
                        Some(-20.0 + tag as f64 / 100.0)
                    );
                    assert_eq!(meters.vu_right, -(tag as f32) / 10_000.0);
                    last = tag;
                }
            }
        });
        let final_meters = lock.try_snapshot();
        assert!(final_meters.is_some());
    }

    #[test]
    fn reset_clears_vu_and_loudness() {
        let lock = MeterSeqlock::new();
        lock.publish(sample(42));
        assert!(lock.try_snapshot().is_some_and(|m| m.vu_left > 0.0));
        lock.reset();
        let reset = lock.try_snapshot().unwrap_or_default();
        assert_eq!(reset, PlaybackMeters::default());
    }
}
