//! Command handlers for clip lifecycle and layout: `AddClip`, `RemoveClip`, `SplitClip`,
//! `TrimClip`, `MoveClip`, `ImportSubtitles` and effect list operations.
//!
//! This module also owns animation trimming across all clip properties, word-level subtitle
//! splitting/rebuilding and deterministic generation of fresh clip/effect identifiers for
//! split halves.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::{
    RetiredIds, TrimEdge, ensure_clip_id_unique, ensure_effect_id_unique, locate_clip,
    locate_effect, writable_track,
};
use crate::animation::trim_animated_start_with;
use crate::effects::Effect;
use crate::error::CoreError;
use crate::ids::{AssetId, ClipId, CompoundId, EffectId, TrackId};
use crate::model::{
    Asset, AudioCrossfade, Clip, ClipContent, Mask, Project, SpeedCurve, SpeedPoint, TextClipData,
    TimeRemap, Timeline, Track, TrackKind, WordTiming,
};
use crate::time::{TimeUs, scale_time_us};

pub(super) fn apply_add_clip(
    project: &mut Project,
    track_id: &TrackId,
    clip: &Clip,
) -> Result<(), CoreError> {
    ensure_clip_id_unique(project, &clip.id)?;
    let track_index = writable_track(project, track_id)?;
    let track = project
        .track_mut(track_index)
        .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
    insert_clip_sorted(track, Arc::new(clip.clone()));
    Ok(())
}

pub(super) fn apply_remove_clip(project: &mut Project, clip_id: &ClipId) -> Result<(), CoreError> {
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    {
        let track = project
            .track_mut(track_index)
            .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
        if clip_index >= track.clips.len() {
            return Err(CoreError::UnknownClip(clip_id.clone()));
        }
        track.clips.remove(clip_index);
    }
    repair_track_crossfades(project, track_index);
    project.repair_track_transitions(track_index);
    Ok(())
}

fn clear_crossfade(slot: &mut Arc<Clip>) {
    if slot.audio.crossfade_out.is_some() {
        Arc::make_mut(slot).audio.crossfade_out = None;
    }
}

fn clip_source_limit(
    assets: &BTreeMap<AssetId, Arc<Asset>>,
    compounds: &BTreeMap<CompoundId, Timeline>,
    clip: &Clip,
) -> Option<TimeUs> {
    match &clip.content {
        ClipContent::Media { asset_id } => {
            assets.get(asset_id).map(|asset| asset.metadata.duration_us)
        }
        ClipContent::Compound { compound_id } => compounds.get(compound_id).map(|timeline| {
            timeline
                .tracks
                .iter()
                .flat_map(|track| track.clips.iter())
                .map(|clip| clip.timeline_end())
                .max()
                .unwrap_or(0)
        }),
        ClipContent::Text(_) | ClipContent::Adjustment => None,
    }
}

fn crossfade_duration_fits(
    assets: &BTreeMap<AssetId, Arc<Asset>>,
    compounds: &BTreeMap<CompoundId, Timeline>,
    left: &Clip,
    right: &Clip,
    incoming_after: TimeUs,
    duration_us: TimeUs,
) -> bool {
    let (before, after) = AudioCrossfade::lengths_for(duration_us);
    if before.saturating_add(incoming_after) > left.duration || after > right.duration {
        return false;
    }
    let Some(left_len) = clip_source_limit(assets, compounds, left) else {
        return false;
    };
    let Some(right_len) = clip_source_limit(assets, compounds, right) else {
        return false;
    };
    let Some(left_total) = left.time_remap.source_duration_us(left.duration) else {
        return false;
    };
    let Some(left_extended) = left
        .duration
        .checked_add(after)
        .and_then(|duration| left.time_remap.source_duration_us(duration))
    else {
        return false;
    };
    let left_fits = if left.time_remap.is_reversed() {
        left.source_in
            .checked_add(left_total)
            .and_then(|end| end.checked_sub(left_extended))
            .is_some_and(|start| start >= 0)
    } else {
        left.source_in
            .checked_add(left_extended)
            .is_some_and(|end| end <= left_len)
    };
    if !left_fits {
        return false;
    }
    let Some(right_total) = right.time_remap.source_duration_us(right.duration) else {
        return false;
    };
    let Some(right_before) = right.time_remap.source_before_start_us(before) else {
        return false;
    };
    if right.time_remap.is_reversed() {
        right
            .source_in
            .checked_add(right_total)
            .and_then(|end| end.checked_add(right_before))
            .is_some_and(|end| end <= right_len)
    } else {
        right
            .source_in
            .checked_sub(right_before)
            .is_some_and(|start| start >= 0)
    }
}

