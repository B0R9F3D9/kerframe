use std::sync::Arc;

use kerframe_core::{
    Animated, Asset, AssetStatus, AudioTimeStretch, Clip, Keyframe, Project, ProjectSnapshot,
    TimeRemap, TimeUs, Track, TrackId, TrackKind, audio_dsp_levels, us_to_sample,
};

use crate::fade::{Envelope, Transition, is_contiguous_source};
use crate::fx::{DelayLine, Dynamics, EffectChain, TruePeakLimiter, db_gain, peak};
use crate::live::{GainSmoother, LiveAudioOverride, LiveAudioState};
use crate::resample::{CLIP_SPEED_GRID_FEATURE, CLIP_SPEED_RATIO_FEATURE, ClipRate};
use crate::source::{CLIP_TIME_REMAP_FEATURE, LanePcm, constant_clip_speed};
use crate::{AudioError, AudioSourceProvider, STEREO_CHANNELS, finite, silent_samples};
use rayon::prelude::*;

const DSP_BLOCK: usize = 4096;
const PARALLEL_SAMPLE_WORK: usize = 4096;
const WARMUP_US: TimeUs = 200_000;

fn validate_clip_speed(clip: &Clip, asset: &Asset, target_rate: u32) -> Result<(), AudioError> {
    let constant = constant_clip_speed(clip).ok_or_else(|| AudioError::Unsupported {
        clip_id: clip.id.clone(),
        feature: CLIP_TIME_REMAP_FEATURE,
    })?;
    let speed = ClipRate::from_speed(constant).ok_or_else(|| AudioError::Unsupported {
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
    let resample_speed = if clip.audio.time_stretch == AudioTimeStretch::PitchPreserved {
        ClipRate::UNITY
    } else {
        speed
    };
    if !resample_speed.fits_rates(source_rate, target_rate) {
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
pub struct OfflineMixer<P> {
    provider: P,
    sample_rate: u32,
    position: i64,
    end_frame: i64,
    total_frames: i64,
    levels: Vec<Vec<AudioLane>>,
    timelines: Vec<Vec<LaneTimeline>>,
    order: Vec<(usize, usize)>,
    track_ids: Vec<TrackId>,
    live_audio: LiveAudioOverride,
    live_base_revision: u64,
    discard: i64,
    master_gain: f32,
    master: Option<TruePeakLimiter>,
    parallel: bool,
    failed: bool,
}

struct BuiltMixer {
    sample_rate: u32,
    position: i64,
    end_frame: i64,
    total_frames: i64,
    levels: Vec<Vec<AudioLane>>,
    timelines: Vec<Vec<LaneTimeline>>,
    order: Vec<(usize, usize)>,
    track_ids: Vec<TrackId>,
    discard: i64,
    master_gain: f32,
    master: Option<TruePeakLimiter>,
    parallel: bool,
}

struct MixerPlan {
    sample_rate: u32,
    position: i64,
    end_frame: i64,
    total_frames: i64,
    mapping: Vec<Vec<usize>>,
    order: Vec<(usize, usize, usize)>,
    chains: Vec<Option<EffectChain>>,
    max_track_latency: usize,
    has_solo: bool,
    discard: i64,
    master_gain: f32,
    master: Option<TruePeakLimiter>,
}

struct VoicePlanner<'a> {
    project: &'a Project,
    sample_rate: u32,
    analysis_start: i64,
    analysis_end: i64,
}

impl VoicePlanner<'_> {
    fn online(&self, clip: &Clip) -> bool {
        clip.enabled
            && clip.audio.enabled
            && !matches!(clip.time_remap, TimeRemap::FreezeFrame { .. })
            && clip
                .asset_id()
                .and_then(|asset_id| self.project.find_asset(asset_id))
                .is_some_and(|asset| asset.status != AssetStatus::MissingMedia)
    }

    fn build_voices(&self, track: &Track) -> Result<Vec<ClipVoice>, AudioError> {
        let mut voices = Vec::new();
        for (index, clip) in track.clips.iter().enumerate() {
            if !self.online(clip) {
                continue;
            }
            let previous = index
                .checked_sub(1)
                .and_then(|i| track.clips.get(i))
                .map(AsRef::as_ref)
                .filter(|other| other.timeline_end() == clip.timeline_start);
            let next = track
                .clips
                .get(index + 1)
                .map(AsRef::as_ref)
                .filter(|other| clip.timeline_end() == other.timeline_start);
            if let Some(voice) = self.build_voice(clip, previous, next)? {
                voices.push(voice);
            }
        }
        Ok(voices)
    }

    fn build_voice(
        &self,
        clip: &Arc<Clip>,
        previous: Option<&Clip>,
        next: Option<&Clip>,
    ) -> Result<Option<ClipVoice>, AudioError> {
        let online_previous = previous.filter(|other| self.online(other));
        let online_next = next.filter(|other| self.online(other));
        let cross_in = online_previous
            .and_then(|left| left.audio.crossfade_out.as_ref())
            .map(|fade| Transition::new(clip.timeline_start, fade, self.sample_rate));
        let cross_out = online_next
            .and(clip.audio.crossfade_out.as_ref())
            .map(|fade| Transition::new(clip.timeline_end(), fade, self.sample_rate));
        let asset_id = clip
            .asset_id()
            .ok_or(AudioError::InvalidPcm("audio clip has no source asset"))?;
        let asset = self
            .project
            .assets
            .get(asset_id)
            .ok_or_else(|| kerframe_core::CoreError::UnknownAsset(asset_id.clone()))?;
        let contiguous_in = online_previous.is_some_and(|prior| is_contiguous_source(prior, clip));
        let contiguous_out = online_next.is_some_and(|next| is_contiguous_source(clip, next));
        let source_end = clip.source_end();
        let auto_in = !contiguous_in && (previous.is_some() || clip.source_in > 0);
        let auto_out = !contiguous_out
            && (next.is_some() || source_end.is_none_or(|end| end < asset.metadata.duration_us));
        let envelope = Envelope::new(
            clip,
            self.sample_rate,
            auto_in,
            auto_out,
            cross_in,
            cross_out,
        );
        if envelope.start == envelope.end
            || envelope.end <= self.analysis_start
            || envelope.start >= self.analysis_end
        {
            return Ok(None);
        }
        validate_clip_speed(clip, asset, self.sample_rate)?;
        let initial_gain = match &clip.audio.volume {
            Animated::Static(value) => clamp_gain(*value),
            Animated::Keyframed(_) => 1.0,
        };
        Ok(Some(ClipVoice {
            clip: Arc::clone(clip),
            asset: Arc::clone(asset),
            envelope,
            chain: EffectChain::new(&clip.audio.effects, self.sample_rate)?,
            gain_smoother: GainSmoother::new(initial_gain),
            unavailable: false,
            gain: None,
        }))
    }
}

struct AudioLane {
    track_id: TrackId,
    base_gain: f32,
    gain_smoother: GainSmoother,
    chain: EffectChain,
    compensation: DelayLine,
    sidechain: Option<(usize, usize, Dynamics)>,
    left: Vec<f32>,
    right: Vec<f32>,
}

struct LaneTimeline {
    voices: Vec<ClipVoice>,
    next_voice: usize,
    pcm: [LanePcm; 2],
}

struct ClipVoice {
    clip: Arc<Clip>,
    asset: Arc<Asset>,
    envelope: Envelope,
    chain: EffectChain,
    gain_smoother: GainSmoother,
    unavailable: bool,
    gain: Option<GainCursor>,
}

impl<P: AudioSourceProvider> OfflineMixer<P> {
    /// Builds a plan for the whole project without decoding media.
    pub fn new(project: &Project, provider: P) -> Result<Self, AudioError> {
        Self::with_range(project, provider, None)
    }

    /// Builds a plan for a half-open timeline In/Out range. The bounds are absolute,
    /// rounded independently to output frames. Rendering starts directly at In, using
    /// source context to prime any resampler without traversing preceding project clips.
    /// A requested Out point beyond the last clip is padded with silence.
    pub fn with_range(
        project: &Project,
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
            true,
            true,
        )
    }

    /// Absolute half-open project sample interval, without a microsecond
    /// conversion round-trip for transport or export readers.
    pub fn with_frame_range(
        project: &Project,
        provider: P,
        position: i64,
        end_frame: i64,
    ) -> Result<Self, AudioError> {
        Self::build(project, provider, position, end_frame, true, true)
    }

    pub(crate) fn with_frame_range_preview(
        project: &Project,
        provider: P,
        position: i64,
        end_frame: i64,
    ) -> Result<Self, AudioError> {
        Self::build(project, provider, position, end_frame, true, false)
    }

    pub(crate) fn premaster_range(
        project: &Project,
        provider: P,
        position: i64,
        end_frame: i64,
    ) -> Result<Self, AudioError> {
        Self::build(project, provider, position, end_frame, false, true)
    }

    fn build(
        project: &Project,
        provider: P,
        position: i64,
        end_frame: i64,
        apply_master: bool,
        parallel: bool,
    ) -> Result<Self, AudioError> {
        let parts = Self::build_parts(project, position, end_frame, apply_master, parallel)?;
        Ok(Self::attach(provider, parts))
    }

    fn attach(provider: P, parts: BuiltMixer) -> Self {
        Self {
            provider,
            sample_rate: parts.sample_rate,
            position: parts.position,
            end_frame: parts.end_frame,
            total_frames: parts.total_frames,
            levels: parts.levels,
            timelines: parts.timelines,
            order: parts.order,
            track_ids: parts.track_ids,
            live_audio: LiveAudioOverride::new(),
            live_base_revision: 0,
            discard: parts.discard,
            master_gain: parts.master_gain,
            master: parts.master,
            parallel: parts.parallel,
            failed: false,
        }
    }

    pub(crate) fn reconfigure(
        &mut self,
        project: &Project,
        position: i64,
        end_frame: i64,
        revision: u64,
    ) -> Result<(), AudioError> {
        let parts = Self::build_parts(project, position, end_frame, true, self.parallel)?;
        self.sample_rate = parts.sample_rate;
        self.position = parts.position;
        self.end_frame = parts.end_frame;
        self.total_frames = parts.total_frames;
        self.levels = parts.levels;
        self.timelines = parts.timelines;
        self.order = parts.order;
        self.track_ids = parts.track_ids;
        self.live_base_revision = revision;
        self.discard = parts.discard;
        self.master_gain = parts.master_gain;
        self.master = parts.master;
        self.parallel = parts.parallel;
        self.failed = false;
        Ok(())
    }

    pub(crate) fn with_live_override(
        provider: P,
        snapshot: &ProjectSnapshot,
        live: LiveAudioOverride,
    ) -> Result<Self, AudioError> {
        let project = snapshot.project();
        let end_us = project
            .timeline
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(|clip| clip.timeline_end())
            .max()
            .unwrap_or(0);
        let end_frame = us_to_sample(end_us, project.canvas.sample_rate);
        let mut mixer = Self::with_frame_range_preview(project, provider, 0, end_frame)?;
        mixer.live_audio = live;
        mixer.live_base_revision = snapshot.revision();
        Ok(mixer)
    }

    pub(crate) fn attach_live_override(&mut self, live: LiveAudioOverride) {
        self.live_audio = live;
        self.live_audio
            .retain_base_revision(self.live_base_revision);
    }

    pub(crate) fn advance_visual_snapshot(&mut self, snapshot: &ProjectSnapshot) {
        self.live_base_revision = snapshot.revision();
    }

    pub(crate) fn replace_snapshot(&mut self, snapshot: &ProjectSnapshot) {
        self.live_base_revision = snapshot.revision();
    }

    /// Applies committed `Track.gain_db` / `Clip.audio.volume` values in place without rebuilding
    /// the DSP graph, source windows or playback renderer. Smoothers ramp to the new targets.
    pub(crate) fn apply_project_audio_params(
        &mut self,
        snapshot: &ProjectSnapshot,
    ) -> Result<(), AudioError> {
        let project = snapshot.project();
        for (index, &(level, slot)) in self.order.iter().enumerate() {
            let Some(track_id) = self.track_ids.get(index) else {
                continue;
            };
            let Some(track) = project
                .timeline
                .tracks
                .iter()
                .find(|track| track.id == *track_id)
            else {
                continue;
            };
            let lane = self
                .levels
                .get_mut(level)
                .and_then(|group| group.get_mut(slot))
                .ok_or(AudioError::InvalidPcm("missing live audio lane"))?;
            lane.base_gain = db_gain(track.gain_db);
            let timeline = self
                .timelines
                .get_mut(level)
                .and_then(|group| group.get_mut(slot))
                .ok_or(AudioError::InvalidPcm("missing live audio timeline"))?;
            for voice in &mut timeline.voices {
                if let Some(updated) = track.clips.iter().find(|clip| clip.id == voice.clip.id) {
                    voice.clip = Arc::clone(updated);
                }
            }
        }
        self.live_base_revision = snapshot.revision();
        Ok(())
    }

    fn plan(
        project: &Project,
        position: i64,
        end_frame: i64,
        apply_master: bool,
    ) -> Result<MixerPlan, AudioError> {
        if position < 0 || end_frame < position {
            return Err(AudioError::InvalidRange);
        }
        project.validate()?;
        let sample_rate = project.canvas.sample_rate;
        let graph_active = (apply_master
            && (project.audio_master.gain_db != 0.0
                || project.audio_master.true_peak_dbtp.is_some()))
            || project.timeline.tracks.iter().any(|track| {
                track.kind == TrackKind::Audio
                    && (track.gain_db != 0.0
                        || !track.audio_effects.is_empty()
                        || track.ducking.is_some()
                        || track
                            .clips
                            .iter()
                            .any(|clip| !clip.audio.effects.is_empty()))
            });
        let master = project
            .audio_master
            .true_peak_dbtp
            .filter(|_| apply_master)
            .map(|ceiling| TruePeakLimiter::new(sample_rate, ceiling, 5, 80.0))
            .transpose()?;
        let master_gain = if apply_master {
            db_gain(project.audio_master.gain_db)
        } else {
            1.0
        };
        let mapping = audio_dsp_levels(project)?;
        let mut order = mapping
            .iter()
            .enumerate()
            .flat_map(|(level, tracks)| {
                tracks
                    .iter()
                    .enumerate()
                    .map(move |(slot, &index)| (index, level, slot))
            })
            .collect::<Vec<_>>();
        order.sort_unstable_by_key(|&(index, _, _)| index);
        let mut chains = (0..project.timeline.tracks.len())
            .map(|_| None)
            .collect::<Vec<_>>();
        let mut max_track_latency = 0;
        for &(index, _, _) in &order {
            let chain =
                EffectChain::new(&project.timeline.tracks[index].audio_effects, sample_rate)?;
            max_track_latency = max_track_latency.max(chain.latency_samples());
            chains[index] = Some(chain);
        }
        let latency = i64::try_from(
            max_track_latency + master.as_ref().map_or(0, TruePeakLimiter::latency_samples),
        )
        .map_err(|_| AudioError::SizeOverflow)?;
        let total_frames = end_frame - position;
        let analysis_start = if graph_active && total_frames > 0 {
            position
                .saturating_sub(us_to_sample(WARMUP_US, sample_rate))
                .max(0)
        } else {
            position
        };
        let analysis_end = end_frame
            .checked_add(latency)
            .ok_or(AudioError::SizeOverflow)?;
        let discard = (position - analysis_start)
            .checked_add(latency)
            .ok_or(AudioError::SizeOverflow)?;
        let has_solo = project
            .timeline
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio && t.solo);
        Ok(MixerPlan {
            sample_rate,
            position: analysis_start,
            end_frame: analysis_end,
            total_frames,
            mapping,
            order,
            chains,
            max_track_latency,
            has_solo,
            discard,
            master_gain,
            master,
        })
    }

    fn build_parts(
        project: &Project,
        position: i64,
        end_frame: i64,
        apply_master: bool,
        parallel: bool,
    ) -> Result<BuiltMixer, AudioError> {
        let plan = Self::plan(project, position, end_frame, apply_master)?;
        Self::build_from_plan(project, plan, parallel)
    }

    fn build_from_plan(
        project: &Project,
        mut plan: MixerPlan,
        parallel: bool,
    ) -> Result<BuiltMixer, AudioError> {
        let lookup = |id| {
            project.find_track(id).and_then(|(i, _)| {
                let at = plan
                    .order
                    .binary_search_by_key(&i, |&(order, _, _)| order)
                    .ok()?;
                Some((plan.order[at].1, plan.order[at].2))
            })
        };
        let planner = VoicePlanner {
            project,
            sample_rate: plan.sample_rate,
            analysis_start: plan.position,
            analysis_end: plan.end_frame,
        };
        let mut levels = Vec::new();
        let mut timelines = Vec::new();
        for group in &plan.mapping {
            let mut level = Vec::new();
            let mut timeline_level = Vec::new();
            for &index in group {
                let track = &project.timeline.tracks[index];
                let voices =
                    if !track.mute && (!plan.has_solo || track.solo) && plan.total_frames > 0 {
                        planner.build_voices(track)?
                    } else {
                        Vec::new()
                    };
                let chain = plan.chains[index]
                    .take()
                    .ok_or(AudioError::InvalidPcm("missing track FX chain"))?;
                let compensation =
                    DelayLine::new(plan.max_track_latency - chain.latency_samples())?;
                let sidechain = track.ducking.as_ref().and_then(|duck| {
                    let (input_level, input_slot) = lookup(&duck.source_track_id)?;
                    Some((
                        input_level,
                        input_slot,
                        Dynamics::ducking(plan.sample_rate, duck),
                    ))
                });
                let scratch = DSP_BLOCK;
                let base_gain = db_gain(track.gain_db);
                timeline_level.push(LaneTimeline {
                    voices,
                    next_voice: 0,
                    pcm: [
                        LanePcm::new(track.id.clone()),
                        LanePcm::new(track.id.clone()),
                    ],
                });
                level.push(AudioLane {
                    track_id: track.id.clone(),
                    base_gain,
                    gain_smoother: GainSmoother::new(base_gain),
                    chain,
                    compensation,
                    sidechain,
                    left: silent_samples(scratch)?,
                    right: silent_samples(scratch)?,
                });
            }
            levels.push(level);
            timelines.push(timeline_level);
        }
        let track_ids = plan
            .order
            .iter()
            .map(|&(index, _, _)| project.timeline.tracks[index].id.clone())
            .collect();
        Ok(BuiltMixer {
            sample_rate: plan.sample_rate,
            position: plan.position,
            end_frame: plan.end_frame,
            total_frames: plan.total_frames,
            levels,
            timelines,
            order: plan
                .order
                .into_iter()
                .map(|(_, level, slot)| (level, slot))
                .collect(),
            track_ids,
            discard: plan.discard,
            master_gain: plan.master_gain,
            master: plan.master,
            parallel,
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
        if let Err(error) = self.dsp_mix(left, right) {
            self.failed = true;
            return Err(error);
        }
        Ok(())
    }

    fn dsp_mix(&mut self, left: &mut [f32], right: &mut [f32]) -> Result<(), AudioError> {
        let mut scratch_left = [0.0; DSP_BLOCK];
        let mut scratch_right = [0.0; DSP_BLOCK];
        while self.discard > 0 {
            let count = self.discard.min(DSP_BLOCK as i64) as usize;
            scratch_left[..count].fill(0.0);
            scratch_right[..count].fill(0.0);
            self.mix_graph_block(&mut scratch_left[..count], &mut scratch_right[..count])?;
            self.discard -= count as i64;
        }
        for (left, right) in left.chunks_mut(DSP_BLOCK).zip(right.chunks_mut(DSP_BLOCK)) {
            self.mix_graph_block(left, right)?;
        }
        Ok(())
    }

    fn available(&self, requested: usize) -> usize {
        requested.min(
            usize::try_from(self.end_frame - self.position - self.discard).unwrap_or(usize::MAX),
        )
    }

    fn mix_graph_block(&mut self, left: &mut [f32], right: &mut [f32]) -> Result<(), AudioError> {
        let count = left.len();
        let end = self.position + count as i64;
        let live = self.live_audio.snapshot();
        let revision = self.live_base_revision;
        let sample_rate = self.sample_rate;
        // Only source PCM retrieval is serialized: codec sessions are not shared
        // across DSP tasks. FX state on each branch has a single owner.
        for (group, timelines) in self.levels.iter_mut().zip(&mut self.timelines) {
            for (lane, timeline) in group.iter_mut().zip(timelines) {
                let l = &mut lane.left[..count];
                let r = &mut lane.right[..count];
                l.fill(0.0);
                r.fill(0.0);
                timeline.mix(
                    &mut self.provider,
                    sample_rate,
                    self.position,
                    end,
                    l,
                    r,
                    live.as_ref(),
                    revision,
                )?;
            }
        }
        let total_lanes = self.order.len();
        let use_parallel = self.parallel
            && total_lanes > 1
            && count.saturating_mul(total_lanes) >= PARALLEL_SAMPLE_WORK;
        if use_parallel {
            let live = live.as_ref();
            self.levels.par_iter_mut().flatten().for_each(|lane| {
                process_lane_chain(lane, count, live, revision, sample_rate);
            });
        } else {
            for group in &mut self.levels {
                for lane in group {
                    process_lane_chain(lane, count, live.as_ref(), revision, sample_rate);
                }
            }
        }
        // Level 0 has no sidechain edges by construction; dependent levels
        // only see already-processed input from earlier levels.
        for index in 1..self.levels.len() {
            let (prior, rest) = self.levels.split_at_mut(index);
            let level = &mut rest[0];
            if !level.iter().any(|lane| lane.sidechain.is_some()) {
                continue;
            }
            if use_parallel && level.len() > 1 {
                level.par_iter_mut().for_each(|lane| {
                    let Some((source_level, source_slot)) = lane
                        .sidechain
                        .as_ref()
                        .map(|(level, slot, _)| (*level, *slot))
                    else {
                        return;
                    };
                    let input = &prior[source_level][source_slot];
                    apply_sidechain(lane, &input.left[..count], &input.right[..count], count);
                });
            } else {
                for lane in level {
                    let Some((source_level, source_slot)) = lane
                        .sidechain
                        .as_ref()
                        .map(|(level, slot, _)| (*level, *slot))
                    else {
                        continue;
                    };
                    let input = &prior[source_level][source_slot];
                    apply_sidechain(lane, &input.left[..count], &input.right[..count], count);
                }
            }
        }
        // Fixed track order makes summing independent of rayon worker scheduling.
        for &(level, slot) in &self.order {
            let lane = &self.levels[level][slot];
            mix_static(left, &lane.left[..count], self.master_gain);
            mix_static(right, &lane.right[..count], self.master_gain);
        }
        if let Some(limiter) = &mut self.master {
            for (l, r) in left.iter_mut().zip(right) {
                [*l, *r] = limiter.process([*l, *r]);
            }
        }
        self.position = end;
        Ok(())
    }
}

fn process_lane_chain(
    lane: &mut AudioLane,
    count: usize,
    live: &LiveAudioState,
    revision: u64,
    sample_rate: u32,
) {
    let AudioLane {
        track_id,
        base_gain,
        gain_smoother,
        chain,
        compensation,
        left,
        right,
        ..
    } = lane;
    let target = live
        .track_gain_db(track_id, revision)
        .map(db_gain)
        .unwrap_or(*base_gain);
    gain_smoother.set_target(target, sample_rate);
    if !gain_smoother.is_ramping() {
        let gain = gain_smoother.current();
        for (l, r) in left[..count].iter_mut().zip(&mut right[..count]) {
            [*l, *r] = compensation.apply(chain.process([*l, *r]));
            *l *= gain;
            *r *= gain;
        }
    } else {
        for (l, r) in left[..count].iter_mut().zip(&mut right[..count]) {
            [*l, *r] = compensation.apply(chain.process([*l, *r]));
            let gain = gain_smoother.next();
            *l *= gain;
            *r *= gain;
        }
    }
}

fn apply_sidechain(lane: &mut AudioLane, source_left: &[f32], source_right: &[f32], count: usize) {
    let Some((_, _, dynamics)) = &mut lane.sidechain else {
        return;
    };
    for ((left, right), (&source_l, &source_r)) in lane.left[..count]
        .iter_mut()
        .zip(&mut lane.right[..count])
        .zip(source_left.iter().zip(source_right))
    {
        [*left, *right] = dynamics.apply([*left, *right], peak([source_l, source_r]));
    }
}

impl LaneTimeline {
    fn mix(
        &mut self,
        provider: &mut impl AudioSourceProvider,
        sample_rate: u32,
        position: i64,
        end: i64,
        left: &mut [f32],
        right: &mut [f32],
        live: &LiveAudioState,
        revision: u64,
    ) -> Result<(), AudioError> {
        let mut index = self.next_voice;
        while let Some(voice) = self.voices.get_mut(index) {
            if voice.envelope.start >= end {
                break;
            }
            let start = voice.envelope.start.max(position);
            let stop = voice.envelope.end.min(end);
            let pcm = &mut self.pcm[index % 2];
            if start < stop && !voice.unavailable {
                let offset =
                    usize::try_from(start - position).map_err(|_| AudioError::SizeOverflow)?;
                let limit =
                    usize::try_from(stop - position).map_err(|_| AudioError::SizeOverflow)?;
                let result = voice.mix(VoiceRender {
                    pcm,
                    provider: &mut *provider,
                    sample_rate,
                    start_sample: start,
                    left: &mut left[offset..limit],
                    right: &mut right[offset..limit],
                    live,
                    revision,
                });
                if let Err(AudioError::AssetOffline(_)) = result {
                    voice.unavailable = true;
                    pcm.finish();
                } else {
                    result?;
                }
            }
            if voice.envelope.end <= end {
                pcm.finish();
                if self.next_voice == index {
                    self.next_voice += 1;
                }
            }
            index += 1;
        }
        if self.next_voice == self.voices.len() {
            for pcm in &mut self.pcm {
                pcm.release();
            }
        }
        Ok(())
    }
}

struct VoiceRender<'a, P> {
    pcm: &'a mut LanePcm,
    provider: &'a mut P,
    sample_rate: u32,
    start_sample: i64,
    left: &'a mut [f32],
    right: &'a mut [f32],
    live: &'a LiveAudioState,
    revision: u64,
}

impl ClipVoice {
    fn mix<P: AudioSourceProvider>(
        &mut self,
        render: VoiceRender<'_, P>,
    ) -> Result<(), AudioError> {
        if !render.pcm.is_started() {
            render.pcm.start(
                render.provider,
                &self.asset,
                &self.clip,
                render.sample_rate,
                render.start_sample,
            )?;
        }
        let committed = match &self.clip.audio.volume {
            Animated::Static(value) => Some(*value),
            Animated::Keyframed(_) => None,
        };
        match committed {
            Some(committed) => self.mix_static_volume(render, committed)?,
            None => self.mix_keyframed(render)?,
        }
        Ok(())
    }

    fn mix_static_volume<P: AudioSourceProvider>(
        &mut self,
        render: VoiceRender<'_, P>,
        committed: f32,
    ) -> Result<(), AudioError> {
        let committed_gain = clamp_gain(committed);
        let target = render
            .live
            .clip_volume(&self.clip.id, render.revision)
            .map(clamp_gain)
            .unwrap_or(committed_gain);
        self.gain_smoother.set_target(target, render.sample_rate);
        let [pan_left, pan_right] = pan_gains(self.clip.audio.pan);
        let changes_gain = self.envelope.changes_gain();
        if self.gain_smoother.is_ramping() {
            self.mix_static_ramping(render, pan_left, pan_right, changes_gain)
        } else {
            self.mix_static_steady(render, pan_left, pan_right, changes_gain)
        }
    }

    fn mix_static_ramping<P: AudioSourceProvider>(
        &mut self,
        render: VoiceRender<'_, P>,
        pan_left: f32,
        pan_right: f32,
        changes_gain: bool,
    ) -> Result<(), AudioError> {
        let Self {
            envelope,
            chain,
            gain_smoother,
            ..
        } = self;
        let VoiceRender {
            pcm,
            provider,
            start_sample,
            left,
            right,
            ..
        } = render;
        let mut pos = 0;
        while pos < left.len() {
            let (src_left, src_right) = pcm.read_planar(provider, left.len() - pos)?;
            let end = pos + src_left.len();
            for offset in 0..end - pos {
                let sample = start_sample + (pos + offset) as i64;
                let fade = if changes_gain {
                    envelope.gain(sample)
                } else {
                    1.0
                };
                let volume = gain_smoother.next() * fade;
                let left_gain = volume * pan_left;
                let right_gain = volume * pan_right;
                if chain.is_empty() {
                    add_sample(&mut left[pos + offset], src_left[offset], left_gain);
                    add_sample(&mut right[pos + offset], src_right[offset], right_gain);
                } else {
                    Self::add_processed(
                        chain,
                        &mut left[pos + offset],
                        &mut right[pos + offset],
                        [src_left[offset], src_right[offset]],
                        [left_gain, right_gain],
                    );
                }
            }
            pos = end;
        }
        Ok(())
    }

    fn mix_static_steady<P: AudioSourceProvider>(
        &mut self,
        render: VoiceRender<'_, P>,
        pan_left: f32,
        pan_right: f32,
        changes_gain: bool,
    ) -> Result<(), AudioError> {
        let Self {
            envelope, chain, ..
        } = self;
        let gain = self.gain_smoother.current();
        let (left_gain, right_gain) = (gain * pan_left, gain * pan_right);
        let VoiceRender {
            pcm,
            provider,
            start_sample,
            left,
            right,
            ..
        } = render;
        let mut pos = 0;
        while pos < left.len() {
            let (src_left, src_right) = pcm.read_planar(provider, left.len() - pos)?;
            let end = pos + src_left.len();
            if !chain.is_empty() {
                for (offset, ((dst_l, dst_r), (&src_l, &src_r))) in left[pos..end]
                    .iter_mut()
                    .zip(&mut right[pos..end])
                    .zip(src_left.iter().zip(src_right))
                    .enumerate()
                {
                    let fade = if changes_gain {
                        envelope.gain(start_sample + (pos + offset) as i64)
                    } else {
                        1.0
                    };
                    Self::add_processed(
                        chain,
                        dst_l,
                        dst_r,
                        [src_l, src_r],
                        [left_gain * fade, right_gain * fade],
                    );
                }
            } else if changes_gain {
                mix_faded_static(
                    envelope,
                    start_sample + pos as i64,
                    &mut left[pos..end],
                    &mut right[pos..end],
                    src_left,
                    src_right,
                    left_gain,
                    right_gain,
                );
            } else {
                mix_static(&mut left[pos..end], src_left, left_gain);
                mix_static(&mut right[pos..end], src_right, right_gain);
            }
            pos = end;
        }
        Ok(())
    }

    fn mix_keyframed<P: AudioSourceProvider>(
        &mut self,
        render: VoiceRender<'_, P>,
    ) -> Result<(), AudioError> {
        let Self {
            clip,
            envelope,
            chain,
            gain,
            ..
        } = self;
        let Animated::Keyframed(keys) = &clip.audio.volume else {
            return Ok(());
        };
        let [pan_left, pan_right] = pan_gains(clip.audio.pan);
        let changes_gain = envelope.changes_gain();
        let sample_rate = render.sample_rate;
        let start_sample = render.start_sample;
        let gain = gain
            .get_or_insert_with(|| GainCursor::new(keys, start_sample, sample_rate, clip.as_ref()));
        let VoiceRender {
            pcm,
            provider,
            left,
            right,
            ..
        } = render;
        let mut pos = 0;
        while pos < left.len() {
            let (src_left, src_right) = pcm.read_planar(provider, left.len() - pos)?;
            let end = pos + src_left.len();
            for (offset, ((dst_l, dst_r), (&src_l, &src_r))) in left[pos..end]
                .iter_mut()
                .zip(&mut right[pos..end])
                .zip(src_left.iter().zip(src_right))
                .enumerate()
            {
                let fade = if changes_gain {
                    envelope.gain(start_sample + (pos + offset) as i64)
                } else {
                    1.0
                };
                let volume = gain.next(keys) * fade;
                Self::add_processed(
                    chain,
                    dst_l,
                    dst_r,
                    [src_l, src_r],
                    [volume * pan_left, volume * pan_right],
                );
            }
            pos = end;
        }
        Ok(())
    }

    fn add_processed(
        chain: &mut EffectChain,
        left: &mut f32,
        right: &mut f32,
        input: [f32; 2],
        gain: [f32; 2],
    ) {
        if chain.is_empty() {
            add_sample(left, input[0], gain[0]);
            add_sample(right, input[1], gain[1]);
        } else {
            // Clip effects are pre-fader/pre-pan and must keep tracking the
            // raw clip signal even while a fade or crossfade is at zero.
            let input = [
                finite(input[0].clamp(-f32::MAX, f32::MAX)),
                finite(input[1].clamp(-f32::MAX, f32::MAX)),
            ];
            let [l, r] = chain.process(input);
            add_sample(left, l, gain[0]);
            add_sample(right, r, gain[1]);
        }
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

fn mix_faded_static(
    envelope: &Envelope,
    base_frame: i64,
    left: &mut [f32],
    right: &mut [f32],
    src_left: &[f32],
    src_right: &[f32],
    left_gain: f32,
    right_gain: f32,
) {
    let frames = left.len();
    if frames == 0 {
        return;
    }
    let end_frame = base_frame.saturating_add(frames as i64);
    let (entry, exit) = envelope.gain_windows();
    let mut points = [
        base_frame, end_frame, base_frame, base_frame, base_frame, base_frame,
    ];
    let mut count = 2;
    for (window_start, window_end) in [entry, exit].into_iter().flatten() {
        for point in [
            window_start.clamp(base_frame, end_frame),
            window_end.clamp(base_frame, end_frame),
        ] {
            if !points[..count].contains(&point) {
                points[count] = point;
                count += 1;
            }
        }
    }
    points[..count].sort_unstable();
    for segment in points[..count].windows(2) {
        let segment_start = segment[0];
        let segment_end = segment[1];
        if segment_start >= segment_end {
            continue;
        }
        let lo = usize::try_from(segment_start - base_frame).unwrap_or(0);
        let hi = usize::try_from(segment_end - base_frame)
            .unwrap_or(frames)
            .min(frames);
        if lo >= hi {
            continue;
        }
        let faded = entry.is_some_and(|(start, end)| segment_start >= start && segment_start < end)
            || exit.is_some_and(|(start, end)| segment_start >= start && segment_start < end);
        if faded {
            for offset in lo..hi {
                let fade = envelope.gain(base_frame + offset as i64);
                add_sample(&mut left[offset], src_left[offset], left_gain * fade);
                add_sample(&mut right[offset], src_right[offset], right_gain * fade);
            }
        } else {
            mix_static(&mut left[lo..hi], &src_left[lo..hi], left_gain);
            mix_static(&mut right[lo..hi], &src_right[lo..hi], right_gain);
        }
    }
}

struct GainCursor {
    right: usize,
    quotient: i128,
    remainder: u64,
    rate: u64,
    step: u64,
    step_remainder: u64,
    timeline_start: TimeUs,
    duration: TimeUs,
}

impl GainCursor {
    fn new(keys: &[Keyframe<f32>], frame: i64, rate: u32, clip: &Clip) -> Self {
        let ticks = i128::from(frame) * 1_000_000;
        let divisor = i128::from(rate);
        let rate = u64::from(rate);
        let mut cursor = Self {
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

    fn next(&mut self, keys: &[Keyframe<f32>]) -> f32 {
        let time = self.local_time();
        self.quotient += i128::from(self.step);
        self.remainder += self.step_remainder;
        if self.remainder >= self.rate {
            self.remainder -= self.rate;
            self.quotient += 1;
        }
        while keys.get(self.right).is_some_and(|key| key.time_us <= time) {
            self.right += 1;
        }
        let value = match (
            self.right.checked_sub(1).and_then(|i| keys.get(i)),
            keys.get(self.right),
        ) {
            (Some(left), Some(right)) => left.sample_to(right, time),
            (Some(key), None) | (None, Some(key)) => key.value,
            (None, None) => 0.0,
        };
        clamp_gain(value)
    }
}
