use std::ops::Range;

use kerframe_core::round_i128;
use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::sinc_interpolator::{SincInterpolator, make_interpolator};
use rubato::{Fft, FixedSync, Resampler, WindowFunction};

use crate::{AudioError, silent_samples};

const FFT_MIN_CHUNK: usize = 256;
const FFT_MAX_CHUNK: usize = 32_768;
const MAX_FFT_PERIOD: u64 = 1024;
const SINC_OUTPUT_BLOCK: usize = 256;
const SINC_MIN_TAPS: usize = 256;
const SINC_MAX_TAPS: usize = 4096;
const SINC_PHASES: usize = 256;
// Bound the sinc filter footprint in time, not just its sample count, so its
// input support fits the two adjacent one-second source windows.
const MIN_RATE: u32 = 1_000;
const MAX_RATE: u32 = 384_000;
const MAX_RATE_RATIO: u64 = 128;

type FillInput<'a> = dyn FnMut(i64, &mut [Vec<f32>], usize) -> Result<(), AudioError> + 'a;

pub(crate) struct VoiceResampler {
    source_rate: u32,
    channels: usize,
    speed: ClipRate,
    plan: Plan,
}

enum Plan {
    Fft(Box<FftPlan>),
    Sinc(SincPlan),
}

impl VoiceResampler {
    pub(crate) fn new(
        source_rate: u32,
        target_rate: u32,
        channels: usize,
    ) -> Result<Self, AudioError> {
        Self::new_scaled(source_rate, target_rate, 1, 1, channels)
    }

    pub(crate) fn new_scaled(
        source_rate: u32,
        target_rate: u32,
        speed_num: u32,
        speed_den: u32,
        channels: usize,
    ) -> Result<Self, AudioError> {
        if !(MIN_RATE..=MAX_RATE).contains(&source_rate)
            || !(MIN_RATE..=MAX_RATE).contains(&target_rate)
        {
            return Err(AudioError::ResampleRates {
                source_rate,
                target_rate,
            });
        }
        let speed =
            ClipRate::from_ratio(speed_num, speed_den).ok_or(AudioError::ResampleRates {
                source_rate,
                target_rate,
            })?;
        if !speed.fits_rates(source_rate, target_rate) {
            return Err(AudioError::ResampleRates {
                source_rate,
                target_rate,
            });
        }
        let source = u64::from(source_rate) * u64::from(speed.num);
        let target = u64::from(target_rate) * u64::from(speed.den);
        let divisor = gcd(source, target);
        let reduced_in = source / divisor;
        let reduced_out = target / divisor;
        let plan = if reduced_in.max(reduced_out) <= MAX_FFT_PERIOD {
            Plan::Fft(Box::new(FftPlan::new(
                reduced_in as u32,
                reduced_out as u32,
                1,
                channels,
            )?))
        } else {
            Plan::Sinc(SincPlan::new(reduced_in, reduced_out, channels)?)
        };
        Ok(Self {
            source_rate,
            channels,
            speed,
            plan,
        })
    }

    pub(crate) fn matches(&self, source_rate: u32, channels: usize, speed: ClipRate) -> bool {
        self.source_rate == source_rate && self.channels == channels && self.speed == speed
    }

    pub(crate) fn reset_at(&mut self, output_frame: i64) -> Result<(), AudioError> {
        match &mut self.plan {
            Plan::Fft(plan) => plan.reset_at(output_frame),
            Plan::Sinc(plan) => {
                plan.reset_at(output_frame);
                Ok(())
            }
        }
    }

    pub(crate) fn read_planar(
        &mut self,
        max_frames: usize,
        mut fill_input: impl FnMut(i64, &mut [Vec<f32>], usize) -> Result<(), AudioError>,
    ) -> Result<(&[f32], &[f32]), AudioError> {
        match &mut self.plan {
            Plan::Fft(plan) => plan.read_planar(max_frames, &mut fill_input),
            Plan::Sinc(plan) => plan.read_planar(max_frames, &mut fill_input),
        }
    }
}

struct PlanarOutput {
    planes: Vec<Vec<f32>>,
    pending: Range<usize>,
}

impl PlanarOutput {
    fn new(channels: usize, frames: usize) -> Result<Self, AudioError> {
        Ok(Self {
            planes: buffers(channels, frames)?,
            pending: 0..0,
        })
    }

    fn take(&mut self, max_frames: usize) -> (&[f32], &[f32]) {
        let start = self.pending.start;
        self.pending.start += self.pending.len().min(max_frames);
        let range = start..self.pending.start;
        let left = &self.planes[0][range.clone()];
        let right = self.planes.get(1).map_or(left, |right| &right[range]);
        (left, right)
    }
}

