//! Shared container timeline normalization helpers used by video and audio decoding.
//!
//! Every stream of one container is normalized against one shared base timestamp so video and
//! audio stay in sync even when individual streams carry different `start_time` values (for
//! example MPEG-TS). Format `start_time` is in `AV_TIME_BASE` microseconds; whenever it is known
//! it wins (negative values clamp to zero, preserving negative AAC priming PTS in MP4), and when
//! it is unavailable (`AV_NOPTS_VALUE`) the minimum non-negative stream start time is used,
//! falling back to zero. Seeks use `base_stream_ts + media_target_ts`.

use kerframe_core::TimeUs;
use rsmpeg::avutil::AVRational;
use rsmpeg::ffi;

/// Decode diagnostics for one `MediaEngine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeStats {
    /// Number of AV seek calls issued by video and audio decoding.
    pub seeks: u64,
    /// Number of decoded video frames produced by FFmpeg decoders.
    pub frames_decoded: u64,
    /// Actual video decoder path last used (`cuda`, `vulkan`, `vaapi`, `cpu`, or `none`).
    pub video_decoder: &'static str,
    /// Why the CPU decoder was used instead of a requested hardware decoder.
    pub decoder_fallback_reason: Option<&'static str>,
}

impl Default for DecodeStats {
    fn default() -> Self {
        Self {
            seeks: 0,
            frames_decoded: 0,
            video_decoder: "none",
            decoder_fallback_reason: None,
        }
    }
}

/// Converts a stream timebase timestamp to microseconds with saturating semantics, rounding
/// to the nearest microsecond (away from zero on ties) to match FFmpeg's `av_rescale_q`.
pub(crate) fn stream_ts_to_us(timestamp: i64, time_base: AVRational) -> TimeUs {
    if time_base.num <= 0 || time_base.den <= 0 {
        return 0;
    }
    let numerator = i128::from(timestamp) * 1_000_000 * i128::from(time_base.num);
    let denominator = i128::from(time_base.den);
    let rounded = if numerator >= 0 {
        (numerator + denominator / 2) / denominator
    } else {
        -((-numerator + denominator / 2) / denominator)
    };
    clamp_i128_to_i64(rounded)
}

/// Converts a non-negative microsecond time to stream timebase ticks.
pub(crate) fn us_to_stream_ts(time_us: TimeUs, time_base: AVRational) -> i64 {
    if time_base.num <= 0 || time_base.den <= 0 || time_us <= 0 {
        return 0;
    }
    let numerator = i128::from(time_us) * i128::from(time_base.den);
    let denominator = 1_000_000i128 * i128::from(time_base.num);
    clamp_i128_to_i64(numerator.div_euclid(denominator))
}

/// Converts a stream's raw `start_time` to microseconds, or `None` when `AV_NOPTS_VALUE`.
pub(crate) fn stream_start_us(stream_start_time: i64, time_base: AVRational) -> Option<TimeUs> {
    (stream_start_time != ffi::AV_NOPTS_VALUE)
        .then(|| stream_ts_to_us(stream_start_time, time_base))
}

/// Computes the shared container base in microseconds.
///
/// - a known format `start_time` (already in `AV_TIME_BASE` microseconds) wins, clamped to `0`
///   when negative so negative priming timestamps remain negative and no video lead is trimmed;
/// - unavailable (`AV_NOPTS_VALUE`) falls back to the minimum non-negative stream start time,
///   else `0`.
pub(crate) fn container_base_us(
    format_start_time: i64,
    stream_starts_us: impl IntoIterator<Item = Option<TimeUs>>,
) -> TimeUs {
    if format_start_time != ffi::AV_NOPTS_VALUE {
        return format_start_time.max(0);
    }
    stream_starts_us
        .into_iter()
        .flatten()
        .filter(|start| *start >= 0)
        .min()
        .unwrap_or(0)
}

/// Converts the shared base to stream timebase ticks for seeking.
pub(crate) fn base_stream_ts(base_us: TimeUs, time_base: AVRational) -> i64 {
    us_to_stream_ts(base_us.max(0), time_base)
}

/// Seek target in stream ticks for a normalized media target: `base_stream_ts + target_ts`.
pub(crate) fn seek_target_ts(
    base_us: TimeUs,
    time_base: AVRational,
    media_target_us: TimeUs,
) -> i64 {
    base_stream_ts(base_us, time_base)
        .saturating_add(us_to_stream_ts(media_target_us.max(0), time_base))
}

