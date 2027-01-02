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

/// Tolerance in microseconds for the "last frame with PTS <= target" rule.
///
/// Microsecond-rounded fractional-rate PTS can differ by one or two microseconds from a
/// rounded timeline boundary (`23.976/29.97/59.94`); the same tolerance is shared by
/// `FramePtsIndex`, the decoder, the renderer and audio placement.
pub const FRAME_PTS_TOLERANCE_US: TimeUs = 2;

/// Returns whether `pts_us` can represent the frame selected for `target_us`.
#[must_use]
pub const fn frame_pts_le_target(pts_us: TimeUs, target_us: TimeUs) -> bool {
    pts_us <= target_us.saturating_add(FRAME_PTS_TOLERANCE_US)
}

/// Returns the inclusive target timestamp used by the shared frame-selection rule.
#[must_use]
pub const fn frame_target_ceiling(target_us: TimeUs) -> TimeUs {
    target_us.saturating_add(FRAME_PTS_TOLERANCE_US)
}

/// Exact rational number, used for frame rates such as `30000/1001`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Default for Rational {
    fn default() -> Self {
        Self::new(1, 1)
    }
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

    /// Whether this rational is one of the fractional NTSC rates with an exact
    /// `1001` denominator (`24000/1001`, `30000/1001`, `60000/1001`, or an equivalent form).
    #[must_use]
    pub fn is_fractional_ntsc(&self) -> bool {
        if !self.is_valid() {
            return false;
        }
        let num = i128::from(self.num);
        let den = i128::from(self.den);
        [24_000_i128, 30_000, 60_000]
            .into_iter()
            .any(|rate| num * 1_001 == den * rate)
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

    fn frame_ratio(&self, time_us: TimeUs) -> (i128, i128) {
        (
            i128::from(time_us) * i128::from(self.num),
            i128::from(self.den) * 1_000_000,
        )
    }

    pub fn nearest_frame_boundary_us(&self, time_us: TimeUs) -> TimeUs {
        if !self.is_valid() {
            return time_us.max(0);
        }
        let time_us = time_us.max(0);
        let (num, den) = self.frame_ratio(time_us);
        let approx = clamp_i64(round_i128(num, den));
        let mut best_boundary = self.frame_to_us_round(approx).max(0);
        let mut best_distance = (i128::from(best_boundary) - i128::from(time_us)).abs();
        for candidate in [approx.saturating_sub(1), approx.saturating_add(1)] {
            if candidate < 0 {
                continue;
            }
            let boundary = self.frame_to_us_round(candidate).max(0);
            let distance = (i128::from(boundary) - i128::from(time_us)).abs();
            if distance < best_distance {
                best_boundary = boundary;
                best_distance = distance;
            }
        }
        best_boundary
    }

    /// Frame index (floor) containing the given timestamp.
    pub fn us_to_frame_floor(&self, time_us: TimeUs) -> i64 {
        if !self.is_valid() {
            return 0;
        }
        let (num, den) = self.frame_ratio(time_us);
        clamp_i64(num.div_euclid(den))
    }

    /// Frame index whose rounded start boundary is the latest one `<= time_us`.
    ///
    /// Uses `frame_to_us_round`, so stepping between frame boundaries stays consistent with
    /// rendering hashes and never skips or sticks on rounded microsecond boundaries.
    pub fn us_to_rounded_frame_floor(&self, time_us: TimeUs) -> i64 {
        if !self.is_valid() {
            return 0;
        }
        let frame = self.us_to_frame_floor(time_us);
        if frame < i64::MAX && self.frame_to_us_round(frame.saturating_add(1)) <= time_us {
            frame.saturating_add(1)
        } else {
            frame
        }
    }

    /// Start timestamp of a frame, rounded to the nearest microsecond (half-to-even).
    pub fn frame_to_us_round(&self, frame: i64) -> TimeUs {
        if !self.is_valid() {
            return 0;
        }
        let num = i128::from(frame)
            .saturating_mul(1_000_000)
            .saturating_mul(i128::from(self.den));
        let den = i128::from(self.num);
        clamp_i64(round_i128(num, den))
    }

    /// Number of frames needed to cover `duration_us` (ceiling, at least 1 for positive durations).
    pub fn frames_ceil(&self, duration_us: TimeUs) -> i64 {
        if duration_us <= 0 || !self.is_valid() {
            return 0;
        }
        let (num, den) = self.frame_ratio(duration_us);
        let frames = (num + den - 1) / den;
        clamp_i64(frames)
    }

    /// Number of frames covering a duration, rounded to the nearest frame (minimum 1 when positive).
    pub fn frames_round(&self, duration_us: TimeUs) -> i64 {
        if duration_us <= 0 || !self.is_valid() {
            return 0;
        }
        let (num, den) = self.frame_ratio(duration_us);
        let frames = round_i128(num, den);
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

/// Deterministic rational division rounded to the nearest integer (half-to-even).
///
/// Returns `0` when `den == 0`.
#[must_use]
pub fn round_i128(num: i128, den: i128) -> i128 {
    if den == 0 {
        return 0;
    }
    let (num, den) = if den < 0 {
        (num.saturating_neg(), den.saturating_neg())
    } else {
        (num, den)
    };
    let q = num / den;
    let rem = num % den;
    if rem == 0 {
        return q;
    }
    let rem_abs = rem.unsigned_abs();
    let den_abs = den.unsigned_abs();
    let doubled = rem_abs.saturating_mul(2);
    let round_away = doubled > den_abs || (doubled == den_abs && (q & 1) != 0);
    if round_away {
        if num >= 0 {
            q.saturating_add(1)
        } else {
            q.saturating_sub(1)
        }
    } else {
        q
    }
}

/// Converts a microsecond timestamp to an absolute audio sample index at `sample_rate`
/// using deterministic half-to-even rounding (`round_i128`).
#[must_use]
pub fn us_to_sample(time_us: TimeUs, sample_rate: u32) -> i64 {
    if sample_rate == 0 {
        return 0;
    }
    let num = i128::from(time_us).saturating_mul(i128::from(sample_rate));
    clamp_i64(round_i128(num, 1_000_000))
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

#[cfg(test)]
mod tests {
    use super::{FRAME_PTS_TOLERANCE_US, Rational, frame_pts_le_target, frame_target_ceiling};

    #[test]
    fn fractional_ntsc_rules_and_shared_boundary_tolerance() {
        for (num, den) in [
            (24_000, 1_001),
            (30_000, 1_001),
            (60_000, 1_001),
            (48_000, 2_002),
        ] {
            assert!(Rational::new(num, den).is_fractional_ntsc());
        }
        for (num, den) in [(30, 1), (30_000, 1_000), (25, 1), (60_000, 1_002)] {
            assert!(!Rational::new(num, den).is_fractional_ntsc());
        }
        assert_eq!(FRAME_PTS_TOLERANCE_US, 2);
        assert_eq!(frame_target_ceiling(16_683), 16_685);
        assert!(frame_pts_le_target(16_684, 16_683));
        assert!(frame_pts_le_target(16_685, 16_683));
        assert!(!frame_pts_le_target(16_686, 16_683));
        // Half-to-even rounding for 59.94/23.976/29.97 frame boundaries.
        assert_eq!(Rational::new(60_000, 1_001).frame_to_us_round(1), 16_683);
        assert_eq!(Rational::new(60_000, 1_001).frame_to_us_round(2), 33_367);
        assert_eq!(Rational::new(24_000, 1_001).frame_to_us_round(1), 41_708);
        assert_eq!(Rational::new(30_000, 1_001).frame_to_us_round(1), 33_367);
    }
}
