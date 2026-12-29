//! File I/O for the shared `AppSettings` DTO stored in `settings.json`.

use std::path::PathBuf;

use kerframe_core::{AppSettings, SettingsError};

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

/// Loads `settings.json` from the platform config directory; missing/invalid files yield
/// defaults with a warning.
#[must_use]
pub fn load_or_default() -> AppSettings {
    match settings_path() {
        Some(path) => match AppSettings::load_from(&path) {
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

#[cfg(test)]
mod tests {
    use super::{AppSettings, load_or_default, settings_path};

    #[test]
    fn defaults_and_parse_reuse_shared_core_dto() {
        let settings = AppSettings::default();
        assert_eq!(settings.schema_version, 1);
        assert_eq!(settings.theme, "shadcn-zinc");
        assert!(settings.lock_viewport_neutral);
        assert_eq!(
            settings.general.startup,
            kerframe_core::StartupBehavior::Welcome
        );
        assert_eq!(
            settings.general.match_first_clip,
            kerframe_core::MatchFirstClipPolicy::Ask
        );
        let _ = load_or_default();
        let _ = settings_path();
        let parsed = AppSettings::parse(r#"{"schema_version":1,"theme":"tokyo-night"}"#).unwrap();
        assert_eq!(parsed.theme, "tokyo-night");
        assert!(AppSettings::parse("{").is_err());
    }
}
