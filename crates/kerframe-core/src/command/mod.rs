//! Public edit command model (`EditCommand`, `PropertyChange`, `AnimatedProperty`,
//! `Transaction`, `EditSource`, `TrimEdge`) and the command dispatcher.
//!
//! Public commands are strictly typed and serializable; `ProjectEngine` maintains
//! structurally-shared project snapshots for atomic `Undo/Redo`.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::audio_dsp::{AudioEffect, AudioMaster, AudioTimeStretch, Ducking};
use crate::effects::{Effect, EffectParam};
use crate::error::CoreError;
use crate::geometry::{BlendMode, Crop, LayerParam, Mask, Rgba, Vec2};
use crate::ids::{AssetId, ClipId, EffectId, LinkGroupId, MarkerId, MediaBinId, TrackId};
pub use crate::model::TrimEdge;
use crate::model::{
    Asset, AssetMetadata, AudioChannelMode, AudioCrossfade, CanvasSettings, Clip, Marker,
    MarkerColor, ProjectMetadata, TextClipData, TimeRemap,
};
use crate::time::TimeUs;

mod asset_track;
mod bins;
mod clip;
mod detach;
mod keyframe;
mod links;
mod markers;
mod property;
mod ripple;

/// Origin of a transaction, shown in history as `[UI]` / `[MCP]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EditSource {
    #[default]
    Human,
    Agent,
}

/// Atomic unit of undo/redo: one transaction equals one history step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transaction {
    pub label: String,
    #[serde(default)]
    pub source: EditSource,
    pub commands: Vec<EditCommand>,
}

impl Transaction {
    pub fn new(label: impl Into<String>, source: EditSource, commands: Vec<EditCommand>) -> Self {
        Self {
            label: label.into(),
            source,
            commands,
        }
    }
}

/// Typed identifier of an animatable clip property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "property", rename_all = "snake_case")]
pub enum AnimatedProperty {
    TransformPosition,
    TransformScale,
    TransformRotation,
    Opacity,
    AudioVolume,
    LayerParam {
        param: LayerParam,
    },
    EffectParam {
        effect_id: EffectId,
        param: EffectParam,
    },
}

