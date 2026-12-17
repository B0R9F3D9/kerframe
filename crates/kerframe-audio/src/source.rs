use kerframe_core::{Asset, AudioChannelMode, TimeUs, TrackId, round_i128};

use crate::resample::{
    CLIP_SPEED_GRID_FEATURE, CLIP_SPEED_RATIO_FEATURE, ClipRate, VoiceResampler, media_output_frame,
};
use crate::{AudioChunk, AudioError, finite, silent_samples};

const WINDOW_US: TimeUs = 1_000_000;
const DIRECT_BLOCK: usize = 1024;
const PLANS_PER_LANE: usize = 2;

/// Supplies source-rate planar PCM aligned to the requested half-open time range.
/// Return mono or stereo PCM; a provider that knows the layout can downmix before
/// returning. A short chunk leaves a silent suffix in this window only.
/// The lane identifies an independent sequential read of the selected stream.
pub trait AudioSourceProvider {
    fn decode(
        &mut self,
        lane: &TrackId,
        asset: &Asset,
        stream_index: u32,
        source_in_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError>;
}

impl<P: AudioSourceProvider + ?Sized> AudioSourceProvider for &mut P {
    fn decode(
        &mut self,
        lane: &TrackId,
        asset: &Asset,
        stream_index: u32,
        source_in_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        (**self).decode(lane, asset, stream_index, source_in_us, duration_us)
    }
}

struct SourceWindow<'project> {
    lane: &'project TrackId,
    subject: Option<(&'project Asset, u32)>,
    chunk: Option<AudioChunk>,
    previous: Option<AudioChunk>,
}

impl<'project> SourceWindow<'project> {
    fn new(lane: &'project TrackId) -> Self {
        Self {
            lane,
            subject: None,
            chunk: None,
            previous: None,
        }
    }

    fn select(
        &mut self,
        provider: &mut impl AudioSourceProvider,
        asset: &'project Asset,
        stream: u32,
        at_us: TimeUs,
    ) -> Result<(u32, u16), AudioError> {
        if !self
            .subject
            .is_some_and(|(old, index)| old.id == asset.id && index == stream)
        {
            self.subject = Some((asset, stream));
            self.chunk = None;
            self.previous = None;
        }
        if self.chunk.is_none() {
            self.fetch(provider, at_us.max(0) / WINDOW_US)?;
        }
        let chunk = self
            .chunk
            .as_ref()
            .ok_or(AudioError::InvalidPcm("missing source format"))?;
        Ok((chunk.sample_rate, chunk.channels))
    }

    fn fetch(
        &mut self,
        provider: &mut impl AudioSourceProvider,
        window: i64,
    ) -> Result<(), AudioError> {
        let (asset, stream) = self
            .subject
            .ok_or(AudioError::InvalidPcm("no selected source"))?;
        let start_us = window
            .checked_mul(WINDOW_US)
            .ok_or(AudioError::SizeOverflow)?;
        let duration_us = WINDOW_US.min(TimeUs::MAX - start_us);
        let chunk = provider.decode(self.lane, asset, stream, start_us, duration_us)?;
        if chunk.start_us != start_us || chunk.sample_rate == 0 || chunk.channels == 0 {
            return Err(AudioError::InvalidPcm(
                "source window is not aligned or has no format",
            ));
        }
        if chunk.channels > 2 {
            return Err(AudioError::UnsupportedChannelLayout {
                channels: chunk.channels,
            });
        }
        let count = chunk
            .channel_stride
            .checked_mul(usize::from(chunk.channels))
            .ok_or(AudioError::SizeOverflow)?;
        if chunk.samples.len() != count || chunk.channel_stride > chunk.sample_rate as usize {
            return Err(AudioError::InvalidPcm(
                "invalid source window plane lengths",
            ));
        }
        if self.chunk.as_ref().is_some_and(|previous| {
            previous.sample_rate != chunk.sample_rate || previous.channels != chunk.channels
        }) {
            return Err(AudioError::InvalidPcm(
                "the source PCM format changed between windows",
            ));
        }
        self.previous = self.chunk.replace(chunk);
        Ok(())
    }

