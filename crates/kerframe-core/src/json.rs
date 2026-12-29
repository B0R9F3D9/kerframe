//! Pure JSON serialization and validation helpers for `.kerframe.json` documents.

use crate::error::CoreError;
use crate::model::Project;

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
