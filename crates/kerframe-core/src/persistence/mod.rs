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
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub mod recovery;
pub use recovery::*;

use crate::error::CoreError;
use crate::model::{Asset, AssetKind, AssetStatus, Project};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` through a uniquely named sibling temp file, `sync_all` and atomic rename.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent != Path::new(".") {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| CoreError::validation("path must contain a file name"))?
        .to_string_lossy()
        .into_owned();
    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{sequence}",
        std::process::id()
    ));
    let write_result = (|| -> Result<(), CoreError> {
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

/// Parses the first valid printf-style integer frame specification in `file_name`.
///
/// Supported forms are `%d`, `%Nd` and `%0Nd` with `1 <= N <= 12`; malformed width
/// specifications such as `%0d`, `%00d`, `%004d`, `%13d` or `%100d` are rejected. `%%` is
/// decoded as a literal `%` in prefix/suffix (as required by FFmpeg `av_get_frame_filename2`);
/// a lone `%` before the real frame specification (for example `shot_50%_frame_%04d.png`) is
/// tolerated leniently. Only a single integer conversion specification is supported; a second
/// `%...d` in the suffix is matched literally.
fn parse_sequence_pattern(file_name: &str) -> Option<(String, usize, String)> {
    let bytes = file_name.as_bytes();
    let mut literal_prefix = String::new();
    let mut copied_until = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            let character = file_name[index..].chars().next()?;
            index += character.len_utf8();
            continue;
        }
        if bytes.get(index + 1) == Some(&b'%') {
            literal_prefix.push_str(&file_name[copied_until..index]);
            literal_prefix.push('%');
            index += 2;
            copied_until = index;
            continue;
        }
        let digit_start = index + 1;
        let mut cursor = digit_start;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b'd') {
            // Lenient handling of a lone `%` that does not start an integer conversion.
            index += 1;
            continue;
        }
        let digits = &file_name[digit_start..cursor];
        let width_digits = if let Some(stripped) = digits.strip_prefix('0') {
            // `%0d`, `%00d`, `%004d` and other redundant zero flags are invalid.
            if stripped.is_empty() || stripped.starts_with('0') {
                return None;
            }
            stripped
        } else {
            digits
        };
        if width_digits.len() > 2 {
            return None;
        }
        let width = if width_digits.is_empty() {
            1
        } else {
            width_digits.parse::<usize>().ok()?
        };
        if width == 0 || width > 12 {
            return None;
        }
        let mut prefix = literal_prefix;
        prefix.push_str(&file_name[copied_until..index]);
        let suffix = unescape_percent_literals(&file_name[cursor + 1..]);
        return Some((prefix, width, suffix));
    }
    None
}

fn unescape_percent_literals(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '%' && characters.peek() == Some(&'%') {
            characters.next();
            result.push('%');
        } else {
            result.push(character);
        }
    }
    result
}

fn first_sequence_frame(pattern: &Path) -> Option<PathBuf> {
    let file_name = pattern.file_name()?.to_str()?;
    let (prefix, width, suffix) = parse_sequence_pattern(file_name)?;
    let directory = pattern
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    // Deterministic key: (frame number, digit length). Two files with the same prefix/suffix,
    // numeric value and digit length necessarily have identical names, so no further tie-break
    // field is needed and directory iteration order cannot affect the result.
    let mut best: Option<(u64, usize, PathBuf)> = None;
    for entry in fs::read_dir(directory).ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(middle) = name
            .strip_prefix(prefix.as_str())
            .and_then(|value| value.strip_suffix(suffix.as_str()))
        else {
            continue;
        };
        if middle.is_empty()
            || middle.len() > 12
            || !middle.bytes().all(|byte| byte.is_ascii_digit())
        {
            continue;
        }
        // FFmpeg `image2` compatibility for every width: `%d` accepts unpadded `0`, `2`, `10`
        // but not `02`/`0002`; `%04d` requires at least four digits, with extra digits only for
        // genuine overflow (e.g. `10000` passes while `00001` is rejected).
        if middle.len() < width || (middle.len() > width && middle.starts_with('0')) {
            continue;
        }
        let Ok(number) = middle.parse::<u64>() else {
            continue;
        };
        let candidate_key = (number, middle.len());
        let is_better = best
            .as_ref()
            .is_none_or(|(best_number, best_len, _)| candidate_key < (*best_number, *best_len));
        if !is_better {
            continue;
        }
        // Only stat entries that would actually replace the current best candidate.
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        best = Some((number, middle.len(), path));
    }
    best.map(|(_, _, path)| path)
}

/// Updates runtime asset statuses (`Online` / `MissingMedia`) before the first snapshot is published.
pub fn refresh_asset_statuses(project: &mut Project, project_dir: &Path) {
    for asset in project.assets.values_mut() {
        let next = if resolve_asset_path(project_dir, asset).is_some() {
            AssetStatus::Online
        } else {
            AssetStatus::MissingMedia
        };
        if asset.status != next {
            Arc::make_mut(asset).status = next;
        }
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
    write_atomic(path, json.as_bytes())
}
