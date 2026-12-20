//! Worker-side conversion to the hardware sample clock and shuttle rate.

use std::sync::Arc;

use kerframe_core::{ProjectSnapshot, TimeUs, us_to_sample};

use crate::AudioError;
use crate::clock::ShuttleRate;
use crate::live::LiveAudioOverride;
use crate::resample::VoiceResampler;

/// Classification of a committed project update relative to the playback worker's snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectUpdate {
    /// Only visual tracks or other audio-irrelevant state changed; the audio stream is untouched.
    VisualOnly,
    /// Only live-adjustable audio mix parameters changed; buffers and renderer stay intact.
    AudioParamsOnly,
    /// Audio timing, clips, routing, effects, assets or master parameters changed. Sources that
    /// support seamless swaps apply them in place with a short crossfade near the playhead;
    /// generic sources require a re-anchor.
    StructuralAudio,
}

/// Random-access stereo project PCM. Implementations run on the audio worker,
/// never in the callback; a short read leaves a silent suffix.
pub trait PlaybackSource {
    fn sample_rate(&self) -> u32;
    fn total_frames(&self) -> i64;
    fn read_frames(
        &mut self,
        start: i64,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<usize, AudioError>;

    /// Applies an immutable project edit without reopening the output stream.
    fn update_project(&mut self, _snapshot: Arc<ProjectSnapshot>) -> Result<(), AudioError> {
        Ok(())
    }

    /// Classifies a pending project snapshot before the update is applied.
    fn project_update_kind(&self, _snapshot: &ProjectSnapshot) -> ProjectUpdate {
        ProjectUpdate::StructuralAudio
    }

    /// Applies a project edit and reports whether the playback transport must re-anchor.
    fn update_project_live(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
    ) -> Result<ProjectUpdate, AudioError> {
        self.update_project(snapshot)?;
        Ok(ProjectUpdate::StructuralAudio)
    }

    /// Adopts a visual-only snapshot without touching mixer state, windows or the clock anchor.
    fn apply_visual_only(&mut self, _snapshot: Arc<ProjectSnapshot>) -> Result<(), AudioError> {
        Ok(())
    }

    /// Applies a structural audio update at the next DSP window boundary while the output stream
    /// keeps running. Returns `Ok(true)` when the source handled the swap in place (with a short
    /// crossfade if the change touches `playhead_us`), or `Ok(false)` when the worker must
    /// re-anchor the renderer and master clock.
    fn update_project_smooth(
        &mut self,
        _snapshot: Arc<ProjectSnapshot>,
        _playhead_us: TimeUs,
    ) -> Result<bool, AudioError> {
        Ok(false)
    }

    /// Installs the shared lock-free live mix override handle owned by the playback worker.
    fn set_live_audio_override(&mut self, _live: LiveAudioOverride) {}
}

/// Reads in either direction and advances by an exact rational source/device
/// ratio. Reconstruction and filter preparation are done on the worker.
pub struct DeviceRenderer {
    start: i64,
    consumed: i64,
    remaining: i64,
    reverse: bool,
    resampler: Option<VoiceResampler>,
}

impl DeviceRenderer {
    pub fn new(
        source: &impl PlaybackSource,
        time_us: TimeUs,
        device_rate: u32,
        rate: ShuttleRate,
    ) -> Result<Self, AudioError> {
        let source_rate = source.sample_rate();
        if source_rate == 0 || device_rate == 0 {
            return Err(AudioError::ResampleRates {
                source_rate,
                target_rate: device_rate,
            });
        }
        let len = source.total_frames().max(0);
        let raw_position = us_to_sample(time_us.max(0), source_rate).max(0);
        let reverse = rate.numerator() < 0;
        let position = if reverse {
            raw_position
        } else {
            raw_position.min(len)
        };
        let source_frames = if reverse { position } else { len - position };
        let start = if reverse {
            position.saturating_sub(1)
        } else {
            position
        };
        let source_step = i128::from(source_rate) * i128::from(rate.numerator().unsigned_abs());
        let target_step = i128::from(device_rate) * i128::from(rate.denominator());
        let remaining = if source_step == 0 {
            0
        } else {
            let scaled = i128::from(source_frames) * target_step;
            i64::try_from((scaled + source_step - 1) / source_step)
                .map_err(|_| AudioError::SizeOverflow)?
        };
        let resampler = if remaining > 0 && source_step != target_step {
            let mut converter = VoiceResampler::new_scaled(
                source_rate,
                device_rate,
                rate.numerator().unsigned_abs(),
                rate.denominator(),
                2,
            )?;
            converter.reset_at(0)?;
            Some(converter)
        } else {
            None
        };
        Ok(Self {
            start,
            consumed: 0,
            remaining,
            reverse,
            resampler,
        })
    }

