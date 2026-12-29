//! Built-in and user JSON theme discovery with override resolution.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::tokens::{ThemeError, ThemeOverrides, ThemeTokens, apply_theme_overrides};

const BUILTIN_THEMES: &[(&str, &str)] = &[
    (
        "shadcn-zinc",
        include_str!("../../../../assets/themes/shadcn-zinc.json"),
    ),
    (
        "shadcn-oled",
        include_str!("../../../../assets/themes/shadcn-oled.json"),
    ),
    (
        "catppuccin-mocha",
        include_str!("../../../../assets/themes/catppuccin-mocha.json"),
    ),
    (
        "catppuccin-latte",
        include_str!("../../../../assets/themes/catppuccin-latte.json"),
    ),
    (
        "tokyo-night",
        include_str!("../../../../assets/themes/tokyo-night.json"),
    ),
    (
        "gruvbox-dark",
        include_str!("../../../../assets/themes/gruvbox-dark.json"),
    ),
];

pub const DEFAULT_THEME_ID: &str = "shadcn-zinc";

#[derive(Clone, Debug, Default)]
pub struct ThemeRegistry {
    themes: BTreeMap<String, ThemeTokens>,
}

impl ThemeRegistry {
    /// Loads the embedded themes. Invalid built-ins are skipped in release builds and caught by
    /// debug assertions in tests.
    #[must_use]
    pub fn builtin() -> Self {
        let mut themes = BTreeMap::new();
        for &(id, source) in BUILTIN_THEMES {
            match ThemeTokens::from_json(source) {
                Ok(tokens) => {
                    debug_assert_eq!(
                        tokens.id, id,
                        "built-in theme {id} resolved with mismatched id"
                    );
                    themes.insert(id.to_owned(), tokens);
                }
                Err(error) => {
                    debug_assert!(false, "built-in theme {id} is invalid: {error}");
                }
            }
        }
        Self { themes }
    }

    /// Adds validated user themes from `dir/*.json`. Invalid files are skipped, leaving the
    /// active registry untouched, and returned so the caller can report them.
    pub fn load_user_dir(&mut self, dir: &Path) -> Vec<(PathBuf, ThemeError)> {
        let mut issues = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return issues,
            Err(error) => {
                issues.push((dir.to_path_buf(), error.into()));
                return issues;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            match load_theme_file(&path) {
                Ok(tokens) => {
                    self.themes.insert(tokens.id.clone(), tokens);
                }
                Err(error) => issues.push((path, error)),
            }
        }
        issues
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&ThemeTokens> {
        self.themes.get(id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.themes.keys().map(String::as_str)
    }

    /// Resolves the selected theme and applies settings overrides. Missing themes fall back
    /// to Shadcn Zinc.
    pub fn resolve(
        &self,
        theme_id: &str,
        overrides: &ThemeOverrides,
    ) -> Result<ThemeTokens, ThemeError> {
        let base = self
            .themes
            .get(theme_id)
            .or_else(|| self.themes.get(DEFAULT_THEME_ID))
            .ok_or_else(|| ThemeError::InvalidField("missing default theme".to_owned()))?;
        let mut resolved = base.clone();
        apply_theme_overrides(overrides, &mut resolved)?;
        Ok(resolved)
    }
}

pub fn load_theme_file(path: &Path) -> Result<ThemeTokens, ThemeError> {
    let source = std::fs::read_to_string(path)?;
    ThemeTokens::from_json(&source)
}

/// `~/.config/kerframe/themes` on Unix/macOS and `%APPDATA%\kerframe\themes` on Windows.
#[must_use]
pub fn user_themes_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("themes"))
}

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

#[cfg(test)]
mod tests {
    use super::{DEFAULT_THEME_ID, ThemeRegistry, load_theme_file};
    use crate::theme::HexColor;
    use crate::theme::ThemeOverrides;

