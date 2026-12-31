//! Worker-side EBU R128 metering and streaming two-pass normalization.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::PathBuf;

use ebur128::{EbuR128, Mode};
use kerframe_core::Project;

use crate::fx::{TruePeakLimiter, db_gain};
use crate::{AudioError, AudioSourceProvider, OfflineMixer, finite};

const BLOCK: usize = 4096;
const BYTES_PER_FRAME: usize = 2 * size_of::<f32>();
const DEFAULT_MEMORY_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LoudnessReading {
    pub momentary_lufs: Option<f64>,
    pub short_term_lufs: Option<f64>,
    pub integrated_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
}

pub struct LoudnessMeter {
    meter: EbuR128,
    rate: u32,
    frames: u64,
    detailed: bool,
}

impl LoudnessMeter {
    pub fn new(rate: u32) -> Result<Self, AudioError> {
        Ok(Self {
            meter: EbuR128::new(2, rate, Mode::M | Mode::S | Mode::I | Mode::TRUE_PEAK)?,
            rate,
            frames: 0,
            detailed: true,
        })
    }

    pub fn push(&mut self, left: &[f32], right: &[f32]) -> Result<(), AudioError> {
        if left.len() != right.len() {
            return Err(AudioError::UnequalOutputPlanes);
        }
        // Public callers can provide invalid PCM. Never poison gating/statistics.
        if left.iter().chain(right).all(|value| value.is_finite()) {
            self.meter.add_frames_planar_f32(&[left, right])?;
        } else {
            let mut l = [0.0; BLOCK];
            let mut r = [0.0; BLOCK];
            for (a, b) in left.chunks(BLOCK).zip(right.chunks(BLOCK)) {
                for (i, (&x, &y)) in a.iter().zip(b).enumerate() {
                    l[i] = finite(x);
                    r[i] = finite(y);
                }
                self.meter
                    .add_frames_planar_f32(&[&l[..a.len()], &r[..b.len()]])?;
            }
        }
        self.frames = self.frames.saturating_add(left.len() as u64);
        Ok(())
    }

    pub fn reading(&self) -> Result<LoudnessReading, AudioError> {
        let value = |x: f64| x.is_finite().then_some(x);
        if !self.detailed {
            return Ok(LoudnessReading {
                momentary_lufs: None,
                short_term_lufs: None,
                integrated_lufs: value(self.meter.loudness_global()?),
                true_peak_dbtp: None,
            });
        }
        let peak = self.meter.true_peak(0)?.max(self.meter.true_peak(1)?);
        let momentary_frames = (u64::from(self.rate) * 2).div_ceil(5);
        let short_frames = 3 * u64::from(self.rate);
        Ok(LoudnessReading {
            momentary_lufs: if self.frames >= momentary_frames {
                value(self.meter.loudness_momentary()?)
            } else {
                None
            },
            short_term_lufs: if self.frames >= short_frames {
                value(self.meter.loudness_shortterm()?)
            } else {
                None
            },
            integrated_lufs: value(self.meter.loudness_global()?),
            true_peak_dbtp: value(20.0 * peak.log10()),
        })
    }
}

const ABSOLUTE_GATE_ENERGY: f64 = 0.000000117246530458229809506033624374;

/// Sequential BS.1770 pass used by offline Pass 1. It keeps the K-weighting
/// biquad state per channel, aggregates 100 ms chunk energies, and evaluates
/// 400 ms gated blocks from the sliding four-chunk sum and the relative gate.
struct Pass1Meter {
    chunk_frames: usize,
    pending_frames: usize,
    coefficients: [f64; 9],
    state: [[f64; 4]; 2],
    chunk_energy: f64,
    recent_energies: [f64; 4],
    chunks: u64,
    blocks: Vec<f64>,
}

impl Pass1Meter {
    fn new(rate: u32) -> Result<Self, AudioError> {
        if rate == 0 {
            return Err(AudioError::InvalidPcm("invalid loudness sample rate"));
        }
        let (b, a) = bs1770_coefficients(f64::from(rate));
        let coefficients = [b[0], b[1], b[2], b[3], b[4], a[1], a[2], a[3], a[4]];
        let chunk_frames = (rate as usize).saturating_add(5) / 10;
        if chunk_frames == 0 {
            return Err(AudioError::InvalidPcm("invalid loudness block size"));
        }
        Ok(Self {
            chunk_frames,
            pending_frames: 0,
            coefficients,
            state: [[0.0; 4]; 2],
            chunk_energy: 0.0,
            recent_energies: [0.0; 4],
            chunks: 0,
            blocks: Vec::new(),
        })
    }