struct FftPlan {
    engine: Fft<f32>,
    input: Vec<Vec<f32>>,
    output: PlanarOutput,
    phase_in: i64,
    phase_out: i64,
    input_frame: i64,
    discard: i64,
}

impl FftPlan {
    fn new(source: u32, target: u32, divisor: u32, channels: usize) -> Result<Self, AudioError> {
        let reduced_in = (source / divisor) as usize;
        let reduced_out = (target / divisor) as usize;
        // Bound both ends of the FFT. In particular 128:1 downsampling must
        // not collapse to a two-sample output and a degenerate low-pass filter.
        let chunks = FFT_MIN_CHUNK
            .div_ceil(reduced_in)
            .max(FFT_MIN_CHUNK.div_ceil(reduced_out))
            .min(FFT_MAX_CHUNK / reduced_in.max(reduced_out));
        let engine = Fft::new(
            source as usize,
            target as usize,
            chunks * reduced_in,
            channels,
            FixedSync::Both,
        )?;
        Ok(Self {
            input: buffers(channels, engine.input_frames_max())?,
            output: PlanarOutput::new(channels, engine.output_frames_max())?,
            phase_in: (chunks * reduced_in) as i64,
            phase_out: (chunks * reduced_out) as i64,
            input_frame: 0,
            discard: 0,
            engine,
        })
    }

    fn reset_at(&mut self, output_frame: i64) -> Result<(), AudioError> {
        let delay = self.engine.output_delay() as i64;
        let preroll = self.phase_out.max(2 * delay);
        // Use an anchor on the common input/output sample lattice so the FFT
        // overlap has both real history and identical phase on splits/In/Out.
        let anchor = output_frame
            .saturating_sub(preroll)
            .div_euclid(self.phase_out);
        let anchor = if output_frame >= 0 {
            anchor.max(0)
        } else {
            anchor
        };
        self.input_frame = anchor
            .checked_mul(self.phase_in)
            .ok_or(AudioError::SizeOverflow)?;
        self.engine.reset();
        self.output.pending = 0..0;
        self.discard = output_frame
            .checked_sub(
                anchor
                    .checked_mul(self.phase_out)
                    .ok_or(AudioError::SizeOverflow)?,
            )
            .and_then(|offset| offset.checked_add(delay))
            .ok_or(AudioError::SizeOverflow)?;
        Ok(())
    }

    fn read_planar(
        &mut self,
        max_frames: usize,
        fill_input: &mut FillInput<'_>,
    ) -> Result<(&[f32], &[f32]), AudioError> {
        while self.output.pending.is_empty() {
            self.process(fill_input)?;
        }
        Ok(self.output.take(max_frames))
    }

    fn process(&mut self, fill_input: &mut FillInput<'_>) -> Result<(), AudioError> {
        let needed = self.engine.input_frames_next();
        let channels = self.input.len();
        fill_input(self.input_frame, &mut self.input, needed)?;
        self.input_frame = self
            .input_frame
            .checked_add(needed as i64)
            .ok_or(AudioError::SizeOverflow)?;
        let input = SequentialSliceOfVecs::new(&self.input, channels, needed)
            .map_err(|_| AudioError::InvalidPcm("invalid resampler input dimensions"))?;
        let capacity = self.output.planes[0].len();
        let mut output =
            SequentialSliceOfVecs::new_mut(&mut self.output.planes, channels, capacity)
                .map_err(|_| AudioError::InvalidPcm("invalid resampler output dimensions"))?;
        let (consumed, produced) = self.engine.process_into_buffer(&input, &mut output, None)?;
        if consumed != needed || produced == 0 || produced > capacity {
            return Err(AudioError::InvalidPcm(
                "resampler made no output progress or returned invalid dimensions",
            ));
        }
        let discard = self.discard.min(produced as i64);
        self.discard -= discard;
        self.output.pending = discard as usize..produced;
        Ok(())
    }
}

/// Absolute-phase sinc for ratios that would require huge FFTs. Use Rubato's
/// coefficient bank and SIMD dot products, but address it with exact rational
/// phase: the streaming Async interface has no way to set a fractional origin.
struct SincPlan {
    kernel: Box<dyn SincInterpolator<f32>>,
    input: Vec<Vec<f32>>,
    output: PlanarOutput,
    source_rate: i64,
    target_rate: i64,
    frame: i64,
}

