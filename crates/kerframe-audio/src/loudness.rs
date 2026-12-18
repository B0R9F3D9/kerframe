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

    pub(crate) fn integrated(rate: u32) -> Result<Self, AudioError> {
        Ok(Self {
            meter: EbuR128::new(2, rate, Mode::I)?,
            rate,
            frames: 0,
            detailed: false,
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
    Disk(BufWriter<File>),
}

enum ReadStore {
    Memory(std::vec::IntoIter<[f32; 2]>),
    Disk(BufReader<File>),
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
            Ok(Self::Disk(BufWriter::new(tempfile::tempfile_in(
                &options.temp_dir,
            )?)))
        }
    }

    fn push(&mut self, left: &[f32], right: &[f32]) -> Result<(), AudioError> {
        if left.len() != right.len() {
            return Err(AudioError::UnequalOutputPlanes);
        }
        match self {
            Self::Memory(data) => data.extend(left.iter().zip(right).map(|(&l, &r)| [l, r])),
            Self::Disk(writer) => {
                let mut bytes = [0; BLOCK * BYTES_PER_FRAME];
                for (l_chunk, r_chunk) in left.chunks(BLOCK).zip(right.chunks(BLOCK)) {
                    let frames = l_chunk.len().min(r_chunk.len());
                    for (chunk, (&l, &r)) in bytes
                        .as_chunks_mut::<BYTES_PER_FRAME>()
                        .0
                        .iter_mut()
                        .zip(l_chunk[..frames].iter().zip(&r_chunk[..frames]))
                    {
                        chunk[..4].copy_from_slice(&l.to_le_bytes());
                        chunk[4..].copy_from_slice(&r.to_le_bytes());
                    }
                    writer.write_all(&bytes[..frames * BYTES_PER_FRAME])?;
                }
            }
        }
        Ok(())
    }

    fn rewind(self) -> Result<ReadStore, AudioError> {
        Ok(match self {
            Self::Memory(data) => ReadStore::Memory(data.into_iter()),
            Self::Disk(file) => {
                let mut file = file
                    .into_inner()
                    .map_err(std::io::IntoInnerError::into_error)?;
                file.rewind()?;
                ReadStore::Disk(BufReader::new(file))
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
            Self::Disk(file) => {
                let mut bytes = [0; BLOCK * BYTES_PER_FRAME];
                for chunk in buffer.chunks_mut(BLOCK) {
                    file.read_exact(&mut bytes[..chunk.len() * BYTES_PER_FRAME])?;
                    for (raw, out) in bytes.as_chunks::<BYTES_PER_FRAME>().0.iter().zip(chunk) {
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
        let mut meter = LoudnessMeter::integrated(rate)?;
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
        let measured = meter.reading()?;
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
        matches!(self.source, ReadStore::Disk(_))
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
        let mut buffer = [[0.0; 2]; BLOCK];
        let mut produced = 0;
        while produced < left.len() {
            let count = self.skip.saturating_add(left.len() - produced).min(BLOCK);
            let available =
                count.min(usize::try_from(self.frames - self.consumed).unwrap_or(usize::MAX));
            self.source.read(&mut buffer[..available])?;
            self.consumed += available as i64;
            buffer[available..count].fill([0.0; 2]);
            for &input in &buffer[..count] {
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