    fn fill(
        &mut self,
        provider: &mut impl AudioSourceProvider,
        rate: u32,
        mode: AudioChannelMode,
        mut frame: i64,
        planes: &mut [Vec<f32>],
        frames: usize,
    ) -> Result<(), AudioError> {
        let rate = i64::from(rate);
        let mut written = 0;
        if frame < 0 {
            written = frames.min(usize::try_from(frame.unsigned_abs()).unwrap_or(usize::MAX));
            for plane in &mut *planes {
                plane[..written].fill(0.0);
            }
            frame += written as i64;
        }
        while written < frames {
            let second = frame / rate;
            let matches = |pcm: &AudioChunk| pcm.start_us / WINDOW_US == second;
            if !self.chunk.as_ref().is_some_and(matches) {
                if self.previous.as_ref().is_some_and(matches) {
                    std::mem::swap(&mut self.chunk, &mut self.previous);
                } else {
                    self.fetch(provider, second)?;
                }
            }
            let source = self
                .chunk
                .as_ref()
                .ok_or(AudioError::InvalidPcm("missing source window"))?;
            let offset = (frame % rate) as usize;
            if offset >= source.channel_stride {
                let silence = (frames - written).min(rate as usize - offset);
                for plane in &mut *planes {
                    plane[written..written + silence].fill(0.0);
                }
                written += silence;
                frame = frame
                    .checked_add(silence as i64)
                    .ok_or(AudioError::SizeOverflow)?;
                continue;
            }
            let available = (frames - written).min(source.channel_stride - offset);
            let input = offset..offset + available;
            let output = written..written + available;
            let left = &source.samples[..source.channel_stride][input.clone()];
            let right = if source.channels == 1 {
                left
            } else {
                &source.samples[source.channel_stride..][input]
            };
            let (first, rest) = planes.split_at_mut(1);
            let out = &mut first[0][output.clone()];
            match mode {
                AudioChannelMode::Stereo => {
                    copy_finite(out, left);
                    if let Some(other) = rest.first_mut() {
                        copy_finite(&mut other[output], right);
                    }
                }
                AudioChannelMode::MonoMix => {
                    for (dst, (&l, &r)) in out.iter_mut().zip(left.iter().zip(right)) {
                        *dst = finite(l) * 0.5 + finite(r) * 0.5;
                    }
                }
                AudioChannelMode::LeftOnly => copy_finite(out, left),
                AudioChannelMode::RightOnly => copy_finite(out, right),
            }
            written += available;
            frame = frame
                .checked_add(available as i64)
                .ok_or(AudioError::SizeOverflow)?;
        }
        Ok(())
    }
}

fn copy_finite(dst: &mut [f32], src: &[f32]) {
    for (dst, &src) in dst.iter_mut().zip(src) {
        *dst = finite(src);
    }
}

pub(crate) struct LanePcm<'project> {
    source: SourceWindow<'project>,
    plans: Vec<VoiceResampler>,
    scratch: Vec<Vec<f32>>,
    active: Option<ActivePcm>,
}

struct ActivePcm {
    source_rate: u32,
    channels: usize,
    mode: AudioChannelMode,
    plan: Option<usize>,
    frame: i64,
}

impl<'project> LanePcm<'project> {
    pub(crate) fn new(lane: &'project TrackId) -> Self {
        Self {
            source: SourceWindow::new(lane),
            plans: Vec::new(),
            scratch: Vec::new(),
            active: None,
        }
    }

    pub(crate) fn release(&mut self) {
        *self = Self::new(self.source.lane);
    }

    pub(crate) fn start(
        &mut self,
        provider: &mut impl AudioSourceProvider,
        asset: &'project Asset,
        clip: &kerframe_core::Clip,
        target_rate: u32,
        timeline_frame: i64,
    ) -> Result<(), AudioError> {
        let speed = ClipRate::from_speed(clip.speed).ok_or_else(|| AudioError::Unsupported {
            clip_id: clip.id.clone(),
            feature: CLIP_SPEED_GRID_FEATURE,
        })?;
        let frame = media_output_frame(
            clip.source_in,
            clip.timeline_start,
            target_rate,
            timeline_frame,
            speed,
        )?;
        let start_us = TimeUs::try_from(round_i128(
            i128::from(frame) * i128::from(WINDOW_US) * i128::from(speed.num),
            i128::from(target_rate) * i128::from(speed.den),
        ))
        .unwrap_or(TimeUs::MAX);
        let (source_rate, channels) =
            self.source
                .select(provider, asset, clip.audio.stream_index, start_us)?;
        if !speed.fits_rates(source_rate, target_rate) {
            return Err(AudioError::Unsupported {
                clip_id: clip.id.clone(),
                feature: CLIP_SPEED_RATIO_FEATURE,
            });
        }
        let mode = clip.audio.channel_mode;
        let channels = if mode == AudioChannelMode::Stereo {
            usize::from(channels)
        } else {
            1
        };
        let plan = if u64::from(source_rate) * u64::from(speed.num)
            == u64::from(target_rate) * u64::from(speed.den)
        {
            while self.scratch.len() < channels {
                self.scratch.push(silent_samples(DIRECT_BLOCK)?);
            }
            None
        } else {
            let mut plan = if let Some(index) = self
                .plans
                .iter()
                .position(|plan| plan.matches(source_rate, channels, speed))
            {
                self.plans.remove(index)
            } else {
                if self.plans.len() == PLANS_PER_LANE {
                    self.plans.remove(0);
                }
                VoiceResampler::new_scaled(
                    source_rate,
                    target_rate,
                    speed.num,
                    speed.den,
                    channels,
                )?
            };
            plan.reset_at(frame)?;
            self.plans.push(plan);
            Some(self.plans.len() - 1)
        };
        self.active = Some(ActivePcm {
            source_rate,
            channels,
            mode,
            plan,
            frame,
        });
        Ok(())
    }

    pub(crate) fn finish(&mut self) {
        self.active = None;
    }

    pub(crate) fn is_started(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn read_planar(
        &mut self,
        provider: &mut impl AudioSourceProvider,
        max_frames: usize,
    ) -> Result<(&[f32], &[f32]), AudioError> {
        let active = self
            .active
            .as_mut()
            .ok_or(AudioError::InvalidPcm("no active PCM voice"))?;
        let source = &mut self.source;
        let mut fill = |position, planes: &mut [Vec<f32>], count| {
            source.fill(
                provider,
                active.source_rate,
                active.mode,
                position,
                planes,
                count,
            )
        };
        if let Some(index) = active.plan {
            return self.plans[index].read_planar(max_frames, fill);
        }
        let frames = max_frames.min(DIRECT_BLOCK);
        fill(active.frame, &mut self.scratch[..active.channels], frames)?;
        active.frame = active
            .frame
            .checked_add(frames as i64)
            .ok_or(AudioError::SizeOverflow)?;
        let left = &self.scratch[0][..frames];
        let right = if active.channels == 1 {
            left
        } else {
            &self.scratch[1][..frames]
        };
        Ok((left, right))
    }
}
