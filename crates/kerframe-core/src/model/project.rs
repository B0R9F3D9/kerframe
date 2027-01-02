//! Root `Project` document, lookup helpers and audio-change classification.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::animation::Animated;
use crate::audio_dsp::AudioMaster;
use crate::error::CoreError;
use crate::geometry::Vec2;
use crate::ids::{AssetId, ClipId, CompoundId, EffectId, LinkGroupId, MarkerId, TrackId};
use crate::time::{Rational, TimeUs};

use super::asset::{Asset, MediaBin};
use super::clip::Clip;
use super::timeline::{CanvasSettings, ColorSpace, Marker, Timeline, Track, TrackKind};

/// Project-wide metadata that never affects rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProjectMetadata {
    #[serde(default = "default_project_name")]
    pub name: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

fn default_project_name() -> String {
    "Untitled".to_owned()
}

impl Default for ProjectMetadata {
    fn default() -> Self {
        Self {
            name: default_project_name(),
            author: None,
            description: None,
        }
    }
}

pub const SCHEMA_VERSION: u32 = 1;

/// Root project document stored in `.kerframe.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub schema_version: u32,
    #[serde(default)]
    pub metadata: ProjectMetadata,
    pub canvas: CanvasSettings,
    #[serde(default)]
    pub assets: BTreeMap<AssetId, Arc<Asset>>,
    #[serde(default)]
    pub timeline: Timeline,
    #[serde(default)]
    pub compounds: BTreeMap<CompoundId, Timeline>,
    #[serde(default)]
    pub bins: Vec<MediaBin>,
    #[serde(default)]
    pub audio_master: AudioMaster,
}

/// Clears `link_group` on clips whose group has fewer than two members anywhere in the project.
/// Called after transactions that remove or overwrite clips so an orphaned group cannot keep
/// rendering as linked.
pub(crate) fn normalize_link_groups(project: &mut Project) {
    fn normalize_timeline(timeline: &mut Timeline, orphaned: &BTreeSet<LinkGroupId>) {
        for track in &mut timeline.tracks {
            let touches_orphan = track.clips.iter().any(|clip| {
                clip.link_group
                    .as_ref()
                    .is_some_and(|g| orphaned.contains(g))
            });
            if !touches_orphan {
                continue;
            }
            let track = Arc::make_mut(track);
            for clip in &mut track.clips {
                if clip
                    .link_group
                    .as_ref()
                    .is_some_and(|group| orphaned.contains(group))
                {
                    Arc::make_mut(clip).link_group = None;
                }
            }
        }
    }

    let mut counts = BTreeMap::<LinkGroupId, usize>::new();
    for timeline in project.timelines() {
        for track in &timeline.tracks {
            for clip in &track.clips {
                if let Some(group) = &clip.link_group {
                    *counts.entry(group.clone()).or_default() += 1;
                }
            }
        }
    }
    let orphaned: BTreeSet<LinkGroupId> = counts
        .into_iter()
        .filter_map(|(group, count)| (count < 2).then_some(group))
        .collect();
    if orphaned.is_empty() {
        return;
    }
    normalize_timeline(&mut project.timeline, &orphaned);
    for timeline in project.compounds.values_mut() {
        normalize_timeline(timeline, &orphaned);
    }
}

impl Project {
    pub(crate) fn clip(&self, track: usize, index: usize) -> Option<&Arc<Clip>> {
        self.timeline.tracks.get(track)?.clips.get(index)
    }

    pub(crate) fn timelines(&self) -> impl Iterator<Item = &Timeline> {
        std::iter::once(&self.timeline).chain(self.compounds.values())
    }

    fn all_tracks(&self) -> impl Iterator<Item = &Arc<Track>> {
        self.timelines().flat_map(|timeline| &timeline.tracks)
    }

    pub(crate) fn track_mut_checked(&mut self, index: usize) -> Result<&mut Track, CoreError> {
        self.track_mut(index)
            .ok_or_else(|| CoreError::validation("track index out of bounds"))
    }

