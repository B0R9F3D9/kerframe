//! Project-frame windows for the random-access device renderer.

use std::sync::Arc;

use kerframe_core::{
    Project, ProjectSnapshot, audio_project_change_touches_window, classify_project_audio_update,
    us_to_sample,
};

use crate::live::LiveAudioOverride;
use crate::{
    AudioError, AudioSourceProvider, OfflineMixer, PlaybackSource, ProjectUpdate, silent_samples,
};

const WINDOW_BEFORE_PLAYHEAD_US: i64 = 100_000;
const WINDOW_AFTER_PLAYHEAD_US: i64 = 250_000;
const STRUCTURAL_CROSSFADE_MS: u64 = 8;

/// Sequential previews retain the same stateful DSP graph and pitch processor
/// as offline rendering. A genuine discontinuity reconstructs the graph with
/// bounded pre-roll; two PCM windows cover adjacent filter reads.
pub struct ProjectPcmSource<P> {
    project: Arc<ProjectSnapshot>,
    mixer: Option<OfflineMixer<P>>,
    live_audio: LiveAudioOverride,
    rate: u32,
    end: i64,
    window_frames: i64,
    next_frame: i64,
    force_reconfigure: bool,
    pending_fade: Option<PendingFade>,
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

struct PendingFade {
    start_frame: i64,
    old_left: Vec<f32>,
    old_right: Vec<f32>,
}

impl PendingFade {
    fn len(&self) -> usize {
        self.old_left.len()
    }

    fn apply(&mut self, window: &mut Window, window_start: i64, window_end: i64) {
        let fade_start = self.start_frame;
        let fade_end = fade_start.saturating_add(self.len() as i64);
        let from = window_start.max(fade_start);
        let to = window_end.min(fade_end);
        if from < to {
            let fade_len = self.len();
            for frame in from..to {
                let fade_index = usize::try_from(frame - fade_start).unwrap_or(0);
                let offset = usize::try_from(frame - window.start).unwrap_or(0);
                if fade_index >= fade_len
                    || offset >= window.len
                    || offset >= window.left.len()
                    || offset >= window.right.len()
                {
                    break;
                }
                let alpha = fade_index as f32 / fade_len.max(1) as f32;
                let old_weight = 1.0 - alpha;
                window.left[offset] =
                    self.old_left[fade_index] * old_weight + window.left[offset] * alpha;
                window.right[offset] =
                    self.old_right[fade_index] * old_weight + window.right[offset] * alpha;
            }
        }
    }

    fn finished_at(&self, window_end: i64) -> bool {
        window_end >= self.start_frame.saturating_add(self.len() as i64)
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
        // Short windows keep live DSP overrides responsive (~5 ms at 48 kHz) while the mixer
        // keeps its sequential filter/resampler state between windows.
        let window_frames = i64::from(rate / 200).clamp(64, 512);
        let frames = usize::try_from(window_frames).map_err(|_| AudioError::SizeOverflow)?;
        let end = project_end(project, rate);
        let live_audio = LiveAudioOverride::new();
        let mut mixer = OfflineMixer::with_frame_range_preview(project, provider, 0, end)?;
        mixer.set_live_audio_override(live_audio.clone());
        mixer.set_live_base_revision(snapshot.revision());
        Ok(Self {
            project: snapshot,
            mixer: Some(mixer),
            live_audio,
            rate,
            window_frames,
            end,
            next_frame: 0,
            force_reconfigure: false,
            pending_fade: None,
            current: Window::new(frames)?,
            prior: Window::new(frames)?,
        })
    }

    pub fn live_audio_override(&self) -> LiveAudioOverride {
        self.live_audio.clone()
    }

    pub fn install_live_audio_override(&mut self, live: LiveAudioOverride) {
        self.live_audio = live.clone();
        if let Some(mixer) = &mut self.mixer {
            mixer.set_live_audio_override(live);
        }
    }

    pub fn update_project(&mut self, snapshot: Arc<ProjectSnapshot>) -> Result<(), AudioError> {
        self.ensure_sample_rate(&snapshot)?;
        self.end = project_end(snapshot.project(), self.rate);
        self.project = snapshot;
        self.pending_fade = None;
        self.force_reconfigure = true;
        self.current.len = 0;
        self.prior.len = 0;
        self.next_frame = 0;
        Ok(())
    }

    fn ensure_sample_rate(&self, snapshot: &ProjectSnapshot) -> Result<(), AudioError> {
        if snapshot.project().canvas.sample_rate != self.rate {
            return Err(AudioError::InvalidPcm(
                "project sample rate changed during playback",
            ));
        }
        Ok(())
    }

    fn update_project_visual_only(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
    ) -> Result<(), AudioError> {
        self.ensure_sample_rate(&snapshot)?;
        let revision = snapshot.revision();
        self.end = project_end(snapshot.project(), self.rate);
        self.project = snapshot;
        if let Some(mixer) = &mut self.mixer {
            mixer.set_live_base_revision(revision);
        }
        self.live_audio.retain_base_revision(revision);
        Ok(())
    }

