//! Headless project file lifecycle: open, save, recovery candidates and path helpers.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::{
    RecoveryCandidate, discard_session, load_project_file, save_project_atomic,
    scan_recovery_candidates,
};
use kerframe_core::{CoreError, Project, ProjectSnapshot};

/// Result of scanning recovery candidates before opening a project path.
pub enum ProjectOpenOutcome {
    Loaded(Box<Project>),
    RecoveryRequired(Vec<RecoveryCandidate>),
}

#[must_use]
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[must_use]
pub fn default_project_file_name(project: &Project) -> String {
    let raw = project.metadata.name.trim();
    let stem = if raw.is_empty() { "Untitled" } else { raw };
    let sanitized: String = stem
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    format!("{sanitized}.kerframe.json")
}

#[must_use]
pub fn ensure_project_extension(mut path: PathBuf) -> PathBuf {
    let has_extension = path.extension().is_some();
    if !has_extension && let Some(name) = path.file_name().and_then(|name| name.to_str()) {
        path.set_file_name(format!("{name}.kerframe.json"));
    }
    path
}

/// Opens a project path, reporting recovery candidates when `recovery_root` has matching sessions.
pub fn load_project_for_open(
    path: &Path,
    recovery_root: Option<&Path>,
) -> Result<ProjectOpenOutcome, CoreError> {
    if let Some(root) = recovery_root {
        let candidates = scan_recovery_candidates(root, Some(path));
        if !candidates.is_empty() {
            return Ok(ProjectOpenOutcome::RecoveryRequired(candidates));
        }
    }
    load_project_file(path).map(|project| ProjectOpenOutcome::Loaded(Box::new(project)))
}

/// Saves a project snapshot atomically and records its metrics.
pub fn save_project_snapshot(snapshot: &ProjectSnapshot, path: &Path) -> Result<(), CoreError> {
    let started = Instant::now();
    save_project_atomic(snapshot.project(), path).inspect(|()| {
        tracing::info!(
            assets = snapshot.project().assets.len(),
            tracks = snapshot.project().timeline.tracks.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "project_save"
        );
    })
}

/// Discards recovery candidates and loads the fallback project when all candidates are gone.
pub fn discard_recovery_candidates(
    candidates: Vec<RecoveryCandidate>,
    all_candidates_discarded: bool,
    requested_path: Option<&Path>,
) -> Result<Option<(PathBuf, Project)>, CoreError> {
    for candidate in candidates {
        discard_session(&candidate.session_dir)?;
    }
    if all_candidates_discarded && let Some(path) = requested_path {
        let project = load_project_file(path)?;
        return Ok(Some((path.to_path_buf(), project)));
    }
    Ok(None)
}
