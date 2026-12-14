//! Time primitives: integer microseconds (`TimeUs = i64`), exact `Rational` frame rates and
//! deterministic frame/time scaling helpers.
//!
//! ```
//! use kerframe_core::{Rational, scale_time_us};
//!
//! let ntsc = Rational::parse("30000/1001").unwrap();
//! assert!(ntsc.is_valid());
//! assert_eq!(scale_time_us(1_000_000, 2.0), Some(2_000_000));
//! assert_eq!(scale_time_us(1_000_000, 1e308), None);
//! ```
use serde::{Deserialize, Serialize};

/// Integer microseconds used for every timeline and keyframe timestamp.
pub type TimeUs = i64;

/// Exact rational number, used for frame rates such as `30000/1001`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Rational {
    pub const fn new(num: i64, den: i64) -> Self {
        Self { num, den }
    }

    pub fn is_valid(&self) -> bool {
        self.den > 0 && self.num > 0
    }

    pub fn as_f64(&self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// Parses `num/den` (or a plain integer) strings used by ffprobe.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        let (num, den) = match value.split_once('/') {
            Some((num, den)) => (
                num.trim().parse::<i64>().ok()?,
                den.trim().parse::<i64>().ok()?,
            ),
            None => (value.parse::<i64>().ok()?, 1),
        };
        let rational = Self { num, den };
        rational.is_valid().then_some(rational)
    }

    /// Frame index (floor) containing the given timestamp.
    pub fn us_to_frame_floor(&self, time_us: TimeUs) -> i64 {
        if self.den <= 0 || self.num <= 0 {
            return 0;
        }
        let num = i128::from(time_us) * i128::from(self.num);
        let den = i128::from(self.den) * 1_000_000;
        clamp_i64(num.div_euclid(den))
    }

    /// Start timestamp of a frame, rounded to the nearest microsecond.
    pub fn frame_to_us_round(&self, frame: i64) -> TimeUs {
        if self.den <= 0 || self.num <= 0 {
            return 0;
        }
        let num = i128::from(frame)
            .saturating_mul(1_000_000)
            .saturating_mul(i128::from(self.den));
        let den = i128::from(self.num);
        clamp_i64(round_div_i128(num, den))
    }

    /// Number of frames needed to cover `duration_us` (ceiling, at least 1 for positive durations).
    pub fn frames_ceil(&self, duration_us: TimeUs) -> i64 {
        if duration_us <= 0 || self.den <= 0 || self.num <= 0 {
            return 0;
        }
        let num = i128::from(duration_us) * i128::from(self.num);
        let den = i128::from(self.den) * 1_000_000;
        let frames = (num + den - 1) / den;
        clamp_i64(frames)
    }

    /// Number of frames covering a duration, rounded to the nearest frame (minimum 1 when positive).
    pub fn frames_round(&self, duration_us: TimeUs) -> i64 {
        if duration_us <= 0 || self.den <= 0 || self.num <= 0 {
            return 0;
        }
        let num = i128::from(duration_us) * i128::from(self.num);
        let den = i128::from(self.den) * 1_000_000;
        let frames = round_div_i128(num, den);
        if frames <= 0 && duration_us > 0 {
            1
        } else {
            clamp_i64(frames)
        }
    }
}

fn clamp_i64(value: i128) -> i64 {
    value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

fn round_div_i128(num: i128, den: i128) -> i128 {
    debug_assert!(den > 0);
    if num >= 0 {
        num.saturating_add(den / 2) / den
    } else {
        num.saturating_sub(den / 2) / den
    }
}

/// Deterministic rounding of `time_us * speed` to microseconds.
///
/// Returns `None` when `speed` is not finite, the product is not finite, or the rounded
/// result does not fit into `TimeUs`.
pub fn scale_time_us(time_us: TimeUs, speed: f64) -> Option<TimeUs> {
    if !speed.is_finite() {
        return None;
    }
    let scaled = time_us as f64 * speed;
    if !scaled.is_finite() {
        return None;
    }
    let rounded = scaled.round();
    // `i64::MAX as f64` rounds up to 2^63, so any value >= it does not fit into i64.
    if rounded < i64::MIN as f64 || rounded >= i64::MAX as f64 {
        return None;
    }
    Some(rounded as TimeUs)
}

/// Converts seconds encoded as `f64` (ffprobe) into microseconds.
pub fn seconds_to_us(seconds: f64) -> Option<TimeUs> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let us = (seconds * 1_000_000.0).round();
    if !us.is_finite() || us >= i64::MAX as f64 {
        return None;
    }
    Some(us as TimeUs)
}
