//! Typed Media Pool bin commands (`CreateBin`, `RenameBin`, `RemoveBin`, `MoveAssetToBin`).

use crate::error::CoreError;
use crate::ids::{AssetId, MediaBinId};
use crate::model::{MediaBin, Project};

fn bin_index(project: &Project, bin_id: &MediaBinId) -> Result<usize, CoreError> {
    project
        .bins
        .iter()
        .position(|bin| &bin.id == bin_id)
        .ok_or_else(|| CoreError::validation(format!("unknown media bin {bin_id}")))
}

fn validated_name(name: &str) -> Result<String, CoreError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CoreError::validation("media bin name must not be empty"));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn apply_create_bin(
    project: &mut Project,
    bin_id: &MediaBinId,
    name: &str,
    parent_id: Option<&MediaBinId>,
) -> Result<(), CoreError> {
    if bin_id.as_str().is_empty() {
        return Err(CoreError::validation("media bin id must not be empty"));
    }
    if project.bins.iter().any(|bin| &bin.id == bin_id) {
        return Err(CoreError::DuplicateId {
            kind: "media_bin",
            id: bin_id.to_string(),
        });
    }
    let name = validated_name(name)?;
    if let Some(parent_id) = parent_id
        && !project.bins.iter().any(|bin| &bin.id == parent_id)
    {
        return Err(CoreError::validation(format!(
            "media bin parent {parent_id} does not exist"
        )));
    }
    project
        .bins
        .push(MediaBin::new(bin_id.clone(), name, parent_id.cloned()));
    Ok(())
}

pub(super) fn apply_rename_bin(
    project: &mut Project,
    bin_id: &MediaBinId,
    name: &str,
) -> Result<(), CoreError> {
    let name = validated_name(name)?;
    let index = bin_index(project, bin_id)?;
    project.bins[index].name = name;
    Ok(())
}

pub(super) fn apply_remove_bin(
    project: &mut Project,
    bin_id: &MediaBinId,
) -> Result<(), CoreError> {
    let index = bin_index(project, bin_id)?;
    let bin = project.bins.remove(index);
    let parent_id = bin.parent_id;
    for child in &mut project.bins {
        if child.parent_id.as_ref() == Some(bin_id) {
            child.parent_id = parent_id.clone();
        }
    }
    if let Some(parent_id) = parent_id {
        let parent_index = bin_index(project, &parent_id)?;
        let parent = &mut project.bins[parent_index];
        for asset_id in bin.asset_ids {
            if !parent.asset_ids.contains(&asset_id) {
                parent.asset_ids.push(asset_id);
            }
        }
    }
    Ok(())
}

pub(super) fn apply_move_asset_to_bin(
    project: &mut Project,
    asset_id: &AssetId,
    bin_id: Option<&MediaBinId>,
) -> Result<(), CoreError> {
    if !project.assets.contains_key(asset_id) {
        return Err(CoreError::UnknownAsset(asset_id.clone()));
    }
    if let Some(bin_id) = bin_id {
        let target = bin_index(project, bin_id)?;
        for bin in &mut project.bins {
            bin.asset_ids.retain(|id| id != asset_id);
        }
        project.bins[target].asset_ids.push(asset_id.clone());
    } else {
        for bin in &mut project.bins {
            bin.asset_ids.retain(|id| id != asset_id);
        }
    }
    Ok(())
}