    fn push(&mut self, left: &[f32], right: &[f32]) -> Result<(), AudioError> {
        if left.len() != right.len() {
            return Err(AudioError::UnequalOutputPlanes);
        }
        let [b0, b1, b2, b3, b4, a1, a2, a3, a4] = self.coefficients;
        let mut offset = 0usize;
        let total = left.len();
        while offset < total {
            let remaining = self.chunk_frames - self.pending_frames;
            let count = remaining.min(total - offset);
            let [mut s1l, mut s2l, mut s3l, mut s4l] = self.state[0];
            let [mut s1r, mut s2r, mut s3r, mut s4r] = self.state[1];
            let mut energy = 0.0f64;
            let end = offset + count;
            for (&l, &r) in left[offset..end].iter().zip(&right[offset..end]) {
                let (l, r) = (f64::from(l), f64::from(r));
                let x_l = l - a1 * s1l - a2 * s2l - a3 * s3l - a4 * s4l;
                let y_l = b0 * x_l + b1 * s1l + b2 * s2l + b3 * s3l + b4 * s4l;
                s4l = s3l;
                s3l = s2l;
                s2l = s1l;
                s1l = x_l;

                let x_r = r - a1 * s1r - a2 * s2r - a3 * s3r - a4 * s4r;
                let y_r = b0 * x_r + b1 * s1r + b2 * s2r + b3 * s3r + b4 * s4r;
                s4r = s3r;
                s3r = s2r;
                s2r = s1r;
                s1r = x_r;

                energy += y_l * y_l + y_r * y_r;
            }
            self.state = [[s1l, s2l, s3l, s4l], [s1r, s2r, s3r, s4r]];
            self.chunk_energy += energy;
            self.pending_frames += count;
            offset = end;
            if self.pending_frames == self.chunk_frames {
                let slot = (self.chunks % 4) as usize;
                self.recent_energies[slot] = self.chunk_energy;
                self.chunks = self.chunks.saturating_add(1);
                if self.chunks >= 4 {
                    let block_energy =
                        self.recent_energies.iter().sum::<f64>() / (self.chunk_frames * 4) as f64;
                    if block_energy >= ABSOLUTE_GATE_ENERGY {
                        self.blocks.push(block_energy);
                    }
                }
                self.pending_frames = 0;
                self.chunk_energy = 0.0;
            }
        }
        Ok(())
    }

    fn reading(&self) -> LoudnessReading {
        let count = self.blocks.len();
        let mut integrated = f64::NEG_INFINITY;
        if count > 0 {
            let mean = self.blocks.iter().sum::<f64>() / count as f64;
            let relative_gate = mean * 0.1;
            let mut gated_sum = 0.0;
            let mut gated_count = 0usize;
            for &energy in &self.blocks {
                if energy >= relative_gate {
                    gated_sum += energy;
                    gated_count += 1;
                }
            }
            if gated_count > 0 {
                integrated = 10.0 * (gated_sum / gated_count as f64).log10() - 0.691;
            }
        }
        LoudnessReading {
            momentary_lufs: None,
            short_term_lufs: None,
            integrated_lufs: integrated.is_finite().then_some(integrated),
            true_peak_dbtp: None,
        }
    }
}