    pub(crate) fn clip_mut_or_err(
        &mut self,
        track_index: usize,
        clip_index: usize,
        clip_id: &ClipId,
    ) -> Result<&mut Clip, CoreError> {
        self.track_mut(track_index)
            .and_then(|track| track.clip_mut(clip_index))
            .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))
    }

    pub(crate) fn asset_or_err(&self, id: &AssetId) -> Result<&Arc<Asset>, CoreError> {
        self.assets
            .get(id)
            .ok_or_else(|| CoreError::UnknownAsset(id.clone()))
    }

    /// Whether the main timeline contains no clips.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.timeline
            .tracks
            .iter()
            .all(|track| track.clips.is_empty())
    }

    /// End of the last clip on the main timeline, excluding work area padding.
    #[must_use]
    pub fn timeline_duration_us(&self) -> TimeUs {
        self.timeline.duration_us()
    }

    pub fn new(canvas: CanvasSettings) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            metadata: ProjectMetadata::default(),
            canvas,
            assets: BTreeMap::new(),
            timeline: Timeline::default(),
            compounds: BTreeMap::new(),
            bins: Vec::new(),
            audio_master: AudioMaster::default(),
        }
    }

    /// Inserts or replaces an asset wrapped in `Arc`.
    pub fn insert_asset(&mut self, asset: Asset) {
        self.assets.insert(asset.id.clone(), Arc::new(asset));
    }

    /// Appends a track wrapped in `Arc`.
    pub fn push_track(&mut self, track: Track) {
        self.timeline.tracks.push(Arc::new(track));
    }

    /// Returns a unique mutable reference to `timeline.tracks[index]` via copy-on-write.
    pub fn track_mut(&mut self, index: usize) -> Option<&mut Track> {
        self.timeline.tracks.get_mut(index).map(Arc::make_mut)
    }

    pub fn find_track(&self, track_id: &TrackId) -> Option<(usize, &Track)> {
        self.timeline
            .tracks
            .iter()
            .enumerate()
            .find(|(_, track)| &track.id == track_id)
            .map(|(index, track)| (index, track.as_ref()))
    }

    pub fn find_marker(&self, marker_id: &MarkerId) -> Option<(usize, &Marker)> {
        self.timeline
            .markers
            .iter()
            .enumerate()
            .find(|(_, marker)| &marker.id == marker_id)
    }

    pub fn find_clip(&self, clip_id: &ClipId) -> Option<(&Track, usize, &Clip)> {
        self.timeline.tracks.iter().find_map(|track| {
            track
                .clips
                .iter()
                .enumerate()
                .find(|(_, clip)| &clip.id == clip_id)
                .map(|(index, clip)| (track.as_ref(), index, clip.as_ref()))
        })
    }

    pub(crate) fn clip_id_exists(&self, clip_id: &ClipId) -> bool {
        self.all_tracks()
            .flat_map(|track| &track.clips)
            .any(|clip| &clip.id == clip_id)
    }

    pub(crate) fn effect_id_exists(&self, effect_id: &EffectId) -> bool {
        self.all_tracks()
            .flat_map(|track| &track.clips)
            .any(|clip| clip.effects.iter().any(|effect| &effect.id == effect_id))
    }

    pub(crate) fn track_id_exists(&self, track_id: &TrackId) -> bool {
        self.all_tracks().any(|track| &track.id == track_id)
    }

    pub(crate) fn marker_id_exists(&self, marker_id: &MarkerId) -> bool {
        self.timelines()
            .flat_map(|timeline| &timeline.markers)
            .any(|marker| &marker.id == marker_id)
    }

    pub(crate) fn link_group_exists(&self, group: &LinkGroupId) -> bool {
        self.all_tracks()
            .flat_map(|track| &track.clips)
            .any(|clip| clip.link_group.as_ref() == Some(group))
    }

    pub fn find_asset(&self, asset_id: &AssetId) -> Option<&Asset> {
        self.assets.get(asset_id).map(Arc::as_ref)
    }
}

/// Helper to construct a [`Vec2`] from plain floats.
pub fn vec2(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y)
}

/// Classification of a committed project snapshot relative to the previous one for the audio
/// playback worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectAudioUpdateKind {
    /// Only visual tracks or other audio-irrelevant state changed; the audio stream is untouched.
    VisualOnly,
    /// Only live-adjustable audio mix parameters (`Track.gain_db`, static `Clip.audio.volume`)
    /// changed. The DSP graph and timing stay intact.
    AudioParamsOnly,
    /// Audio timing, clips, routing, effects, referenced assets or master configuration changed.
    StructuralAudio,
}