/// Strictly typed property change used by `SetProperty` (no string paths).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "property", rename_all = "snake_case")]
pub enum PropertyChange {
    ClipEnabled {
        clip_id: ClipId,
        enabled: bool,
    },
    TimeRemap {
        clip_id: ClipId,
        value: TimeRemap,
    },
    TransformPosition {
        clip_id: ClipId,
        value: Vec2,
    },
    TransformScale {
        clip_id: ClipId,
        value: f32,
    },
    TransformRotation {
        clip_id: ClipId,
        value: f32,
    },
    TransformFit {
        clip_id: ClipId,
        value: crate::geometry::FitMode,
    },
    TransformFlip {
        clip_id: ClipId,
        flip_x: bool,
        flip_y: bool,
    },
    TransformAnchor {
        clip_id: ClipId,
        value: Vec2,
    },
    Opacity {
        clip_id: ClipId,
        value: f32,
    },
    VideoFade {
        clip_id: ClipId,
        edge: TrimEdge,
        duration_us: TimeUs,
    },
    Mask {
        clip_id: ClipId,
        #[serde(default)]
        effect_id: Option<EffectId>,
        value: Option<Mask>,
    },
    Crop {
        clip_id: ClipId,
        value: Crop,
    },
    BlendMode {
        clip_id: ClipId,
        value: BlendMode,
    },
    LayerParam {
        clip_id: ClipId,
        param: LayerParam,
        value: f32,
    },
    LayerBorderColor {
        clip_id: ClipId,
        value: Rgba,
    },
    EffectEnabled {
        clip_id: ClipId,
        effect_id: EffectId,
        enabled: bool,
    },
    EffectParam {
        clip_id: ClipId,
        effect_id: EffectId,
        param: EffectParam,
        value: f32,
    },
    EffectColorParam {
        clip_id: ClipId,
        effect_id: EffectId,
        param: EffectParam,
        value: [f32; 3],
    },
    EffectLutAssetId {
        clip_id: ClipId,
        effect_id: EffectId,
        asset_id: Option<AssetId>,
    },
    EffectKeyColor {
        clip_id: ClipId,
        effect_id: EffectId,
        value: Rgba,
    },
    AudioEnabled {
        clip_id: ClipId,
        enabled: bool,
    },
    ScaleAudioVolume {
        clip_id: ClipId,
        multiplier: f32,
    },
    AudioVolume {
        clip_id: ClipId,
        value: f32,
    },
    AudioPan {
        clip_id: ClipId,
        value: f32,
    },
    AudioFade {
        clip_id: ClipId,
        fade_in_us: TimeUs,
        fade_out_us: TimeUs,
    },
    AudioStreamIndex {
        clip_id: ClipId,
        stream_index: u32,
    },
    AudioChannelMode {
        clip_id: ClipId,
        value: AudioChannelMode,
    },
    AudioMicroFade {
        clip_id: ClipId,
        duration_us: TimeUs,
    },
    AudioCrossfade {
        clip_id: ClipId,
        value: Option<AudioCrossfade>,
    },
    TextClip {
        clip_id: ClipId,
        value: TextClipData,
    },
    ClipAudioEffects {
        clip_id: ClipId,
        value: Vec<AudioEffect>,
    },
    AudioTimeStretch {
        clip_id: ClipId,
        value: AudioTimeStretch,
    },
    TrackAudioEffects {
        track_id: TrackId,
        value: Vec<AudioEffect>,
    },
    TrackDucking {
        track_id: TrackId,
        value: Option<Ducking>,
    },
    AudioMaster {
        value: AudioMaster,
    },
    TrackLocked {
        track_id: TrackId,
        locked: bool,
    },
    TrackHidden {
        track_id: TrackId,
        hidden: bool,
    },
    TrackColor {
        track_id: TrackId,
        color: Option<crate::model::TrackColor>,
    },
    TrackGain {
        track_id: TrackId,
        gain_db: f32,
    },
    TrackMute {
        track_id: TrackId,
        mute: bool,
    },
    TrackSolo {
        track_id: TrackId,
        solo: bool,
    },
    TrackName {
        track_id: TrackId,
        name: String,
    },
    ProjectMetadata {
        value: ProjectMetadata,
    },
}

impl PropertyChange {
    pub fn clip_id(&self) -> Option<&ClipId> {
        match self {
            Self::TrackLocked { .. }
            | Self::TrackHidden { .. }
            | Self::TrackColor { .. }
            | Self::TrackGain { .. }
            | Self::TrackMute { .. }
            | Self::TrackAudioEffects { .. }
            | Self::TrackDucking { .. }
            | Self::AudioMaster { .. }
            | Self::TrackSolo { .. }
            | Self::TrackName { .. }
            | Self::ProjectMetadata { .. } => None,
            Self::ClipEnabled { clip_id, .. }
            | Self::TimeRemap { clip_id, .. }
            | Self::TransformPosition { clip_id, .. }
            | Self::TransformScale { clip_id, .. }
            | Self::TransformRotation { clip_id, .. }
            | Self::TransformFit { clip_id, .. }
            | Self::TransformFlip { clip_id, .. }
            | Self::TransformAnchor { clip_id, .. }
            | Self::Opacity { clip_id, .. }
            | Self::VideoFade { clip_id, .. }
            | Self::Mask { clip_id, .. }
            | Self::Crop { clip_id, .. }
            | Self::BlendMode { clip_id, .. }
            | Self::LayerParam { clip_id, .. }
            | Self::LayerBorderColor { clip_id, .. }
            | Self::EffectEnabled { clip_id, .. }
            | Self::EffectParam { clip_id, .. }
            | Self::EffectColorParam { clip_id, .. }
            | Self::EffectLutAssetId { clip_id, .. }
            | Self::EffectKeyColor { clip_id, .. }
            | Self::AudioEnabled { clip_id, .. }
            | Self::ScaleAudioVolume { clip_id, .. }
            | Self::AudioVolume { clip_id, .. }
            | Self::AudioPan { clip_id, .. }
            | Self::AudioFade { clip_id, .. }
            | Self::AudioStreamIndex { clip_id, .. }
            | Self::AudioChannelMode { clip_id, .. }
            | Self::AudioMicroFade { clip_id, .. }
            | Self::AudioCrossfade { clip_id, .. }
            | Self::ClipAudioEffects { clip_id, .. }
            | Self::AudioTimeStretch { clip_id, .. }
            | Self::TextClip { clip_id, .. } => Some(clip_id),
        }
    }
}