    fn update_project_audio_params(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
    ) -> Result<(), AudioError> {
        self.ensure_sample_rate(&snapshot)?;
        let revision = snapshot.revision();
        self.end = project_end(snapshot.project(), self.rate);
        self.project = snapshot;
        if let Some(mixer) = &mut self.mixer {
            mixer.apply_project_audio_params(&self.project)?;
        }
        // The committed revision is now the base; drop finished gesture entries while keeping
        // a newer drag that already started against this revision.
        self.live_audio.retain_base_revision(revision);
        Ok(())
    }

    /// Swaps the project without re-anchoring the device renderer. When the edit touches the
    /// playhead window, the next 8 ms fade from the old render to the new snapshot; edits far
    /// away swap silently at the next window boundary because both outputs are identical there.
    fn update_project_structural_smooth(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
        crossfade: bool,
    ) -> Result<(), AudioError> {
        self.ensure_sample_rate(&snapshot)?;
        if crossfade
            && self.pending_fade.is_none()
            && let Some(mixer) = &mut self.mixer
        {
            let fade_len =
                (u64::from(self.rate) * STRUCTURAL_CROSSFADE_MS / 1000).clamp(1, 8192) as usize;
            let mut old_left = silent_samples(fade_len)?;
            let mut old_right = silent_samples(fade_len)?;
            let _ = mixer.mix_into(&mut old_left, &mut old_right)?;
            self.pending_fade = Some(PendingFade {
                start_frame: self.next_frame,
                old_left,
                old_right,
            });
        }
        let revision = snapshot.revision();
        self.end = project_end(snapshot.project(), self.rate);
        self.project = snapshot;
        if let Some(mixer) = &mut self.mixer {
            mixer.set_live_base_revision(revision);
        }
        self.live_audio.retain_base_revision(revision);
        self.force_reconfigure = true;
        Ok(())
    }

    fn fetch(&mut self, frame: i64) -> Result<(), AudioError> {
        let start = frame / self.window_frames * self.window_frames;
        let revision = self.project.revision();
        let mixer = self.mixer.as_mut().ok_or(AudioError::MixerFailed)?;
        if self.force_reconfigure || start != self.next_frame {
            mixer.reconfigure(self.project.project(), start, self.end, revision)?;
            self.force_reconfigure = false;
        }
        let len = mixer.mix_into(&mut self.prior.left, &mut self.prior.right)?;
        self.prior.start = start;
        self.prior.len = len;
        let window_end = start.saturating_add(len as i64);
        let mut fade_finished = false;
        if let Some(fade) = &mut self.pending_fade {
            fade.apply(&mut self.prior, start, window_end);
            fade_finished = fade.finished_at(window_end);
        }
        if fade_finished {
            self.pending_fade = None;
        }
        self.next_frame = window_end;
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

    fn project_update_kind(&self, snapshot: &ProjectSnapshot) -> ProjectUpdate {
        match classify_project_audio_update(self.project.project(), snapshot.project()) {
            kerframe_core::ProjectAudioUpdateKind::VisualOnly => ProjectUpdate::VisualOnly,
            kerframe_core::ProjectAudioUpdateKind::AudioParamsOnly => {
                ProjectUpdate::AudioParamsOnly
            }
            kerframe_core::ProjectAudioUpdateKind::StructuralAudio => {
                ProjectUpdate::StructuralAudio
            }
        }
    }

    fn update_project_live(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
    ) -> Result<ProjectUpdate, AudioError> {
        let kind = self.project_update_kind(&snapshot);
        match kind {
            ProjectUpdate::VisualOnly => self.update_project_visual_only(snapshot)?,
            ProjectUpdate::AudioParamsOnly => self.update_project_audio_params(snapshot)?,
            ProjectUpdate::StructuralAudio => Self::update_project(self, snapshot)?,
        }
        Ok(kind)
    }

    fn apply_visual_only(&mut self, snapshot: Arc<ProjectSnapshot>) -> Result<(), AudioError> {
        self.update_project_visual_only(snapshot)
    }

    fn update_project_smooth(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
        playhead_us: i64,
    ) -> Result<bool, AudioError> {
        if self.project_update_kind(&snapshot) != ProjectUpdate::StructuralAudio {
            return Ok(false);
        }
        let window_start = playhead_us.saturating_sub(WINDOW_BEFORE_PLAYHEAD_US);
        let window_end = playhead_us.saturating_add(WINDOW_AFTER_PLAYHEAD_US);
        let crossfade = audio_project_change_touches_window(
            self.project.project(),
            snapshot.project(),
            window_start,
            window_end,
        );
        self.update_project_structural_smooth(snapshot, crossfade)?;
        Ok(true)
    }

    fn set_live_audio_override(&mut self, live: LiveAudioOverride) {
        self.install_live_audio_override(live);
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