/// Returns `true` when two projects are identical after ignoring live-adjustable audio mix
/// parameters (`Track.gain_db` and `Clip.audio.volume`). Callers can skip rebuilding visual
/// previews and re-anchoring playback for commits that only touch these values.
#[must_use]
pub fn projects_equivalent_ignoring_audio_mix_params(previous: &Project, next: &Project) -> bool {
    fn normalized(mut project: Project) -> Project {
        for track in &mut project.timeline.tracks {
            let track = Arc::make_mut(track);
            track.gain_db = 0.0;
            for clip in &mut track.clips {
                let clip = Arc::make_mut(clip);
                if matches!(clip.audio.volume, Animated::Static(_)) {
                    clip.audio.volume = Animated::Static(1.0);
                }
            }
        }
        project
    }

    if previous == next {
        return true;
    }
    normalized(previous.clone()) == normalized(next.clone())
}

fn audio_project_view(
    project: &Project,
    ignore_mix_params: bool,
    window: Option<(TimeUs, TimeUs)>,
) -> Project {
    let mut assets = BTreeMap::new();
    let mut tracks = Vec::new();
    for track in &project.timeline.tracks {
        if track.kind != TrackKind::Audio {
            continue;
        }
        let mut view = (**track).clone();
        view.name.clear();
        view.color = None;
        view.locked = false;
        view.hidden = false;
        view.transitions.clear();
        if let Some((window_start, window_end)) = window {
            view.clips.retain(|clip| {
                clip.timeline_start < window_end && clip.timeline_end() > window_start
            });
        }
        if ignore_mix_params {
            view.gain_db = 0.0;
            for clip in &mut view.clips {
                let clip = Arc::make_mut(clip);
                if matches!(clip.audio.volume, Animated::Static(_)) {
                    clip.audio.volume = Animated::Static(1.0);
                }
            }
        }
        for clip in &view.clips {
            if let Some(asset_id) = clip.asset_id()
                && let Some(asset) = project.assets.get(asset_id)
            {
                assets.insert(asset_id.clone(), Arc::clone(asset));
            }
        }
        tracks.push(Arc::new(view));
    }
    Project {
        schema_version: project.schema_version,
        metadata: ProjectMetadata::default(),
        canvas: CanvasSettings {
            width: 2,
            height: 2,
            fps: Rational::new(1, 1),
            sample_rate: project.canvas.sample_rate,
            color_space: ColorSpace::Bt709,
        },
        assets,
        timeline: Timeline {
            work_area: None,
            markers: Vec::new(),
            tracks,
        },
        compounds: BTreeMap::new(),
        bins: Vec::new(),
        audio_master: project.audio_master,
    }
}

/// Returns `true` when the audible result of both projects is identical: only visual tracks and
/// other audio-irrelevant state may differ. Editing or moving video/text clips therefore never
/// requires touching the audio playback worker.
#[must_use]
pub fn projects_equivalent_for_audio(previous: &Project, next: &Project) -> bool {
    if previous == next {
        return true;
    }
    audio_project_view(previous, false, None) == audio_project_view(next, false, None)
}

/// Returns `true` when the audible result is identical after ignoring live-adjustable mix
/// parameters, so only track gain or static clip volume changed on affected audio tracks.
#[must_use]
pub fn projects_equivalent_for_audio_ignoring_mix_params(
    previous: &Project,
    next: &Project,
) -> bool {
    if previous == next {
        return true;
    }
    audio_project_view(previous, true, None) == audio_project_view(next, true, None)
}

/// Classifies a committed snapshot for the playback worker.
#[must_use]
pub fn classify_project_audio_update(previous: &Project, next: &Project) -> ProjectAudioUpdateKind {
    if previous == next || projects_equivalent_for_audio(previous, next) {
        ProjectAudioUpdateKind::VisualOnly
    } else if projects_equivalent_for_audio_ignoring_mix_params(previous, next) {
        ProjectAudioUpdateKind::AudioParamsOnly
    } else {
        ProjectAudioUpdateKind::StructuralAudio
    }
}

/// Returns `true` when structural audio changes between two projects intersect the playback
/// window `[window_start_us, window_end_us)`. Clip changes entirely outside the window and
/// edits to audio assets not used inside it do not require a crossfade at the playhead.
#[must_use]
pub fn audio_project_change_touches_window(
    previous: &Project,
    next: &Project,
    window_start_us: TimeUs,
    window_end_us: TimeUs,
) -> bool {
    if previous == next {
        return false;
    }
    if window_start_us >= window_end_us {
        return true;
    }
    audio_project_view(previous, false, Some((window_start_us, window_end_us)))
        != audio_project_view(next, false, Some((window_start_us, window_end_us)))
}