/// Serializable public edit intent (used by UI, MCP `apply_edits` and JSON logs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum EditCommand {
    AddAsset {
        asset: Asset,
    },
    RemoveAsset {
        asset_id: AssetId,
    },
    RelinkAsset {
        asset_id: AssetId,
        relative_path: String,
        fallback_absolute_path: String,
        metadata: AssetMetadata,
    },
    AddTrack {
        track: crate::model::Track,
    },
    RemoveTrack {
        track_id: TrackId,
    },
    ReorderTrack {
        track_id: TrackId,
        new_index: usize,
    },
    SetWorkArea {
        range: Option<(TimeUs, TimeUs)>,
    },
    AddMarker {
        marker: Marker,
    },
    RemoveMarker {
        marker_id: MarkerId,
    },
    MoveMarker {
        marker_id: MarkerId,
        time_us: TimeUs,
    },
    SetMarkerLabel {
        marker_id: MarkerId,
        name: String,
    },
    SetMarkerColor {
        marker_id: MarkerId,
        color: Option<MarkerColor>,
    },
    DetachAudio {
        video_clip_id: ClipId,
        target_audio_track_id: TrackId,
    },
    DuplicateClips {
        clip_ids: Vec<ClipId>,
        delta_us: TimeUs,
        target_track_offset: i32,
    },
    InsertClip {
        track_id: TrackId,
        clip: Box<Clip>,
        ripple_scope: crate::model::RippleScope,
    },
    OverwriteClip {
        track_id: TrackId,
        clip: Box<Clip>,
    },
    RippleDeleteGap {
        track_id: TrackId,
        start_us: TimeUs,
        #[serde(default)]
        ripple_scope: crate::model::RippleScope,
    },
    LinkClips {
        clip_ids: Vec<ClipId>,
        #[serde(default)]
        link_group: Option<LinkGroupId>,
    },
    UnlinkClips {
        clip_ids: Vec<ClipId>,
    },
    RippleDelete {
        clip_id: ClipId,
        #[serde(default)]
        ripple_scope: crate::model::RippleScope,
    },
    RippleDeleteClips {
        clip_ids: Vec<ClipId>,
        #[serde(default)]
        ripple_scope: crate::model::RippleScope,
    },
    RippleTrimClip {
        clip_id: ClipId,
        edge: TrimEdge,
        new_boundary: TimeUs,
        #[serde(default)]
        ripple_scope: crate::model::RippleScope,
    },
    RippleTrimClips {
        clip_ids: Vec<ClipId>,
        edge: TrimEdge,
        new_boundary: TimeUs,
        #[serde(default)]
        ripple_scope: crate::model::RippleScope,
    },
    AddClip {
        track_id: TrackId,
        clip: Box<Clip>,
    },
    RemoveClip {
        clip_id: ClipId,
    },
    SplitClip {
        clip_id: ClipId,
        at_us: TimeUs,
    },
    TrimClip {
        clip_id: ClipId,
        edge: TrimEdge,
        /// New absolute timeline boundary: new `timeline_start` for `Start`, new end for `End`.
        new_boundary: TimeUs,
    },
    MoveClip {
        clip_id: ClipId,
        target_track_id: TrackId,
        timeline_start: TimeUs,
    },
    SetCanvasSettings {
        canvas: CanvasSettings,
    },
    SetProperty {
        change: PropertyChange,
    },
    AddEffect {
        clip_id: ClipId,
        effect: Effect,
        #[serde(default)]
        index: Option<usize>,
    },
    RemoveEffect {
        clip_id: ClipId,
        effect_id: EffectId,
    },
    ReorderEffect {
        clip_id: ClipId,
        effect_id: EffectId,
        new_index: usize,
    },
    AddKeyframe {
        clip_id: ClipId,
        property: AnimatedProperty,
        keyframe: crate::animation::Keyframe<crate::geometry::AnimatedValue>,
    },
    RemoveKeyframe {
        clip_id: ClipId,
        property: AnimatedProperty,
        time_us: TimeUs,
    },
    ImportSubtitles {
        track_id: TrackId,
        clips: Vec<Clip>,
    },
    CreateBin {
        bin_id: MediaBinId,
        name: String,
        #[serde(default)]
        parent_id: Option<MediaBinId>,
    },
    RenameBin {
        bin_id: MediaBinId,
        name: String,
    },
    RemoveBin {
        bin_id: MediaBinId,
    },
    MoveAssetToBin {
        asset_id: AssetId,
        #[serde(default)]
        bin_id: Option<MediaBinId>,
    },
}

