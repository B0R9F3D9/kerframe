use kerframe_core::{
    Animated, Asset, AssetStatus, Clip, Keyframe, Project, TimeUs, TrackKind, us_to_sample,
};

use crate::resample::{CLIP_SPEED_GRID_FEATURE, CLIP_SPEED_RATIO_FEATURE, ClipRate};
use crate::source::LanePcm;
use crate::{AudioError, AudioSourceProvider, STEREO_CHANNELS, finite, silent_samples};

fn validate_clip_speed(clip: &Clip, asset: &Asset, target_rate: u32) -> Result<(), AudioError> {
    let speed = ClipRate::from_speed(clip.speed).ok_or_else(|| AudioError::Unsupported {
        clip_id: clip.id.clone(),
        feature: CLIP_SPEED_GRID_FEATURE,
    })?;
    let source_rate = asset
        .metadata
        .audio_streams
        .iter()
        .find(|stream| stream.stream_index == clip.audio.stream_index)
        .map(|stream| stream.sample_rate)
        .ok_or(AudioError::InvalidPcm(
            "audio clip stream metadata is missing",
        ))?;
    if !speed.fits_rates(source_rate, target_rate) {
        return Err(AudioError::Unsupported {
            clip_id: clip.id.clone(),
            feature: CLIP_SPEED_RATIO_FEATURE,
        });
    }
    Ok(())
}

/// Stereo PCM with the left plane followed by the right plane.
#[derive(Debug, PartialEq)]
pub struct PcmBlock {
    pub sample_rate: u32,
    pub channel_stride: usize,
    pub samples: Vec<f32>,
}

impl PcmBlock {
    #[must_use]
    pub fn channel(&self, channel: usize) -> Option<&[f32]> {
        if channel >= STEREO_CHANNELS {
            return None;
        }
        let start = channel.checked_mul(self.channel_stride)?;
        self.samples
            .get(start..start.checked_add(self.channel_stride)?)
    }
}

/// Sequential mixer over a project snapshot. Only audio tracks contribute sound.
/// A video asset can contribute via a clip on an audio track. Missing source media
/// contributes silence, and each active lane buffers a bounded source window.
pub struct OfflineMixer<'project, P> {
    provider: P,
    sample_rate: u32,
    position: i64,
    end_frame: i64,
    total_frames: i64,
    lanes: Vec<AudioLane<'project>>,
    failed: bool,
}

struct AudioLane<'project> {
    voices: Vec<ClipVoice<'project>>,
    next_voice: usize,
    pcm: LanePcm<'project>,
}

struct ClipVoice<'project> {
    clip: &'project Clip,
    asset: &'project Asset,
    start: i64,
    end: i64,
    unavailable: bool,
    gain: Option<GainCursor<'project>>,
}

impl<'project, P: AudioSourceProvider> OfflineMixer<'project, P> {
    /// Builds a plan for the whole project without decoding media.
    pub fn new(project: &'project Project, provider: P) -> Result<Self, AudioError> {
        Self::with_range(project, provider, None)
    }

    /// Builds a plan for a half-open timeline In/Out range. The bounds are absolute,
    /// rounded independently to output frames. Rendering starts directly at In, using
    /// source context to prime any resampler without traversing preceding project clips.
    /// A requested Out point beyond the last clip is padded with silence.
    pub fn with_range(
        project: &'project Project,
        provider: P,
        range: Option<(TimeUs, TimeUs)>,
    ) -> Result<Self, AudioError> {
        project.validate()?;
        let end_us = project
            .timeline
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(|clip| clip.timeline_end())
            .max()
            .unwrap_or(0);
        let (range_start, range_end) = range.unwrap_or((0, end_us));
        if range_start < 0 || range_start > range_end {
            return Err(AudioError::InvalidRange);
        }
        let rate = project.canvas.sample_rate;
        Self::build(
            project,
            provider,
            us_to_sample(range_start, rate),
            us_to_sample(range_end, rate),
        )
    }

    /// Absolute half-open project sample interval, without a microsecond
    /// conversion round-trip for transport or export readers.
    pub fn with_frame_range(
        project: &'project Project,
        provider: P,
        position: i64,
        end_frame: i64,
    ) -> Result<Self, AudioError> {
        if position < 0 || end_frame < position {
            return Err(AudioError::InvalidRange);
        }
        project.validate()?;
        Self::build(project, provider, position, end_frame)
    }