    #[test]
    fn builtin_registry_loads_all_themes_and_skips_bad_user_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = crate::test_support::tempdir()?;
        std::fs::write(dir.path().join("broken.json"), "{")?;
        let mut valid: serde_json::Value =
            serde_json::from_str(include_str!("../../../../assets/themes/shadcn-oled.json"))?;
        valid["id"] = serde_json::Value::String("custom-test".to_owned());
        std::fs::write(
            dir.path().join("custom.json"),
            serde_json::to_string(&valid)?,
        )?;
        let mut registry = ThemeRegistry::builtin();
        registry.load_user_dir(dir.path());
        assert!(registry.get(DEFAULT_THEME_ID).is_some());
        assert!(registry.get("custom-test").is_some());
        assert!(registry.get("catppuccin-latte").is_some());
        assert!(registry.get("broken").is_none());
        let latte = registry.resolve("catppuccin-latte", &ThemeOverrides::default())?;
        assert_eq!(latte.appearance, crate::theme::Appearance::Light);
        assert_eq!(
            latte.nle.safe_zone_guide,
            HexColor::parse("#4c4f69cc").map_err(|error| error.to_string())?
        );
        assert_eq!(latte.nle.viewport_bg, latte.viewport_background(false));
        assert_eq!(
            latte.viewport_background(true),
            crate::theme::NEUTRAL_VIEWPORT
        );
        let tokens = registry.resolve("missing", &ThemeOverrides::default())?;
        assert_eq!(tokens.id, DEFAULT_THEME_ID);
        Ok(())
    }

    #[test]
    fn overrides_apply_known_tokens_and_reject_unknown_keys()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let mut overrides = ThemeOverrides::default();
        overrides
            .values
            .insert("nle.playhead".to_owned(), "#ff0000".to_owned());
        overrides
            .values
            .insert("metrics.radius_sm".to_owned(), "2.5".to_owned());
        let tokens = registry.resolve(DEFAULT_THEME_ID, &overrides)?;
        assert_eq!(tokens.nle.playhead, HexColor::new(255, 0, 0));
        assert!((tokens.metrics.radius_sm - 2.5).abs() < f32::EPSILON);
        let mut bad = overrides;
        bad.values
            .insert("nle.unknown".to_owned(), "#ffffff".to_owned());
        assert!(registry.resolve(DEFAULT_THEME_ID, &bad).is_err());
        let _ = load_theme_file;
        Ok(())
    }

    #[test]
    fn minimal_user_theme_loads_with_optional_defaults_and_schema() {
        let dir = crate::test_support::tempdir().unwrap();
        let minimal = r##"{
            "schema_version": 1,
            "id": "minimal-user",
            "name": "Minimal User",
            "appearance": "light",
            "ui": {
                "bg_base": "#ffffff", "bg_panel": "#f4f4f5", "bg_surface": "#fafafa",
                "bg_hover": "#e4e4e7", "border_subtle": "#e4e4e7", "border_strong": "#a1a1aa",
                "text_primary": "#09090b", "text_secondary": "#52525b", "text_muted": "#71717a",
                "accent": "#18181b", "accent_foreground": "#fafafa", "danger": "#dc2626",
                "warning": "#d97706", "success": "#16a34a"
            }
        }"##;
        std::fs::write(dir.path().join("minimal.json"), minimal).unwrap();
        let mut registry = ThemeRegistry::builtin();
        registry.load_user_dir(dir.path());
        let tokens = registry
            .resolve("minimal-user", &ThemeOverrides::default())
            .unwrap();
        assert_eq!(tokens.appearance, crate::theme::Appearance::Light);
        assert_eq!(tokens.ui.context_menu_bg, tokens.ui.bg_surface);
        assert_eq!(tokens.nle.playhead, tokens.ui.danger);
        assert_eq!(tokens.nle.work_area_fill.a, 0x40);
        assert_eq!(tokens.metrics.radius_sm, 4.0);
        assert_eq!(tokens.ui_scale, 1.0);

        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../../../schemas/theme.v1.schema.json")).unwrap();
        assert_eq!(schema["properties"]["schema_version"]["const"], 1);
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "appearance")
        );
        for id in registry.ids() {
            let raw: serde_json::Value = match id {
                "shadcn-zinc" => {
                    serde_json::from_str(include_str!("../../../../assets/themes/shadcn-zinc.json"))
                        .unwrap()
                }
                "shadcn-oled" => {
                    serde_json::from_str(include_str!("../../../../assets/themes/shadcn-oled.json"))
                        .unwrap()
                }
                "catppuccin-mocha" => serde_json::from_str(include_str!(
                    "../../../../assets/themes/catppuccin-mocha.json"
                ))
                .unwrap(),
                "catppuccin-latte" => serde_json::from_str(include_str!(
                    "../../../../assets/themes/catppuccin-latte.json"
                ))
                .unwrap(),
                "tokyo-night" => {
                    serde_json::from_str(include_str!("../../../../assets/themes/tokyo-night.json"))
                        .unwrap()
                }
                "gruvbox-dark" => serde_json::from_str(include_str!(
                    "../../../../assets/themes/gruvbox-dark.json"
                ))
                .unwrap(),
                _ => continue,
            };
            assert!(raw.get("metrics").and_then(|m| m.get("ui_scale")).is_none());
            assert!(raw["nle"].get("track_header_bg").is_none());
            assert!(raw["nle"].get("context_menu_bg").is_none());
            let color = raw["nle"]["work_area_fill"].as_str().unwrap();
            assert_eq!(color.len(), 9, "built-in work area fill uses #RRGGBBAA");
        }
    }

    #[test]
    fn overrides_reject_removed_ui_scale_and_support_alpha_colors() {
        let registry = ThemeRegistry::builtin();
        let mut overrides = ThemeOverrides::default();
        overrides
            .values
            .insert("metrics.ui_scale".to_owned(), "2.0".to_owned());
        assert!(registry.resolve(DEFAULT_THEME_ID, &overrides).is_err());
        let mut overrides = ThemeOverrides::default();
        overrides
            .values
            .insert("nle.work_area_fill".to_owned(), "#11223344".to_owned());
        overrides
            .values
            .insert("ui.context_menu_bg".to_owned(), "#aabbccdd".to_owned());
        let tokens = registry.resolve(DEFAULT_THEME_ID, &overrides).unwrap();
        assert_eq!(
            tokens.nle.work_area_fill,
            HexColor::new_rgba(0x11, 0x22, 0x33, 0x44)
        );
        assert_eq!(
            tokens.ui.context_menu_bg,
            HexColor::new_rgba(0xaa, 0xbb, 0xcc, 0xdd)
        );
    }
}
