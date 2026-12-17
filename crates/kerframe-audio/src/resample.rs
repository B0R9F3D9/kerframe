use std::ops::Range;

use kerframe_core::round_i128;
use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::sinc_interpolator::{SincInterpolator, make_interpolator};
use rubato::{Fft, FixedSync, Resampler, WindowFunction};

use crate::{AudioError, silent_samples};

const FFT_MIN_CHUNK: usize = 256;
const FFT_MAX_CHUNK: usize = 32_768;
const MAX_FFT_PERIOD: u32 = 1024;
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
        let faster = source_rate.max(target_rate);
        let slower = source_rate.min(target_rate);
        if slower < MIN_RATE
            || faster > MAX_RATE
            || u64::from(faster) > u64::from(slower) * MAX_RATE_RATIO
        {
            return Err(AudioError::ResampleRates {
                source_rate,
                target_rate,
            });
        }
        Self::new_ratio(source_rate, target_rate, channels)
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
        let source = u64::from(source_rate) * u64::from(speed_num);
        let target = u64::from(target_rate) * u64::from(speed_den);
        let slower = source.min(target);
        if slower == 0 || source.max(target) > slower * MAX_RATE_RATIO {
            return Err(AudioError::ResampleRates {
                source_rate,
                target_rate,
            });
        }
        let gcd = gcd64(source, target);
        let source = u32::try_from(source / gcd).map_err(|_| AudioError::SizeOverflow)?;
        let target = u32::try_from(target / gcd).map_err(|_| AudioError::SizeOverflow)?;
        Self::new_ratio(source, target, channels)
    }

    fn new_ratio(source_rate: u32, target_rate: u32, channels: usize) -> Result<Self, AudioError> {
        let divisor = gcd(source_rate, target_rate);
        let plan = if source_rate.max(target_rate) / divisor <= MAX_FFT_PERIOD {
            Plan::Fft(Box::new(FftPlan::new(
                source_rate,
                target_rate,
                divisor,
                channels,
            )?))
        } else {
            Plan::Sinc(SincPlan::new(source_rate, target_rate, channels)?)
        };
        Ok(Self {
            source_rate,
            channels,
            plan,
        })
    }

    pub(crate) fn matches(&self, source_rate: u32, channels: usize) -> bool {
        self.source_rate == source_rate && self.channels == channels
    }

    pub(crate) fn reset_at(&mut self, output_frame: i64) -> Result<(), AudioError> {
        match &mut self.plan {
            Plan::Fft(plan) => plan.reset_at(output_frame),
            Plan::Sinc(plan) => {
                plan.frame = output_frame;
                plan.output.pending = 0..0;
                Ok(())
            }
        }
    }

    pub(crate) fn read_planar(
        &mut self,
        max_frames: usize,
        mut fill_input: impl FnMut(i64, &mut [Vec<f32>], usize) -> Result<(), AudioError>,
    ) -> Result<(&[f32], &[f32]), AudioError> {
        let output = match &mut self.plan {
            Plan::Fft(plan) => {
                while plan.output.pending.is_empty() {
                    plan.process(&mut fill_input)?;
                }
                &mut plan.output
            }
            Plan::Sinc(plan) => {
                if plan.output.pending.is_empty() {
                    plan.process(&mut fill_input)?;
                }
                &mut plan.output
            }
        };
        Ok(output.take(max_frames))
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
    fn new(source: u32, target: u32, channels: usize) -> Result<Self, AudioError> {
        let src = source as usize;
        let dst = target as usize;
        // A downsampling filter needs more input taps for the same output
        // bandwidth. The cap still keeps memory bounded for extreme rates.
        let taps = (SINC_MIN_TAPS * src)
            .div_ceil(dst)
            .clamp(SINC_MIN_TAPS, SINC_MAX_TAPS)
            .next_multiple_of(8);
        let kernel = make_interpolator(
            taps,
            f64::from(target) / f64::from(source),
            None,
            SINC_PHASES,
            WindowFunction::BlackmanHarris2,
        );
        let capacity = (SINC_OUTPUT_BLOCK * src).div_ceil(dst) + kernel.nbr_points() + 2;
        Ok(Self {
            kernel: Box::new(kernel),
            input: buffers(channels, capacity)?,
            output: PlanarOutput::new(channels, SINC_OUTPUT_BLOCK)?,
            source_rate: i64::from(source),
            target_rate: i64::from(target),
            frame: 0,
        })
    }

    fn process(&mut self, fill_input: &mut FillInput<'_>) -> Result<(), AudioError> {
        let denominator = i128::from(self.target_rate);
        let position = i128::from(self.frame) * i128::from(self.source_rate);
        let input_centre = i64::try_from(position.div_euclid(denominator))
            .map_err(|_| AudioError::SizeOverflow)?;
        let mut remainder = position.rem_euclid(denominator) as i64;
        let taps = self.kernel.nbr_points();
        let first = input_centre
            .checked_sub((taps / 2) as i64)
            .ok_or(AudioError::SizeOverflow)?;
        let last =
            (remainder + (SINC_OUTPUT_BLOCK as i64 - 1) * self.source_rate) / self.target_rate;
        fill_input(first, &mut self.input, last as usize + taps + 1)?;

        let mut centre_offset = 0;
        let phases = self.kernel.get_sincs();
        for frame in 0..SINC_OUTPUT_BLOCK {
            let fraction = remainder * SINC_PHASES as i64;
            let phase = (fraction / self.target_rate) as usize;
            let weight = (fraction % self.target_rate) as f32 / self.target_rate as f32;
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
            remainder += self.source_rate;
            centre_offset += (remainder / self.target_rate) as usize;
            remainder %= self.target_rate;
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

pub(crate) fn media_output_frame(
    source_in: i64,
    timeline_start: i64,
    target_rate: u32,
    timeline_frame: i64,
) -> Result<i64, AudioError> {
    let offset = (i128::from(source_in) - i128::from(timeline_start)) * i128::from(target_rate);
    i64::try_from(i128::from(timeline_frame) + round_i128(offset, 1_000_000))
        .map_err(|_| AudioError::SizeOverflow)
}

fn gcd(mut left: u32, mut right: u32) -> u32 {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left
}

fn gcd64(mut left: u64, mut right: u64) -> u64 {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left
}

#[cfg(test)]
mod tests {
    use super::VoiceResampler;
    use crate::AudioError;

    #[test]
    fn rejects_rates_whose_filter_would_span_multiple_pcm_windows() {
        assert!(matches!(
            VoiceResampler::new(383, 48_000, 1),
            Err(AudioError::ResampleRates {
                source_rate: 383,
                target_rate: 48_000
            })
        ));
    }

    #[test]
    fn scaled_rates_reduce_before_conversion() -> Result<(), AudioError> {
        let mut plan = VoiceResampler::new_scaled(48_000, 48_000, 8_192, 1_024, 2)?;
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
    fn coprime_start_reads_near_input_position_not_the_previous_second() -> Result<(), AudioError> {
        let mut plan = VoiceResampler::new(44_099, 48_000, 1)?;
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
