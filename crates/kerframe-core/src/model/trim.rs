//! Read-only clip trimming, splitting helpers and boundary clamping.
//!
//! These calculations live in the model layer so commands can call them top-down without the
//! model depending on command dispatch.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::animation::trim_animated_start_with;
use crate::effects::Effect;
use crate::error::CoreError;
use crate::geometry::Mask;
use crate::ids::ClipId;
use crate::time::{TimeUs, scale_time_us};

use super::clip::{
    Clip, ClipContent, SpeedCurve, SpeedPoint, TextClipData, TimeRemap, TrimEdge, WordTiming,
};
use super::project::Project;
use super::ripple::{RippleEdit, affected_tracks, linked_groups_for_target};
use super::timeline::RippleScope;

pub(crate) struct RippleTrimPlan {
    pub(crate) target_tracks: Vec<usize>,
    pub(crate) replacements: Vec<(ClipId, Clip)>,
    pub(crate) delta: TimeUs,
    pub(crate) cutoff: TimeUs,
    pub(crate) affected: Vec<usize>,
}

impl Project {
    /// Finds a clip and rejects edits on locked tracks.
    pub(crate) fn locate_clip(&self, clip_id: &ClipId) -> Result<(usize, usize), CoreError> {
        for (track_index, track) in self.timeline.tracks.iter().enumerate() {
            if let Some(clip_index) = track.clips.iter().position(|clip| &clip.id == clip_id) {
                if track.locked {
                    return Err(CoreError::validation(format!(
                        "track {} is locked",
                        track.id
                    )));
                }
                return Ok((track_index, clip_index));
            }
        }
        Err(CoreError::UnknownClip(clip_id.clone()))
    }

    pub(crate) fn clip_is_time_dependent(&self, clip: &Clip) -> bool {
        if matches!(clip.time_remap, TimeRemap::FreezeFrame { .. }) {
            return false;
        }
        match &clip.content {
            ClipContent::Media { asset_id } => self
                .assets
                .get(asset_id)
                .is_some_and(|asset| !asset.kind.is_static()),
            ClipContent::Compound { .. } => true,
            ClipContent::Text(_) | ClipContent::Adjustment => false,
        }
    }

    fn media_source_duration(&self, clip: &Clip) -> Option<TimeUs> {
        match &clip.content {
            ClipContent::Media { asset_id } => self
                .assets
                .get(asset_id)
                .map(|asset| asset.metadata.duration_us),
            ClipContent::Compound { compound_id } => {
                self.compounds.get(compound_id).map(|timeline| {
                    timeline
                        .tracks
                        .iter()
                        .flat_map(|track| track.clips.iter())
                        .map(|clip| clip.timeline_end())
                        .max()
                        .unwrap_or(0)
                })
            }
            ClipContent::Text(_) | ClipContent::Adjustment => None,
        }
    }

