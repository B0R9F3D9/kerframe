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
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::CoreError;
use crate::model::{Asset, AssetKind, AssetStatus, Project};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Serializes a validated project into human-readable JSON with a trailing newline.
pub fn to_json_string(project: &Project) -> Result<String, CoreError> {
    project.validate()?;
    let mut json = serde_json::to_string_pretty(project)?;
    json.push('\n');
    Ok(json)
}

/// Parses and validates a `.kerframe.json` document. Runtime asset statuses stay `MissingMedia`
/// until the loader refreshes them against the filesystem.
pub fn from_json_str(json: &str) -> Result<Project, CoreError> {
    let project: Project = serde_json::from_str(json)?;
    project.validate()?;
    Ok(project)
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

fn first_sequence_frame(pattern: &Path) -> Option<PathBuf> {
    let text = pattern.to_str()?;
    let percent = text.find('%')?;
    let rest = &text[percent + 1..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.len() > 2 {
        return None;
    }
    let after_digits = &rest[digits.len()..];
    if !after_digits.starts_with('d') {
        return None;
    }
    let width = if digits.is_empty() {
        1
    } else {
        digits.parse::<usize>().ok()?
    };
    if width > 12 {
        return None;
    }
    let frame = format!("{:0width$}", 1, width = width);
    let mut expanded = String::with_capacity(text.len() + width);
    expanded.push_str(&text[..percent]);
    expanded.push_str(&frame);
    expanded.push_str(&after_digits[1..]);
    Some(PathBuf::from(expanded))
}

/// Updates runtime asset statuses (`Online` / `MissingMedia`) before the first snapshot is published.
pub fn refresh_asset_statuses(project: &mut Project, project_dir: &Path) {
    for asset in project.assets.values_mut() {
        asset.status = if resolve_asset_path(project_dir, asset).is_some() {
            AssetStatus::Online
        } else {
            AssetStatus::MissingMedia
        };
    }
}

/// Loads a project file, refreshes asset statuses and validates the model.
pub fn load_project_file(path: &Path) -> Result<Project, CoreError> {
    let content = fs::read_to_string(path)?;
    let mut project = from_json_str(&content)?;
    let project_dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    refresh_asset_statuses(&mut project, project_dir);
    Ok(project)
}

/// Atomically writes a project: temp file in the same directory, fsync, then rename.
pub fn save_project_atomic(project: &Project, path: &Path) -> Result<(), CoreError> {
    let json = to_json_string(project)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent != Path::new(".") {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| CoreError::validation("project path must contain a file name"))?
        .to_string_lossy()
        .into_owned();
    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{sequence}",
        std::process::id()
    ));

    let write_result = (|| -> Result<(), CoreError> {
        let mut file = fs::File::create(&temp_path)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}
