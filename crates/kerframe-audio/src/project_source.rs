//! Project-frame windows for the random-access device renderer.

use std::sync::Arc;

use kerframe_core::{Project, ProjectSnapshot, us_to_sample};

use crate::{AudioError, AudioSourceProvider, OfflineMixer, PlaybackSource, silent_samples};

/// Sequential previews retain the same stateful DSP graph and pitch processor
/// as offline rendering. A genuine discontinuity reconstructs the graph with
/// bounded pre-roll; two PCM windows cover adjacent filter reads.
pub struct ProjectPcmSource<P> {
    project: Arc<ProjectSnapshot>,
    mixer: Option<OfflineMixer<P>>,
    rate: u32,
    end: i64,
    window_frames: i64,
    next_frame: i64,
    current: Window,
    prior: Window,
}

fn project_end(project: &Project, rate: u32) -> i64 {
    let end_us = project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .map(|clip| clip.timeline_end())
        .max()
        .unwrap_or(0);
    us_to_sample(end_us, rate)
}

struct Window {
    start: i64,
    len: usize,
    left: Vec<f32>,
    right: Vec<f32>,
}

impl Window {
    fn new(frames: usize) -> Result<Self, AudioError> {
        Ok(Self {
            start: 0,
            len: 0,
            left: silent_samples(frames)?,
            right: silent_samples(frames)?,
        })
    }

    fn includes(&self, frame: i64) -> bool {
        frame >= self.start && frame - self.start < self.len as i64
    }
}

impl<P: AudioSourceProvider> ProjectPcmSource<P> {
    pub fn new(project: Arc<Project>, provider: P) -> Result<Self, AudioError> {
        let snapshot = Arc::new(ProjectSnapshot::new(0, (*project).clone()));
        Self::from_snapshot(snapshot, provider)
    }

    pub fn from_snapshot(snapshot: Arc<ProjectSnapshot>, provider: P) -> Result<Self, AudioError> {
        let project = snapshot.project();
        let rate = project.canvas.sample_rate;
        let window_frames = i64::from(rate.div_ceil(4)).clamp(1, 96_000);
        let frames = usize::try_from(window_frames).map_err(|_| AudioError::SizeOverflow)?;
        let end = project_end(project, rate);
        let mixer = OfflineMixer::with_frame_range_preview(project, provider, 0, end)?;
        Ok(Self {
            project: snapshot,
            mixer: Some(mixer),
            rate,
            window_frames,
            end,
            next_frame: 0,
            current: Window::new(frames)?,
            prior: Window::new(frames)?,
        })
    }

    pub fn update_project(&mut self, snapshot: Arc<ProjectSnapshot>) -> Result<(), AudioError> {
        let rate = snapshot.project().canvas.sample_rate;
        if rate != self.rate {
            return Err(AudioError::InvalidPcm(
                "project sample rate changed during playback",
            ));
        }
        self.end = project_end(snapshot.project(), self.rate);
        self.project = snapshot;
        self.current.len = 0;
        self.prior.len = 0;
        self.next_frame = i64::MIN;
        Ok(())
    }

    fn fetch(&mut self, frame: i64) -> Result<(), AudioError> {
        let start = frame / self.window_frames * self.window_frames;
        let mixer = self.mixer.as_mut().ok_or(AudioError::MixerFailed)?;
        if start != self.next_frame {
            mixer.reconfigure(self.project.project(), start, self.end)?;
        }
        let len = mixer.mix_into(&mut self.prior.left, &mut self.prior.right)?;
        self.prior.start = start;
        self.prior.len = len;
        self.next_frame = start + len as i64;
        std::mem::swap(&mut self.current, &mut self.prior);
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

    fn update_project(&mut self, snapshot: Arc<ProjectSnapshot>) -> Result<(), AudioError> {
        Self::update_project(self, snapshot)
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
            if !self.current.includes(pos) && !self.prior.includes(pos) {
                self.fetch(pos)?;
            }
            let window = if self.prior.includes(pos) {
                &self.prior
            } else {
                &self.current
            };
            let offset =
                usize::try_from(pos - window.start).map_err(|_| AudioError::SizeOverflow)?;
            let count = (window.len - offset).min(left.len() - written);
            if count == 0 {
                return Err(AudioError::InvalidPcm("no progress reading project PCM"));
            }
            left[written..written + count].copy_from_slice(&window.left[offset..offset + count]);
            right[written..written + count].copy_from_slice(&window.right[offset..offset + count]);
            pos += count as i64;
            written += count;
        }
        left[written..].fill(0.0);
        right[written..].fill(0.0);
        Ok(written)
    }
}