    pub(crate) fn trim_clip_preview(
        &self,
        original: &Clip,
        edge: TrimEdge,
        new_boundary: TimeUs,
    ) -> Result<Clip, CoreError> {
        let time_dependent = self.clip_is_time_dependent(original);
        let mut trimmed = original.clone();
        match edge {
            TrimEdge::Start => {
                let delta = new_boundary
                    .checked_sub(original.timeline_start)
                    .ok_or_else(|| CoreError::validation("trim range overflows"))?;
                let new_duration = original
                    .duration
                    .checked_sub(delta)
                    .ok_or_else(|| CoreError::validation("trim duration overflows"))?;
                if new_boundary < 0 {
                    return Err(CoreError::validation(
                        "trimmed timeline_start must be non-negative",
                    ));
                }
                if new_duration <= 0 {
                    return Err(CoreError::validation(
                        "trimmed clip duration must be positive",
                    ));
                }
                trimmed.timeline_start = new_boundary;
                trimmed.duration = new_duration;
                match &original.time_remap {
                    TimeRemap::FreezeFrame { .. } => {}
                    TimeRemap::Constant { speed, reverse } => {
                        if time_dependent {
                            if *reverse {
                                trimmed.source_in = original.source_in;
                            } else {
                                let consumed = scale_time_us(delta, *speed).ok_or_else(|| {
                                    CoreError::validation("trim source range overflows")
                                })?;
                                let shifted =
                                    original.source_in.checked_add(consumed).ok_or_else(|| {
                                        CoreError::validation("trim source range overflows")
                                    })?;
                                if shifted < 0 {
                                    return Err(CoreError::validation(
                                        "trim would move source_in below zero",
                                    ));
                                }
                                trimmed.source_in = shifted;
                            }
                        } else {
                            trimmed.source_in = 0;
                        }
                    }
                    TimeRemap::SpeedCurve { curve, reverse } => {
                        let consumed = curve
                            .integral_us(delta)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                        trimmed.time_remap = TimeRemap::SpeedCurve {
                            curve: rebase_speed_curve(curve, delta),
                            reverse: *reverse,
                        };
                        if time_dependent {
                            if *reverse {
                                trimmed.source_in = original.source_in;
                            } else {
                                let shifted =
                                    original.source_in.checked_add(consumed).ok_or_else(|| {
                                        CoreError::validation("trim source range overflows")
                                    })?;
                                if shifted < 0 {
                                    return Err(CoreError::validation(
                                        "trim would move source_in below zero",
                                    ));
                                }
                                trimmed.source_in = shifted;
                            }
                        } else {
                            trimmed.source_in = 0;
                        }
                    }
                }
                trim_clip_animations_start(&mut trimmed, delta);
                if let Some(text) = trimmed.text_mut() {
                    let had_words = !text.words.is_empty();
                    text.words = split_words_right(&text.words, delta)?;
                    rebuild_text_from_words(text, had_words);
                }
            }
            TrimEdge::End => {
                let new_duration = new_boundary
                    .checked_sub(original.timeline_start)
                    .ok_or_else(|| CoreError::validation("trim range overflows"))?;
                if new_duration <= 0 {
                    return Err(CoreError::validation(
                        "trimmed clip duration must be positive",
                    ));
                }
                let mut final_duration = new_duration;
                match &original.time_remap {
                    TimeRemap::FreezeFrame { .. } => {}
                    TimeRemap::Constant { speed, reverse } => {
                        if !time_dependent {
                            trimmed.source_in = 0;
                        } else if *reverse {
                            let original_total = scale_time_us(original.duration, *speed)
                                .ok_or_else(|| {
                                    CoreError::validation("trim source range overflows")
                                })?;
                            let old_source_end =
                                original.source_in.checked_add(original_total).ok_or_else(
                                    || CoreError::validation("trim source range overflows"),
                                )?;
                            let wanted_total =
                                scale_time_us(new_duration, *speed).ok_or_else(|| {
                                    CoreError::validation("trim source range overflows")
                                })?;
                            if wanted_total > old_source_end {
                                let max_duration = if *speed > 0.0 {
                                    ((old_source_end as f64) / *speed).floor() as TimeUs
                                } else {
                                    0
                                };
                                final_duration = new_duration.min(max_duration);
                                if final_duration <= 0 {
                                    return Err(CoreError::validation(
                                        "trimmed clip duration must be positive",
                                    ));
                                }
                            }
                            let total = scale_time_us(final_duration, *speed).ok_or_else(|| {
                                CoreError::validation("trim source range overflows")
                            })?;
                            trimmed.source_in = old_source_end
                                .checked_sub(total)
                                .ok_or_else(|| {
                                    CoreError::validation("trim source range overflows")
                                })?
                                .max(0);
                        }
                    }
                    TimeRemap::SpeedCurve { curve, reverse } => {
                        if !time_dependent {
                            trimmed.source_in = 0;
                            trimmed.time_remap = TimeRemap::SpeedCurve {
                                curve: truncate_speed_curve(curve, new_duration),
                                reverse: *reverse,
                            };
                        } else if *reverse {
                            let original_total =
                                curve.integral_us(original.duration).ok_or_else(|| {
                                    CoreError::validation("trim source range overflows")
                                })?;
                            let old_source_end =
                                original.source_in.checked_add(original_total).ok_or_else(
                                    || CoreError::validation("trim source range overflows"),
                                )?;
                            let wanted_total =
                                curve.integral_us(new_duration).ok_or_else(|| {
                                    CoreError::validation("trim source range overflows")
                                })?;
                            if wanted_total > old_source_end {
                                let max_duration =
                                    curve.inverse_integral_us(old_source_end).ok_or_else(|| {
                                        CoreError::validation("trim source range overflows")
                                    })?;
                                final_duration = new_duration.min(max_duration);
                                if final_duration <= 0 {
                                    return Err(CoreError::validation(
                                        "trimmed clip duration must be positive",
                                    ));
                                }
                            }
                            let total = curve.integral_us(final_duration).ok_or_else(|| {
                                CoreError::validation("trim source range overflows")
                            })?;
                            trimmed.source_in = old_source_end
                                .checked_sub(total)
                                .ok_or_else(|| {
                                    CoreError::validation("trim source range overflows")
                                })?
                                .max(0);
                            trimmed.time_remap = TimeRemap::SpeedCurve {
                                curve: truncate_speed_curve(curve, final_duration),
                                reverse: *reverse,
                            };
                        } else {
                            if let Some(available) = self.media_source_duration(original)
                                && let Some(max_source) = available.checked_sub(original.source_in)
                            {
                                let wanted = curve.integral_us(new_duration).ok_or_else(|| {
                                    CoreError::validation("trim source range overflows")
                                })?;
                                if wanted > max_source {
                                    let max_duration =
                                        curve.inverse_integral_us(max_source).ok_or_else(|| {
                                            CoreError::validation("trim source range overflows")
                                        })?;
                                    final_duration = new_duration.min(max_duration);
                                    if final_duration <= 0 {
                                        return Err(CoreError::validation(
                                            "trimmed clip duration must be positive",
                                        ));
                                    }
                                }
                            }
                            trimmed.time_remap = TimeRemap::SpeedCurve {
                                curve: truncate_speed_curve(curve, final_duration),
                                reverse: *reverse,
                            };
                        }
                    }
                }
                trimmed.duration = final_duration;
                trim_clip_animations_end(&mut trimmed, final_duration);
                if let Some(text) = trimmed.text_mut() {
                    let had_words = !text.words.is_empty();
                    text.words = split_words_left(&text.words, final_duration);
                    rebuild_text_from_words(text, had_words);
                }
            }
        }
        Ok(trimmed)
    }