    fn build(
        project: &'project Project,
        provider: P,
        position: i64,
        end_frame: i64,
    ) -> Result<Self, AudioError> {
        let sample_rate = project.canvas.sample_rate;
        let audio_tracks = project
            .timeline
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio);
        let has_solo = audio_tracks.clone().any(|track| track.solo);
        let mut lanes = Vec::new();
        if position < end_frame {
            for track in audio_tracks.filter(|track| !track.mute && (!has_solo || track.solo)) {
                let mut voices = Vec::new();
                for clip in track.clips.iter().filter(|clip| clip.enabled) {
                    let start = us_to_sample(clip.timeline_start, sample_rate);
                    let end = us_to_sample(clip.timeline_end(), sample_rate);
                    if start == end || end <= position || start >= end_frame {
                        continue;
                    }
                    let asset_id = clip
                        .asset_id
                        .as_ref()
                        .ok_or(AudioError::InvalidPcm("audio clip has no source asset"))?;
                    let asset = project
                        .find_asset(asset_id)
                        .ok_or_else(|| kerframe_core::CoreError::UnknownAsset(asset_id.clone()))?;
                    if asset.status == AssetStatus::MissingMedia {
                        continue;
                    }
                    validate_clip_speed(clip, asset, sample_rate)?;
                    if clip.audio.fade_in_us != 0 || clip.audio.fade_out_us != 0 {
                        return Err(AudioError::Unsupported {
                            clip_id: clip.id.clone(),
                            feature: "clip audio fades",
                        });
                    }
                    voices.push(ClipVoice {
                        clip,
                        asset,
                        start,
                        end,
                        unavailable: false,
                        gain: None,
                    });
                }
                if !voices.is_empty() {
                    lanes.push(AudioLane {
                        voices,
                        next_voice: 0,
                        pcm: LanePcm::new(&track.id),
                    });
                }
            }
        }
        Ok(Self {
            provider,
            sample_rate,
            position,
            end_frame,
            total_frames: end_frame - position,
            lanes,
            failed: false,
        })
    }

    /// Selected range length in output frames, including silent regions.
    #[must_use]
    pub fn total_frames(&self) -> i64 {
        self.total_frames
    }

    /// Reads up to the common length of the caller's two stereo planes. Returns the
    /// number of frames written, leaving the suffix of both planes untouched at EOF.
    /// No output Vec is allocated. Starting/refilling a source or filter may allocate.
    /// A rendering error invalidates the mixer because resamplers may have advanced.
    pub fn mix_into(&mut self, left: &mut [f32], right: &mut [f32]) -> Result<usize, AudioError> {
        if self.failed {
            return Err(AudioError::MixerFailed);
        }
        if left.len() != right.len() {
            return Err(AudioError::UnequalOutputPlanes);
        }
        let frames = self.available(left.len());
        if frames == 0 {
            return Ok(0);
        }
        let left = &mut left[..frames];
        let right = &mut right[..frames];
        left.fill(0.0);
        right.fill(0.0);
        self.mix_precleared(left, right)?;
        Ok(frames)
    }

    /// Allocating convenience wrapper around [Self::mix_into]. Varying the requested
    /// block size does not affect the resulting PCM.
    pub fn next_block(&mut self, frames: usize) -> Result<PcmBlock, AudioError> {
        if self.failed {
            return Err(AudioError::MixerFailed);
        }
        let frames = self.available(frames);
        let count = frames
            .checked_mul(STEREO_CHANNELS)
            .ok_or(AudioError::SizeOverflow)?;
        let mut samples = silent_samples(count)?;
        let (left, right) = samples.split_at_mut(frames);
        self.mix_precleared(left, right)?;
        Ok(PcmBlock {
            sample_rate: self.sample_rate,
            channel_stride: frames,
            samples,
        })
    }

    fn mix_precleared(&mut self, left: &mut [f32], right: &mut [f32]) -> Result<(), AudioError> {
        if left.is_empty() {
            return Ok(());
        }
        let end =
            self.position + i64::try_from(left.len()).map_err(|_| AudioError::SizeOverflow)?;
        if let Err(error) = self.mix_until(end, left, right) {
            self.failed = true;
            return Err(error);
        }
        self.position = end;
        Ok(())
    }

    fn available(&self, requested: usize) -> usize {
        requested.min(usize::try_from(self.end_frame - self.position).unwrap_or(usize::MAX))
    }

    fn mix_until(
        &mut self,
        end: i64,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), AudioError> {
        // Track order fixes each sample's sequence of floating-point additions.
        for lane in &mut self.lanes {
            while let Some(voice) = lane.voices.get_mut(lane.next_voice) {
                if voice.start >= end {
                    break;
                }
                let start = voice.start.max(self.position);
                let stop = voice.end.min(end);
                if start < stop && !voice.unavailable {
                    let offset = usize::try_from(start - self.position)
                        .map_err(|_| AudioError::SizeOverflow)?;
                    let limit = usize::try_from(stop - self.position)
                        .map_err(|_| AudioError::SizeOverflow)?;
                    let result = voice.mix(
                        &mut lane.pcm,
                        &mut self.provider,
                        self.sample_rate,
                        start,
                        &mut left[offset..limit],
                        &mut right[offset..limit],
                    );
                    if let Err(AudioError::AssetOffline(_)) = result {
                        // The source disappeared after validation. Keep the timeline and
                        // previously mixed tracks rather than invalidating the entire mix.
                        voice.unavailable = true;
                        lane.pcm.finish();
                    } else {
                        result?;
                    }
                }
                if voice.end > end {
                    break;
                }
                lane.pcm.finish();
                lane.next_voice += 1;
                if lane.next_voice == lane.voices.len() {
                    lane.pcm.release();
                }
            }
        }
        Ok(())
    }
}

