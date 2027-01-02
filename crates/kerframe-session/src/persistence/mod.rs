//! JSON serialization and atomic `.kerframe.json` persistence (`schema_version = 1`).
//!
//! Parsing and validation are pure (`from_json_str`, `to_json_string`); file helpers in this
//! module are the only place `kerframe-core` touches `std::fs`. Atomic saves write a uniquely
//! named temporary file in the target directory, sync it and rename it over the destination.
//!
//! ```
//! use kerframe_core::{CanvasSettings, Project, from_json_str, to_json_string};
//!
//! let project = Project::new(CanvasSettings::default());
//! let json = to_json_string(&project)?;
//! let parsed = from_json_str(&json)?;
//! assert_eq!(parsed, project);
//! # Ok::<(), kerframe_core::CoreError>(())
//! ```
use kerframe_media::first_sequence_frame;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub mod persist;
pub mod recovery;
pub mod settings_io;

pub use kerframe_core::{from_json_str, to_json_string};

use kerframe_core::{Asset, AssetKind, AssetStatus, CoreError, Project};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` through a uniquely named sibling temp file, `sync_all` and atomic rename.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    if path.file_name().is_none() {
        return Err(CoreError::validation("path must contain a file name"));
    }
    Ok(atomic_write(path, bytes)?)
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent != Path::new(".") {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing file name"))?
        .to_string_lossy()
        .into_owned();
    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{sequence}",
        std::process::id()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
        return write_result;
    }
    #[cfg(unix)]
    {
        let _ = fs::File::open(parent).and_then(|directory| directory.sync_all());
    }
    Ok(())
}

/// Resolves the on-disk path of an asset: relative to the project directory first, then fallback.
///
/// For `ImageSequence`, the path may point to a concrete first frame (`frame_0001.png`), a
/// printf-style pattern (`frame_%04d.png`, resolved via the first frame) or a sequence directory.
pub fn resolve_asset_path(project_dir: &Path, asset: &Asset) -> Option<PathBuf> {
    if !asset.relative_path.is_empty() {
        let candidate = project_dir.join(&asset.relative_path);
        if let Some(found) = resolve_candidate(candidate, asset.kind) {
            return Some(found);
        }
    }
    if !asset.fallback_absolute_path.is_empty() {
        let candidate = PathBuf::from(&asset.fallback_absolute_path);
        if let Some(found) = resolve_candidate(candidate, asset.kind) {
            return Some(found);
        }
    }
    None
}

fn resolve_untitled_asset(asset: &Asset) -> Option<PathBuf> {
    let path = [&asset.fallback_absolute_path, &asset.relative_path]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_absolute())?;

    resolve_candidate(path.to_path_buf(), asset.kind)
}

fn resolve_candidate(candidate: PathBuf, kind: AssetKind) -> Option<PathBuf> {
    if candidate.is_file() {
        return Some(candidate);
    }
    if kind == AssetKind::ImageSequence {
        if candidate.is_dir() {
            return Some(candidate);
        }
        if let Some(first_frame) = first_sequence_frame(&candidate)
            && first_frame.is_file()
        {
            return Some(first_frame);
        }
    }
    None
}

/// Updates runtime asset statuses (`Online` / `MissingMedia`) before the first snapshot is published.
/// Untitled sessions have no stable base directory for relative paths.
pub fn refresh_asset_statuses(project: &mut Project, project_dir: Option<&Path>) {
    for asset in project.assets.values_mut() {
        let resolved = match project_dir {
            Some(dir) => resolve_asset_path(dir, asset),
            None => resolve_untitled_asset(asset),
        };
        let next = if resolved.is_some() {
            AssetStatus::Online
        } else {
            AssetStatus::MissingMedia
        };
        if asset.status != next {
            Arc::make_mut(asset).status = next;
        }
    }
}

fn project_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Loads a project file, refreshes asset statuses and validates the model.
pub fn load_project_file(path: &Path) -> Result<Project, CoreError> {
    let content = fs::read_to_string(path)?;
    let mut project = from_json_str(&content)?;
    refresh_asset_statuses(&mut project, Some(project_directory(path)));
    Ok(project)
}

/// Atomically writes a project: temp file in the same directory, fsync, then rename.
pub fn save_project_atomic(project: &Project, path: &Path) -> Result<(), CoreError> {
    let json = to_json_string(project)?;
    write_atomic(path, json.as_bytes())
}
