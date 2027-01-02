//! Deterministic calibration sine rendered through the existing output ring.

use super::AudioDeviceWriter;

#[derive(Clone, Copy)]
pub(super) struct TestTone {
    pub(super) frequency_hz: f32,
    pub(super) amplitude: f32,
    phase: f64,
}

impl TestTone {
    pub(super) fn new(frequency_hz: f32, level_dbfs: f32) -> Self {
        let frequency_hz = if frequency_hz.is_finite() && (20.0..=20_000.0).contains(&frequency_hz)
        {
            frequency_hz
        } else {
            440.0
        };
        let level_dbfs = if level_dbfs.is_finite() {
            level_dbfs.clamp(-80.0, 0.0)
        } else {
            -18.0
        };
        Self {
            frequency_hz,
            amplitude: 10.0_f32.powf(level_dbfs / 20.0),
            phase: 0.0,
        }
    }

    pub(super) fn next_sample(&mut self, rate: u32) -> f32 {
        let rate = f64::from(rate.max(1));
        let sample = (self.phase.sin() as f32) * self.amplitude;
        self.phase += std::f64::consts::TAU * f64::from(self.frequency_hz) / rate;
        if self.phase >= std::f64::consts::TAU {
            self.phase -= std::f64::consts::TAU;
        }
        sample
    }
}

pub(super) fn fill_test_tone(
    writer: &mut AudioDeviceWriter,
    rate: u32,
    tone: &mut TestTone,
    left: &mut [f32],
    right: &mut [f32],
) {
    loop {
        let space = writer.free_frames().min(left.len());
        if space == 0 {
            break;
        }
        for slot in left.iter_mut().take(space) {
            *slot = tone.next_sample(rate.max(1));
        }
        right[..space].copy_from_slice(&left[..space]);
        let written = writer.push_planar(&left[..space], &right[..space]);
        if written < space {
            break;
        }
    }
}

pub(super) fn disable_test_tone(outlet: &mut Option<super::Outlet>) {
    if let Some(output) = outlet.as_mut() {
        let _ = output.writer.try_set_test_tone(false);
    }
}

#[cfg(test)]
mod tests {
    use super::TestTone;
    use super::fill_test_tone;
    use crate::{ClockSeqlock, ClockState, DeviceTiming, ShuttleRate, device_audio_ring};

    #[test]
    fn deterministic_calibration_tone_renders_through_the_same_device_ring()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, mut reader) = device_audio_ring(8)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        assert!(writer.try_set_anchor_tagged(0, ShuttleRate::PAUSED, 1, 1));
        assert!(writer.try_set_test_tone(true));
        let mut tone = TestTone::new(440.0, -18.0);
        let mut left = [0.0f32; 8];
        let mut right = [0.0f32; 8];
        fill_test_tone(&mut writer, 48_000, &mut tone, &mut left, &mut right);
        assert!(left[1].abs() > 0.0);
        assert_eq!(left, right);

        let mut out = [9.0f32; 16];
        let timing = DeviceTiming {
            device_rate: 48_000,
            callback_monotonic_ns: 1_000_000,
            output_latency_samples: 0,
        };
        reader.render(&mut out, 2, timing, &clock, |sample| sample);
        for (frame, expected) in left.iter().enumerate() {
            assert_eq!(out[frame * 2], *expected, "left tone sample");
            assert_eq!(out[frame * 2 + 1], *expected, "right tone sample");
        }
        assert_eq!(writer.take_underruns(), 0);
        let snapshot = clock.try_snapshot_full().ok_or("test tone clock")?;
        assert_eq!(snapshot.session_id, 1);
        assert_eq!(snapshot.command_id, 1);
        assert_eq!(snapshot.state.speed, ShuttleRate::PAUSED);

        // Disabling the tone returns the paused callback to authored silence.
        assert!(writer.try_set_test_tone(false));
        let mut out = [9.0f32; 16];
        reader.render(&mut out, 2, timing, &clock, |sample| sample);
        assert_eq!(out, [0.0; 16]);
        Ok(())
    }

    #[test]
    fn test_tone_is_deterministic_and_clamps_invalid_parameters() {
        let mut first = TestTone::new(1_000.0, -6.0);
        let mut second = TestTone::new(1_000.0, -6.0);
        let a: Vec<f32> = (0..32).map(|_| first.next_sample(48_000)).collect();
        let b: Vec<f32> = (0..32).map(|_| second.next_sample(48_000)).collect();
        assert_eq!(a, b);
        assert!(a[0].abs() < 1e-7);
        let amplitude = 10.0_f32.powf(-6.0 / 20.0);
        let expected = amplitude * (2.0 * std::f32::consts::PI * 1_000.0 / 48_000.0).sin();
        assert!((a[1] - expected).abs() < 1e-5, "{a:?} vs {expected}");
        let fallback = TestTone::new(f32::NAN, f32::NAN);
        assert_eq!(fallback.frequency_hz, 440.0);
        assert!(fallback.amplitude.is_finite());
        let quiet = TestTone::new(440.0, -200.0);
        assert!(quiet.amplitude <= 10.0_f32.powf(-80.0 / 20.0) + 1e-9);
    }
}
