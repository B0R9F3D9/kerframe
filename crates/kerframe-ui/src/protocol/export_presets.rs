//! User export preset templates stored as `export_presets/*.json`.

use std::path::{Path, PathBuf};

use kerframe_core::export::ExportConfig;

/// Parsed user export template.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportTemplate {
    pub name: String,
    pub path: PathBuf,
    pub config: ExportConfig,
}

/// Directory containing user templates under the platform config root.
#[must_use]
pub fn presets_dir() -> Option<PathBuf> {
    kerframe_design::theme::config_dir().map(|dir| dir.join("export_presets"))
}

fn template_name_from_path(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_string_lossy().trim().to_owned();
    (!stem.is_empty()).then_some(stem)
}

/// Sanitizes a user-provided template name into a safe JSON file stem.
#[must_use]
pub fn sanitize_template_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sanitized: String = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('.').trim().to_owned();
    (!sanitized.is_empty()).then_some(sanitized)
}

/// Loads valid templates; corrupt JSON files are logged and skipped.
#[must_use]
pub fn load_export_templates() -> Vec<ExportTemplate> {
    let Some(dir) = presets_dir() else {
        return Vec::new();
    };
    load_export_templates_in(&dir)
}

/// Testable directory-scoped loader.
#[must_use]
pub fn load_export_templates_in(dir: &Path) -> Vec<ExportTemplate> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut templates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(name) = template_name_from_path(&path) else {
            continue;
        };
        let config = match std::fs::read_to_string(&path)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                serde_json::from_str::<ExportConfig>(&text).map_err(|error| error.to_string())
            }) {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "skipping invalid export template");
                continue;
            }
        };
        templates.push(ExportTemplate { name, path, config });
    }
    templates.sort_by(|left, right| left.name.cmp(&right.name));
    templates
}

/// Atomically persists a template JSON file.
pub fn save_export_template_in(
    dir: &Path,
    name: &str,
    config: &ExportConfig,
) -> Result<ExportTemplate, String> {
    let stem =
        sanitize_template_name(name).ok_or_else(|| "Template name is required".to_owned())?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{stem}.json"));
    let json = serde_json::to_vec_pretty(config).map_err(|error| error.to_string())?;
    kerframe_session::persist::write_atomic(&path, &json)?;
    Ok(ExportTemplate {
        name: stem,
        path,
        config: config.clone(),
    })
}

/// Saves a template into the platform config directory.
pub fn save_export_template(name: &str, config: &ExportConfig) -> Result<ExportTemplate, String> {
    let dir = presets_dir().ok_or_else(|| "Config directory is unavailable".to_owned())?;
    save_export_template_in(&dir, name, config)
}

/// Deletes a template file; missing files are treated as already deleted.
pub fn delete_export_template(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}
