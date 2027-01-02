//! File I/O for the shared `AppSettings` DTO stored in `settings.json`.

use super::atomic_write;
use kerframe_core::settings::{AppSettings, SettingsError};
use std::path::{Path, PathBuf};

/// `~/.config/kerframe` on Unix/macOS and `%APPDATA%\kerframe` on Windows.
#[must_use]
pub fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("kerframe"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|base| base.join("kerframe"))
    }
}

/// Path of `settings.json` in the platform config directory.
#[must_use]
pub fn settings_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("settings.json"))
}

/// Loads `AppSettings` from `path`, parsing and validating it.
pub fn load_from(path: &Path) -> Result<AppSettings, SettingsError> {
    let text = std::fs::read_to_string(path)?;
    AppSettings::parse(&text)
}

/// Loads settings from an explicit path; a missing or invalid file yields defaults.
#[must_use]
pub fn load_or_default_from(path: &Path) -> AppSettings {
    match load_from(path) {
        Ok(settings) => settings,
        Err(SettingsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            AppSettings::default()
        }
        Err(_) => AppSettings::default(),
    }
}

/// Loads `settings.json` from the platform config directory; missing/invalid files yield
/// defaults with a warning.
#[must_use]
pub fn load_or_default() -> AppSettings {
    match settings_path() {
        Some(path) => match load_from(&path) {
            Ok(settings) => settings,
            Err(SettingsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                AppSettings::default()
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "using default settings");
                AppSettings::default()
            }
        },
        None => AppSettings::default(),
    }
}

/// Writes atomically through a unique sibling temporary file, syncing data before persist.
pub fn save_to(settings: &AppSettings, path: &Path) -> Result<(), SettingsError> {
    settings.validate()?;
    if path.file_name().is_none() {
        return Err(SettingsError::Invalid(
            "settings path must have a file name".to_owned(),
        ));
    }

    let bytes = serde_json::to_vec_pretty(settings)?;
    Ok(atomic_write(path, &bytes)?)
}

#[cfg(test)]
mod tests {
    use super::{
        AppSettings, SettingsError, load_from, load_or_default, load_or_default_from, save_to,
        settings_path,
    };
    use kerframe_core::settings::MatchFirstClipPolicy;

    #[test]
    fn defaults_and_parse_reuse_shared_core_dto() {
        let settings = AppSettings::default();
        assert_eq!(settings.schema_version, 1);
        assert_eq!(settings.theme, "shadcn-zinc");
        assert!(!settings.appearance.ui_scale.is_nan());
        let _ = load_or_default();
        let _ = settings_path();
        let parsed = AppSettings::parse(r#"{"schema_version":1,"theme":"tokyo-night"}"#).unwrap();
        assert_eq!(parsed.theme, "tokyo-night");
        assert!(AppSettings::parse("{").is_err());
    }

    #[test]
    fn broken_settings_fall_back_and_atomic_save_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(load_or_default_from(&path), AppSettings::default());
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(load_or_default_from(&path), AppSettings::default());
        std::fs::write(
            &path,
            r#"{"schema_version":1,"hardware":{"l1_vram_limit":{"mib":0}}}"#,
        )
        .unwrap();
        assert_eq!(load_or_default_from(&path), AppSettings::default());

        let mut settings = AppSettings {
            theme: "tokyo-night".to_owned(),
            general: kerframe_core::settings::GeneralSettings {
                match_first_clip: MatchFirstClipPolicy::Never,
                ..kerframe_core::settings::GeneralSettings::default()
            },
            ..AppSettings::default()
        };
        settings.record_recent_project(std::path::PathBuf::from("/tmp/a.kerframe.json"), 1);
        let nested = dir.path().join("nested").join("settings.json");
        save_to(&settings, &nested).unwrap();
        assert_eq!(load_from(&nested).unwrap(), settings);
        let entries: Vec<_> = std::fs::read_dir(nested.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("settings.json")]);

        let invalid = AppSettings {
            theme: String::new(),
            ..settings.clone()
        };
        assert!(matches!(
            save_to(&invalid, &nested),
            Err(SettingsError::Invalid(_))
        ));
        assert_eq!(load_from(&nested).unwrap(), settings);
    }
}
