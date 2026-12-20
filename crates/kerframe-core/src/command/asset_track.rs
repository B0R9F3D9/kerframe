//! Command handlers for assets, tracks and canvas settings: `AddAsset`, `RemoveAsset`,
//! `RelinkAsset`, `AddTrack`, `RemoveTrack`, `ReorderTrack` and `SetCanvasSettings`.
use std::sync::Arc;

use super::locate_track;
use crate::effects::EffectKind;
use crate::error::CoreError;
use crate::ids::{AssetId, TrackId};
use crate::model::{Asset, AssetMetadata, AssetStatus, CanvasSettings, Project, Track};

pub(super) fn apply_add_asset(project: &mut Project, asset: &Asset) -> Result<(), CoreError> {
    if project.assets.contains_key(&asset.id) {
        return Err(CoreError::DuplicateId {
            kind: "asset",
            id: asset.id.to_string(),
        });
    }
    asset.validate()?;
    let mut online = asset.clone();
    online.status = AssetStatus::Online;
    project.insert_asset(online);
    Ok(())
}

pub(super) fn apply_remove_asset(
    project: &mut Project,
    asset_id: &AssetId,
) -> Result<(), CoreError> {
    if !project.assets.contains_key(asset_id) {
        return Err(CoreError::UnknownAsset(asset_id.clone()));
    }
    for timeline in std::iter::once(&project.timeline).chain(project.compounds.values()) {
        for track in &timeline.tracks {
            for clip in &track.clips {
                if clip.asset_id() == Some(asset_id) {
                    return Err(CoreError::validation(format!(
                        "cannot remove asset {asset_id}: referenced by clip {}",
                        clip.id
                    )));
                }
                for effect in &clip.effects {
                    if let EffectKind::ColorGrade {
                        lut_asset_id: Some(lut_id),
                        ..
                    } = &effect.kind
                        && lut_id == asset_id
                    {
                        return Err(CoreError::validation(format!(
                            "cannot remove asset {asset_id}: referenced by color_grade effect {} on clip {}",
                            effect.id, clip.id
                        )));
                    }
                }
            }
        }
    }
    project.assets.remove(asset_id);
    for bin in &mut project.bins {
        bin.asset_ids.retain(|id| id != asset_id);
    }
    Ok(())
}

pub(super) fn apply_relink_asset(
    project: &mut Project,
    asset_id: &AssetId,
    relative_path: &str,
    fallback_absolute_path: &str,
    metadata: &AssetMetadata,
) -> Result<(), CoreError> {
    let old = project
        .assets
        .get(asset_id)
        .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
    let mut replacement = (**old).clone();
    replacement.relative_path = relative_path.to_owned();
    replacement.fallback_absolute_path = fallback_absolute_path.to_owned();
    replacement.metadata = metadata.clone();
    replacement.status = AssetStatus::Online;
    replacement.validate()?;
    project.insert_asset(replacement);
    Ok(())
}

pub(super) fn apply_add_track(project: &mut Project, track: &Track) -> Result<(), CoreError> {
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
    project.timeline.tracks.push(Arc::new(track.clone()));
    Ok(())
}

pub(super) fn apply_remove_track(
    project: &mut Project,
    track_id: &TrackId,
) -> Result<(), CoreError> {
    let index = locate_track(project, track_id)?;
    project.timeline.tracks.remove(index);
    for track in &mut project.timeline.tracks {
        if track
            .ducking
            .as_ref()
            .is_some_and(|duck| &duck.source_track_id == track_id)
        {
            Arc::make_mut(track).ducking = None;
        }
    }
    Ok(())
}

pub(super) fn apply_reorder_track(
    project: &mut Project,
    track_id: &TrackId,
    new_index: usize,
) -> Result<(), CoreError> {
    let old_index = locate_track(project, track_id)?;
    if new_index >= project.timeline.tracks.len() {
        return Err(CoreError::validation(format!(
            "new_index {new_index} is out of bounds for {} tracks",
            project.timeline.tracks.len()
        )));
    }
    let track = project.timeline.tracks.remove(old_index);
    project.timeline.tracks.insert(new_index, track);
    Ok(())
}

pub(super) fn apply_set_canvas(
    project: &mut Project,
    canvas: &CanvasSettings,
) -> Result<(), CoreError> {
    canvas.validate()?;
    project.canvas = canvas.clone();
    Ok(())
}