impl<'project> ClipVoice<'project> {
    fn mix(
        &mut self,
        pcm: &mut LanePcm<'project>,
        provider: &mut impl AudioSourceProvider,
        sample_rate: u32,
        start_sample: i64,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), AudioError> {
        if !pcm.is_started() {
            pcm.start(provider, self.asset, self.clip, sample_rate, start_sample)?;
        }
        let audio = &self.clip.audio;
        let [pan_left, pan_right] = pan_gains(audio.pan);
        match &audio.volume {
            Animated::Static(gain) => {
                let gain = clamp_gain(*gain);
                let (left_gain, right_gain) = (gain * pan_left, gain * pan_right);
                let mut pos = 0;
                while pos < left.len() {
                    let (src_left, src_right) = pcm.read_planar(provider, left.len() - pos)?;
                    let end = pos + src_left.len();
                    mix_static(&mut left[pos..end], src_left, left_gain);
                    mix_static(&mut right[pos..end], src_right, right_gain);
                    pos = end;
                }
            }
            Animated::Keyframed(keys) => {
                let gain = self.gain.get_or_insert_with(|| {
                    GainCursor::new(keys, start_sample, sample_rate, self.clip)
                });
                let mut pos = 0;
                while pos < left.len() {
                    let (src_left, src_right) = pcm.read_planar(provider, left.len() - pos)?;
                    let end = pos + src_left.len();
                    for ((dst_l, dst_r), (&src_l, &src_r)) in left[pos..end]
                        .iter_mut()
                        .zip(&mut right[pos..end])
                        .zip(src_left.iter().zip(src_right))
                    {
                        let volume = gain.next();
                        add_sample(dst_l, src_l, volume * pan_left);
                        add_sample(dst_r, src_r, volume * pan_right);
                    }
                    pos = end;
                }
            }
        }
        Ok(())
    }
}

/// Unity-centre stereo balance, also used for routed mono to avoid a +3 dB
/// gain at the extremes and preserve the level of existing centre-panned media.
fn pan_gains(pan: f32) -> [f32; 2] {
    [1.0 - pan.max(0.0), 1.0 + pan.min(0.0)]
}

fn clamp_gain(gain: f32) -> f32 {
    if gain.is_nan() {
        0.0
    } else {
        gain.clamp(0.0, 16.0)
    }
}

#[inline]
fn add_sample(dst: &mut f32, src: f32, gain: f32) {
    // Divert a bad contribution before it can poison other lanes. A finite sum
    // may exceed full scale, but may not overflow the representation of f32.
    let contribution = (src * gain).clamp(-f32::MAX, f32::MAX);
    *dst = (*dst + finite(contribution)).clamp(-f32::MAX, f32::MAX);
}

fn mix_static(dst: &mut [f32], source: &[f32], gain: f32) {
    if gain == 0.0 {
        return;
    }
    for (dst, &src) in dst.iter_mut().zip(source) {
        add_sample(dst, src, gain);
    }
}

struct GainCursor<'a> {
    keys: &'a [Keyframe<f32>],
    right: usize,
    quotient: i128,
    remainder: u64,
    rate: u64,
    step: u64,
    step_remainder: u64,
    timeline_start: TimeUs,
    duration: TimeUs,
}

impl<'a> GainCursor<'a> {
    fn new(keys: &'a [Keyframe<f32>], frame: i64, rate: u32, clip: &Clip) -> Self {
        let ticks = i128::from(frame) * 1_000_000;
        let divisor = i128::from(rate);
        let rate = u64::from(rate);
        let mut cursor = Self {
            keys,
            right: 0,
            quotient: ticks / divisor,
            remainder: (ticks % divisor) as u64,
            rate,
            step: 1_000_000 / rate,
            step_remainder: 1_000_000 % rate,
            timeline_start: clip.timeline_start,
            duration: clip.duration,
        };
        let time = cursor.local_time();
        cursor.right = keys.partition_point(|key| key.time_us <= time);
        cursor
    }

    fn local_time(&self) -> TimeUs {
        let twice = self.remainder * 2;
        let rounded = self.quotient
            + i128::from(twice > self.rate || (twice == self.rate && self.quotient & 1 != 0));
        (rounded - i128::from(self.timeline_start)).clamp(0, i128::from(self.duration)) as TimeUs
    }

    fn next(&mut self) -> f32 {
        let time = self.local_time();
        self.quotient += i128::from(self.step);
        self.remainder += self.step_remainder;
        if self.remainder >= self.rate {
            self.remainder -= self.rate;
            self.quotient += 1;
        }
        while self
            .keys
            .get(self.right)
            .is_some_and(|key| key.time_us <= time)
        {
            self.right += 1;
        }
        let value = match (
            self.right.checked_sub(1).and_then(|i| self.keys.get(i)),
            self.keys.get(self.right),
        ) {
            (Some(left), Some(right)) => left.sample_to(right, time),
            (Some(key), None) | (None, Some(key)) => key.value,
            (None, None) => 0.0,
        };
        clamp_gain(value)
    }
}
