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
    locate_effect, locate_track,
};
use crate::animation::{trim_animated_end_with, trim_animated_start_with};
use crate::effects::Effect;
use crate::error::CoreError;
use crate::ids::{AssetId, ClipId, EffectId, TrackId};
use crate::model::{
    Asset, AudioCrossfade, Clip, Project, TextClipData, Track, TrackKind, WordTiming,
};
use crate::time::{TimeUs, scale_time_us};

pub(super) fn apply_add_clip(
    project: &mut Project,
    track_id: &TrackId,
    clip: &Clip,
) -> Result<(), CoreError> {
    ensure_clip_id_unique(project, &clip.id)?;
    let track_index = locate_track(project, track_id)?;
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
    Ok(())
}

fn clear_crossfade(slot: &mut Arc<Clip>) {
    if slot.audio.crossfade_out.is_some() {
        Arc::make_mut(slot).audio.crossfade_out = None;
    }
}

fn crossfade_duration_fits(
    assets: &BTreeMap<AssetId, Arc<Asset>>,
    left: &Clip,
    right: &Clip,
    incoming_after: TimeUs,
    duration_us: TimeUs,
) -> bool {
    let (before, after) = AudioCrossfade::lengths_for(duration_us);
    if before.saturating_add(incoming_after) > left.duration || after > right.duration {
        return false;
    }
    let source_end = left
        .duration
        .checked_add(after)
        .and_then(|duration| scale_time_us(duration, left.speed))
        .and_then(|consumed| left.source_in.checked_add(consumed));
    let source_len = left
        .asset_id
        .as_ref()
        .and_then(|id| assets.get(id))
        .map(|asset| asset.metadata.duration_us);
    if source_end
        .zip(source_len)
        .is_none_or(|(end, len)| end > len)
    {
        return false;
    }
    let handle_start = scale_time_us(before, right.speed)
        .and_then(|consumed| right.source_in.checked_sub(consumed));
    handle_start.is_some_and(|start| start >= 0)
}

