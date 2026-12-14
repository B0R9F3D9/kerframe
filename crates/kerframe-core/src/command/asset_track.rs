//! Command handlers for assets, tracks and canvas settings: `AddAsset`, `RemoveAsset`,
//! `RelinkAsset`, `AddTrack`, `RemoveTrack`, `ReorderTrack` and `SetCanvasSettings`.
//!
//! Each handler mutates the working project copy and returns the internal undo operations
//! needed to restore the exact previous state (including runtime asset status).
use super::{UndoOp, locate_track};
use crate::error::CoreError;
use crate::ids::{AssetId, TrackId};
use crate::model::{Asset, AssetMetadata, AssetStatus, CanvasSettings, Project, Track};

pub(super) fn apply_add_asset(
    project: &mut Project,
    asset: &Asset,
) -> Result<Vec<UndoOp>, CoreError> {
    if project.assets.contains_key(&asset.id) {
        return Err(CoreError::DuplicateId {
            kind: "asset",
            id: asset.id.to_string(),
        });
    }
    asset.validate()?;
    let mut online = asset.clone();
    online.status = AssetStatus::Online;
    project.assets.insert(online.id.clone(), online);
    Ok(vec![UndoOp::Command(super::EditCommand::RemoveAsset {
        asset_id: asset.id.clone(),
    })])
}

pub(super) fn apply_remove_asset(
    project: &mut Project,
    asset_id: &AssetId,
) -> Result<Vec<UndoOp>, CoreError> {
    let asset = project
        .assets
        .get(asset_id)
        .cloned()
        .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            if clip.asset_id.as_ref() == Some(asset_id) {
                return Err(CoreError::validation(format!(
                    "cannot remove asset {asset_id}: referenced by clip {}",
                    clip.id
                )));
            }
        }
    }
    project.assets.remove(asset_id);
    Ok(vec![UndoOp::RestoreAsset(asset)])
}

pub(super) fn apply_relink_asset(
    project: &mut Project,
    asset_id: &AssetId,
    relative_path: &str,
    fallback_absolute_path: &str,
    metadata: &AssetMetadata,
) -> Result<Vec<UndoOp>, CoreError> {
    let old = project
        .assets
        .get(asset_id)
        .cloned()
        .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
    let mut replacement = old.clone();
    replacement.relative_path = relative_path.to_owned();
    replacement.fallback_absolute_path = fallback_absolute_path.to_owned();
    replacement.metadata = metadata.clone();
    replacement.status = AssetStatus::Online;
    replacement.validate()?;
    project.assets.insert(asset_id.clone(), replacement);
    Ok(vec![UndoOp::RestoreAsset(old)])
}

/// Internal undo helper: restores an asset with its exact runtime status.
pub(super) fn apply_restore_asset(project: &mut Project, asset: &Asset) -> Result<(), CoreError> {
    asset.validate()?;
    project.assets.insert(asset.id.clone(), asset.clone());
    Ok(())
}

pub(super) fn apply_add_track(
    project: &mut Project,
    track: &Track,
) -> Result<Vec<UndoOp>, CoreError> {
    if project
        .timeline
        .tracks
        .iter()
        .any(|existing| existing.id == track.id)
    {
        return Err(CoreError::DuplicateId {
            kind: "track",
            id: track.id.to_string(),
        });
    }
    project.timeline.tracks.push(track.clone());
    Ok(vec![UndoOp::Command(super::EditCommand::RemoveTrack {
        track_id: track.id.clone(),
    })])
}

pub(super) fn apply_remove_track(
    project: &mut Project,
    track_id: &TrackId,
) -> Result<Vec<UndoOp>, CoreError> {
    let index = locate_track(project, track_id)?;
    let track = project.timeline.tracks.remove(index);
    Ok(vec![
        UndoOp::Command(super::EditCommand::AddTrack { track }),
        UndoOp::Command(super::EditCommand::ReorderTrack {
            track_id: track_id.clone(),
            new_index: index,
        }),
    ])
}

pub(super) fn apply_reorder_track(
    project: &mut Project,
    track_id: &TrackId,
    new_index: usize,
) -> Result<Vec<UndoOp>, CoreError> {
    let old_index = locate_track(project, track_id)?;
    if new_index >= project.timeline.tracks.len() {
        return Err(CoreError::validation(format!(
            "new_index {new_index} is out of bounds for {} tracks",
            project.timeline.tracks.len()
        )));
    }
    let track = project.timeline.tracks.remove(old_index);
    project.timeline.tracks.insert(new_index, track);
    Ok(vec![UndoOp::Command(super::EditCommand::ReorderTrack {
        track_id: track_id.clone(),
        new_index: old_index,
    })])
}

pub(super) fn apply_set_canvas(
    project: &mut Project,
    canvas: &CanvasSettings,
) -> Result<Vec<UndoOp>, CoreError> {
    canvas.validate()?;
    let old = std::mem::replace(&mut project.canvas, canvas.clone());
    Ok(vec![UndoOp::Command(
        super::EditCommand::SetCanvasSettings { canvas: old },
    )])
}
