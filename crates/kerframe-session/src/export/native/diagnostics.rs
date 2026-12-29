use super::{ExportFrameSample, ExportPlan, ExportTimings, SourceStats};
use std::time::Duration;

// Bound diagnostic memory independently of clip length. Benchmarks retain every frame.
pub(super) fn stride(frames: u64, all: bool) -> u64 {
    if all { 1 } else { frames.div_ceil(2048).max(1) }
}

fn p95_us(samples: impl Iterator<Item = Duration>) -> Option<u128> {
    let mut times: Vec<_> = samples.collect();
    if times.is_empty() {
        return None;
    }
    let rank = (times.len() * 95).div_ceil(100) - 1;
    Some(times.select_nth_unstable(rank).1.as_micros())
}

pub(super) fn completed(
    plan: &ExportPlan,
    timings: &ExportTimings,
    elapsed: Duration,
    samples: &[ExportFrameSample],
    encode_samples: &[Duration],
    stats: Option<&SourceStats>,
) {
    let wall_s = elapsed.as_secs_f64();
    let avg_fps = timings.frames as f64 / wall_s.max(f64::EPSILON);
    tracing::info!(
        encoder = %plan.encoder,
        pixel_format = ?plan.video.as_ref().map(|video| video.pixel_format),
        internal_options = ?plan.video.as_ref().map(|video| &video.internal_options),
        user_options = ?plan.video.as_ref().map(|video| &video.user_options),
        frames = timings.frames,
        wall_s = %format_args!("{wall_s:.3}"),
        avg_fps = %format_args!("{avg_fps:.2}"),
        speed_x = %format_args!("{:.2}",avg_fps/plan.fps.as_f64()),
        decode_total_ms = timings.decode_total.as_millis(),
        composite_total_ms = timings.composite_total.as_millis(),
        encode_total_ms = timings.encode_total.as_millis(),
        audio_ms = timings.audio_total.as_millis(),
        finalize_ms = timings.finalize_total.as_millis(),
        samples = samples.len(),
        encode_samples = encode_samples.len(),
        decode_p95_us = p95_us(samples.iter().map(|s|s.decode)),
        composite_p95_us = p95_us(samples.iter().map(|s|s.composite)),
        encode_p95_us = p95_us(encode_samples.iter().copied()),
        seeks = stats.map(|(_,decode)|decode.seeks),
        upload_copies = timings.upload_copies,
        readback_copies = timings.readback_copies,
        size_bytes = std::fs::metadata(&plan.output_path).ok().map(|m|m.len()),
        bottleneck = ?timings.bottleneck(),
        "export_completed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnostic_samples_are_bounded_and_use_nearest_rank() {
        assert_eq!(stride(1_000_000, true), 1);
        assert!(1_000_000u64.div_ceil(stride(1_000_000, false)) <= 2048);
        let samples: Vec<_> = (1..=100)
            .rev()
            .map(|n| ExportFrameSample {
                decode: Duration::from_micros(n),
                ..Default::default()
            })
            .collect();
        assert_eq!(p95_us(samples.iter().map(|s| s.decode)), Some(95));
    }

    #[test]
    fn encoder_percentile_uses_its_own_samples() {
        let frames = 2049;
        let step = stride(frames, false);
        let samples: Vec<_> = (0..frames)
            .filter(|n| n.is_multiple_of(step))
            .map(|_| Duration::from_micros(47))
            .collect();
        assert_eq!(samples.len(), 1025);
        assert_eq!(p95_us(samples.iter().copied()), Some(47));
        assert_eq!(p95_us(samples[1..].iter().copied()), Some(47));
        assert_eq!(p95_us(std::iter::empty()), None);
    }
}