fn max_fitting_crossfade(
    assets: &BTreeMap<AssetId, Arc<Asset>>,
    left: &Clip,
    right: &Clip,
    incoming_after: TimeUs,
    current: TimeUs,
) -> TimeUs {
    if current <= 0 {
        return 0;
    }
    if crossfade_duration_fits(assets, left, right, incoming_after, current) {
        return current;
    }
    let mut low = 0;
    let mut high = current;
    while low < high {
        let mid = low + (high - low + 1) / 2;
        if crossfade_duration_fits(assets, left, right, incoming_after, mid) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

fn repair_track_crossfades(project: &mut Project, track_index: usize) {
    let Project {
        assets, timeline, ..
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
        let max_duration =
            max_fitting_crossfade(assets, &left, &right, incoming_after, current_duration);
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
    clip.asset_id
        .as_ref()
        .and_then(|asset_id| project.assets.get(asset_id))
        .is_some_and(|asset| !asset.kind.is_static())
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
    for effect in &mut clip.effects {
        effect.kind.map_f32_params(&mut |animated| {
            *animated = trim_animated_start_with(animated, delta_us, |value| value);
        });
        effect.kind.clamp_animated_params();
    }
}

fn trim_clip_animations_end(clip: &mut Clip, new_duration_us: TimeUs) {
    clip.transform.position =
        trim_animated_end_with(&clip.transform.position, new_duration_us, |value| value);
    clip.transform.scale =
        trim_animated_end_with(&clip.transform.scale, new_duration_us, |value| {
            value.max(0.0)
        });
    clip.transform.rotation =
        trim_animated_end_with(&clip.transform.rotation, new_duration_us, |value| value);
    clip.transform.opacity =
        trim_animated_end_with(&clip.transform.opacity, new_duration_us, |value| {
            value.clamp(0.0, 1.0)
        });
    clip.layer_params.corner_radius =
        trim_animated_end_with(&clip.layer_params.corner_radius, new_duration_us, |value| {
            value.clamp(0.0, 0.5)
        });
    clip.layer_params.border_width =
        trim_animated_end_with(&clip.layer_params.border_width, new_duration_us, |value| {
            value.clamp(0.0, 0.5)
        });
    clip.audio.volume = trim_animated_end_with(&clip.audio.volume, new_duration_us, |value| {
        value.clamp(0.0, 16.0)
    });
    for effect in &mut clip.effects {
        effect.kind.map_f32_params(&mut |animated| {
            *animated = trim_animated_end_with(animated, new_duration_us, |value| value);
        });
        effect.kind.clamp_animated_params();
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
        if project.find_clip(&id).is_none() && !retired.is_clip_retired(&id) {
            return id;
        }
    }
    ClipId::new(base)
}

fn collect_effect_ids(project: &Project, retired: &RetiredIds, used: &mut BTreeSet<EffectId>) {
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            for effect in &clip.effects {
                used.insert(effect.id.clone());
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
    if let Some(text) = &mut left.text {
        let had_words = !text.words.is_empty();
        text.words = split_words_left(&text.words, cut);
        rebuild_text_from_words(text, had_words);
    }

    let mut right = (*original).clone();
    right.id = right_id.clone();
    right.timeline_start = at_us;
    right.duration = right_duration;
    right.source_in = if time_dependent {
        let consumed = scale_time_us(cut, original.speed)
            .ok_or_else(|| CoreError::validation("split source range overflows"))?;
        original
            .source_in
            .checked_add(consumed)
            .ok_or_else(|| CoreError::validation("split source range overflows"))?
    } else {
        0
    };
    assign_unique_split_effect_ids(project, retired, &mut right, &right_id);
    trim_clip_animations_start(&mut right, cut);
    if let Some(text) = &mut right.text {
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
    Ok(())
}

pub(super) fn apply_trim_clip(
    project: &mut Project,
    clip_id: &ClipId,
    edge: TrimEdge,
    new_boundary: TimeUs,
) -> Result<(), CoreError> {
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
    let time_dependent = clip_is_time_dependent(project, &original);
    let mut trimmed = (*original).clone();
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
            trimmed.source_in = if time_dependent {
                let consumed = scale_time_us(delta, original.speed)
                    .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                let shifted = original
                    .source_in
                    .checked_add(consumed)
                    .ok_or_else(|| CoreError::validation("trim source range overflows"))?;
                if shifted < 0 {
                    return Err(CoreError::validation(
                        "trim would move source_in below zero",
                    ));
                }
                shifted
            } else {
                0
            };
            trim_clip_animations_start(&mut trimmed, delta);
            if let Some(text) = &mut trimmed.text {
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
            trimmed.duration = new_duration;
            if !time_dependent {
                trimmed.source_in = 0;
            }
            trim_clip_animations_end(&mut trimmed, new_duration);
            if let Some(text) = &mut trimmed.text {
                let had_words = !text.words.is_empty();
                text.words = split_words_left(&text.words, new_duration);
                rebuild_text_from_words(text, had_words);
            }
        }
    }
    let track = project
        .track_mut(track_index)
        .ok_or(CoreError::UnknownTrack(track_id))?;
    if clip_index >= track.clips.len() {
        return Err(CoreError::UnknownClip(clip_id.clone()));
    }
    track.clips.remove(clip_index);
    insert_clip_sorted(track, Arc::new(trimmed));
    repair_track_crossfades(project, track_index);
    Ok(())
}

pub(super) fn apply_move_clip(
    project: &mut Project,
    clip_id: &ClipId,
    target_track_id: &TrackId,
    timeline_start: TimeUs,
) -> Result<(), CoreError> {
    if timeline_start < 0 {
        return Err(CoreError::validation(
            "clip timeline_start must be non-negative",
        ));
    }
    let (source_track_index, clip_index) = locate_clip(project, clip_id)?;
    let target_track_index = locate_track(project, target_track_id)?;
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
    repair_track_crossfades(project, source_track_index);
    if target_track_index != source_track_index {
        repair_track_crossfades(project, target_track_index);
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
    let track_index = locate_track(project, track_id)?;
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
        if clip.text.is_none() || clip.asset_id.is_some() {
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