/// Identifiers removed by committed transactions; later forward transactions may not reuse them.
#[derive(Debug, Clone, Default)]
pub(crate) struct RetiredIds {
    pub(crate) assets: BTreeSet<AssetId>,
    pub(crate) tracks: BTreeSet<TrackId>,
    pub(crate) clips: BTreeSet<ClipId>,
    pub(crate) effects: BTreeSet<EffectId>,
    pub(crate) bins: BTreeSet<MediaBinId>,
    pub(crate) markers: BTreeSet<MarkerId>,
}

/// Split and duplicate IDs have deterministic bases. Only the chosen suffix
/// depends on history that may predate the recovery checkpoint.
pub(crate) struct EditIds<'a> {
    pub(crate) retired: &'a RetiredIds,
    pub(crate) recorded: Vec<u32>,
    pub(crate) replay: Option<&'a [u32]>,
}

impl EditIds<'_> {
    fn allocate<T>(
        &mut self,
        candidate: impl Fn(u32) -> T,
        mut available: impl FnMut(&T) -> bool,
    ) -> Result<T, CoreError> {
        let range = match self.replay {
            Some(ids) => {
                let suffix = ids
                    .get(self.recorded.len())
                    .copied()
                    .filter(|n| *n != 0)
                    .ok_or_else(|| CoreError::validation("invalid journal ID suffix"))?;
                suffix..=suffix
            }
            None => 1..=u32::MAX,
        };
        for suffix in range {
            let id = candidate(suffix);
            if available(&id) {
                self.recorded.push(suffix);
                return Ok(id);
            }
        }
        Err(CoreError::validation("generated ID unavailable"))
    }
}

pub(crate) fn apply_move_clips_group(
    project: &mut crate::model::Project,
    moves: &[(ClipId, TrackId, TimeUs)],
) -> Result<(), CoreError> {
    clip::apply_move_clips_group(project, moves)
}

#[derive(Default)]
pub(crate) struct FreshInsertGroups {
    used: BTreeSet<LinkGroupId>,
    next_suffix: u32,
}

impl FreshInsertGroups {
    pub(crate) fn reserve_commands(&mut self, commands: &[EditCommand]) {
        for command in commands {
            if let EditCommand::InsertClip { clip, .. } | EditCommand::OverwriteClip { clip, .. } =
                command
                && let Some(group) = &clip.link_group
            {
                self.used.insert(group.clone());
            }
        }
    }