/// Normalized frame timestamp: raw microsecond PTS minus the shared container base.
pub(crate) fn normalized_pts_us(raw_pts_us: TimeUs, base_us: TimeUs) -> TimeUs {
    raw_pts_us.saturating_sub(base_us)
}

/// Minimum representable microsecond step for a clock at `ticks_per_second`.
pub(crate) fn tick_us(tick_num: i64, tick_den: i64) -> TimeUs {
    if tick_num <= 0 || tick_den <= 0 {
        return 1;
    }
    let numerator = 1_000_000i128 * i128::from(tick_num);
    let denominator = i128::from(tick_den);
    let ceil = (numerator + denominator - 1) / denominator;
    TimeUs::try_from(ceil)
        .ok()
        .filter(|&value| value > 0)
        .unwrap_or(1)
}

/// True when PTS intervals vary beyond the clock's microsecond quantization step.
pub(crate) fn is_vfr_pts(pts: &[TimeUs], tick_us: TimeUs) -> bool {
    if pts.len() < 2 {
        return false;
    }
    let mut min = TimeUs::MAX;
    let mut max = TimeUs::MIN;
    for pair in pts.windows(2) {
        let delta = pair[1].saturating_sub(pair[0]);
        min = min.min(delta);
        max = max.max(delta);
    }
    let tolerance = tick_us.min(min / 4).saturating_add(2);
    max.saturating_sub(min) > tolerance
}

fn clamp_i128_to_i64(value: i128) -> i64 {
    value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

#[cfg(test)]
mod tests {
    use super::{
        base_stream_ts, container_base_us, normalized_pts_us, seek_target_ts, stream_start_us,
        stream_ts_to_us, us_to_stream_ts,
    };
    use rsmpeg::avutil::AVRational;
    use rsmpeg::ffi;

    #[test]
    fn converts_between_microseconds_and_stream_timebase() {
        let thirty_fps = AVRational { num: 1, den: 30 };
        assert_eq!(us_to_stream_ts(1_000_000, thirty_fps), 30);
        assert_eq!(stream_ts_to_us(30, thirty_fps), 1_000_000);
        assert_eq!(stream_ts_to_us(1, thirty_fps), 33_333);
        assert_eq!(us_to_stream_ts(-500_000, thirty_fps), 0);
    }

    #[test]
    fn computes_shared_container_base() {
        assert_eq!(
            container_base_us(1_400_000, [Some(1_500_000), None]),
            1_400_000
        );
        assert_eq!(container_base_us(0, [Some(1_500_000)]), 0);
        assert_eq!(
            container_base_us(
                ffi::AV_NOPTS_VALUE,
                [Some(900_000), Some(100_000), Some(-5_000)]
            ),
            100_000
        );
        assert_eq!(
            container_base_us(ffi::AV_NOPTS_VALUE, [Some(-5_000), None]),
            0
        );
        assert_eq!(container_base_us(-21_333, [Some(500_000)]), 0);
    }

    #[test]
    fn stream_start_helpers_handle_missing_and_negative_values() {
        let tb = AVRational {
            num: 1,
            den: 90_000,
        };
        assert_eq!(stream_start_us(127_920, tb), Some(1_421_333));
        assert_eq!(stream_start_us(ffi::AV_NOPTS_VALUE, tb), None);
        assert_eq!(base_stream_ts(1_400_000, tb), 126_000);
        assert_eq!(seek_target_ts(1_400_000, tb, 500_000), 126_000 + 45_000);
        assert_eq!(normalized_pts_us(1_421_333, 1_400_000), 21_333);
        assert_eq!(normalized_pts_us(-21_334, 0), -21_334);
    }

    #[test]
    fn vfr_detection_tolerates_timebase_quantization() {
        use super::{is_vfr_pts, tick_us};

        let cfr_1000 = [0, 33_000, 66_000, 100_000, 133_000, 167_000, 200_000];
        assert!(!is_vfr_pts(&cfr_1000, tick_us(1, 1_000)));
        let cfr_90k = [0, 41_711, 83_411, 125_122, 166_822];
        assert!(!is_vfr_pts(&cfr_90k, tick_us(1, 90_000)));
        let mut vfr = [0, 33_333, 100_000, 133_333];
        vfr[2] += 1;
        assert!(is_vfr_pts(&vfr, tick_us(1, 90_000)));
        // A 30 -> 15 fps drop with media_scale == 30 has deltas of 1 and 2 ticks.
        assert!(is_vfr_pts(
            &[0, 33_333, 100_000, 133_333, 200_000],
            tick_us(1, 30)
        ));
    }
}