impl SincPlan {
    fn new(source: u64, target: u64, channels: usize) -> Result<Self, AudioError> {
        let src = u128::from(source);
        let dst = u128::from(target);
        // A downsampling filter needs more input taps for the same output
        // bandwidth. The cap still keeps memory bounded for extreme rates.
        let taps = (SINC_MIN_TAPS as u128 * src)
            .div_ceil(dst)
            .clamp(SINC_MIN_TAPS as u128, SINC_MAX_TAPS as u128);
        let taps = usize::try_from(taps).map_err(|_| AudioError::SizeOverflow)?;
        let taps = taps.next_multiple_of(8);
        let kernel = make_interpolator(
            taps,
            target as f64 / source as f64,
            None,
            SINC_PHASES,
            WindowFunction::BlackmanHarris2,
        );
        let capacity = usize::try_from((SINC_OUTPUT_BLOCK as u128 * src).div_ceil(dst))
            .map_err(|_| AudioError::SizeOverflow)?
            .checked_add(kernel.nbr_points())
            .and_then(|value| value.checked_add(2))
            .ok_or(AudioError::SizeOverflow)?;
        Ok(Self {
            kernel: Box::new(kernel),
            input: buffers(channels, capacity)?,
            output: PlanarOutput::new(channels, SINC_OUTPUT_BLOCK)?,
            source_rate: i64::try_from(source).map_err(|_| AudioError::SizeOverflow)?,
            target_rate: i64::try_from(target).map_err(|_| AudioError::SizeOverflow)?,
            frame: 0,
        })
    }

    fn reset_at(&mut self, output_frame: i64) {
        self.frame = output_frame;
        self.output.pending = 0..0;
    }

    fn read_planar(
        &mut self,
        max_frames: usize,
        fill_input: &mut FillInput<'_>,
    ) -> Result<(&[f32], &[f32]), AudioError> {
        if self.output.pending.is_empty() {
            self.process(fill_input)?;
        }
        Ok(self.output.take(max_frames))
    }

    fn process(&mut self, fill_input: &mut FillInput<'_>) -> Result<(), AudioError> {
        let denominator = i128::from(self.target_rate);
        let position = i128::from(self.frame) * i128::from(self.source_rate);
        let input_centre = i64::try_from(position.div_euclid(denominator))
            .map_err(|_| AudioError::SizeOverflow)?;
        let mut remainder = position.rem_euclid(denominator);
        let taps = self.kernel.nbr_points();
        let first = input_centre
            .checked_sub(i64::try_from(taps / 2).map_err(|_| AudioError::SizeOverflow)?)
            .ok_or(AudioError::SizeOverflow)?;
        let last = (remainder
            + i128::from(SINC_OUTPUT_BLOCK as i64 - 1) * i128::from(self.source_rate))
            / denominator;
        let count = usize::try_from(last)
            .map_err(|_| AudioError::SizeOverflow)?
            .checked_add(taps)
            .and_then(|value| value.checked_add(1))
            .ok_or(AudioError::SizeOverflow)?;
        fill_input(first, &mut self.input, count)?;

        let mut centre_offset = 0usize;
        let phases = self.kernel.get_sincs();
        for frame in 0..SINC_OUTPUT_BLOCK {
            let fraction = remainder * i128::from(SINC_PHASES as i64);
            let phase =
                usize::try_from(fraction / denominator).map_err(|_| AudioError::SizeOverflow)?;
            let weight = (fraction % denominator) as f32 / self.target_rate as f32;
            // Rubato's final table row is centred at N/2; after it we shift
            // the input by one sample and continue at the first fractional row.
            let (low_offset, low_phase) = if phase == 0 {
                (centre_offset, SINC_PHASES - 1)
            } else {
                (centre_offset + 1, phase - 1)
            };
            for (src, dst) in self.input.iter().zip(&mut self.output.planes) {
                let low = self
                    .kernel
                    .get_sinc_dot_product(src, low_offset, &phases[low_phase]);
                dst[frame] = if weight == 0.0 {
                    low
                } else {
                    let high =
                        self.kernel
                            .get_sinc_dot_product(src, centre_offset + 1, &phases[phase]);
                    low * (1.0 - weight) + high * weight
                };
            }
            remainder += i128::from(self.source_rate);
            let advance =
                usize::try_from(remainder / denominator).map_err(|_| AudioError::SizeOverflow)?;
            centre_offset = centre_offset
                .checked_add(advance)
                .ok_or(AudioError::SizeOverflow)?;
            remainder %= denominator;
        }
        self.frame = self
            .frame
            .checked_add(SINC_OUTPUT_BLOCK as i64)
            .ok_or(AudioError::SizeOverflow)?;
        self.output.pending = 0..SINC_OUTPUT_BLOCK;
        Ok(())
    }
}

fn buffers(channels: usize, frames: usize) -> Result<Vec<Vec<f32>>, AudioError> {
    (0..channels).map(|_| silent_samples(frames)).collect()
}

pub(crate) const CLIP_SPEED_GRID_FEATURE: &str =
    "clip speed outside the representable audio rate grid";
pub(crate) const CLIP_SPEED_RATIO_FEATURE: &str =
    "clip speed and audio rate ratio outside the 128x resampler range";

