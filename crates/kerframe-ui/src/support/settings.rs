//! GUI access to the shared `AppSettings` DTO and `settings.json` location.

use std::path::PathBuf;

use crate::theme::config_dir;
pub use kerframe_core::{
    AppSettings, AppearanceSettings, ExportDefaults, GeneralSettings, HardwareSettings,
    KeymapLayout, MatchFirstClipPolicy, McpSettings, McpTransport, RecentProject,
    SETTINGS_SCHEMA_VERSION, SettingsError, StartupBehavior, ThemeOverrides,
};

/// Backwards-compatible name for the shared root settings DTO.
pub type Settings = AppSettings;

pub fn settings_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("settings.json"))
}

/// Loads `settings.json` from the platform config directory; missing/invalid files yield
/// defaults with a warning.
#[must_use]
pub fn load_or_default() -> Settings {
    match settings_path() {
        Some(path) => match Settings::load_from(&path) {
            Ok(settings) => settings,
            Err(SettingsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Settings::default()
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "using default settings");
                Settings::default()
            }
        },
        None => Settings::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Settings, load_or_default, settings_path};

    #[test]
    fn defaults_and_parse_reuse_shared_core_dto() {
        let settings = Settings::default();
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
        let parsed = Settings::parse(r#"{"schema_version":1,"theme":"tokyo-night"}"#).unwrap();
        assert_eq!(parsed.theme, "tokyo-night");
        assert!(Settings::parse("{").is_err());
    }
}
