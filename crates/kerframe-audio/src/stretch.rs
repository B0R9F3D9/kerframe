//! A seeded Signalsmith analysis/synthesis lane. Input sampling runs at the
//! project rate and its time ratio comes from an integer lattice, not FFT bins.

use std::ops::Range;

use audio_stretch::AudioStretch;
use kerframe_core::round_i128;

use crate::resample::ClipRate;
use crate::{AudioError, silent_samples};

const BLOCK: usize = 512;

pub(crate) struct PitchPlan {
    processor: AudioStretch<f32>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    speed: ClipRate,
    input_position: i128,
    output_position: i128,
    source_preroll: i64,
    discard: usize,
    pending: Range<usize>,
}

impl PitchPlan {
    pub(crate) fn new(
        channels: usize,
        sample_rate: u32,
        speed: ClipRate,
    ) -> Result<Self, AudioError> {
        let n = usize::try_from(speed.num).map_err(|_| AudioError::SizeOverflow)?;
        let d = usize::try_from(speed.den).map_err(|_| AudioError::SizeOverflow)?;
        let ratio = f64::from(speed.num) / f64::from(speed.den);
        if !(0.125..=8.0).contains(&ratio) {
            return Err(AudioError::InvalidPcm(
                "pitch-preserving speed must be from 0.125× to 8×",
            ));
        }
        let mut processor = AudioStretch::<f32>::with_seed(0x4b46);
        processor.preset_default(channels, sample_rate as f32, false);
        let source_preroll = processor.seek_length();
        let discard = (source_preroll + processor.input_latency())
            .checked_mul(d)
            .ok_or(AudioError::SizeOverflow)?
            .div_ceil(n)
            + processor.output_latency();
        let planes = |frames| -> Result<Vec<_>, AudioError> {
            (0..channels).map(|_| silent_samples(frames)).collect()
        };
        let maximum_input = BLOCK
            .checked_mul(n)
            .ok_or(AudioError::SizeOverflow)?
            .div_ceil(d);
        Ok(Self {
            processor,
            input: planes(maximum_input)?,
            output: planes(BLOCK)?,
            speed,
            input_position: 0,
            output_position: 0,
            source_preroll: source_preroll as i64,
            discard,
            pending: 0..0,
        })
    }

    pub(crate) const fn source_preroll(&self) -> i64 {
        self.source_preroll
    }

    pub(crate) fn prepare(
        &mut self,
        mut fill: impl FnMut(&mut [Vec<f32>], usize) -> Result<(), AudioError>,
    ) -> Result<(), AudioError> {
        while self.pending.is_empty() {
            self.output_position += BLOCK as i128;
            let position = round_i128(
                self.output_position * i128::from(self.speed.num),
                i128::from(self.speed.den),
            );
            let count = usize::try_from(position - self.input_position)
                .map_err(|_| AudioError::SizeOverflow)?;
            fill(&mut self.input, count)?;
            self.processor.process(
                self.input.as_slice(),
                count,
                self.output.as_mut_slice(),
                BLOCK,
            );
            self.input_position = position;
            let skip = self.discard.min(BLOCK);
            self.discard -= skip;
            self.pending = skip..BLOCK;
        }
        Ok(())
    }

    pub(crate) fn take(&mut self, max_frames: usize) -> (&[f32], &[f32]) {
        let start = self.pending.start;
        let end = start + self.pending.len().min(max_frames);
        self.pending.start = end;
        let left = &self.output[0][start..end];
        let right = self.output.get(1).map_or(left, |plane| &plane[start..end]);
        (left, right)
    }
}