/// A clip's scalar speed on an exact rational sample lattice. A millionth
/// resolves decimal project speed settings without cumulative float drift.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClipRate {
    pub(crate) num: u32,
    pub(crate) den: u32,
}

impl ClipRate {
    pub(crate) const UNITY: Self = Self { num: 1, den: 1 };

    pub(crate) fn from_speed(speed: f64) -> Option<Self> {
        const STEPS: u32 = 1_000_000;
        let steps = (speed * f64::from(STEPS)).round();
        if !(1.0..=f64::from(u32::MAX)).contains(&steps) {
            return None;
        }
        Self::from_ratio(steps as u32, STEPS)
    }

    pub(crate) fn from_ratio(num: u32, den: u32) -> Option<Self> {
        if num == 0 || den == 0 {
            return None;
        }
        let divisor = u32::try_from(gcd(u64::from(num), u64::from(den))).ok()?;
        Some(Self {
            num: num / divisor,
            den: den / divisor,
        })
    }

    pub(crate) fn fits_rates(self, source_rate: u32, target_rate: u32) -> bool {
        let source = u128::from(source_rate) * u128::from(self.num);
        let target = u128::from(target_rate) * u128::from(self.den);
        let slower = source.min(target);
        slower != 0 && source.max(target) <= slower * u128::from(MAX_RATE_RATIO)
    }
}

pub(crate) fn media_output_frame(
    source_in: i64,
    timeline_start: i64,
    target_rate: u32,
    timeline_frame: i64,
    rate: ClipRate,
) -> Result<i64, AudioError> {
    let n = i128::from(rate.num);
    let offset = (i128::from(source_in) * i128::from(rate.den) - i128::from(timeline_start) * n)
        * i128::from(target_rate);
    i64::try_from(i128::from(timeline_frame) + round_i128(offset, 1_000_000 * n))
        .map_err(|_| AudioError::SizeOverflow)
}

fn gcd(mut left: u64, mut right: u64) -> u64 {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left
}

#[cfg(test)]
mod tests {
    use super::{ClipRate, VoiceResampler};
    use crate::AudioError;

    #[test]
    fn rejects_rates_whose_filter_would_span_multiple_pcm_windows() {
        assert!(matches!(
            VoiceResampler::new_scaled(383, 48_000, 1, 1, 1),
            Err(AudioError::ResampleRates {
                source_rate: 383,
                target_rate: 48_000
            })
        ));
    }

    #[test]
    fn scaled_rates_reduce_before_conversion() -> Result<(), AudioError> {
        let mut plan = VoiceResampler::new_scaled(48_000, 48_000, 8_192, 1_024, 2)?;
        assert!(plan.matches(48_000, 2, ClipRate { num: 8, den: 1 }));
        assert_eq!(
            ClipRate::from_ratio(8_192, 1_024),
            Some(ClipRate { num: 8, den: 1 })
        );
        let (left, right) = plan.read_planar(16, |_, planes, frames| {
            planes[0][..frames].fill(0.25);
            planes[1][..frames].fill(0.25);
            Ok(())
        })?;
        assert_eq!(left.len(), 16);
        assert!(left.iter().all(|sample| sample.is_finite()));
        assert_eq!(right.len(), 16);
        assert!(matches!(
            VoiceResampler::new_scaled(48_000, 48_000, u32::MAX, 1, 2),
            Err(AudioError::ResampleRates { .. })
        ));
        Ok(())
    }

    #[test]
    fn sinc_plan_handles_hour_long_output_frames() -> Result<(), AudioError> {
        let mut plan = VoiceResampler::new_scaled(44_099, 48_000, 1_234_567, 1_000_000, 1)?;
        plan.reset_at(3_600 * 48_000)?;
        let (left, right) = plan.read_planar(16, |start, planes, frames| {
            assert!(start > 0);
            planes[0][..frames].fill(0.25);
            Ok(())
        })?;
        assert_eq!(left.len(), 16);
        assert!(left.iter().all(|sample| sample.is_finite()));
        assert_eq!(right.len(), 16);
        Ok(())
    }

    #[test]
    fn coprime_start_reads_near_input_position_not_the_previous_second() -> Result<(), AudioError> {
        let mut plan = VoiceResampler::new_scaled(44_099, 48_000, 1, 1, 1)?;
        plan.reset_at(47_999)?;
        let mut reads = 0;
        let (left, right) = plan.read_planar(16, |start, planes, frames| {
            reads += 1;
            assert!((43_000..44_100).contains(&start), "read started at {start}");
            assert!(frames < 1_000, "cold start requested {frames} input frames");
            planes[0][..frames].fill(0.25);
            Ok(())
        })?;
        assert_eq!(reads, 1);
        assert_eq!(left, right);
        assert!(left.iter().all(|&sample| (sample - 0.25).abs() < 1e-4));
        Ok(())
    }
}
