//! Shared pure ripple placement helpers used by model trimming and command handlers.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::error::CoreError;
use crate::ids::{ClipId, LinkGroupId};
use crate::model::{Clip, RippleScope, Track};
use crate::time::TimeUs;

pub(crate) fn linked_groups_for_target(
    track: &Track,
    target_group: Option<&LinkGroupId>,
    cutoff: TimeUs,
) -> BTreeSet<LinkGroupId> {
    let mut groups = BTreeSet::new();
    if let Some(group) = target_group {
        groups.insert(group.clone());
    }
    for clip in &track.clips {
        if clip.timeline_start >= cutoff
            && let Some(group) = &clip.link_group
        {
            groups.insert(group.clone());
        }
    }
    groups
}

pub(crate) fn affected_tracks(
    tracks: &[Arc<Track>],
    target_tracks: &[usize],
    scope: RippleScope,
    linked_groups: &BTreeSet<LinkGroupId>,
) -> Vec<usize> {
    let mut affected: BTreeSet<usize> = target_tracks.iter().copied().collect();
    match scope {
        RippleScope::TrackOnly => {}
        RippleScope::AllUnlockedTracks => {
            for (index, track) in tracks.iter().enumerate() {
                if !track.locked {
                    affected.insert(index);
                }
            }
        }
        RippleScope::LinkedTracks => {
            if !linked_groups.is_empty() {
                for (index, track) in tracks.iter().enumerate() {
                    if track.locked {
                        continue;
                    }
                    let participates = track.clips.iter().any(|clip| {
                        clip.link_group
                            .as_ref()
                            .is_some_and(|group| linked_groups.contains(group))
                    });
                    if participates {
                        affected.insert(index);
                    }
                }
            }
        }
    }
    affected.into_iter().collect()
}

pub(crate) fn shifts_clip(
    track_index: usize,
    target_tracks: &[usize],
    scope: RippleScope,
    cutoff: TimeUs,
    clip: &Clip,
) -> bool {
    if clip.timeline_start < cutoff {
        return false;
    }
    if target_tracks.contains(&track_index) {
        return true;
    }
    match scope {
        RippleScope::TrackOnly => false,
        RippleScope::AllUnlockedTracks | RippleScope::LinkedTracks => true,
    }
}

pub(crate) struct RippleEdit<'a> {
    pub(crate) target_tracks: &'a [usize],
    pub(crate) scope: RippleScope,
    pub(crate) cutoff: TimeUs,
    pub(crate) delta: TimeUs,
    pub(crate) removed: &'a [ClipId],
    pub(crate) replacements: &'a [(ClipId, Clip)],
}

impl RippleEdit<'_> {
    pub(crate) fn validate(
        &self,
        tracks: &[Arc<Track>],
        affected: &[usize],
    ) -> Result<(), CoreError> {
        for &track_index in affected {
            let track = tracks
                .get(track_index)
                .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
            let mut previous_end: Option<TimeUs> = None;
            for clip in &track.clips {
                if self.removed.contains(&clip.id) {
                    continue;
                }
                let (start, duration) = if let Some((_, replacement)) =
                    self.replacements.iter().find(|(id, _)| id == &clip.id)
                {
                    (replacement.timeline_start, replacement.duration)
                } else {
                    let start = if shifts_clip(
                        track_index,
                        self.target_tracks,
                        self.scope,
                        self.cutoff,
                        clip,
                    ) {
                        clip.timeline_start
                            .checked_add(self.delta)
                            .ok_or_else(|| CoreError::validation("ripple shift overflows"))?
                    } else {
                        clip.timeline_start
                    };
                    (start, clip.duration)
                };
                if start < 0 || duration <= 0 {
                    return Err(CoreError::validation(format!(
                        "ripple edit would create an invalid clip position on track {}",
                        track.id
                    )));
                }
                let end = start
                    .checked_add(duration)
                    .ok_or_else(|| CoreError::validation("ripple shift overflows"))?;
                if let Some(previous_end) = previous_end
                    && start < previous_end
                {
                    return Err(CoreError::validation(format!(
                        "ripple edit would overlap or reorder clips on track {}",
                        track.id
                    )));
                }
                previous_end = Some(end);
            }
        }
        Ok(())
    }

    pub(crate) fn apply(
        &self,
        tracks: &mut [Arc<Track>],
        affected: &[usize],
    ) -> Result<(), CoreError> {
        if !self.removed.is_empty() {
            for track in tracks.iter_mut() {
                if track
                    .clips
                    .iter()
                    .any(|clip| self.removed.contains(&clip.id))
                {
                    let track = Arc::make_mut(track);
                    track.clips.retain(|clip| !self.removed.contains(&clip.id));
                }
            }
        }
        for &index in affected {
            let track = tracks
                .get_mut(index)
                .map(Arc::make_mut)
                .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
            for (replacement_id, replacement) in self.replacements {
                if let Some(slot) = track
                    .clips
                    .iter_mut()
                    .find(|clip| &clip.id == replacement_id)
                {
                    *slot = Arc::new(replacement.clone());
                }
            }
            for slot in &mut track.clips {
                if self
                    .replacements
                    .iter()
                    .any(|(replacement_id, _)| &slot.id == replacement_id)
                {
                    continue;
                }
                if self.removed.contains(&slot.id) {
                    continue;
                }
                if shifts_clip(index, self.target_tracks, self.scope, self.cutoff, slot) {
                    let clip = Arc::make_mut(slot);
                    clip.timeline_start = clip
                        .timeline_start
                        .checked_add(self.delta)
                        .ok_or_else(|| CoreError::validation("ripple shift overflows"))?;
                }
            }
        }
        Ok(())
    }
}
