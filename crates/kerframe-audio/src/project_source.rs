//! Project-frame windows for the random-access device renderer.

use std::sync::Arc;

use kerframe_core::{Project, us_to_sample};

use crate::{AudioError, AudioSourceProvider, OfflineMixer, PlaybackSource, silent_samples};

/// Keeps a bounded mixed window at the worker's current position. It renders
/// through the same mixer as offline export, including source-side filter handles.
pub struct ProjectPcmSource<P> {
    project: Arc<Project>,
    provider: P,
    rate: u32,
    end: i64,
    window_frames: i64,
    window_start: i64,
    len: usize,
    left: Vec<f32>,
    right: Vec<f32>,
}

impl<P: AudioSourceProvider> ProjectPcmSource<P> {
    pub fn new(project: Arc<Project>, provider: P) -> Result<Self, AudioError> {
        project.validate()?;
        let rate = project.canvas.sample_rate;
        let window_frames = i64::from(rate.div_ceil(4)).clamp(1, 96_000);
        let frames = usize::try_from(window_frames).map_err(|_| AudioError::SizeOverflow)?;
        let end_us = project
            .timeline
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(|clip| clip.timeline_end())
            .max()
            .unwrap_or(0);
        Ok(Self {
            project,
            provider,
            rate,
            window_frames,
            end: us_to_sample(end_us, rate),
            window_start: 0,
            len: 0,
            left: silent_samples(frames)?,
            right: silent_samples(frames)?,
        })
    }

    fn fetch(&mut self, start: i64) -> Result<(), AudioError> {
        let start = start / self.window_frames * self.window_frames;
        let end = start.saturating_add(self.window_frames).min(self.end);
        let total =
            usize::try_from(end.saturating_sub(start)).map_err(|_| AudioError::SizeOverflow)?;
        let mut mixer =
            OfflineMixer::with_frame_range(&self.project, &mut self.provider, start, end)?;
        let mut filled = 0;
        while filled < total {
            let count = mixer.mix_into(
                &mut self.left[filled..total],
                &mut self.right[filled..total],
            )?;
            if count == 0 {
                break;
            }
            filled += count;
        }
        self.len = filled;
        self.window_start = start;
        Ok(())
    }
}

impl<P: AudioSourceProvider> PlaybackSource for ProjectPcmSource<P> {
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn total_frames(&self) -> i64 {
        self.end
    }

    fn read_frames(
        &mut self,
        start: i64,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<usize, AudioError> {
        if left.len() != right.len() {
            return Err(AudioError::UnequalOutputPlanes);
        }
        if start < 0 {
            return Err(AudioError::InvalidRange);
        }
        let mut pos = start;
        let mut written = 0;
        while pos < self.end && written < left.len() {
            if pos < self.window_start || pos - self.window_start >= self.len as i64 {
                self.fetch(pos)?;
            }
            let offset =
                usize::try_from(pos - self.window_start).map_err(|_| AudioError::SizeOverflow)?;
            let count = self.len.saturating_sub(offset).min(left.len() - written);
            if count == 0 {
                break;
            }
            left[written..written + count].copy_from_slice(&self.left[offset..offset + count]);
            right[written..written + count].copy_from_slice(&self.right[offset..offset + count]);
            pos += count as i64;
            written += count;
        }
        left[written..].fill(0.0);
        right[written..].fill(0.0);
        Ok(written)
    }
}