    pub fn preview_trim(
        &self,
        id: &ClipId,
        edge: TrimEdge,
        boundary: TimeUs,
    ) -> Result<Arc<Clip>, CoreError> {
        let (track_index, clip_index) = self.locate_clip(id)?;
        let track = self
            .timeline
            .tracks
            .get(track_index)
            .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
        let original = track
            .clips
            .get(clip_index)
            .ok_or_else(|| CoreError::UnknownClip(id.clone()))?;
        let trimmed = self.trim_clip_preview(original, edge, boundary)?;
        let new_start = trimmed.timeline_start;
        let new_end = trimmed
            .timeline_start
            .checked_add(trimmed.duration)
            .ok_or_else(|| CoreError::validation("trimmed clip timeline range overflows"))?;
        if new_start < 0 || trimmed.duration <= 0 {
            return Err(CoreError::validation("invalid trimmed clip bounds"));
        }
        if clip_index > 0 && track.clips[clip_index - 1].timeline_end() > new_start {
            return Err(CoreError::validation("trim overlaps previous clip"));
        }
        if let Some(next) = track.clips.get(clip_index + 1)
            && next.timeline_start < new_end
        {
            return Err(CoreError::validation("trim overlaps next clip"));
        }
        self.validate_preview_source_bounds(&trimmed)?;
        Ok(Arc::new(trimmed))
    }

    fn validate_preview_source_bounds(&self, clip: &Clip) -> Result<(), CoreError> {
        match &clip.content {
            ClipContent::Media { asset_id } => {
                let asset = self
                    .assets
                    .get(asset_id)
                    .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
                if asset.kind.is_static() {
                    if clip.source_in != 0 {
                        return Err(CoreError::validation(
                            "static clip must keep source_in at 0",
                        ));
                    }
                    return Ok(());
                }
                if clip.source_in < 0 {
                    return Err(CoreError::validation("clip has negative source_in"));
                }
                let source_end = clip
                    .source_end()
                    .ok_or_else(|| CoreError::validation("clip source range overflows"))?;
                if source_end > asset.metadata.duration_us {
                    return Err(CoreError::validation(
                        "clip source range exceeds asset duration",
                    ));
                }
            }
            ClipContent::Compound { .. } => {
                let source_end = clip
                    .source_end()
                    .ok_or_else(|| CoreError::validation("clip source range overflows"))?;
                let limit = self
                    .media_source_duration(clip)
                    .ok_or_else(|| CoreError::validation("unknown compound clip"))?;
                if source_end > limit {
                    return Err(CoreError::validation(
                        "clip source range exceeds compound duration",
                    ));
                }
            }
            ClipContent::Text(_) | ClipContent::Adjustment => {}
        }
        Ok(())
    }

