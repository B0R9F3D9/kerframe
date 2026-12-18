//! Persistent user settings (`settings.json`): theme selection, neutral viewport lock and keymap.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::theme::{ThemeError, ThemeOverrides, config_dir};

pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeymapLayout {
    #[default]
    PremiereResolve,
    Vegas,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_schema")]
    pub schema_version: u32,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_lock_viewport_neutral")]
    pub lock_viewport_neutral: bool,
    #[serde(default)]
    pub theme_overrides: ThemeOverrides,
    #[serde(default)]
    pub keymap_layout: KeymapLayout,
}

const fn default_schema() -> u32 {
    SETTINGS_SCHEMA_VERSION
}

fn default_theme() -> String {
    crate::theme::DEFAULT_THEME_ID.to_owned()
}

const fn default_lock_viewport_neutral() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            theme: default_theme(),
            lock_viewport_neutral: true,
            theme_overrides: ThemeOverrides::default(),
            keymap_layout: KeymapLayout::default(),
        }
    }
}

#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("unsupported settings schema version {0}")]
    UnsupportedSchema(u32),
    #[error("invalid settings: {0}")]
    Invalid(String),
    #[error("settings I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("settings JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Theme(#[from] ThemeError),
}

impl Settings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if self.schema_version != SETTINGS_SCHEMA_VERSION {
            return Err(SettingsError::UnsupportedSchema(self.schema_version));
        }
        if self.theme.trim().is_empty() {
            return Err(SettingsError::Invalid("theme must not be empty".to_owned()));
        }
        Ok(())
    }

    pub fn parse(text: &str) -> Result<Self, SettingsError> {
        let settings: Self = serde_json::from_str(text)?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn load_from(path: &Path) -> Result<Self, SettingsError> {
        let text = std::fs::read_to_string(path)?;
        Self::parse(&text)
    }

    /// Loads settings; a missing or invalid file yields defaults instead of failing startup.
    #[must_use]
    pub fn load_or_default() -> Self {
        let Some(path) = settings_path() else {
            return Self::default();
        };
        match Self::load_from(&path) {
            Ok(settings) => settings,
            Err(SettingsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::default()
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "using default settings");
                Self::default()
            }
        }
    }

    /// Writes atomically through a unique sibling temporary file, syncing data before persist.
    pub fn save_to(&self, path: &Path) -> Result<(), SettingsError> {
        self.validate()?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let bytes = serde_json::to_vec_pretty(self)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(path)
            .map_err(|error| SettingsError::Io(error.error))?;
        #[cfg(unix)]
        if let Err(error) = std::fs::File::open(parent).and_then(|directory| directory.sync_all()) {
            tracing::debug!(
                path = %parent.display(),
                %error,
                "settings directory fsync unavailable"
            );
        }
        Ok(())
    }
}

pub fn settings_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("settings.json"))
}

#[cfg(test)]
mod tests {
    use super::{KeymapLayout, Settings};

    #[test]
    fn defaults_lock_neutral_viewport_and_use_shadcn_zinc() {
        let settings = Settings::default();
        assert_eq!(settings.schema_version, 1);
        assert_eq!(settings.theme, "shadcn-zinc");
        assert!(settings.lock_viewport_neutral);
        assert_eq!(settings.keymap_layout, KeymapLayout::PremiereResolve);
    }

    #[test]
    fn invalid_json_and_schema_fall_back_or_reject() -> Result<(), Box<dyn std::error::Error>> {
        assert!(Settings::parse("{").is_err());
        let foreign = r#"{"schema_version": 9, "theme": "shadcn-zinc"}"#;
        assert!(Settings::parse(foreign).is_err());
        let text = r##"{
            "theme": "catppuccin-mocha",
            "lock_viewport_neutral": false,
            "theme_overrides": {"nle.playhead": "#00ff00"},
            "keymap_layout": "vegas"
        }"##;
        let settings = Settings::parse(text)?;
        assert!(!settings.lock_viewport_neutral);
        assert_eq!(settings.keymap_layout, KeymapLayout::Vegas);
        assert_eq!(
            settings
                .theme_overrides
                .values
                .get("nle.playhead")
                .map(String::as_str),
            Some("#00ff00")
        );
        Ok(())
    }

    #[test]
    fn round_trip_save_and_load_is_atomic() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("nested").join("settings.json");
        let settings = Settings {
            theme: "tokyo-night".to_owned(),
            lock_viewport_neutral: false,
            ..Settings::default()
        };
        settings.save_to(&path)?;
        assert_eq!(Settings::load_from(&path)?, settings);
        assert!(!path.with_extension("json.tmp").exists());
        let updated = Settings {
            theme: "catppuccin-latte".to_owned(),
            ..settings
        };
        updated.save_to(&path)?;
        assert_eq!(Settings::load_from(&path)?, updated);
        Ok(())
    }
}