    pub(crate) fn next(&mut self, project: &crate::model::Project) -> LinkGroupId {
        loop {
            self.next_suffix = self.next_suffix.wrapping_add(1).max(1);
            let candidate = LinkGroupId::new(format!("group_insert_{}", self.next_suffix));
            if !project.link_group_exists(&candidate) && self.used.insert(candidate.clone()) {
                return candidate;
            }
        }
    }

    pub(crate) fn next_with_base(
        &mut self,
        project: &crate::model::Project,
        base: &str,
    ) -> LinkGroupId {
        let first = LinkGroupId::new(base.to_owned());
        if !first.as_str().is_empty()
            && !project.link_group_exists(&first)
            && self.used.insert(first.clone())
        {
            return first;
        }
        for suffix in 2u32..=u32::MAX {
            let candidate = LinkGroupId::new(format!("{base}_{suffix}"));
            if !project.link_group_exists(&candidate) && self.used.insert(candidate.clone()) {
                return candidate;
            }
        }
        LinkGroupId::new(format!("{base}_overflow"))
    }
}

struct CommandContext<'a, 'ids> {
    project: &'a mut crate::model::Project,
    ids: &'a mut EditIds<'ids>,
    insert_link_group: Option<LinkGroupId>,
    split_link_group: Option<&'a LinkGroupId>,
    fresh_groups: &'a mut FreshInsertGroups,
}

impl CommandContext<'_, '_> {
    fn apply(&mut self, command: &EditCommand) -> Result<(), CoreError> {
        if let Some(result) = self.apply_lifecycle(command) {
            return result;
        }
        if let Some(result) = self.apply_ripple(command) {
            return result;
        }
        if let Some(result) = self.apply_asset_track(command) {
            return result;
        }
        if let Some(result) = self.apply_marker_bin(command) {
            return result;
        }
        self.apply_effect_keyframe(command)
            .unwrap_or_else(|| Err(CoreError::validation("unhandled edit command")))
    }

    fn apply_lifecycle(&mut self, command: &EditCommand) -> Option<Result<(), CoreError>> {
        Some(match command {
            EditCommand::DetachAudio {
                video_clip_id,
                target_audio_track_id,
            } => detach::apply(self.project, video_clip_id, target_audio_track_id, self.ids),
            EditCommand::DuplicateClips {
                clip_ids,
                delta_us,
                target_track_offset,
            } => clip::duplicate(
                self.project,
                clip_ids,
                *delta_us,
                *target_track_offset,
                self.ids,
            ),
            EditCommand::InsertClip {
                track_id,
                clip,
                ripple_scope,
            } => clip::insert(
                self.project,
                track_id,
                clip,
                *ripple_scope,
                self.ids,
                self.insert_link_group.clone(),
                self.fresh_groups,
            ),
            EditCommand::OverwriteClip { track_id, clip } => clip::overwrite(
                self.project,
                track_id,
                clip,
                self.ids,
                self.insert_link_group.clone(),
            ),
            EditCommand::LinkClips {
                clip_ids,
                link_group,
            } => links::apply_link_clips(self.project, clip_ids, link_group.as_ref()),
            EditCommand::UnlinkClips { clip_ids } => {
                links::apply_unlink_clips(self.project, clip_ids)
            }
            EditCommand::AddClip { track_id, clip } => {
                clip::apply_add_clip(self.project, track_id, clip)
            }
            EditCommand::RemoveClip { clip_id } => clip::apply_remove_clip(self.project, clip_id),
            EditCommand::SplitClip { clip_id, at_us } => clip::apply_split_clip(
                self.project,
                clip_id,
                *at_us,
                self.ids,
                self.split_link_group,
            ),
            EditCommand::TrimClip {
                clip_id,
                edge,
                new_boundary,
            } => clip::apply_trim_clip(self.project, clip_id, *edge, *new_boundary),
            EditCommand::MoveClip {
                clip_id,
                target_track_id,
                timeline_start,
            } => clip::apply_move_clip(self.project, clip_id, target_track_id, *timeline_start),
            EditCommand::ImportSubtitles { track_id, clips } => {
                clip::apply_import_subtitles(self.project, track_id, clips)
            }
            _ => return None,
        })
    }

