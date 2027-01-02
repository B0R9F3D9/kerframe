//! Structural validation of projects, timelines, tracks, clips and audio routing.

use crate::audio_dsp::dynamics;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::audio_dsp::AudioTimeStretch;
use crate::effects::EffectKind;
use crate::error::CoreError;
use crate::ids::{AssetId, CompoundId};
use crate::time::TimeUs;

use super::asset::AssetKind;
use super::clip::{Clip, ClipContent, TextClipData, TimeRemap};
use super::project::{Project, SCHEMA_VERSION};
use super::timeline::{Timeline, Track, TrackKind};
use super::transition::Transition;

impl Project {
    /// Validates every structural invariant of the model.
    pub fn validate(&self) -> Result<(), CoreError> {
        self.validate_for_audio().map(drop)
    }

    /// Validates the project and returns main timeline tracks in DSP dependency order.
    pub fn validate_for_audio(&self) -> Result<Vec<Vec<usize>>, CoreError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(CoreError::InvalidSchemaVersion {
                found: self.schema_version,
                expected: SCHEMA_VERSION,
            });
        }
        self.canvas.validate()?;
        self.audio_master.validate()?;
        self.validate_bins()?;
        for (asset_id, asset) in &self.assets {
            if asset_id != &asset.id {
                return Err(CoreError::validation(format!(
                    "asset map key {asset_id} does not match asset.id {}",
                    asset.id
                )));
            }
            asset.validate()?;
        }
        for timeline in std::iter::once(&self.timeline).chain(self.compounds.values()) {
            if timeline.work_area.is_some_and(|(a, b)| a < 0 || a >= b) {
                return Err(CoreError::validation("invalid work area"));
            }
            validate_markers(&timeline.markers)?;
        }
        self.validate_compounds()?;
        self.validate_unique_ids()?;
        for track in &self.timeline.tracks {
            self.validate_track(track)?;
        }
        for (compound_id, timeline) in &self.compounds {
            if compound_id.as_str().is_empty() {
                return Err(CoreError::validation("compound id must not be empty"));
            }
            for track in &timeline.tracks {
                self.validate_track(track)?;
            }
            audio_dsp_levels_in_tracks(&timeline.tracks)?;
        }
        self.audio_dsp_levels()
    }

    fn validate_bins(&self) -> Result<(), CoreError> {
        let mut ids = BTreeSet::new();
        for bin in &self.bins {
            if bin.id.as_str().is_empty() {
                return Err(CoreError::validation("media bin id must not be empty"));
            }
            if !ids.insert(bin.id.clone()) {
                return Err(CoreError::DuplicateId {
                    kind: "media_bin",
                    id: bin.id.to_string(),
                });
            }
            if bin.name.trim().is_empty() {
                return Err(CoreError::validation("media bin name must not be empty"));
            }
            if let Some(parent_id) = &bin.parent_id {
                if parent_id == &bin.id {
                    return Err(CoreError::validation(format!(
                        "media bin {} cannot be its own parent",
                        bin.id
                    )));
                }
                if !self.bins.iter().any(|candidate| &candidate.id == parent_id) {
                    return Err(CoreError::validation(format!(
                        "media bin {} references unknown parent {parent_id}",
                        bin.id
                    )));
                }
            }
        }
        let mut seen_assets = BTreeSet::new();
        for bin in &self.bins {
            let mut cursor = bin.parent_id.as_ref();
            let mut steps = 0usize;
            while let Some(parent_id) = cursor {
                steps += 1;
                if steps > self.bins.len() + 1 {
                    return Err(CoreError::validation(format!(
                        "media bin {} has a parent cycle",
                        bin.id
                    )));
                }
                let Some(parent) = self
                    .bins
                    .iter()
                    .find(|candidate| &candidate.id == parent_id)
                else {
                    break;
                };
                if parent.id == bin.id {
                    return Err(CoreError::validation(format!(
                        "media bin {} has a parent cycle",
                        bin.id
                    )));
                }
                cursor = parent.parent_id.as_ref();
            }
            for asset_id in &bin.asset_ids {
                if !self.assets.contains_key(asset_id) {
                    return Err(CoreError::validation(format!(
                        "media bin {} references unknown asset {asset_id}",
                        bin.id
                    )));
                }
                if !seen_assets.insert(asset_id.clone()) {
                    return Err(CoreError::validation(format!(
                        "asset {asset_id} appears in more than one media bin"
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_compounds(&self) -> Result<(), CoreError> {
        let mut edges: BTreeMap<CompoundId, BTreeSet<CompoundId>> = self
            .compounds
            .keys()
            .map(|id| (id.clone(), BTreeSet::new()))
            .collect();
        let mut top_level_refs = BTreeSet::new();
        for timeline in std::iter::once(&self.timeline).chain(self.compounds.values()) {
            for track in &timeline.tracks {
                for clip in &track.clips {
                    let Some(compound_id) = clip.compound_id() else {
                        continue;
                    };
                    if !self.compounds.contains_key(compound_id) {
                        return Err(CoreError::validation(format!(
                            "clip {} references unknown compound {compound_id}",
                            clip.id
                        )));
                    }
                }
            }
        }
        for track in &self.timeline.tracks {
            for clip in &track.clips {
                if let Some(compound_id) = clip.compound_id() {
                    top_level_refs.insert(compound_id.clone());
                }
            }
        }
        for (source, timeline) in &self.compounds {
            let Some(targets) = edges.get_mut(source) else {
                continue;
            };
            for track in &timeline.tracks {
                for clip in &track.clips {
                    if let Some(target) = clip.compound_id() {
                        targets.insert(target.clone());
                    }
                }
            }
        }
        let mut state = BTreeMap::new();
        let mut depths = BTreeMap::new();
        for compound_id in self.compounds.keys() {
            let depth = compound_depth(compound_id, &edges, &mut state, &mut depths)?;
            if depth > MAX_COMPOUND_DEPTH {
                return Err(CoreError::validation(format!(
                    "compound nesting depth exceeds {MAX_COMPOUND_DEPTH}"
                )));
            }
        }
        for compound_id in &top_level_refs {
            let depth = compound_depth(compound_id, &edges, &mut state, &mut depths)?;
            if depth > MAX_COMPOUND_DEPTH {
                return Err(CoreError::validation(format!(
                    "compound nesting depth exceeds {MAX_COMPOUND_DEPTH}"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_track(&self, track: &Track) -> Result<(), CoreError> {
        if !(-96.0..=24.0).contains(&track.gain_db)
            || (track.kind != TrackKind::Audio && track.gain_db != 0.)
        {
            return Err(CoreError::validation("invalid track gain"));
        }
        if track.id.as_str().is_empty() {
            return Err(CoreError::validation("track id must not be empty"));
        }
        if track.kind != TrackKind::Audio
            && (!track.audio_effects.is_empty() || track.ducking.is_some())
        {
            return Err(CoreError::validation(
                "audio effects and ducking require an audio track",
            ));
        }
        if track.audio_effects.len() > crate::audio_dsp::MAX_AUDIO_EFFECTS {
            return Err(CoreError::validation("too many track audio effects"));
        }
        for effect in &track.audio_effects {
            effect.validate()?;
        }
        for clip in &track.clips {
            self.validate_clip(track.kind, clip)?;
        }
        validate_track_sequence(track)?;
        self.validate_transitions(track)?;
        self.validate_audio_crossfades(track)
    }

    pub(crate) fn repair_track_transitions(&mut self, track_index: usize) {
        let Some(mut track) = self
            .timeline
            .tracks
            .get(track_index)
            .map(|track| (**track).clone())
        else {
            return;
        };
        if track.kind == TrackKind::Audio {
            track.transitions.clear();
            self.timeline.tracks[track_index] = Arc::new(track);
            return;
        }
        let mut original = std::mem::take(&mut track.transitions);
        original.sort_by_key(|transition| {
            track
                .clips
                .iter()
                .find(|clip| clip.id == transition.left_clip_id)
                .map_or(TimeUs::MAX, |clip| clip.timeline_end())
        });
        let mut kept: Vec<Transition> = Vec::new();
        let mut pairs = BTreeSet::new();
        let mut previous_left_end: Option<TimeUs> = None;
        for transition in original {
            let pair = (
                transition.left_clip_id.clone(),
                transition.right_clip_id.clone(),
            );
            if pairs.contains(&pair) {
                continue;
            }
            let Some(left_index) = track
                .clips
                .iter()
                .position(|clip| clip.id == transition.left_clip_id)
            else {
                continue;
            };
            let Some(right_index) = track
                .clips
                .iter()
                .position(|clip| clip.id == transition.right_clip_id)
            else {
                continue;
            };
            if right_index != left_index + 1 {
                continue;
            }
            let left = &track.clips[left_index];
            let right = &track.clips[right_index];
            if left.timeline_end() != right.timeline_start {
                continue;
            }
            if previous_left_end.is_some_and(|previous| left.timeline_end() < previous) {
                continue;
            }
            if self
                .validate_transition_handles(
                    left,
                    right,
                    transition.overlap_after_end(),
                    transition.overlap_before_start(),
                )
                .is_err()
            {
                continue;
            }
            let overlap_ok = track.clips.iter().all(|clip| {
                let mut before: TimeUs = kept
                    .iter()
                    .filter(|existing| existing.right_clip_id == clip.id)
                    .map(Transition::overlap_before_start)
                    .sum();
                let mut after: TimeUs = kept
                    .iter()
                    .filter(|existing| existing.left_clip_id == clip.id)
                    .map(Transition::overlap_after_end)
                    .sum();
                if transition.right_clip_id == clip.id {
                    before = before.saturating_add(transition.overlap_before_start());
                }
                if transition.left_clip_id == clip.id {
                    after = after.saturating_add(transition.overlap_after_end());
                }
                before.saturating_add(after) <= clip.duration
            });
            if !overlap_ok {
                continue;
            }
            pairs.insert(pair);
            previous_left_end = Some(left.timeline_end());
            kept.push(transition);
        }
        track.transitions = kept;
        self.timeline.tracks[track_index] = Arc::new(track);
    }

    fn validate_transitions(&self, track: &Track) -> Result<(), CoreError> {
        if track.kind == TrackKind::Audio && !track.transitions.is_empty() {
            return Err(CoreError::validation(format!(
                "track {} is audio: use AudioParams.crossfade_out instead of Track.transitions",
                track.id
            )));
        }
        let mut pairs = BTreeSet::new();
        let mut previous_left_end: Option<TimeUs> = None;
        for transition in &track.transitions {
            if transition.id.as_str().is_empty() {
                return Err(CoreError::validation("transition id must not be empty"));
            }
            if transition.duration_us <= 0 {
                return Err(CoreError::validation(
                    "transition duration_us must be positive",
                ));
            }
            transition.validate_params()?;
            if !pairs.insert((
                transition.left_clip_id.clone(),
                transition.right_clip_id.clone(),
            )) {
                return Err(CoreError::validation(
                    "duplicate transition for the same clip pair",
                ));
            }
            let left_index = track
                .clips
                .iter()
                .position(|clip| clip.id == transition.left_clip_id)
                .ok_or_else(|| {
                    CoreError::validation(format!(
                        "transition {} references unknown left clip {}",
                        transition.id, transition.left_clip_id
                    ))
                })?;
            let right_index = track
                .clips
                .iter()
                .position(|clip| clip.id == transition.right_clip_id)
                .ok_or_else(|| {
                    CoreError::validation(format!(
                        "transition {} references unknown right clip {}",
                        transition.id, transition.right_clip_id
                    ))
                })?;
            if right_index != left_index + 1 {
                return Err(CoreError::validation(
                    "transitions require adjacent clips on the same track",
                ));
            }
            let left = &track.clips[left_index];
            let right = &track.clips[right_index];
            if left.timeline_end() != right.timeline_start {
                return Err(CoreError::validation(
                    "transitions require touching adjacent clips",
                ));
            }
            if let Some(previous) = previous_left_end
                && left.timeline_end() < previous
            {
                return Err(CoreError::validation(
                    "track transitions must be ordered by left clip end",
                ));
            }
            previous_left_end = Some(left.timeline_end());
            self.validate_transition_handles(
                left,
                right,
                transition.overlap_after_end(),
                transition.overlap_before_start(),
            )?;
        }
        for clip in &track.clips {
            let before_start: TimeUs = track
                .transitions
                .iter()
                .filter(|transition| transition.right_clip_id == clip.id)
                .map(Transition::overlap_before_start)
                .sum();
            let after_end: TimeUs = track
                .transitions
                .iter()
                .filter(|transition| transition.left_clip_id == clip.id)
                .map(Transition::overlap_after_end)
                .sum();
            if before_start.saturating_add(after_end) > clip.duration {
                return Err(CoreError::validation(format!(
                    "transitions on clip {} overlap beyond its duration",
                    clip.id
                )));
            }
        }
        Ok(())
    }

    fn validate_transition_handles(
        &self,
        left: &Clip,
        right: &Clip,
        need_left_tail: TimeUs,
        need_right_head: TimeUs,
    ) -> Result<(), CoreError> {
        if need_left_tail > 0
            && let Some((_, tail)) = self.clip_handles(left)?
            && tail < need_left_tail
        {
            return Err(CoreError::validation(
                "transition exceeds left clip available tail handle",
            ));
        }
        if need_right_head > 0
            && let Some((head, _)) = self.clip_handles(right)?
            && head < need_right_head
        {
            return Err(CoreError::validation(
                "transition exceeds right clip available head handle",
            ));
        }
        Ok(())
    }

    /// Returns `(head, tail)` timeline handles in microseconds, or `None` for static clips
    /// that hold their frame indefinitely.
    fn clip_handles(&self, clip: &Clip) -> Result<Option<(TimeUs, TimeUs)>, CoreError> {
        if matches!(clip.time_remap, TimeRemap::FreezeFrame { .. }) {
            return Ok(None);
        }
        let (source_limit, source_in, source_end) = match &clip.content {
            ClipContent::Media { asset_id } => {
                let asset = self.assets.get(asset_id).ok_or_else(|| {
                    CoreError::validation(format!("clip {} references unknown asset", clip.id))
                })?;
                if asset.kind.is_static() {
                    return Ok(None);
                }
                (
                    asset.metadata.duration_us,
                    clip.source_in,
                    clip.source_end().ok_or_else(|| {
                        CoreError::validation(format!("clip {} source range overflows", clip.id))
                    })?,
                )
            }
            ClipContent::Text(_) | ClipContent::Adjustment => return Ok(None),
            ClipContent::Compound { compound_id } => {
                let timeline = self.compounds.get(compound_id).ok_or_else(|| {
                    CoreError::validation(format!(
                        "clip {} references unknown compound {compound_id}",
                        clip.id
                    ))
                })?;
                (
                    max_timeline_end(timeline),
                    clip.source_in,
                    clip.source_end().ok_or_else(|| {
                        CoreError::validation(format!("clip {} source range overflows", clip.id))
                    })?,
                )
            }
        };
        let reversed = clip.time_remap.is_reversed();
        let available_head = if reversed {
            source_limit.saturating_sub(source_end)
        } else {
            source_in.max(0)
        };
        let available_tail = if reversed {
            source_in.max(0)
        } else {
            source_limit.saturating_sub(source_end)
        };
        match &clip.time_remap {
            TimeRemap::Constant { speed, .. } => {
                if !speed.is_finite() || *speed <= 0.0 {
                    return Err(CoreError::validation(format!(
                        "clip {} has invalid constant speed",
                        clip.id
                    )));
                }
                Ok(Some((
                    ((available_head.max(0) as f64) / *speed).floor().max(0.0) as TimeUs,
                    ((available_tail.max(0) as f64) / *speed).floor().max(0.0) as TimeUs,
                )))
            }
            TimeRemap::SpeedCurve { curve, .. } => {
                let start_speed = curve.speed_at(0);
                if !start_speed.is_finite() || start_speed <= 0.0 {
                    return Err(CoreError::validation(format!(
                        "clip {} has invalid speed curve",
                        clip.id
                    )));
                }
                let head = ((available_head.max(0) as f64) / start_speed)
                    .floor()
                    .max(0.0) as TimeUs;
                let base_source = curve.integral_us(clip.duration).ok_or_else(|| {
                    CoreError::validation(format!("clip {} source range overflows", clip.id))
                })?;
                let limit = base_source
                    .checked_add(available_tail.max(0))
                    .ok_or_else(|| {
                        CoreError::validation(format!("clip {} handle range overflows", clip.id))
                    })?;
                let absolute = curve.inverse_integral_us(limit).ok_or_else(|| {
                    CoreError::validation(format!("clip {} handle range overflows", clip.id))
                })?;
                let tail = absolute.saturating_sub(clip.duration).max(0);
                Ok(Some((head, tail)))
            }
            TimeRemap::FreezeFrame { .. } => Ok(None),
        }
    }

    fn validate_audio_crossfades(&self, track: &Track) -> Result<(), CoreError> {
        let mut previous_handle = 0;
        for (index, left) in track.clips.iter().enumerate() {
            let Some(transition) = &left.audio.crossfade_out else {
                previous_handle = 0;
                continue;
            };
            let Some(right) = track.clips.get(index + 1) else {
                return Err(CoreError::validation("audio crossfade has no next clip"));
            };
            if track.kind != TrackKind::Audio
                || right.id != transition.next_clip_id
                || left.timeline_end() != right.timeline_start
            {
                return Err(CoreError::validation(
                    "audio crossfade needs touching adjacent clips on one audio track",
                ));
            }
            let (before, after) = transition.lengths();
            if before.saturating_add(previous_handle) > left.duration || after > right.duration {
                return Err(CoreError::validation(
                    "audio crossfades overlap or exceed clip durations",
                ));
            }
            previous_handle = after;
            let left_limit = self.clip_source_limit(left).ok_or_else(|| {
                CoreError::validation("audio crossfade requires a media or compound clip")
            })?;
            let right_limit = self.clip_source_limit(right).ok_or_else(|| {
                CoreError::validation("audio crossfade requires a media or compound clip")
            })?;
            let left_total = left
                .time_remap
                .source_duration_us(left.duration)
                .ok_or_else(|| CoreError::validation("audio crossfade source range overflows"))?;
            let left_extended = left
                .duration
                .checked_add(after)
                .and_then(|duration| left.time_remap.source_duration_us(duration))
                .ok_or_else(|| CoreError::validation("audio crossfade source range overflows"))?;
            let left_ok = if left.time_remap.is_reversed() {
                left.source_in
                    .checked_add(left_total)
                    .and_then(|end| end.checked_sub(left_extended))
                    .is_some_and(|start| start >= 0)
            } else {
                left.source_in
                    .checked_add(left_extended)
                    .is_some_and(|end| end <= left_limit)
            };
            let right_total = right
                .time_remap
                .source_duration_us(right.duration)
                .ok_or_else(|| CoreError::validation("audio crossfade source range overflows"))?;
            let right_before = right
                .time_remap
                .source_before_start_us(before)
                .ok_or_else(|| CoreError::validation("audio crossfade source range overflows"))?;
            let right_ok = if right.time_remap.is_reversed() {
                right
                    .source_in
                    .checked_add(right_total)
                    .and_then(|end| end.checked_add(right_before))
                    .is_some_and(|end| end <= right_limit)
            } else {
                right
                    .source_in
                    .checked_sub(right_before)
                    .is_some_and(|start| start >= 0)
            };
            if !left_ok || !right_ok {
                return Err(CoreError::validation(
                    "audio crossfade requires source samples on both sides of the edit",
                ));
            }
        }
        Ok(())
    }

    fn clip_source_limit(&self, clip: &Clip) -> Option<TimeUs> {
        match &clip.content {
            ClipContent::Media { asset_id } => self
                .assets
                .get(asset_id)
                .map(|asset| asset.metadata.duration_us),
            ClipContent::Compound { compound_id } => {
                self.compounds.get(compound_id).map(max_timeline_end)
            }
            ClipContent::Text(_) | ClipContent::Adjustment => None,
        }
    }

    fn validate_clip(&self, track_kind: TrackKind, clip: &Clip) -> Result<(), CoreError> {
        self.validate_clip_bounds(clip)?;
        self.validate_clip_properties(clip)?;
        self.validate_clip_content(track_kind, clip)
    }

    fn validate_clip_bounds(&self, clip: &Clip) -> Result<(), CoreError> {
        if clip.id.as_str().is_empty() {
            return Err(CoreError::validation("clip id must not be empty"));
        }
        if clip.timeline_start < 0 {
            return Err(CoreError::validation(format!(
                "clip {} has negative timeline_start",
                clip.id
            )));
        }
        if clip.duration <= 0 {
            return Err(CoreError::validation(format!(
                "clip {} must have positive duration",
                clip.id
            )));
        }
        if clip.timeline_start.checked_add(clip.duration).is_none() {
            return Err(CoreError::validation(format!(
                "clip {} timeline range overflows TimeUs",
                clip.id
            )));
        }
        clip.time_remap.validate()?;
        if let TimeRemap::FreezeFrame { source_time_us } = &clip.time_remap {
            match &clip.content {
                ClipContent::Media { asset_id } => {
                    let asset = self
                        .assets
                        .get(asset_id)
                        .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
                    if *source_time_us > asset.metadata.duration_us {
                        return Err(CoreError::validation(format!(
                            "freeze frame source_time_us {source_time_us} exceeds asset {} duration {}",
                            asset.id, asset.metadata.duration_us
                        )));
                    }
                }
                _ => {
                    return Err(CoreError::validation(
                        "freeze frame time remap requires a media asset",
                    ));
                }
            }
        }
        if clip
            .link_group
            .as_ref()
            .is_some_and(|group| group.as_str().is_empty())
        {
            return Err(CoreError::validation(format!(
                "clip {} has an empty link_group",
                clip.id
            )));
        }
        Ok(())
    }

    fn validate_clip_content(&self, track_kind: TrackKind, clip: &Clip) -> Result<(), CoreError> {
        match &clip.content {
            ClipContent::Media { asset_id } => {
                self.validate_media_clip(track_kind, clip, asset_id)?;
            }
            ClipContent::Text(text) => validate_text_clip(track_kind, clip, text)?,
            ClipContent::Adjustment => {
                if !matches!(track_kind, TrackKind::Video | TrackKind::OverlayText) {
                    return Err(CoreError::validation(format!(
                        "adjustment clip {} is only allowed on Video and Overlay/Text tracks",
                        clip.id
                    )));
                }
                if clip.source_in != 0 {
                    return Err(CoreError::validation(format!(
                        "adjustment clip {} must keep source_in at 0",
                        clip.id
                    )));
                }
            }
            ClipContent::Compound { compound_id } => {
                if !matches!(track_kind, TrackKind::Video | TrackKind::Audio) {
                    return Err(CoreError::validation(format!(
                        "compound clip {} is only allowed on Video and Audio tracks",
                        clip.id
                    )));
                }
                if clip.source_in < 0 {
                    return Err(CoreError::validation(format!(
                        "clip {} has negative source_in",
                        clip.id
                    )));
                }
                let timeline = self.compounds.get(compound_id).ok_or_else(|| {
                    CoreError::validation(format!(
                        "clip {} references unknown compound {compound_id}",
                        clip.id
                    ))
                })?;
                let source_end = clip.source_end().ok_or_else(|| {
                    CoreError::validation(format!("clip {} source range overflows", clip.id))
                })?;
                let nested_end = max_timeline_end(timeline);
                if source_end > nested_end {
                    return Err(CoreError::validation(format!(
                        "compound clip {} source_end {source_end} exceeds nested timeline end {nested_end}",
                        clip.id
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_clip_properties(&self, clip: &Clip) -> Result<(), CoreError> {
        clip.transform.validate(clip.duration)?;
        clip.crop.validate()?;
        if clip.video_fade_in_us < 0 || clip.video_fade_out_us < 0 {
            return Err(CoreError::validation(format!(
                "clip {} video fades must be non-negative",
                clip.id
            )));
        }
        clip.layer_params.validate(clip.duration)?;
        clip.mask
            .as_ref()
            .map_or(Ok(()), |mask| mask.validate(clip.duration))?;
        clip.audio.validate(clip.duration)?;
        validate_time_stretch(clip)?;
        self.validate_effects(clip)
    }

    fn validate_media_clip(
        &self,
        track_kind: TrackKind,
        clip: &Clip,
        asset_id: &AssetId,
    ) -> Result<(), CoreError> {
        let asset = self
            .assets
            .get(asset_id)
            .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
        let compatible = match track_kind {
            TrackKind::Video => asset.kind.is_visual(),
            TrackKind::Audio => matches!(asset.kind, AssetKind::Video | AssetKind::Audio),
            TrackKind::OverlayText => false,
        };
        if !compatible {
            return Err(CoreError::validation(format!(
                "clip {} with {:?} asset cannot be placed on {:?} track",
                clip.id, asset.kind, track_kind
            )));
        }
        if track_kind == TrackKind::Audio
            && !asset.metadata.has_audio_stream(clip.audio.stream_index)
        {
            return Err(CoreError::validation(format!(
                "clip {} references missing audio stream_index {} on asset {}",
                clip.id, clip.audio.stream_index, asset.id
            )));
        }
        if asset.kind.is_static() {
            if clip.source_in != 0 {
                return Err(CoreError::validation(format!(
                    "static clip {} must keep source_in at 0",
                    clip.id
                )));
            }
            return Ok(());
        }
        if clip.source_in < 0 {
            return Err(CoreError::validation(format!(
                "clip {} has negative source_in",
                clip.id
            )));
        }
        let source_end = clip.source_end().ok_or_else(|| {
            CoreError::validation(format!("clip {} source range overflows", clip.id))
        })?;
        if source_end > asset.metadata.duration_us {
            return Err(CoreError::validation(format!(
                "clip {} source range [{}; {}] exceeds asset {} duration {}",
                clip.id, clip.source_in, source_end, asset.id, asset.metadata.duration_us
            )));
        }
        Ok(())
    }

    fn validate_unique_ids(&self) -> Result<(), CoreError> {
        let mut track_ids = BTreeSet::new();
        let mut clip_ids = BTreeSet::new();
        let mut effect_ids = BTreeSet::new();
        let mut transition_ids = BTreeSet::new();
        let mut marker_ids = BTreeSet::new();
        for timeline in std::iter::once(&self.timeline).chain(self.compounds.values()) {
            for marker in &timeline.markers {
                if !marker_ids.insert(marker.id.clone()) {
                    return Err(CoreError::DuplicateId {
                        kind: "marker",
                        id: marker.id.to_string(),
                    });
                }
            }
            for track in &timeline.tracks {
                if !track_ids.insert(track.id.clone()) {
                    return Err(CoreError::DuplicateId {
                        kind: "track",
                        id: track.id.to_string(),
                    });
                }
                for transition in &track.transitions {
                    if !transition_ids.insert(transition.id.clone()) {
                        return Err(CoreError::DuplicateId {
                            kind: "transition",
                            id: transition.id.to_string(),
                        });
                    }
                }
                for clip in &track.clips {
                    if !clip_ids.insert(clip.id.clone()) {
                        return Err(CoreError::DuplicateId {
                            kind: "clip",
                            id: clip.id.to_string(),
                        });
                    }
                    for effect in &clip.effects {
                        if !effect_ids.insert(effect.id.clone()) {
                            return Err(CoreError::DuplicateId {
                                kind: "effect",
                                id: effect.id.to_string(),
                            });
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn audio_dsp_levels(&self) -> Result<Vec<Vec<usize>>, CoreError> {
        audio_dsp_levels_in_tracks(&self.timeline.tracks)
    }
}

fn validate_markers(markers: &[super::timeline::Marker]) -> Result<(), CoreError> {
    let mut previous_time: Option<TimeUs> = None;
    for marker in markers {
        if marker.id.as_str().trim().is_empty() {
            return Err(CoreError::validation("marker id must not be empty"));
        }
        if marker.time_us < 0 {
            return Err(CoreError::validation("marker time_us must be non-negative"));
        }
        if let Some(previous) = previous_time
            && marker.time_us < previous
        {
            return Err(CoreError::validation(
                "timeline markers must be ordered by time_us",
            ));
        }
        previous_time = Some(marker.time_us);
    }
    Ok(())
}

const MAX_COMPOUND_DEPTH: usize = 8;

fn max_timeline_end(timeline: &Timeline) -> TimeUs {
    timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .map(|clip| clip.timeline_end())
        .max()
        .unwrap_or(0)
}

fn compound_depth(
    compound_id: &CompoundId,
    edges: &BTreeMap<CompoundId, BTreeSet<CompoundId>>,
    state: &mut BTreeMap<CompoundId, u8>,
    depths: &mut BTreeMap<CompoundId, usize>,
) -> Result<usize, CoreError> {
    if let Some(depth) = depths.get(compound_id) {
        return Ok(*depth);
    }
    match state.get(compound_id).copied().unwrap_or(0) {
        1 => {
            return Err(CoreError::validation(format!(
                "compound reference cycle at {compound_id}"
            )));
        }
        2 => {
            return Ok(*depths.get(compound_id).unwrap_or(&1));
        }
        _ => {}
    }
    state.insert(compound_id.clone(), 1);
    let mut depth = 1;
    if let Some(children) = edges.get(compound_id) {
        for child in children {
            let child_depth = compound_depth(child, edges, state, depths)?;
            depth = depth.max(child_depth.saturating_add(1));
        }
    }
    state.insert(compound_id.clone(), 2);
    depths.insert(compound_id.clone(), depth);
    Ok(depth)
}

fn validate_time_stretch(clip: &Clip) -> Result<(), CoreError> {
    if clip.audio.time_stretch != AudioTimeStretch::PitchPreserved {
        return Ok(());
    }
    match &clip.time_remap {
        TimeRemap::Constant {
            speed,
            reverse: false,
        } if (0.125..=8.0).contains(speed) => Ok(()),
        _ => Err(CoreError::validation(
            "pitch-preserving stretch requires TimeRemap::Constant in 0.125×..8× without reverse",
        )),
    }
}

fn validate_text_clip(
    track_kind: TrackKind,
    clip: &Clip,
    text: &TextClipData,
) -> Result<(), CoreError> {
    if track_kind != TrackKind::OverlayText {
        return Err(CoreError::validation(format!(
            "text clip {} is only allowed on Overlay/Text tracks",
            clip.id
        )));
    }
    if clip.source_in != 0 {
        return Err(CoreError::validation(format!(
            "text clip {} must keep source_in at 0",
            clip.id
        )));
    }
    text.style.validate()?;
    let mut previous_end: Option<TimeUs> = None;
    for word in &text.words {
        if word.text.trim().is_empty() {
            return Err(CoreError::validation(format!(
                "word in clip {} must have non-empty text",
                clip.id
            )));
        }
        if word.start_us < 0 || word.end_us <= word.start_us || word.end_us > clip.duration {
            return Err(CoreError::validation(format!(
                "word timing [{}; {}] in clip {} must be a non-empty interval inside [0; {}]",
                word.start_us, word.end_us, clip.id, clip.duration
            )));
        }
        if let Some(previous) = previous_end
            && word.start_us < previous
        {
            return Err(CoreError::validation(format!(
                "word timings in clip {} overlap or are unsorted",
                clip.id
            )));
        }
        previous_end = Some(word.end_us);
    }
    Ok(())
}

impl Project {
    fn validate_effects(&self, clip: &Clip) -> Result<(), CoreError> {
        let mut seen = BTreeSet::new();
        for effect in &clip.effects {
            effect.validate(clip.duration)?;
            if let EffectKind::ColorGrade {
                lut_asset_id: Some(lut_id),
                ..
            } = &effect.kind
            {
                let asset = self
                    .assets
                    .get(lut_id)
                    .ok_or_else(|| CoreError::UnknownAsset(lut_id.clone()))?;
                if asset.kind != AssetKind::Lut {
                    return Err(CoreError::validation(format!(
                        "color_grade lut_asset_id {lut_id} must reference a lut asset, found {:?}",
                        asset.kind
                    )));
                }
            }
            if !seen.insert(effect.id.clone()) {
                return Err(CoreError::DuplicateId {
                    kind: "effect",
                    id: effect.id.to_string(),
                });
            }
        }
        Ok(())
    }
}

fn validate_track_sequence(track: &Track) -> Result<(), CoreError> {
    for pair in track.clips.windows(2) {
        let Some(previous) = pair.first() else {
            continue;
        };
        let Some(current) = pair.get(1) else {
            continue;
        };
        if current.timeline_start < previous.timeline_start {
            return Err(CoreError::validation(format!(
                "clips on track {} must be sorted by timeline_start",
                track.id
            )));
        }
        if previous.timeline_end() > current.timeline_start {
            return Err(CoreError::Overlap {
                track_id: track.id.clone(),
            });
        }
    }
    Ok(())
}

/// Validates `Ducking` references, ranges and acyclicity for one timeline's tracks.
pub(crate) fn audio_dsp_levels_in_tracks(
    tracks: &[Arc<Track>],
) -> Result<Vec<Vec<usize>>, CoreError> {
    let indices: BTreeMap<_, _> = tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| track.kind == TrackKind::Audio)
        .map(|(index, track)| (&track.id, index))
        .collect();
    let mut degree = vec![0u8; tracks.len()];
    let mut downstream = vec![Vec::new(); tracks.len()];
    for &index in indices.values() {
        let Some(duck) = &tracks[index].ducking else {
            continue;
        };
        dynamics(
            duck.threshold_db,
            duck.ratio,
            duck.attack_ms,
            duck.release_ms,
        )?;
        let &source = indices.get(&duck.source_track_id).ok_or_else(|| {
            CoreError::validation("ducking source must be an existing audio track")
        })?;
        if source == index {
            return Err(CoreError::validation("ducking cannot target its own track"));
        }
        degree[index] = 1;
        downstream[source].push(index);
    }

    let mut current: Vec<_> = (0..tracks.len())
        .filter(|&i| tracks[i].kind == TrackKind::Audio && degree[i] == 0)
        .collect();
    let mut result = Vec::new();
    let mut emitted = 0;
    while !current.is_empty() {
        emitted += current.len();
        let mut next = Vec::new();
        for &source in &current {
            for &target in &downstream[source] {
                degree[target] -= 1;
                if degree[target] == 0 {
                    next.push(target);
                }
            }
        }
        next.sort_unstable();
        result.push(current);
        current = next;
    }
    if emitted != indices.len() {
        return Err(CoreError::validation("ducking contains a sidechain cycle"));
    }
    Ok(result)
}

/// Topological levels of audio track indices, stable in project order.
pub fn audio_dsp_levels(project: &Project) -> Result<Vec<Vec<usize>>, CoreError> {
    project.audio_dsp_levels()
}

#[cfg(test)]
mod tests {
    use crate::audio_dsp::MAX_AUDIO_EFFECTS;
    use crate::{
        Asset, AssetId, AssetKind, AssetMetadata, AudioEffect, AudioMaster, AudioParams,
        AudioStreamInfo, AudioTimeStretch, CanvasSettings, Clip, ClipId, CoreError, Ducking,
        EditCommand, EditSource, Project, ProjectEngine, ProjectEvent, PropertyChange, Track,
        TrackId, TrackKind, Transaction, online_asset,
    };

    fn duck(source: &TrackId) -> Ducking {
        Ducking {
            source_track_id: source.clone(),
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 8.0,
            release_ms: 80.0,
        }
    }

    fn audio_project(speed: f64, stretch: AudioTimeStretch) -> Project {
        let mut project = Project::new(CanvasSettings::default());
        let asset = online_asset(Asset::new(
            AssetId::from("a"),
            AssetKind::Audio,
            "a.wav",
            "/a.wav",
            AssetMetadata {
                duration_us: 1_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm_f32le".to_owned(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ));
        project.insert_asset(asset);
        let mut clip = Clip::new_media(ClipId::from("c"), AssetId::from("a"), 0, 0, 10_000);
        clip.time_remap = crate::model::TimeRemap::Constant {
            speed,
            reverse: false,
        };
        clip.audio.time_stretch = stretch;
        let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        track.push_clip(clip);
        project.push_track(track);
        project
    }

    #[test]
    fn rejects_sidechain_cycle_without_mutation_and_remove_cascades_through_undo()
    -> Result<(), CoreError> {
        let music = TrackId::from("music");
        let vocal = TrackId::from("vocal");
        let mut project = Project::new(CanvasSettings::default());
        let mut background = Track::new(music.clone(), TrackKind::Audio, "Music");
        background.ducking = Some(duck(&vocal));
        project.push_track(background);
        project.push_track(Track::new(vocal.clone(), TrackKind::Audio, "Vocal"));
        let mut engine = ProjectEngine::new(project.clone())?;
        let cycle = Transaction::new(
            "Cycle",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TrackDucking {
                    track_id: vocal.clone(),
                    value: Some(duck(&music)),
                },
            }],
        );
        assert!(engine.apply(cycle).is_err());
        assert_eq!(engine.revision(), 0);
        assert_eq!(engine.project(), &project);
        let outcome = engine.apply(Transaction::new(
            "Remove sidechain source",
            EditSource::Human,
            vec![EditCommand::RemoveTrack { track_id: vocal }],
        ))?;
        assert!(matches!(
            outcome.event,
            ProjectEvent::TransactionApplied {
                changed_entities,
                ..
            } if changed_entities.tracks.contains(&music)
        ));
        assert!(engine.project().timeline.tracks[0].ducking.is_none());
        engine.undo()?;
        assert_eq!(engine.project(), &project);
        Ok(())
    }

    #[test]
    fn dsp_defaults_are_backwards_compatible() -> Result<(), serde_json::Error> {
        let mut json = serde_json::to_value(Project::new(CanvasSettings::default()))?;
        if let Some(fields) = json.as_object_mut() {
            fields.remove("audio_master");
        }
        let decoded: Project = serde_json::from_value(json)?;
        assert_eq!(decoded.audio_master, AudioMaster::default());

        let mut json = serde_json::to_value(AudioParams::default())?;
        if let Some(fields) = json.as_object_mut() {
            fields.remove("effects");
            fields.remove("time_stretch");
        }
        let clip_audio: AudioParams = serde_json::from_value(json)?;
        assert_eq!(clip_audio.time_stretch, AudioTimeStretch::Varispeed);
        assert!(clip_audio.effects.is_empty());
        Ok(())
    }

    #[test]
    fn ducking_rejects_self_missing_non_audio_and_three_node_cycles() {
        let audio = |id: &str| Track::new(TrackId::from(id), TrackKind::Audio, id);
        let mut project = Project::new(CanvasSettings::default());
        project.push_track(audio("a"));
        project.push_track(audio("b"));
        project.push_track(audio("c"));
        project.push_track(Track::new(TrackId::from("v"), TrackKind::Video, "Video"));
        project.track_mut(0).unwrap().ducking = Some(duck(&TrackId::from("a")));
        assert!(project.validate().is_err());
        project.track_mut(0).unwrap().ducking = Some(duck(&TrackId::from("missing")));
        assert!(project.validate().is_err());
        project.track_mut(0).unwrap().ducking = Some(duck(&TrackId::from("v")));
        assert!(project.validate().is_err());
        project.track_mut(0).unwrap().ducking = Some(duck(&TrackId::from("b")));
        project.track_mut(1).unwrap().ducking = Some(duck(&TrackId::from("c")));
        project.track_mut(2).unwrap().ducking = Some(duck(&TrackId::from("a")));
        assert!(project.validate().is_err());
    }

    #[test]
    fn effect_limits_and_track_effect_cap_are_validated() {
        let invalid = [
            AudioEffect::Eq3Band {
                low_db: f32::NAN,
                mid_db: 0.0,
                high_db: 0.0,
            },
            AudioEffect::Eq3Band {
                low_db: 25.0,
                mid_db: 0.0,
                high_db: 0.0,
            },
            AudioEffect::Compressor {
                threshold_db: f32::INFINITY,
                ratio: 2.0,
                attack_ms: 10.0,
                release_ms: 50.0,
            },
            AudioEffect::Compressor {
                threshold_db: -20.0,
                ratio: 0.5,
                attack_ms: 10.0,
                release_ms: 50.0,
            },
            AudioEffect::NoiseGate {
                threshold_db: -20.0,
                reduction_db: 101.0,
                attack_ms: 1.0,
                release_ms: 20.0,
            },
            AudioEffect::PeakLimiter {
                ceiling_dbfs: 0.1,
                release_ms: 50.0,
                lookahead_ms: 0,
            },
            AudioEffect::PeakLimiter {
                ceiling_dbfs: -1.0,
                release_ms: 50.0,
                lookahead_ms: 26,
            },
        ];
        for effect in invalid {
            assert!(effect.validate().is_err(), "{effect:?}");
        }
        let mut project = audio_project(1.0, AudioTimeStretch::Varispeed);
        {
            let track = project.track_mut(0).unwrap();
            track.audio_effects = vec![
                AudioEffect::Eq3Band {
                    low_db: 0.0,
                    mid_db: 0.0,
                    high_db: 0.0,
                };
                MAX_AUDIO_EFFECTS + 1
            ];
        }
        assert!(project.validate().is_err());
        project
            .track_mut(0)
            .unwrap()
            .audio_effects
            .truncate(MAX_AUDIO_EFFECTS);
        assert!(project.validate().is_ok());
    }

    #[test]
    fn clip_lookahead_and_pitch_speed_are_validated() {
        let mut project = audio_project(1.0, AudioTimeStretch::Varispeed);
        let limiter = AudioEffect::PeakLimiter {
            ceiling_dbfs: -1.0,
            release_ms: 50.0,
            lookahead_ms: 1,
        };
        project
            .track_mut(0)
            .unwrap()
            .clip_mut(0)
            .unwrap()
            .audio
            .effects = vec![limiter];
        assert!(project.validate().is_err());
        project
            .track_mut(0)
            .unwrap()
            .clip_mut(0)
            .unwrap()
            .audio
            .effects = vec![AudioEffect::PeakLimiter {
            ceiling_dbfs: -1.0,
            release_ms: 50.0,
            lookahead_ms: 0,
        }];
        assert!(project.validate().is_ok());

        let clipped_effects = project
            .track_mut(0)
            .unwrap()
            .clip_mut(0)
            .unwrap()
            .audio
            .effects
            .len();
        assert_eq!(clipped_effects, 1);
        for (speed, valid) in [(0.125, true), (8.0, true), (0.124, false), (8.001, false)] {
            let mut project = audio_project(speed, AudioTimeStretch::PitchPreserved);
            project
                .track_mut(0)
                .unwrap()
                .clip_mut(0)
                .unwrap()
                .audio
                .effects
                .clear();
            assert_eq!(project.validate().is_ok(), valid, "speed {speed}");
        }
    }

    #[test]
    fn new_property_changes_round_trip_through_json() -> Result<(), serde_json::Error> {
        let changes = vec![
            PropertyChange::ClipAudioEffects {
                clip_id: ClipId::from("c"),
                value: vec![AudioEffect::Compressor {
                    threshold_db: -18.0,
                    ratio: 4.0,
                    attack_ms: 5.0,
                    release_ms: 80.0,
                }],
            },
            PropertyChange::AudioTimeStretch {
                clip_id: ClipId::from("c"),
                value: AudioTimeStretch::PitchPreserved,
            },
            PropertyChange::TrackAudioEffects {
                track_id: TrackId::from("audio"),
                value: vec![AudioEffect::Eq3Band {
                    low_db: 1.0,
                    mid_db: -1.0,
                    high_db: 2.0,
                }],
            },
            PropertyChange::TrackDucking {
                track_id: TrackId::from("audio"),
                value: Some(duck(&TrackId::from("voice"))),
            },
            PropertyChange::AudioMaster {
                value: AudioMaster {
                    gain_db: -2.0,
                    true_peak_dbtp: Some(-1.0),
                },
            },
        ];
        let json = serde_json::to_string(&changes)?;
        let decoded: Vec<PropertyChange> = serde_json::from_str(&json)?;
        assert_eq!(decoded, changes);
        Ok(())
    }
}