    pub(crate) fn plan_ripple_trim(
        &self,
        clip_ids: &[ClipId],
        edge: TrimEdge,
        new_boundary: TimeUs,
        scope: RippleScope,
    ) -> Result<RippleTrimPlan, CoreError> {
        if clip_ids.is_empty() {
            return Err(CoreError::validation(
                "RippleTrimClips requires at least one clip",
            ));
        }
        let mut seen = BTreeSet::new();
        let mut targets = Vec::with_capacity(clip_ids.len());
        for clip_id in clip_ids {
            if !seen.insert(clip_id) {
                return Err(CoreError::validation(format!(
                    "duplicate clip id {clip_id} in ripple trim"
                )));
            }
            let (track_index, clip_index) = self.locate_clip(clip_id)?;
            let clip = self
                .timeline
                .tracks
                .get(track_index)
                .and_then(|track| track.clips.get(clip_index))
                .cloned()
                .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
            targets.push((clip_id.clone(), track_index, clip));
        }
        let first = targets
            .first()
            .map(|(_, _, clip)| clip)
            .ok_or_else(|| CoreError::validation("RippleTrimClips requires at least one clip"))?;
        let cutoff = first.timeline_end();
        let mut delta: Option<TimeUs> = None;
        let mut target_tracks: Vec<usize> = Vec::new();
        let mut linked_groups = BTreeSet::new();
        let mut replacements = Vec::with_capacity(targets.len());
        for (clip_id, track_index, original) in &targets {
            if original.timeline_end() != cutoff {
                return Err(CoreError::validation(
                    "RippleTrimClips requires clips with the same timeline_end",
                ));
            }
            let mut trimmed = self.trim_clip_preview(original, edge, new_boundary)?;
            if edge == TrimEdge::Start {
                trimmed.timeline_start = original.timeline_start;
            }
            if trimmed.timeline_start < 0 || trimmed.duration <= 0 {
                return Err(CoreError::validation("invalid ripple trim bounds"));
            }
            trimmed
                .timeline_start
                .checked_add(trimmed.duration)
                .ok_or_else(|| CoreError::validation("ripple trim timeline range overflows"))?;
            self.validate_preview_source_bounds(&trimmed)?;
            let clip_delta = trimmed
                .duration
                .checked_sub(original.duration)
                .ok_or_else(|| CoreError::validation("ripple trim duration overflows"))?;
            if let Some(expected) = delta {
                if clip_delta != expected {
                    return Err(CoreError::validation(
                        "RippleTrimClips requires an identical duration delta for all clips",
                    ));
                }
            } else {
                delta = Some(clip_delta);
            }
            if !target_tracks.contains(track_index) {
                target_tracks.push(*track_index);
            }
            if let Some(track) = self.timeline.tracks.get(*track_index) {
                linked_groups.extend(linked_groups_for_target(
                    track,
                    original.link_group.as_ref(),
                    cutoff,
                ));
            }
            replacements.push((clip_id.clone(), trimmed));
        }
        let delta = delta.unwrap_or(0);
        let affected =
            affected_tracks(&self.timeline.tracks, &target_tracks, scope, &linked_groups);
        let removed: [ClipId; 0] = [];
        let edit = RippleEdit {
            target_tracks: &target_tracks,
            scope,
            cutoff,
            delta,
            removed: &removed,
            replacements: &replacements,
        };
        edit.validate(&self.timeline.tracks, &affected)?;
        Ok(RippleTrimPlan {
            target_tracks,
            replacements,
            delta,
            cutoff,
            affected,
        })
    }

    /// Returns the placed clips and duration delta for a ripple trim without mutating the project.
    pub fn ripple_trim_clips_preview(
        &self,
        clip_ids: &[ClipId],
        edge: TrimEdge,
        new_boundary: TimeUs,
    ) -> Result<(Vec<(ClipId, Clip)>, TimeUs), CoreError> {
        self.ripple_trim_clips_preview_in_scope(
            clip_ids,
            edge,
            new_boundary,
            RippleScope::AllUnlockedTracks,
        )
    }