fn max_fitting_crossfade(
    assets: &BTreeMap<AssetId, Arc<Asset>>,
    compounds: &BTreeMap<CompoundId, Timeline>,
    left: &Clip,
    right: &Clip,
    incoming_after: TimeUs,
    current: TimeUs,
) -> TimeUs {
    if current <= 0 {
        return 0;
    }
    if crossfade_duration_fits(assets, compounds, left, right, incoming_after, current) {
        return current;
    }
    let mut low = 0;
    let mut high = current;
    while low < high {
        let mid = low + (high - low + 1) / 2;
        if crossfade_duration_fits(assets, compounds, left, right, incoming_after, mid) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

fn repair_track_crossfades(project: &mut Project, track_index: usize) {
    let Project {
        assets,
        timeline,
        compounds,
        ..
    } = project;
    let Some(track) = timeline.tracks.get_mut(track_index).map(Arc::make_mut) else {
        return;
    };
    if track.kind != TrackKind::Audio {
        for clip in &mut track.clips {
            clear_crossfade(clip);
        }
        return;
    }
    for index in 0..track.clips.len() {
        let Some(current_duration) = track.clips[index]
            .audio
            .crossfade_out
            .as_ref()
            .map(|transition| transition.duration_us)
        else {
            continue;
        };
        let left = Arc::clone(&track.clips[index]);
        let Some(right) = track.clips.get(index + 1).map(Arc::clone) else {
            clear_crossfade(&mut track.clips[index]);
            continue;
        };
        let target_matches = left
            .audio
            .crossfade_out
            .as_ref()
            .is_some_and(|transition| transition.next_clip_id == right.id);
        if !target_matches || left.timeline_end() != right.timeline_start {
            clear_crossfade(&mut track.clips[index]);
            continue;
        }
        let incoming_after = if index > 0 {
            let previous = &track.clips[index - 1];
            if previous.timeline_end() == left.timeline_start {
                previous
                    .audio
                    .crossfade_out
                    .as_ref()
                    .filter(|transition| transition.next_clip_id == left.id)
                    .map_or(0, |transition| transition.lengths().1)
            } else {
                0
            }
        } else {
            0
        };
        let max_duration = max_fitting_crossfade(
            assets,
            compounds,
            &left,
            &right,
            incoming_after,
            current_duration,
        );
        if max_duration <= 0 {
            clear_crossfade(&mut track.clips[index]);
        } else if max_duration < current_duration
            && let Some(transition) = Arc::make_mut(&mut track.clips[index])
                .audio
                .crossfade_out
                .as_mut()
        {
            transition.duration_us = max_duration;
        }
    }
}

fn insert_clip_sorted(track: &mut Track, clip: Arc<Clip>) {
    let position = track
        .clips
        .iter()
        .position(|existing| existing.timeline_start > clip.timeline_start)
        .unwrap_or(track.clips.len());
    track.clips.insert(position, clip);
}

fn clip_is_time_dependent(project: &Project, clip: &Clip) -> bool {
    if matches!(clip.time_remap, TimeRemap::FreezeFrame { .. }) {
        return false;
    }
    match &clip.content {
        ClipContent::Media { asset_id } => project
            .assets
            .get(asset_id)
            .is_some_and(|asset| !asset.kind.is_static()),
        ClipContent::Compound { .. } => true,
        ClipContent::Text(_) | ClipContent::Adjustment => false,
    }
}

fn trim_mask_animations_start(mask: &mut Mask, delta_us: TimeUs) {
    mask.trim_animations_start(delta_us);
}

fn trim_mask_animations_end(mask: &mut Mask, new_duration_us: TimeUs) {
    mask.trim_animations_end(new_duration_us);
}

fn trim_effect_animations_start(effect: &mut Effect, delta_us: TimeUs) {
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

fn trim_effect_animations_end(effect: &mut Effect, new_duration_us: TimeUs) {
    *effect = effect.trimmed_to_duration(new_duration_us);
}

fn trim_clip_animations_start(clip: &mut Clip, delta_us: TimeUs) {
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

fn trim_clip_animations_end(clip: &mut Clip, new_duration_us: TimeUs) {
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

fn rebuild_text_from_words(text: &mut TextClipData, had_words: bool) {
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

fn split_words_left(words: &[WordTiming], cut: TimeUs) -> Vec<WordTiming> {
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

fn split_words_right(words: &[WordTiming], cut: TimeUs) -> Result<Vec<WordTiming>, CoreError> {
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

fn generate_right_clip_id(
    project: &Project,
    original: &Clip,
    at_us: TimeUs,
    retired: &RetiredIds,
) -> ClipId {
    let base = format!("{}_split_{at_us}", original.id);
    for suffix in 1u32..=u32::MAX {
        let candidate = if suffix == 1 {
            base.clone()
        } else {
            format!("{base}_{suffix}")
        };
        let id = ClipId::new(candidate);
        if !project.clip_id_exists(&id) && !retired.is_clip_retired(&id) {
            return id;
        }
    }
    ClipId::new(base)
}

fn collect_effect_ids(project: &Project, retired: &RetiredIds, used: &mut BTreeSet<EffectId>) {
    for timeline in std::iter::once(&project.timeline).chain(project.compounds.values()) {
        for track in &timeline.tracks {
            for clip in &track.clips {
                for effect in &clip.effects {
                    used.insert(effect.id.clone());
                }
            }
        }
    }
    used.extend(retired.effects.iter().cloned());
}

fn fresh_effect_id(base: &str, used: &mut BTreeSet<EffectId>) -> EffectId {
    for suffix in 1u32..=u32::MAX {
        let candidate = if suffix == 1 {
            base.to_owned()
        } else {
            format!("{base}__{suffix}")
        };
        let id = EffectId::new(candidate);
        if used.insert(id.clone()) {
            return id;
        }
    }
    EffectId::new(base)
}

fn assign_unique_split_effect_ids(
    project: &Project,
    retired: &RetiredIds,
    right: &mut Clip,
    right_id: &ClipId,
) {
    let mut used = BTreeSet::new();
    collect_effect_ids(project, retired, &mut used);
    for effect in &mut right.effects {
        let base = format!("{}__{}", effect.id, right_id);
        effect.id = fresh_effect_id(&base, &mut used);
    }
}

pub(super) fn apply_split_clip(
    project: &mut Project,
    clip_id: &ClipId,
    at_us: TimeUs,
    retired: &RetiredIds,
) -> Result<(), CoreError> {
    split_clip(project, clip_id, at_us, retired).map(|_| ())
}

fn split_clip(
    project: &mut Project,
    clip_id: &ClipId,
    at_us: TimeUs,
    retired: &RetiredIds,
) -> Result<ClipId, CoreError> {
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    let track = project
        .timeline
        .tracks
        .get(track_index)
        .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
    let track_id = track.id.clone();
    let original = track
        .clips
        .get(clip_index)
        .cloned()
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    let cut = at_us
        .checked_sub(original.timeline_start)
        .ok_or_else(|| CoreError::validation("split point overflows"))?;
    if cut <= 0 || cut >= original.duration {
        return Err(CoreError::validation(format!(
            "split point {at_us} must be strictly inside clip {clip_id} [{}; {})",
            original.timeline_start,
            original.timeline_end()
        )));
    }
    let right_id = generate_right_clip_id(project, &original, at_us, retired);
    let time_dependent = clip_is_time_dependent(project, &original);
    let right_duration = original
        .duration
        .checked_sub(cut)
        .ok_or_else(|| CoreError::validation("split duration overflows"))?;

    let mut left = (*original).clone();
    left.duration = cut;
    left.audio.crossfade_out = None;
    trim_clip_animations_end(&mut left, cut);
    if let Some(text) = left.text_mut() {
        let had_words = !text.words.is_empty();
        text.words = split_words_left(&text.words, cut);
        rebuild_text_from_words(text, had_words);
    }

    let mut right = (*original).clone();
    right.id = right_id.clone();
    right.timeline_start = at_us;
    right.duration = right_duration;
    right.link_group = None;
    match &original.time_remap {
        TimeRemap::FreezeFrame { .. } => {}
        TimeRemap::Constant { speed, reverse } => {
            if time_dependent {
                let right_consumed = scale_time_us(right_duration, *speed)
                    .ok_or_else(|| CoreError::validation("split source range overflows"))?;
                if *reverse {
                    left.source_in = original
                        .source_in
                        .checked_add(right_consumed)
                        .ok_or_else(|| CoreError::validation("split source range overflows"))?;
                    right.source_in = original.source_in;
                } else {
                    let consumed = scale_time_us(cut, *speed)
                        .ok_or_else(|| CoreError::validation("split source range overflows"))?;
                    right.source_in = original
                        .source_in
                        .checked_add(consumed)
                        .ok_or_else(|| CoreError::validation("split source range overflows"))?;
                    left.source_in = original.source_in;
                }
            } else {
                right.source_in = 0;
            }
        }
        TimeRemap::SpeedCurve { curve, reverse } => {
            let (left_curve, right_curve) = split_speed_curve(curve, cut);
            let left_consumed = curve
                .integral_us(cut)
                .ok_or_else(|| CoreError::validation("split source range overflows"))?;
            let total = curve
                .integral_us(original.duration)
                .ok_or_else(|| CoreError::validation("split source range overflows"))?;
            let right_consumed = total
                .checked_sub(left_consumed)
                .ok_or_else(|| CoreError::validation("split source range overflows"))?;
            if time_dependent {
                if *reverse {
                    left.source_in = original
                        .source_in
                        .checked_add(right_consumed)
                        .ok_or_else(|| CoreError::validation("split source range overflows"))?;
                    right.source_in = original.source_in;
                } else {
                    right.source_in = original
                        .source_in
                        .checked_add(left_consumed)
                        .ok_or_else(|| CoreError::validation("split source range overflows"))?;
                    left.source_in = original.source_in;
                }
            } else {
                right.source_in = 0;
            }
            left.time_remap = TimeRemap::SpeedCurve {
                curve: left_curve,
                reverse: *reverse,
            };
            right.time_remap = TimeRemap::SpeedCurve {
                curve: right_curve,
                reverse: *reverse,
            };
        }
    }
    assign_unique_split_effect_ids(project, retired, &mut right, &right_id);
    trim_clip_animations_start(&mut right, cut);
    if let Some(text) = right.text_mut() {
        let had_words = !text.words.is_empty();
        text.words = split_words_right(&text.words, cut)?;
        rebuild_text_from_words(text, had_words);
    }

    let track = project
        .track_mut(track_index)
        .ok_or(CoreError::UnknownTrack(track_id))?;
    if let Some(slot) = track.clips.get_mut(clip_index) {
        *slot = Arc::new(left);
    }
    insert_clip_sorted(track, Arc::new(right));
    repair_track_crossfades(project, track_index);
    project.repair_track_transitions(track_index);
    Ok(right_id)
}

pub(super) fn trim_clip_preview(
    project: &Project,
    original: &Clip,
    edge: TrimEdge,
    new_boundary: TimeUs,
) -> Result<Clip, CoreError> {
    let time_dependent = clip_is_time_dependent(project, original);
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
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                        let old_source_end = original
                            .source_in
                            .checked_add(original_total)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                        let wanted_total = scale_time_us(new_duration, *speed)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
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
                        let total = scale_time_us(final_duration, *speed)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                        trimmed.source_in = old_source_end
                            .checked_sub(total)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?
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
                        let original_total = curve
                            .integral_us(original.duration)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                        let old_source_end = original
                            .source_in
                            .checked_add(original_total)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                        let wanted_total = curve
                            .integral_us(new_duration)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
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
                        let total = curve
                            .integral_us(final_duration)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                        trimmed.source_in = old_source_end
                            .checked_sub(total)
                            .ok_or_else(|| CoreError::validation("trim source range overflows"))?
                            .max(0);
                        trimmed.time_remap = TimeRemap::SpeedCurve {
                            curve: truncate_speed_curve(curve, final_duration),
                            reverse: *reverse,
                        };
                    } else {
                        if let Some(available) = project_media_source_duration(project, original)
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

pub(super) fn apply_trim_clip(
    project: &mut Project,
    clip_id: &ClipId,
    edge: TrimEdge,
    new_boundary: TimeUs,
) -> Result<(), CoreError> {
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    let original = project
        .timeline
        .tracks
        .get(track_index)
        .and_then(|track| track.clips.get(clip_index))
        .cloned()
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    let trimmed = trim_clip_preview(project, &original, edge, new_boundary)?;
    let track = project
        .track_mut(track_index)
        .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
    if clip_index >= track.clips.len() {
        return Err(CoreError::UnknownClip(clip_id.clone()));
    }
    track.clips.remove(clip_index);
    insert_clip_sorted(track, Arc::new(trimmed));
    repair_track_crossfades(project, track_index);
    project.repair_track_transitions(track_index);
    Ok(())
}

pub(super) fn preview_trim(
    project: &Project,
    clip_id: &ClipId,
    edge: TrimEdge,
    new_boundary: TimeUs,
) -> Result<Arc<Clip>, CoreError> {
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    let track = project
        .timeline
        .tracks
        .get(track_index)
        .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
    let original = track
        .clips
        .get(clip_index)
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    let trimmed = trim_clip_preview(project, original, edge, new_boundary)?;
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
    validate_preview_source_bounds(project, &trimmed)?;
    Ok(Arc::new(trimmed))
}

fn validate_preview_source_bounds(project: &Project, clip: &Clip) -> Result<(), CoreError> {
    match &clip.content {
        ClipContent::Media { asset_id } => {
            let asset = project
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
            let limit = project_media_source_duration(project, clip)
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

fn apply_move_clip_inner(
    project: &mut Project,
    clip_id: &ClipId,
    target_track_id: &TrackId,
    timeline_start: TimeUs,
) -> Result<(usize, usize), CoreError> {
    if timeline_start < 0 {
        return Err(CoreError::validation(
            "clip timeline_start must be non-negative",
        ));
    }
    let (source_track_index, clip_index) = locate_clip(project, clip_id)?;
    let target_track_index = writable_track(project, target_track_id)?;
    let source_track = project
        .track_mut(source_track_index)
        .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
    if clip_index >= source_track.clips.len() {
        return Err(CoreError::UnknownClip(clip_id.clone()));
    }
    let mut clip = source_track.clips.remove(clip_index);
    Arc::make_mut(&mut clip).timeline_start = timeline_start;
    let target_track = project
        .track_mut(target_track_index)
        .ok_or_else(|| CoreError::UnknownTrack(target_track_id.clone()))?;
    insert_clip_sorted(target_track, clip);
    Ok((source_track_index, target_track_index))
}

pub(super) fn apply_move_clip(
    project: &mut Project,
    clip_id: &ClipId,
    target_track_id: &TrackId,
    timeline_start: TimeUs,
) -> Result<(), CoreError> {
    let (source_track_index, target_track_index) =
        apply_move_clip_inner(project, clip_id, target_track_id, timeline_start)?;
    repair_track_crossfades(project, source_track_index);
    project.repair_track_transitions(source_track_index);
    if target_track_index != source_track_index {
        repair_track_crossfades(project, target_track_index);
        project.repair_track_transitions(target_track_index);
    }
    Ok(())
}

/// Applies a group of `MoveClip` commands atomically and repairs crossfades/transitions only on
/// the final state so internal links between clips moved together survive.
pub(super) fn apply_move_clips_group(
    project: &mut Project,
    moves: &[(ClipId, TrackId, TimeUs)],
) -> Result<(), CoreError> {
    let moved_ids: BTreeSet<&ClipId> = moves.iter().map(|(clip_id, _, _)| clip_id).collect();
    // Transitions live on tracks, so a pair moved together to another track would be dropped by
    // the source-track repair. Detach transitions touching moved clips first and reattach them
    // to whichever track holds both adjacent clips after the final move.
    let mut detached = Vec::new();
    for track_index in 0..project.timeline.tracks.len() {
        let has_moved_reference =
            project.timeline.tracks[track_index]
                .transitions
                .iter()
                .any(|transition| {
                    moved_ids.contains(&transition.left_clip_id)
                        || moved_ids.contains(&transition.right_clip_id)
                });
        if !has_moved_reference {
            continue;
        }
        let track = project
            .track_mut(track_index)
            .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
        let mut kept = Vec::with_capacity(track.transitions.len());
        for transition in track.transitions.drain(..) {
            if moved_ids.contains(&transition.left_clip_id)
                || moved_ids.contains(&transition.right_clip_id)
            {
                detached.push(transition);
            } else {
                kept.push(transition);
            }
        }
        track.transitions = kept;
    }
    let mut affected = BTreeSet::new();
    for (clip_id, target_track_id, timeline_start) in moves {
        let (source_track_index, target_track_index) =
            apply_move_clip_inner(project, clip_id, target_track_id, *timeline_start)?;
        affected.insert(source_track_index);
        affected.insert(target_track_index);
    }
    for transition in detached {
        let target_track_index = project
            .timeline
            .tracks
            .iter()
            .position(|track| {
                track.kind != TrackKind::Audio
                    && track
                        .clips
                        .iter()
                        .position(|clip| clip.id == transition.left_clip_id)
                        .and_then(|left_index| {
                            track
                                .clips
                                .get(left_index + 1)
                                .filter(|right| right.id == transition.right_clip_id)
                                .map(|right| {
                                    (track.clips[left_index].timeline_end(), right.timeline_start)
                                })
                        })
                        .is_some_and(|(left_end, right_start)| left_end == right_start)
            })
            .filter(|target_index| {
                let track = &project.timeline.tracks[*target_index];
                !track.transitions.iter().any(|existing| {
                    existing.left_clip_id == transition.left_clip_id
                        && existing.right_clip_id == transition.right_clip_id
                })
            });
        if let Some(target_track_index) = target_track_index {
            let track = project
                .track_mut(target_track_index)
                .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
            track.transitions.push(transition);
            affected.insert(target_track_index);
        }
    }
    for track_index in affected {
        repair_track_crossfades(project, track_index);
        project.repair_track_transitions(track_index);
    }
    Ok(())
}

pub(super) fn apply_add_effect(
    project: &mut Project,
    clip_id: &ClipId,
    effect: &Effect,
    index: Option<usize>,
) -> Result<(), CoreError> {
    ensure_effect_id_unique(project, &effect.id)?;
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    let clip = project
        .timeline
        .tracks
        .get(track_index)
        .and_then(|track| track.clips.get(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    effect.validate(clip.duration)?;
    let insert_at = index.unwrap_or(clip.effects.len());
    if insert_at > clip.effects.len() {
        return Err(CoreError::validation(format!(
            "effect index {insert_at} is out of bounds for {} effects",
            clip.effects.len()
        )));
    }
    let clip = project
        .track_mut(track_index)
        .and_then(|track| track.clip_mut(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    clip.effects.insert(insert_at, effect.clone());
    Ok(())
}

pub(super) fn apply_remove_effect(
    project: &mut Project,
    clip_id: &ClipId,
    effect_id: &EffectId,
) -> Result<(), CoreError> {
    let (track_index, clip_index, effect_index) = locate_effect(project, clip_id, effect_id)?;
    let clip = project
        .track_mut(track_index)
        .and_then(|track| track.clip_mut(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    clip.effects.remove(effect_index);
    Ok(())
}

pub(super) fn apply_reorder_effect(
    project: &mut Project,
    clip_id: &ClipId,
    effect_id: &EffectId,
    new_index: usize,
) -> Result<(), CoreError> {
    let (track_index, clip_index, old_index) = locate_effect(project, clip_id, effect_id)?;
    let clip = project
        .track_mut(track_index)
        .and_then(|track| track.clip_mut(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    if new_index >= clip.effects.len() {
        return Err(CoreError::validation(format!(
            "new_index {new_index} is out of bounds for {} effects",
            clip.effects.len()
        )));
    }
    let effect = clip.effects.remove(old_index);
    clip.effects.insert(new_index, effect);
    Ok(())
}

pub(super) fn apply_ripple_delete_gap(
    project: &mut Project,
    track_id: &TrackId,
    start_us: TimeUs,
    ripple_scope: crate::model::RippleScope,
) -> Result<(), CoreError> {
    use crate::model::RippleScope;
    if start_us < 0 {
        return Err(CoreError::validation(
            "ripple delete gap start must be non-negative",
        ));
    }
    let track_index = writable_track(project, track_id)?;
    let track = project
        .timeline
        .tracks
        .get(track_index)
        .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
    // Locate the first clip starting at or after the requested point. A clip that strictly
    // contains `start_us` means the point is not inside a gap.
    let next_index = track
        .clips
        .partition_point(|clip| clip.timeline_start < start_us);
    if let Some(previous) = next_index.checked_sub(1).and_then(|i| track.clips.get(i))
        && previous.timeline_end() > start_us
    {
        return Err(CoreError::validation(format!(
            "ripple delete gap point {start_us} lies inside clip {}",
            previous.id
        )));
    }
    let next = track.clips.get(next_index).ok_or_else(|| {
        CoreError::validation("ripple delete gap requires a following clip to close the gap")
    })?;
    let gap_start = if next_index > 0 {
        track.clips[next_index - 1].timeline_end().max(0)
    } else {
        0
    };
    let gap_end = next.timeline_start;
    if start_us < gap_start || start_us >= gap_end || gap_end <= gap_start {
        return Err(CoreError::validation(
            "ripple delete gap requires 0 <= start < gap before a following clip",
        ));
    }
    let gap_len = gap_end - gap_start;
    let linked_groups: BTreeSet<crate::ids::LinkGroupId> =
        if ripple_scope == RippleScope::LinkedTracks {
            track
                .clips
                .iter()
                .filter(|clip| clip.timeline_start >= gap_end)
                .filter_map(|clip| clip.link_group.clone())
                .collect()
        } else {
            BTreeSet::new()
        };
    let mut affected: Vec<usize> = Vec::new();
    for (index, candidate) in project.timeline.tracks.iter().enumerate() {
        let is_target = index == track_index;
        if candidate.locked {
            continue;
        }
        let include = match ripple_scope {
            RippleScope::TrackOnly => is_target,
            RippleScope::AllUnlockedTracks => true,
            RippleScope::LinkedTracks => {
                is_target
                    || candidate.clips.iter().any(|clip| {
                        clip.timeline_start >= gap_end
                            && clip
                                .link_group
                                .as_ref()
                                .is_some_and(|group| linked_groups.contains(group))
                    })
            }
        };
        if include {
            affected.push(index);
        }
    }
    if !affected.contains(&track_index) {
        return Err(CoreError::validation(format!("track {track_id} is locked")));
    }
    let should_shift = |index: usize, clip: &Clip| {
        clip.timeline_start >= gap_end
            && (index == track_index
                || ripple_scope != RippleScope::LinkedTracks
                || clip
                    .link_group
                    .as_ref()
                    .is_some_and(|group| linked_groups.contains(group)))
    };
    // Pre-validate every affected track before mutating anything: shifting the suffix by the
    // target gap length can collide with a different gap, a clip spanning the boundary, or a
    // short clip sitting inside the target gap on another track.
    for &index in &affected {
        let candidate = project
            .timeline
            .tracks
            .get(index)
            .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
        let mut previous_end: TimeUs = 0;
        let mut previous_start: Option<TimeUs> = None;
        for slot in &candidate.clips {
            let new_start = if should_shift(index, slot) {
                slot.timeline_start
                    .checked_sub(gap_len)
                    .ok_or_else(|| CoreError::validation("ripple shift underflows"))?
            } else {
                slot.timeline_start
            };
            if new_start < 0 || new_start < previous_end {
                return Err(CoreError::validation(format!(
                    "ripple delete gap would overlap or reorder clips on track {}",
                    candidate.id
                )));
            }
            if previous_start.is_some_and(|previous| new_start <= previous) {
                return Err(CoreError::validation(format!(
                    "ripple delete gap would overlap or reorder clips on track {}",
                    candidate.id
                )));
            }
            previous_start = Some(new_start);
            previous_end = new_start.saturating_add(slot.duration);
        }
    }
    for index in affected {
        let shifts_any = project
            .timeline
            .tracks
            .get(index)
            .ok_or_else(|| CoreError::validation("track index out of bounds"))?
            .clips
            .iter()
            .any(|slot| should_shift(index, slot));
        if !shifts_any {
            continue;
        }
        let track = project
            .track_mut(index)
            .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
        for slot in &mut track.clips {
            if should_shift(index, slot) {
                let clip = Arc::make_mut(slot);
                clip.timeline_start = clip
                    .timeline_start
                    .checked_sub(gap_len)
                    .ok_or_else(|| CoreError::validation("ripple shift underflows"))?;
            }
        }
        repair_track_crossfades(project, index);
        project.repair_track_transitions(index);
    }
    Ok(())
}

pub(super) fn apply_import_subtitles(
    project: &mut Project,
    track_id: &TrackId,
    clips: &[Clip],
) -> Result<(), CoreError> {
    if clips.is_empty() {
        return Err(CoreError::validation(
            "ImportSubtitles requires at least one clip",
        ));
    }
    let track_index = writable_track(project, track_id)?;
    let track = project
        .timeline
        .tracks
        .get(track_index)
        .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
    if track.kind != TrackKind::OverlayText {
        return Err(CoreError::validation(format!(
            "ImportSubtitles requires an overlay_text track, {} is {:?}",
            track.id, track.kind
        )));
    }
    let mut seen = Vec::with_capacity(clips.len());
    for clip in clips {
        ensure_clip_id_unique(project, &clip.id)?;
        if seen.contains(&clip.id) {
            return Err(CoreError::DuplicateId {
                kind: "clip",
                id: clip.id.to_string(),
            });
        }
        seen.push(clip.id.clone());
        if !clip.is_text() {
            return Err(CoreError::validation(format!(
                "subtitle clip {} must be an inline text clip",
                clip.id
            )));
        }
    }
    let track = project
        .track_mut(track_index)
        .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
    for clip in clips {
        insert_clip_sorted(track, Arc::new(clip.clone()));
    }
    Ok(())
}

fn split_speed_curve(curve: &SpeedCurve, cut: TimeUs) -> (SpeedCurve, SpeedCurve) {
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

fn rebase_speed_curve(curve: &SpeedCurve, delta: TimeUs) -> SpeedCurve {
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

fn truncate_speed_curve(curve: &SpeedCurve, duration_us: TimeUs) -> SpeedCurve {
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

fn project_media_source_duration(project: &Project, clip: &Clip) -> Option<TimeUs> {
    match &clip.content {
        ClipContent::Media { asset_id } => project
            .assets
            .get(asset_id)
            .map(|asset| asset.metadata.duration_us),
        ClipContent::Compound { compound_id } => {
            project.compounds.get(compound_id).map(|timeline| {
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

pub(super) fn duplicate(
    project: &mut Project,
    ids: &[ClipId],
    delta: TimeUs,
    offset: i32,
    retired: &RetiredIds,
) -> Result<(), CoreError> {
    if ids.is_empty() || ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(CoreError::validation("expected distinct clips"));
    }
    let mut source_groups = BTreeMap::new();
    for id in ids {
        let (_, _, original) = project
            .find_clip(id)
            .ok_or_else(|| CoreError::UnknownClip(id.clone()))?;
        if let Some(group) = &original.link_group {
            *source_groups.entry(group.clone()).or_insert(0usize) += 1;
        }
    }
    let mut groups = BTreeMap::new();
    for id in ids {
        let (source, _, original) = project
            .find_clip(id)
            .ok_or_else(|| CoreError::UnknownClip(id.clone()))?;
        let index = super::locate_track(project, &source.id)?;
        let target = index
            .checked_add_signed(offset as isize)
            .and_then(|i| project.timeline.tracks.get(i))
            .filter(|t| t.kind == source.kind)
            .ok_or_else(|| CoreError::validation("invalid duplicate destination"))?;
        let target_id = target.id.clone();
        let mut copy = original.clone();
        copy.timeline_start = copy
            .timeline_start
            .checked_add(delta)
            .ok_or_else(|| CoreError::validation("duplicate time overflow"))?;
        let fresh = generate_right_clip_id(project, original, copy.timeline_start, retired);
        assign_unique_split_effect_ids(project, retired, &mut copy, &fresh);
        copy.link_group = copy.link_group.take().and_then(|group| {
            (source_groups.get(&group).copied().unwrap_or(0) >= 2).then(|| {
                groups
                    .entry(group)
                    .or_insert_with(|| {
                        let base = format!("group_{fresh}");
                        let mut candidate = crate::LinkGroupId::new(base.clone());
                        let mut suffix = 1u32;
                        while project.link_group_exists(&candidate) {
                            suffix = suffix.saturating_add(1);
                            candidate = crate::LinkGroupId::new(format!("{base}_{suffix}"));
                            if suffix == u32::MAX {
                                break;
                            }
                        }
                        candidate
                    })
                    .clone()
            })
        });
        copy.id = fresh;
        copy.audio.crossfade_out = None;
        apply_add_clip(project, &target_id, &copy)?;
    }
    Ok(())
}

pub(super) fn overwrite(
    project: &mut Project,
    target: &TrackId,
    clip: &Clip,
    retired: &RetiredIds,
    link_override: Option<crate::ids::LinkGroupId>,
) -> Result<(), CoreError> {
    let i = writable_track(project, target)?;
    ensure_clip_id_unique(project, &clip.id)?;
    for effect in &clip.effects {
        ensure_effect_id_unique(project, &effect.id)?;
    }
    let start = clip.timeline_start;
    let end = start
        .checked_add(clip.duration)
        .filter(|e| *e > start && start >= 0)
        .ok_or_else(|| CoreError::validation("invalid overwrite interval"))?;
    let track = Arc::make_mut(&mut project.timeline.tracks[i]);
    let affected: Vec<_> = track
        .clips
        .iter()
        .filter(|c| c.timeline_start < end && c.timeline_end() > start)
        .cloned()
        .collect();
    for c in affected {
        match (c.timeline_start < start, c.timeline_end() > end) {
            (true, true) => {
                apply_split_clip(project, &c.id, end, retired)?;
                apply_trim_clip(project, &c.id, TrimEdge::End, start)?;
            }
            (true, false) => apply_trim_clip(project, &c.id, TrimEdge::End, start)?,
            (false, true) => apply_trim_clip(project, &c.id, TrimEdge::Start, end)?,
            (false, false) => apply_remove_clip(project, &c.id)?,
        }
    }
    let mut inserted = clip.clone();
    inserted.audio.crossfade_out = None;
    if let Some(group) = link_override {
        inserted.link_group = Some(group);
    }
    apply_add_clip(project, target, &inserted)?;
    repair_track_crossfades(project, i);
    project.repair_track_transitions(i);
    Ok(())
}

pub(super) fn insert(
    project: &mut Project,
    target: &TrackId,
    clip: &Clip,
    scope: crate::RippleScope,
    retired: &RetiredIds,
    link_group: Option<crate::ids::LinkGroupId>,
    fresh_groups: &mut super::FreshInsertGroups,
) -> Result<(), CoreError> {
    use crate::RippleScope;
    let index = writable_track(project, target)?;
    ensure_clip_id_unique(project, &clip.id)?;
    for effect in &clip.effects {
        ensure_effect_id_unique(project, &effect.id)?;
    }
    let at = clip.timeline_start;
    if at < 0 || clip.duration <= 0 || at.checked_add(clip.duration).is_none() {
        return Err(CoreError::validation("invalid insert interval"));
    }
    let target_groups: BTreeSet<_> = project.timeline.tracks[index]
        .clips
        .iter()
        .filter(|c| c.timeline_end() > at)
        .filter_map(|c| c.link_group.clone())
        .collect();
    let mut affected: Vec<(usize, bool, bool)> = Vec::new();
    for (i, track) in project.timeline.tracks.iter().enumerate() {
        if i == index {
            affected.push((i, true, false));
            continue;
        }
        if track.locked {
            continue;
        }
        match scope {
            RippleScope::TrackOnly => {}
            RippleScope::AllUnlockedTracks => affected.push((i, false, false)),
            RippleScope::LinkedTracks => {
                let relevant = track.clips.iter().any(|c| {
                    c.link_group
                        .as_ref()
                        .is_some_and(|g| target_groups.contains(g))
                        && (c.timeline_end() > at || c.timeline_start >= at)
                });
                if relevant {
                    affected.push((i, false, true));
                }
            }
        }
    }
    let mut right_halves: Vec<(crate::ids::LinkGroupId, ClipId)> = Vec::new();
    for &(i, is_target, linked_only) in &affected {
        let cuts: Vec<(ClipId, Option<crate::ids::LinkGroupId>)> = project.timeline.tracks[i]
            .clips
            .iter()
            .filter(|c| c.timeline_start < at && at < c.timeline_end())
            .filter(|c| {
                is_target
                    || !linked_only
                    || c.link_group
                        .as_ref()
                        .is_some_and(|g| target_groups.contains(g))
            })
            .map(|c| (c.id.clone(), c.link_group.clone()))
            .collect();
        for (id, group) in cuts {
            let right_id = split_clip(project, &id, at, retired)?;
            if let Some(group) = group {
                set_clip_link_group(project, &right_id, Some(group.clone()));
                right_halves.push((group, right_id));
            }
        }
    }
    for &(i, is_target, linked_only) in &affected {
        let track = project
            .timeline
            .tracks
            .get_mut(i)
            .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
        for slot in &mut Arc::make_mut(track).clips {
            let should_shift = slot.timeline_start >= at
                && (is_target
                    || !linked_only
                    || slot
                        .link_group
                        .as_ref()
                        .is_some_and(|g| target_groups.contains(g)));
            if should_shift {
                slot.timeline_end()
                    .checked_add(clip.duration)
                    .ok_or_else(|| CoreError::validation("insert shift overflow"))?;
                Arc::make_mut(slot).timeline_start += clip.duration;
            }
        }
    }
    let mut right_counts = BTreeMap::new();
    for (group, _) in &right_halves {
        *right_counts.entry(group.clone()).or_insert(0usize) += 1;
    }
    let mut reassigned: BTreeMap<crate::ids::LinkGroupId, crate::ids::LinkGroupId> =
        BTreeMap::new();
    for (group, right_id) in right_halves {
        if right_counts.get(&group).copied().unwrap_or(0) < 2 {
            set_clip_link_group(project, &right_id, None);
            continue;
        }
        let fresh = reassigned
            .entry(group)
            .or_insert_with(|| fresh_groups.next(project));
        set_clip_link_group(project, &right_id, Some(fresh.clone()));
    }
    let mut inserted = clip.clone();
    inserted.audio.crossfade_out = None;
    inserted.link_group = link_group;
    apply_add_clip(project, target, &inserted)?;
    for &(i, _, _) in &affected {
        repair_track_crossfades(project, i);
        project.repair_track_transitions(i);
    }
    Ok(())
}

fn set_clip_link_group(
    project: &mut Project,
    clip_id: &ClipId,
    link_group: Option<crate::ids::LinkGroupId>,
) {
    for track in &mut project.timeline.tracks {
        let Some(slot) = track.clips.iter().position(|clip| &clip.id == clip_id) else {
            continue;
        };
        let track = Arc::make_mut(track);
        if let Some(clip) = track.clips.get_mut(slot) {
            Arc::make_mut(clip).link_group = link_group;
        }
        return;
    }
}