    fn apply_ripple(&mut self, command: &EditCommand) -> Option<Result<(), CoreError>> {
        Some(match command {
            EditCommand::RippleDeleteGap {
                track_id,
                start_us,
                ripple_scope,
            } => ripple::apply_ripple_delete_gap(self.project, track_id, *start_us, *ripple_scope),
            EditCommand::RippleDelete {
                clip_id,
                ripple_scope,
            } => ripple::apply_ripple_delete(self.project, clip_id, *ripple_scope),
            EditCommand::RippleDeleteClips {
                clip_ids,
                ripple_scope,
            } => ripple::apply_ripple_delete_clips(self.project, clip_ids, *ripple_scope),
            EditCommand::RippleTrimClip {
                clip_id,
                edge,
                new_boundary,
                ripple_scope,
            } => ripple::apply_ripple_trim_clip(
                self.project,
                clip_id,
                *edge,
                *new_boundary,
                *ripple_scope,
            ),
            EditCommand::RippleTrimClips {
                clip_ids,
                edge,
                new_boundary,
                ripple_scope,
            } => ripple::apply_ripple_trim_clips(
                self.project,
                clip_ids,
                *edge,
                *new_boundary,
                *ripple_scope,
            ),
            _ => return None,
        })
    }

    fn apply_asset_track(&mut self, command: &EditCommand) -> Option<Result<(), CoreError>> {
        Some(match command {
            EditCommand::AddAsset { asset } => asset_track::apply_add_asset(self.project, asset),
            EditCommand::RemoveAsset { asset_id } => {
                asset_track::apply_remove_asset(self.project, asset_id)
            }
            EditCommand::RelinkAsset {
                asset_id,
                relative_path,
                fallback_absolute_path,
                metadata,
            } => asset_track::apply_relink_asset(
                self.project,
                asset_id,
                relative_path,
                fallback_absolute_path,
                metadata,
            ),
            EditCommand::AddTrack { track } => asset_track::apply_add_track(self.project, track),
            EditCommand::RemoveTrack { track_id } => {
                asset_track::apply_remove_track(self.project, track_id)
            }
            EditCommand::ReorderTrack {
                track_id,
                new_index,
            } => asset_track::apply_reorder_track(self.project, track_id, *new_index),
            EditCommand::SetWorkArea { range } => {
                self.project.timeline.work_area = *range;
                Ok(())
            }
            EditCommand::SetCanvasSettings { canvas } => {
                asset_track::apply_set_canvas(self.project, canvas)
            }
            _ => return None,
        })
    }

    fn apply_marker_bin(&mut self, command: &EditCommand) -> Option<Result<(), CoreError>> {
        Some(match command {
            EditCommand::AddMarker { marker } => markers::apply_add_marker(self.project, marker),
            EditCommand::RemoveMarker { marker_id } => {
                markers::apply_remove_marker(self.project, marker_id)
            }
            EditCommand::MoveMarker { marker_id, time_us } => {
                markers::apply_move_marker(self.project, marker_id, *time_us)
            }
            EditCommand::SetMarkerLabel { marker_id, name } => {
                markers::apply_set_marker_label(self.project, marker_id, name)
            }
            EditCommand::SetMarkerColor { marker_id, color } => {
                markers::apply_set_marker_color(self.project, marker_id, *color)
            }
            EditCommand::CreateBin {
                bin_id,
                name,
                parent_id,
            } => bins::apply_create_bin(self.project, bin_id, name, parent_id.as_ref()),
            EditCommand::RenameBin { bin_id, name } => {
                bins::apply_rename_bin(self.project, bin_id, name)
            }
            EditCommand::RemoveBin { bin_id } => bins::apply_remove_bin(self.project, bin_id),
            EditCommand::MoveAssetToBin { asset_id, bin_id } => {
                bins::apply_move_asset_to_bin(self.project, asset_id, bin_id.as_ref())
            }
            _ => return None,
        })
    }

