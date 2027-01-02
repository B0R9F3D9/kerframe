//! Shared compact formatting for rates and time-like metadata in the UI.

use kerframe_core::Rational;

/// Formats a project frame rate without trailing zeroes: `30`, `29.97`, `23.976`.
#[must_use]
pub(crate) fn fps(fps: Rational) -> String {
    let value = fps.as_f64();
    if !value.is_finite() {
        return format!("{value}");
    }
    let rounded = (value * 1000.0).round() / 1000.0;
    if (rounded - rounded.round()).abs() < 0.0005 {
        format!("{:.0}", rounded.round())
    } else {
        let formatted = format!("{rounded:.3}");
        formatted
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

pub(crate) use kerframe_session::playback::transport::sample_rate_khz;

#[cfg(test)]
mod tests {
    use super::{fps, sample_rate_khz};
    use kerframe_core::Rational;

    #[test]
    fn frame_rates_omit_integer_fraction_and_trim_fractional_zeroes() {
        assert_eq!(fps(Rational::new(30, 1)), "30");
        assert_eq!(fps(Rational::new(29_970, 1_000)), "29.97");
        assert_eq!(fps(Rational::new(30_000, 1_001)), "29.97");
        assert_eq!(fps(Rational::new(24_000, 1_001)), "23.976");
        assert_eq!(fps(Rational::new(60, 1)), "60");
    }

    #[test]
    fn sample_rates_use_khz() {
        assert_eq!(sample_rate_khz(48_000), "48 kHz");
        assert_eq!(sample_rate_khz(44_100), "44.1 kHz");
        assert_eq!(sample_rate_khz(32_000), "32 kHz");
    }
}
