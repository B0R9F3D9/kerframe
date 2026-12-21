//! `LinkClips` and `UnlinkClips` command handlers.

use std::collections::BTreeSet;

use crate::error::CoreError;
use crate::ids::{ClipId, LinkGroupId};
use crate::model::Project;

fn validated_clip_ids(project: &Project, clip_ids: &[ClipId]) -> Result<(), CoreError> {
    if clip_ids.is_empty() {
        return Err(CoreError::validation(
            "clip_ids must contain at least one clip",
        ));
    }
    let mut seen = BTreeSet::new();
    for clip_id in clip_ids {
        if !seen.insert(clip_id) {
            return Err(CoreError::validation(format!(
                "duplicate clip id {clip_id} in link operation"
            )));
        }
        project.locate_clip(clip_id)?;
    }
    Ok(())
}

fn fresh_link_group(project: &Project, base: &str) -> LinkGroupId {
    let first = LinkGroupId::new(base.to_owned());
    if !first.as_str().is_empty() && !project.link_group_exists(&first) {
        return first;
    }
    for suffix in 2u32..=u32::MAX {
        let candidate = LinkGroupId::new(format!("{base}_{suffix}"));
        if !project.link_group_exists(&candidate) {
            return candidate;
        }
    }
    LinkGroupId::new(format!("{base}_overflow"))
}

fn set_link_group(
    project: &mut Project,
    clip_id: &ClipId,
    link_group: Option<LinkGroupId>,
) -> Result<(), CoreError> {
    let (track_index, clip_index) = project.locate_clip(clip_id)?;
    let clip = project
        .track_mut(track_index)
        .and_then(|track| track.clip_mut(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    clip.link_group = link_group;
    Ok(())
}

pub(super) fn apply_link_clips(
    project: &mut Project,
    clip_ids: &[ClipId],
    link_group: Option<&LinkGroupId>,
) -> Result<(), CoreError> {
    validated_clip_ids(project, clip_ids)?;
    if clip_ids.len() < 2 {
        return Err(CoreError::validation(
            "LinkClips requires at least two clips",
        ));
    }
    if link_group.is_some_and(|group| group.as_str().trim().is_empty()) {
        return Err(CoreError::validation("link_group must not be empty"));
    }
    let group = match link_group {
        Some(group) => group.clone(),
        None => fresh_link_group(project, &format!("link_{}", clip_ids[0].as_str())),
    };
    for clip_id in clip_ids {
        set_link_group(project, clip_id, Some(group.clone()))?;
    }
    Ok(())
}

pub(super) fn apply_unlink_clips(
    project: &mut Project,
    clip_ids: &[ClipId],
) -> Result<(), CoreError> {
    validated_clip_ids(project, clip_ids)?;
    for clip_id in clip_ids {
        set_link_group(project, clip_id, None)?;
    }
    Ok(())
}