    /// Scoped variant of [`Self::ripple_trim_clips_preview`].
    pub fn ripple_trim_clips_preview_in_scope(
        &self,
        clip_ids: &[ClipId],
        edge: TrimEdge,
        new_boundary: TimeUs,
        scope: RippleScope,
    ) -> Result<(Vec<(ClipId, Clip)>, TimeUs), CoreError> {
        let plan = self.plan_ripple_trim(clip_ids, edge, new_boundary, scope)?;
        Ok((plan.replacements, plan.delta))
    }

    /// Returns the placed clip and duration delta for a ripple trim without mutating the project.
    /// `TrimEdge::Start` keeps the clip at its original timeline start so following clips close
    /// the gap; `TrimEdge::End` keeps the start and changes the duration.
    pub fn ripple_trim_preview(
        &self,
        id: &ClipId,
        edge: TrimEdge,
        new_boundary: TimeUs,
    ) -> Result<(Arc<Clip>, TimeUs), CoreError> {
        let plan = self.plan_ripple_trim(
            std::slice::from_ref(id),
            edge,
            new_boundary,
            RippleScope::AllUnlockedTracks,
        )?;
        let clip = plan
            .replacements
            .into_iter()
            .next()
            .map(|(_, clip)| Arc::new(clip))
            .ok_or_else(|| CoreError::validation("ripple trim produced no clip"))?;
        Ok((clip, plan.delta))
    }