fn bs1770_coefficients(rate: f64) -> ([f64; 5], [f64; 5]) {
    let f0 = 1_681.974_450_955_533;
    let gain = 3.999_843_853_973_347;
    let q = 0.707_175_236_955_419_6;
    let k = (std::f64::consts::PI * f0 / rate).tan();
    let vh = 10.0_f64.powf(gain / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let mut pb = [0.0; 3];
    let mut pa = [1.0, 0.0, 0.0];
    let rb = [1.0, -2.0, 1.0];
    let mut ra = [1.0, 0.0, 0.0];
    let a0 = 1.0 + k / q + k * k;
    pb[0] = (vh + vb * k / q + k * k) / a0;
    pb[1] = 2.0 * (k * k - vh) / a0;
    pb[2] = (vh - vb * k / q + k * k) / a0;
    pa[1] = 2.0 * (k * k - 1.0) / a0;
    pa[2] = (1.0 - k / q + k * k) / a0;

    let f0 = 38.135_470_876_024_44;
    let q = 0.500_327_037_323_877_3;
    let k = (std::f64::consts::PI * f0 / rate).tan();
    ra[1] = 2.0 * (k * k - 1.0) / (1.0 + k / q + k * k);
    ra[2] = (1.0 - k / q + k * k) / (1.0 + k / q + k * k);
    (
        [
            pb[0] * rb[0],
            pb[0] * rb[1] + pb[1] * rb[0],
            pb[0] * rb[2] + pb[1] * rb[1] + pb[2] * rb[0],
            pb[1] * rb[2] + pb[2] * rb[1],
            pb[2] * rb[2],
        ],
        [
            pa[0] * ra[0],
            pa[0] * ra[1] + pa[1] * ra[0],
            pa[0] * ra[2] + pa[1] * ra[1] + pa[2] * ra[0],
            pa[1] * ra[2] + pa[2] * ra[1],
            pa[2] * ra[2],
        ],
    )
}

/// Pass 1 uses the supplied cache directory only if the stereo PCM exceeds
/// the RAM threshold; temporary files are unlinked/deleted on drop.
#[derive(Clone, Debug)]
pub struct NormalizationOptions {
    pub target_lufs: f32,
    pub ceiling_dbtp: f32,
    pub memory_bytes: usize,
    pub temp_dir: PathBuf,
}

impl Default for NormalizationOptions {
    fn default() -> Self {
        Self {
            target_lufs: -14.0,
            ceiling_dbtp: -1.0,
            memory_bytes: DEFAULT_MEMORY_BYTES,
            temp_dir: std::env::temp_dir(),
        }
    }
}

enum WriteStore {
    Memory(Vec<[f32; 2]>),
    Disk {
        writer: BufWriter<File>,
        scratch: Vec<u8>,
    },
}

enum ReadStore {
    Memory(std::vec::IntoIter<[f32; 2]>),
    Disk {
        reader: BufReader<File>,
        scratch: Vec<u8>,
    },
}

impl WriteStore {
    fn new(total_frames: i64, options: &NormalizationOptions) -> Result<Self, AudioError> {
        let bytes = u64::try_from(total_frames)
            .map_err(|_| AudioError::SizeOverflow)?
            .checked_mul(BYTES_PER_FRAME as u64)
            .ok_or(AudioError::SizeOverflow)?;
        if bytes < options.memory_bytes as u64 {
            let frames = usize::try_from(total_frames).map_err(|_| AudioError::SizeOverflow)?;
            let mut frames_store = Vec::new();
            frames_store.try_reserve_exact(frames)?;
            Ok(Self::Memory(frames_store))
        } else {
            Ok(Self::Disk {
                writer: BufWriter::new(tempfile::tempfile_in(&options.temp_dir)?),
                scratch: vec![0u8; BLOCK * BYTES_PER_FRAME],
            })
        }
    }

    fn push(&mut self, left: &[f32], right: &[f32]) -> Result<(), AudioError> {
        if left.len() != right.len() {
            return Err(AudioError::UnequalOutputPlanes);
        }
        match self {
            Self::Memory(data) => data.extend(left.iter().zip(right).map(|(&l, &r)| [l, r])),
            Self::Disk { writer, scratch } => {
                for (l_chunk, r_chunk) in left.chunks(BLOCK).zip(right.chunks(BLOCK)) {
                    let frames = l_chunk.len().min(r_chunk.len());
                    for (chunk, (&l, &r)) in scratch
                        .as_chunks_mut::<BYTES_PER_FRAME>()
                        .0
                        .iter_mut()
                        .zip(l_chunk[..frames].iter().zip(&r_chunk[..frames]))
                    {
                        chunk[..4].copy_from_slice(&l.to_le_bytes());
                        chunk[4..].copy_from_slice(&r.to_le_bytes());
                    }
                    writer.write_all(&scratch[..frames * BYTES_PER_FRAME])?;
                }
            }
        }
        Ok(())
    }

    fn rewind(self) -> Result<ReadStore, AudioError> {
        Ok(match self {
            Self::Memory(data) => ReadStore::Memory(data.into_iter()),
            Self::Disk { writer, scratch } => {
                let mut file = writer
                    .into_inner()
                    .map_err(std::io::IntoInnerError::into_error)?;
                file.rewind()?;
                ReadStore::Disk {
                    reader: BufReader::new(file),
                    scratch,
                }
            }
        })
    }
}

impl ReadStore {
    fn read(&mut self, buffer: &mut [[f32; 2]]) -> Result<(), AudioError> {
        match self {
            Self::Memory(frames) => {
                for frame in buffer {
                    *frame = frames
                        .next()
                        .ok_or(AudioError::InvalidPcm("truncated premaster PCM"))?;
                }
            }
            Self::Disk { reader, scratch } => {
                for chunk in buffer.chunks_mut(BLOCK) {
                    reader.read_exact(&mut scratch[..chunk.len() * BYTES_PER_FRAME])?;
                    for (raw, out) in scratch.as_chunks::<BYTES_PER_FRAME>().0.iter().zip(chunk) {
                        let [a, b, c, d, e, f, g, h] = *raw;
                        *out = [
                            f32::from_le_bytes([a, b, c, d]),
                            f32::from_le_bytes([e, f, g, h]),
                        ];
                    }
                }
            }
        }
        Ok(())
    }
}

/// Exact-length Pass 2. Reads saved premaster PCM; neither the decoder nor
/// track DSP is invoked again. The caller can feed each returned plane to an
/// audio encoder independently of the size of the first-pass blocks.
pub struct NormalizedAudio {
    source: ReadStore,
    limiter: TruePeakLimiter,
    frames: i64,
    consumed: i64,
    remaining: i64,
    skip: usize,
    gain_db: f32,
    gain: f32,
    measured: LoudnessReading,
    scratch: Vec<[f32; 2]>,
    failed: bool,
}

impl NormalizedAudio {
    pub fn prepare(
        project: &Project,
        source: impl AudioSourceProvider,
        start_sample: i64,
        end_sample: i64,
        options: &NormalizationOptions,
    ) -> Result<Self, AudioError> {
        Self::prepare_cancellable(project, source, start_sample, end_sample, options, || false)
    }

    /// Like `prepare`, but observes cancellation before each bounded input block.
    pub fn prepare_cancellable(
        project: &Project,
        source: impl AudioSourceProvider,
        start_sample: i64,
        end_sample: i64,
        options: &NormalizationOptions,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Self, AudioError> {
        if !(-70.0..=0.0).contains(&options.target_lufs)
            || !(-40.0..=0.0).contains(&options.ceiling_dbtp)
        {
            return Err(AudioError::InvalidPcm(
                "invalid target loudness or true peak ceiling",
            ));
        }
        let mut mixer = OfflineMixer::premaster_range(project, source, start_sample, end_sample)?;
        let rate = project.canvas.sample_rate;
        let mut meter = Pass1Meter::new(rate)?;
        let mut store = WriteStore::new(mixer.total_frames(), options)?;
        let mut left = [0.0; BLOCK];
        let mut right = [0.0; BLOCK];
        loop {
            if cancelled() {
                return Err(AudioError::Cancelled);
            }
            let frames = mixer.mix_into(&mut left, &mut right)?;
            if frames == 0 {
                break;
            }
            meter.push(&left[..frames], &right[..frames])?;
            store.push(&left[..frames], &right[..frames])?;
        }
        let measured = meter.reading();
        let gain_db = measured.integrated_lufs.map_or(0.0, |lufs| {
            (options.target_lufs - lufs as f32).clamp(-80.0, 80.0)
        });
        let ceiling = project
            .audio_master
            .true_peak_dbtp
            .map_or(options.ceiling_dbtp, |value| {
                value.min(options.ceiling_dbtp)
            });
        let limiter = TruePeakLimiter::new(rate, ceiling, 5, 80.0)?;
        Ok(Self {
            source: store.rewind()?,
            skip: limiter.latency_samples(),
            limiter,
            frames: mixer.total_frames(),
            consumed: 0,
            remaining: mixer.total_frames(),
            gain_db,
            gain: db_gain(gain_db),
            measured,
            scratch: vec![[0.0; 2]; BLOCK],
            failed: false,
        })
    }

    #[must_use]
    pub const fn measurement(&self) -> LoudnessReading {
        self.measured
    }

    #[must_use]
    pub const fn gain_db(&self) -> f32 {
        self.gain_db
    }

    #[must_use]
    pub const fn is_spilled(&self) -> bool {
        matches!(self.source, ReadStore::Disk { .. })
    }

    #[must_use]
    pub const fn total_frames(&self) -> i64 {
        self.frames
    }

    pub fn read_into(&mut self, left: &mut [f32], right: &mut [f32]) -> Result<usize, AudioError> {
        if self.failed {
            return Err(AudioError::MixerFailed);
        }
        if left.len() != right.len() {
            return Err(AudioError::UnequalOutputPlanes);
        }
        let count = left
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        if count == 0 {
            return Ok(0);
        }
        if let Err(error) = self.render(&mut left[..count], &mut right[..count]) {
            self.failed = true;
            return Err(error);
        }
        self.remaining -= count as i64;
        Ok(count)
    }

    fn render(&mut self, left: &mut [f32], right: &mut [f32]) -> Result<(), AudioError> {
        let mut produced = 0;
        while produced < left.len() {
            let count = self.skip.saturating_add(left.len() - produced).min(BLOCK);
            let available =
                count.min(usize::try_from(self.frames - self.consumed).unwrap_or(usize::MAX));
            self.source.read(&mut self.scratch[..available])?;
            self.consumed += available as i64;
            self.scratch[available..count].fill([0.0; 2]);
            for &input in &self.scratch[..count] {
                let [l, r] = self
                    .limiter
                    .process(input.map(|x| (x * self.gain).clamp(-f32::MAX, f32::MAX)));
                if self.skip == 0 {
                    left[produced] = l;
                    right[produced] = r;
                    produced += 1;
                } else {
                    self.skip -= 1;
                }
            }
        }
        Ok(())
    }
}

/// Linear gain from the absolute sample peak across all channels.
pub fn normalize_peak_gain(peak: f32, target_dbfs: f32) -> f32 {
    if !peak.is_finite() || peak <= 0.0 || !target_dbfs.is_finite() {
        return 1.0;
    }

    (10_f32.powf(target_dbfs / 20.0) / peak).min(f32::MAX)
}

#[cfg(test)]
mod tests {
    use super::{LoudnessMeter, Pass1Meter};
    use crate::AudioError;

    #[test]
    fn peak_gain_ignores_silence_and_targets_absolute_dbfs() {
        assert_eq!(super::normalize_peak_gain(0.0, -3.0), 1.0);
        assert_eq!(super::normalize_peak_gain(f32::NAN, -3.0), 1.0);
        assert!((super::normalize_peak_gain(0.5, -3.0) - 1.4158915).abs() < 1e-6);
    }

    fn deterministic_blocks(rate: u32, frames: usize) -> (Vec<f32>, Vec<f32>) {
        let mut left = Vec::with_capacity(frames);
        let mut right = Vec::with_capacity(frames);
        let mut state = 0x1234_5678u32;
        for frame in 0..frames {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (state >> 8) as f32 / 16_777_216.0 - 0.5;
            let t = frame as f32 / rate as f32;
            let tone = (std::f32::consts::TAU * 220.0 * t).sin() * 0.08;
            left.push(tone * 0.6 + noise * 0.015);
            right.push(tone * 0.4 - noise * 0.018);
        }
        (left, right)
    }

    #[test]
    fn pass1_block_meter_matches_ebur128_integrated() -> Result<(), AudioError> {
        for rate in [44_100u32, 48_000, 96_000] {
            let frames = rate as usize * 3;
            let (left, right) = deterministic_blocks(rate, frames);
            let mut pass1 = Pass1Meter::new(rate)?;
            let mut reference = LoudnessMeter::new(rate)?;
            for start in (0..frames).step_by(1_337) {
                let end = (start + 1_337).min(frames);
                pass1.push(&left[start..end], &right[start..end])?;
                reference.push(&left[start..end], &right[start..end])?;
            }
            let fast = pass1.reading().integrated_lufs;
            let reference = reference.reading()?.integrated_lufs;
            let (Some(fast), Some(reference)) = (fast, reference) else {
                return Err(AudioError::InvalidPcm("missing integrated loudness"));
            };
            assert!(
                (fast - reference).abs() < 0.01,
                "rate {rate}: pass1 {fast} vs ebur128 {reference}"
            );
        }
        Ok(())
    }
}