    /// Returns device frames written to equal-length planar buffers.
    pub fn render(
        &mut self,
        source: &mut impl PlaybackSource,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<usize, AudioError> {
        if left.len() != right.len() {
            return Err(AudioError::UnequalOutputPlanes);
        }
        let frames = left
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        if frames == 0 {
            return Ok(0);
        }
        let origin = self.start;
        let reverse = self.reverse;
        if let Some(resampler) = &mut self.resampler {
            let mut written = 0;
            while written < frames {
                let (l, r) = resampler.read_planar(frames - written, |offset, planes, count| {
                    let (l, r) = planes.split_at_mut(1);
                    fill(
                        source,
                        origin,
                        offset,
                        reverse,
                        &mut l[0][..count],
                        &mut r[0][..count],
                    )
                })?;
                let end = written + l.len();
                left[written..end].copy_from_slice(l);
                right[written..end].copy_from_slice(r);
                written = end;
            }
        } else {
            fill(
                source,
                origin,
                self.consumed,
                reverse,
                &mut left[..frames],
                &mut right[..frames],
            )?;
        }
        self.consumed += frames as i64;
        self.remaining -= frames as i64;
        Ok(frames)
    }
}

fn fill(
    source: &mut impl PlaybackSource,
    origin: i64,
    relative: i64,
    reverse: bool,
    left: &mut [f32],
    right: &mut [f32],
) -> Result<(), AudioError> {
    let count = i64::try_from(left.len()).map_err(|_| AudioError::SizeOverflow)?;
    let start = if reverse {
        origin.saturating_sub(relative).saturating_sub(count - 1)
    } else {
        origin.saturating_add(relative)
    };
    let limit = source.total_frames().max(0);
    let first = start.clamp(0, limit);
    let end = start.saturating_add(count).clamp(0, limit);
    left.fill(0.0);
    right.fill(0.0);
    if end > first {
        let offset = usize::try_from(first - start).map_err(|_| AudioError::SizeOverflow)?;
        let size = usize::try_from(end - first).map_err(|_| AudioError::SizeOverflow)?;
        let _read = source.read_frames(
            first,
            &mut left[offset..offset + size],
            &mut right[offset..offset + size],
        )?;
    }
    if reverse {
        left.reverse();
        right.reverse();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{DeviceRenderer, PlaybackSource};
    use crate::{AudioError, ShuttleRate};

    struct Ramp {
        rate: u32,
        frames: i64,
    }
    impl PlaybackSource for Ramp {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn total_frames(&self) -> i64 {
            self.frames
        }
        fn read_frames(
            &mut self,
            start: i64,
            left: &mut [f32],
            right: &mut [f32],
        ) -> Result<usize, AudioError> {
            for (offset, (left, right)) in left.iter_mut().zip(right).enumerate() {
                *left = ((start + offset as i64) % 1000) as f32 * 0.125;
                *right = -*left;
            }
            Ok(left.len())
        }
    }

    #[test]
    fn one_to_one_reverse_starts_at_last_timeline_sample() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut source = Ramp {
            rate: 1000,
            frames: 5,
        };
        let rate = ShuttleRate::new(-1, 1).ok_or("reverse")?;
        let mut renderer = DeviceRenderer::new(&source, 5000, 1000, rate)?;
        let (mut left, mut right) = ([9.0; 6], [9.0; 6]);
        assert_eq!(renderer.render(&mut source, &mut left, &mut right)?, 5);
        assert_eq!(left, [0.5, 0.375, 0.25, 0.125, 0.0, 9.0]);
        assert_eq!(right[..5], [-0.5, -0.375, -0.25, -0.125, 0.0]);
        assert_eq!(renderer.render(&mut source, &mut left, &mut right)?, 0);
        Ok(())
    }

    #[test]
    fn reverse_from_zero_plays_nothing_and_midpoint_excludes_playhead_sample()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut source = Ramp {
            rate: 1000,
            frames: 5,
        };
        let rate = ShuttleRate::new(-1, 1).ok_or("reverse")?;
        let mut at_zero = DeviceRenderer::new(&source, 0, 1000, rate)?;
        let (mut left, mut right) = ([9.0; 4], [9.0; 4]);
        assert_eq!(at_zero.render(&mut source, &mut left, &mut right)?, 0);

        let mut midpoint = DeviceRenderer::new(&source, 3000, 1000, rate)?;
        assert_eq!(midpoint.render(&mut source, &mut left, &mut right)?, 3);
        assert_eq!(left, [0.25, 0.125, 0.0, 9.0]);
        assert_eq!(right, [-0.25, -0.125, 0.0, 9.0]);
        assert_eq!(midpoint.render(&mut source, &mut left, &mut right)?, 0);
        Ok(())
    }

    #[test]
    fn reverse_beyond_tail_plays_silence_before_timeline_audio()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut source = Ramp {
            rate: 1000,
            frames: 5,
        };
        let rate = ShuttleRate::new(-1, 1).ok_or("reverse")?;
        let mut renderer = DeviceRenderer::new(&source, 10_000, 1000, rate)?;
        let (mut left, mut right) = ([9.0; 10], [9.0; 10]);
        assert_eq!(renderer.render(&mut source, &mut left, &mut right)?, 10);
        assert_eq!(
            left,
            [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.375, 0.25, 0.125, 0.0]
        );
        assert_eq!(
            right,
            [0.0, 0.0, 0.0, 0.0, 0.0, -0.5, -0.375, -0.25, -0.125, 0.0]
        );
        assert_eq!(renderer.render(&mut source, &mut left, &mut right)?, 0);
        Ok(())
    }

    #[test]
    fn variable_speed_and_device_conversion_ignore_output_block_splits()
    -> Result<(), Box<dyn std::error::Error>> {
        let rate = ShuttleRate::new(2, 1).ok_or("shuttle")?;
        let mut source = Ramp {
            rate: 48_000,
            frames: 4_800,
        };
        let mut renderer = DeviceRenderer::new(&source, 0, 44_100, rate)?;
        let (mut expected, mut scratch) = (vec![0.0; 2205], vec![0.0; 2205]);
        assert_eq!(
            renderer.render(&mut source, &mut expected, &mut scratch)?,
            2205
        );
        let mut renderer = DeviceRenderer::new(&source, 0, 44_100, rate)?;
        let (mut actual, mut right) = (Vec::new(), [0.0; 137]);
        let mut left = [0.0; 137];
        loop {
            let count = renderer.render(&mut source, &mut left, &mut right)?;
            if count == 0 {
                break;
            }
            actual.extend_from_slice(&left[..count]);
        }
        assert_eq!(actual, expected);
        Ok(())
    }
}