    /// Clamps `desired` to the nearest boundary that produces a valid ripple trim preview.
    pub fn clamp_ripple_trim_boundary(
        &self,
        clip_ids: &[ClipId],
        edge: TrimEdge,
        desired: TimeUs,
        ripple_scope: RippleScope,
    ) -> Result<(TimeUs, Arc<Clip>, TimeUs), CoreError> {
        let first_id = clip_ids
            .first()
            .ok_or_else(|| CoreError::validation("RippleTrimClips requires at least one clip"))?;
        let (track_index, clip_index) = self.locate_clip(first_id)?;
        let track = &self.timeline.tracks[track_index];
        let original = track
            .clips
            .get(clip_index)
            .ok_or_else(|| CoreError::UnknownClip(first_id.clone()))?;
        let original_boundary = match edge {
            TrimEdge::Start => original.timeline_start,
            TrimEdge::End => original.timeline_end(),
        };
        let clamped = match edge {
            TrimEdge::Start => desired.clamp(0, original.timeline_end().saturating_sub(1).max(0)),
            TrimEdge::End => desired.max(original.timeline_start.saturating_add(1)),
        };
        if clamped == original_boundary {
            return Ok((clamped, Arc::clone(original), 0));
        }
        if let Ok(plan) = self.plan_ripple_trim(clip_ids, edge, clamped, ripple_scope) {
            let clip = plan
                .replacements
                .into_iter()
                .next()
                .map(|(_, clip)| Arc::new(clip))
                .ok_or_else(|| CoreError::validation("ripple trim produced no clip"))?;
            return Ok((clamped, clip, plan.delta));
        }
        let (mut lo, mut hi) = if clamped < original_boundary {
            (clamped, original_boundary)
        } else {
            (original_boundary, clamped)
        };
        if clamped < original_boundary {
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self
                    .plan_ripple_trim(clip_ids, edge, mid, ripple_scope)
                    .is_ok()
                {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
        } else {
            while lo < hi {
                let span = hi - lo;
                let mid = lo + span / 2 + span % 2;
                if self
                    .plan_ripple_trim(clip_ids, edge, mid, ripple_scope)
                    .is_ok()
                {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
        }
        if lo == original_boundary {
            return Ok((lo, Arc::clone(original), 0));
        }
        let plan = self.plan_ripple_trim(clip_ids, edge, lo, ripple_scope)?;
        let clip = plan
            .replacements
            .into_iter()
            .next()
            .map(|(_, clip)| Arc::new(clip))
            .ok_or_else(|| CoreError::validation("ripple trim produced no clip"))?;
        Ok((lo, clip, plan.delta))
    }

    /// Clamps `desired` to the nearest boundary that produces a valid local trim preview.
    pub fn clamp_trim_boundary(
        &self,
        id: &ClipId,
        edge: TrimEdge,
        desired: TimeUs,
    ) -> Result<(TimeUs, Arc<Clip>), CoreError> {
        let (track_index, clip_index) = self.locate_clip(id)?;
        let track = &self.timeline.tracks[track_index];
        let clip = track
            .clips
            .get(clip_index)
            .ok_or_else(|| CoreError::UnknownClip(id.clone()))?;
        let original_boundary = match edge {
            TrimEdge::Start => clip.timeline_start,
            TrimEdge::End => clip.timeline_end(),
        };
        let clamped = match edge {
            TrimEdge::Start => {
                let min = if clip_index > 0 {
                    track.clips[clip_index - 1].timeline_end()
                } else {
                    0
                };
                let max = clip.timeline_end().saturating_sub(1).max(min);
                desired.clamp(min, max)
            }
            TrimEdge::End => {
                let min = clip.timeline_start.saturating_add(1);
                let max = track
                    .clips
                    .get(clip_index + 1)
                    .map_or(TimeUs::MAX, |next| next.timeline_start)
                    .max(min);
                desired.clamp(min, max)
            }
        };
        if clamped == original_boundary {
            return Ok((clamped, Arc::clone(clip)));
        }
        if let Ok(trimmed) = self.preview_trim(id, edge, clamped) {
            return Ok((clamped, trimmed));
        }
        let (mut lo, mut hi) = if clamped < original_boundary {
            (clamped, original_boundary)
        } else {
            (original_boundary, clamped)
        };
        if clamped < original_boundary {
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.preview_trim(id, edge, mid).is_ok() {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
        } else {
            while lo < hi {
                let span = hi - lo;
                let mid = lo + span / 2 + span % 2;
                if self.preview_trim(id, edge, mid).is_ok() {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
        }
        let trimmed = if lo == original_boundary {
            Arc::clone(clip)
        } else {
            self.preview_trim(id, edge, lo)?
        };
        Ok((lo, trimmed))
    }
}

pub(crate) fn trim_mask_animations_start(mask: &mut Mask, delta_us: TimeUs) {
    mask.trim_animations_start(delta_us);
}

pub(crate) fn trim_mask_animations_end(mask: &mut Mask, new_duration_us: TimeUs) {
    mask.trim_animations_end(new_duration_us);
}

pub(crate) fn trim_effect_animations_start(effect: &mut Effect, delta_us: TimeUs) {
    effect.kind.map_f32_params(&mut |animated| {
        *animated = trim_animated_start_with(animated, delta_us, |value| value);
    });
    effect.kind.map_color_params(&mut |animated| {
        *animated = trim_animated_start_with(animated, delta_us, |value| value);
    });
    effect.kind.clamp_animated_params();
    if let Some(mask) = &mut effect.mask {
        trim_mask_animations_start(mask, delta_us);
    }
}

pub(crate) fn trim_effect_animations_end(effect: &mut Effect, new_duration_us: TimeUs) {
    *effect = effect.trimmed_to_duration(new_duration_us);
}

pub(crate) fn trim_clip_animations_start(clip: &mut Clip, delta_us: TimeUs) {
    clip.transform.position =
        trim_animated_start_with(&clip.transform.position, delta_us, |value| value);
    clip.transform.scale =
        trim_animated_start_with(&clip.transform.scale, delta_us, |value| value.max(0.0));
    clip.transform.rotation =
        trim_animated_start_with(&clip.transform.rotation, delta_us, |value| value);
    clip.transform.opacity = trim_animated_start_with(&clip.transform.opacity, delta_us, |value| {
        value.clamp(0.0, 1.0)
    });
    clip.layer_params.corner_radius =
        trim_animated_start_with(&clip.layer_params.corner_radius, delta_us, |value| {
            value.clamp(0.0, 0.5)
        });
    clip.layer_params.border_width =
        trim_animated_start_with(&clip.layer_params.border_width, delta_us, |value| {
            value.clamp(0.0, 0.5)
        });
    clip.audio.volume =
        trim_animated_start_with(&clip.audio.volume, delta_us, |value| value.clamp(0.0, 16.0));
    if let Some(mask) = &mut clip.mask {
        trim_mask_animations_start(mask, delta_us);
    }
    for effect in &mut clip.effects {
        trim_effect_animations_start(effect, delta_us);
    }
}

pub(crate) fn trim_clip_animations_end(clip: &mut Clip, new_duration_us: TimeUs) {
    clip.transform = clip.transform.trimmed_end(new_duration_us);
    clip.layer_params = clip.layer_params.trimmed_end(new_duration_us);
    clip.audio = clip.audio.trimmed_end(new_duration_us);
    if let Some(mask) = &mut clip.mask {
        trim_mask_animations_end(mask, new_duration_us);
    }
    for effect in &mut clip.effects {
        trim_effect_animations_end(effect, new_duration_us);
    }
}

pub(crate) fn rebuild_text_from_words(text: &mut TextClipData, had_words: bool) {
    if !had_words {
        return;
    }
    text.text = text
        .words
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
}

pub(crate) fn split_words_left(words: &[WordTiming], cut: TimeUs) -> Vec<WordTiming> {
    words
        .iter()
        .filter_map(|word| {
            if word.start_us >= cut {
                return None;
            }
            let end_us = word.end_us.min(cut);
            (end_us > word.start_us).then(|| WordTiming {
                text: word.text.clone(),
                start_us: word.start_us,
                end_us,
            })
        })
        .collect()
}

pub(crate) fn split_words_right(
    words: &[WordTiming],
    cut: TimeUs,
) -> Result<Vec<WordTiming>, CoreError> {
    let mut result = Vec::new();
    for word in words {
        if word.end_us <= cut {
            continue;
        }
        let start_us = word
            .start_us
            .max(cut)
            .checked_sub(cut)
            .ok_or_else(|| CoreError::validation("word timing overflows"))?;
        let end_us = word
            .end_us
            .checked_sub(cut)
            .ok_or_else(|| CoreError::validation("word timing overflows"))?;
        if end_us > start_us {
            result.push(WordTiming {
                text: word.text.clone(),
                start_us,
                end_us,
            });
        }
    }
    Ok(result)
}

pub(crate) fn split_speed_curve(curve: &SpeedCurve, cut: TimeUs) -> (SpeedCurve, SpeedCurve) {
    let cut = cut.max(0);
    let value = curve.speed_at(cut);
    let mut left: Vec<SpeedPoint> = curve
        .points
        .iter()
        .filter(|point| point.time_us < cut)
        .copied()
        .collect();
    left.push(SpeedPoint {
        time_us: cut,
        speed: value,
    });
    let mut right = vec![SpeedPoint {
        time_us: 0,
        speed: value,
    }];
    right.extend(
        curve
            .points
            .iter()
            .filter(|point| point.time_us > cut)
            .map(|point| SpeedPoint {
                time_us: point.time_us - cut,
                speed: point.speed,
            }),
    );
    (SpeedCurve { points: left }, SpeedCurve { points: right })
}

pub(crate) fn rebase_speed_curve(curve: &SpeedCurve, delta: TimeUs) -> SpeedCurve {
    if delta == 0 {
        return curve.clone();
    }
    let value = curve.speed_at(delta);
    let mut points = vec![SpeedPoint {
        time_us: 0,
        speed: value,
    }];
    if delta > 0 {
        points.extend(
            curve
                .points
                .iter()
                .filter(|point| point.time_us > delta)
                .map(|point| SpeedPoint {
                    time_us: point.time_us - delta,
                    speed: point.speed,
                }),
        );
    } else {
        points.extend(curve.points.iter().map(|point| SpeedPoint {
            time_us: point.time_us.saturating_sub(delta),
            speed: point.speed,
        }));
    }
    SpeedCurve { points }
}

pub(crate) fn truncate_speed_curve(curve: &SpeedCurve, duration_us: TimeUs) -> SpeedCurve {
    let has_after = curve.points.iter().any(|point| point.time_us > duration_us);
    let has_exact = curve
        .points
        .iter()
        .any(|point| point.time_us == duration_us);
    let mut points: Vec<SpeedPoint> = curve
        .points
        .iter()
        .filter(|point| point.time_us <= duration_us)
        .copied()
        .collect();
    if has_after && !has_exact {
        points.push(SpeedPoint {
            time_us: duration_us,
            speed: curve.speed_at(duration_us),
        });
    }
    if points.is_empty() {
        points.push(SpeedPoint {
            time_us: 0,
            speed: curve.speed_at(0),
        });
    }
    SpeedCurve { points }
}