    fn apply_effect_keyframe(&mut self, command: &EditCommand) -> Option<Result<(), CoreError>> {
        Some(match command {
            EditCommand::SetProperty { change } => {
                property::apply_set_property(self.project, change)
            }
            EditCommand::AddEffect {
                clip_id,
                effect,
                index,
            } => clip::apply_add_effect(self.project, clip_id, effect, *index),
            EditCommand::RemoveEffect { clip_id, effect_id } => {
                clip::apply_remove_effect(self.project, clip_id, effect_id)
            }
            EditCommand::ReorderEffect {
                clip_id,
                effect_id,
                new_index,
            } => clip::apply_reorder_effect(self.project, clip_id, effect_id, *new_index),
            EditCommand::AddKeyframe {
                clip_id,
                property,
                keyframe,
            } => keyframe::apply_add_keyframe(self.project, clip_id, property, keyframe),
            EditCommand::RemoveKeyframe {
                clip_id,
                property,
                time_us,
            } => keyframe::apply_remove_keyframe(self.project, clip_id, property, *time_us),
            _ => return None,
        })
    }
}

pub(crate) fn apply_command(
    project: &mut crate::model::Project,
    command: &EditCommand,
    ids: &mut EditIds<'_>,
    insert_link_group: Option<LinkGroupId>,
    split_link_group: Option<&LinkGroupId>,
    fresh_groups: &mut FreshInsertGroups,
) -> Result<(), CoreError> {
    let mut context = CommandContext {
        project,
        ids,
        insert_link_group,
        split_link_group,
        fresh_groups,
    };
    context.apply(command)
}

pub(super) fn locate_track(
    project: &crate::model::Project,
    track_id: &TrackId,
) -> Result<usize, CoreError> {
    project
        .timeline
        .tracks
        .iter()
        .position(|track| &track.id == track_id)
        .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))
}

fn writable_track(project: &crate::model::Project, id: &TrackId) -> Result<usize, CoreError> {
    let i = locate_track(project, id)?;
    if project.timeline.tracks[i].locked {
        return Err(CoreError::validation(format!("track {id} is locked")));
    }
    Ok(i)
}

pub(super) fn locate_effect(
    project: &crate::model::Project,
    clip_id: &ClipId,
    effect_id: &EffectId,
) -> Result<(usize, usize, usize), CoreError> {
    let (track_index, clip_index) = project.locate_clip(clip_id)?;
    let clip = project
        .timeline
        .tracks
        .get(track_index)
        .and_then(|track| track.clips.get(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    let effect_index = clip
        .effects
        .iter()
        .position(|effect| &effect.id == effect_id)
        .ok_or_else(|| CoreError::UnknownEffect(effect_id.clone()))?;
    Ok((track_index, clip_index, effect_index))
}

pub(super) fn ensure_clip_id_unique(
    project: &crate::model::Project,
    clip_id: &ClipId,
) -> Result<(), CoreError> {
    if clip_id.as_str().is_empty() {
        return Err(CoreError::validation("clip id must not be empty"));
    }
    if project.clip_id_exists(clip_id) {
        return Err(CoreError::DuplicateId {
            kind: "clip",
            id: clip_id.to_string(),
        });
    }
    Ok(())
}

pub(super) fn ensure_effect_id_unique(
    project: &crate::model::Project,
    effect_id: &EffectId,
) -> Result<(), CoreError> {
    if project.effect_id_exists(effect_id) {
        return Err(CoreError::DuplicateId {
            kind: "effect",
            id: effect_id.to_string(),
        });
    }
    Ok(())
}
