//! Persistent UI session layout (`ui_layout.json`): panel sizes, collapsed flags, active tabs
//! and Explorer favorites. This state lives outside `Project`, `Undo/Redo` and `revision`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use kerframe_design::style;
use kerframe_design::theme::config_dir;

pub(crate) const TOP_MENU_BAR_HEIGHT: f32 = 36.0;
pub const RULER_HEIGHT: f32 = 22.0;
pub const DEFAULT_TRACK_HEIGHT: f32 = 56.0;

pub const UI_LAYOUT_SCHEMA_VERSION: u32 = 1;

/// Minimum left panel width before the splitter is pinned.
pub const MIN_LEFT_WIDTH_PX: f32 = 200.0;
/// Working left panel width for a fresh layout.
pub const DEFAULT_LEFT_WIDTH_PX: f32 = 280.0;
/// Minimum inspector width before the splitter is pinned.
pub const MIN_INSPECTOR_WIDTH_PX: f32 = 240.0;
/// Working inspector width for a fresh layout.
pub const DEFAULT_INSPECTOR_WIDTH_PX: f32 = 320.0;
/// Minimum timeline height: ruler, one default track and the track-header footer.
pub const MIN_TIMELINE_HEIGHT_PX: f32 =
    RULER_HEIGHT + DEFAULT_TRACK_HEIGHT + style::COMPACT_HEIGHT + 8.0;
/// Working timeline height for a fresh layout.
pub const DEFAULT_TIMELINE_HEIGHT_PX: f32 = 240.0;
/// Minimum width available to the center column between side panels.
const MIN_CENTER_WIDTH_PX: f32 = 320.0;
/// Fixed horizontal chrome reserved around both side panels (splitters/seams).
const CHROME_WIDTH_PX: f32 = 2.0 * style::COMPACT_HEIGHT + 24.0;
/// Fixed vertical chrome outside the upper area and timeline (toolbar, controls, seams, status).
const CHROME_HEIGHT_PX: f32 = 95.0;
/// Minimum height of the upper player area; the video scales via `Fit` inside whatever remains.
pub const MIN_PLAYER_HEIGHT_PX: f32 = 180.0;

/// Pure layout clamp shared by splitter drag guides and committed panel sizes.
///
/// Inputs are logical pixels. Non-finite or non-positive dimensions fall back to the layout
/// defaults, then every panel is clamped to the current viewport.
#[must_use]
pub fn clamp_layout_values(
    viewport_width: f32,
    viewport_height: f32,
    mut left_width_px: f32,
    mut inspector_width_px: f32,
    mut timeline_height_px: f32,
) -> (f32, f32, f32) {
    if !left_width_px.is_finite() || left_width_px <= 0.0 {
        left_width_px = DEFAULT_LEFT_WIDTH_PX;
    }
    if !inspector_width_px.is_finite() || inspector_width_px <= 0.0 {
        inspector_width_px = DEFAULT_INSPECTOR_WIDTH_PX;
    }
    if !timeline_height_px.is_finite() || timeline_height_px <= 0.0 {
        timeline_height_px = DEFAULT_TIMELINE_HEIGHT_PX;
    }
    clamp_positive_minimum(&mut left_width_px, MIN_LEFT_WIDTH_PX);
    clamp_positive_minimum(&mut inspector_width_px, MIN_INSPECTOR_WIDTH_PX);
    clamp_positive_minimum(&mut timeline_height_px, MIN_TIMELINE_HEIGHT_PX);
    if viewport_width.is_finite() && viewport_width > 0.0 {
        let available =
            (viewport_width - MIN_CENTER_WIDTH_PX - CHROME_WIDTH_PX).max(MIN_LEFT_WIDTH_PX);
        let max_left = (available - MIN_INSPECTOR_WIDTH_PX).max(MIN_LEFT_WIDTH_PX);
        left_width_px = left_width_px.min(max_left);
        let max_inspector = (available - left_width_px).max(MIN_INSPECTOR_WIDTH_PX);
        inspector_width_px = inspector_width_px.min(max_inspector);
        let max_side_total = (viewport_width - MIN_CENTER_WIDTH_PX - CHROME_WIDTH_PX)
            .max(MIN_LEFT_WIDTH_PX + MIN_INSPECTOR_WIDTH_PX);
        let total = left_width_px + inspector_width_px;
        if total > max_side_total {
            let overflow = total - max_side_total;
            let left_slack = left_width_px - MIN_LEFT_WIDTH_PX;
            let left_cut = overflow.min(left_slack);
            left_width_px -= left_cut;
            let remaining = overflow - left_cut;
            inspector_width_px = (inspector_width_px - remaining).max(MIN_INSPECTOR_WIDTH_PX);
        }
    }
    if viewport_height.is_finite() && viewport_height > 0.0 {
        let max_timeline =
            (viewport_height - CHROME_HEIGHT_PX - MIN_PLAYER_HEIGHT_PX).max(MIN_TIMELINE_HEIGHT_PX);
        timeline_height_px = timeline_height_px.min(max_timeline);
    }
    (left_width_px, inspector_width_px, timeline_height_px)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftTab {
    #[default]
    Explorer,
    Media,
    Effects,
    History,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectorTab {
    #[default]
    Video,
    Color,
    Audio,
    Effects,
    #[serde(alias = "fileinfo")]
    FileInfo,
}

/// Session layout persisted independently of the project file.
///
/// Sizes are bounded below by panel minimums only. There is intentionally no arbitrary upper
/// bound here: the effective maximum depends on the runtime viewport and is applied by the UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiLayout {
    pub schema_version: u32,
    pub left_width_px: f32,
    pub inspector_width_px: f32,
    pub timeline_height_px: f32,
    pub left_collapsed: bool,
    pub inspector_collapsed: bool,
    pub timeline_collapsed: bool,
    pub active_left_tab: LeftTab,
    pub active_inspector_tab: InspectorTab,
    pub grid_columns: u8,
    pub explorer_favorites: Vec<PathBuf>,
}

#[derive(Deserialize)]
struct VersionProbe {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
}

const fn default_schema_version() -> u32 {
    UI_LAYOUT_SCHEMA_VERSION
}

fn check_schema_version(version: u32) -> Result<(), UiLayoutError> {
    if version != UI_LAYOUT_SCHEMA_VERSION {
        return Err(UiLayoutError::UnsupportedSchema(version));
    }
    Ok(())
}

impl Default for UiLayout {
    fn default() -> Self {
        Self {
            schema_version: UI_LAYOUT_SCHEMA_VERSION,
            left_width_px: DEFAULT_LEFT_WIDTH_PX,
            inspector_width_px: DEFAULT_INSPECTOR_WIDTH_PX,
            timeline_height_px: DEFAULT_TIMELINE_HEIGHT_PX,
            left_collapsed: false,
            inspector_collapsed: false,
            timeline_collapsed: false,
            active_left_tab: LeftTab::Explorer,
            active_inspector_tab: InspectorTab::Video,
            grid_columns: 2,
            explorer_favorites: Vec::new(),
        }
    }
}

#[derive(Debug, Error)]
pub enum UiLayoutError {
    #[error("unsupported ui layout schema version {0}")]
    UnsupportedSchema(u32),
    #[error("invalid ui layout: {0}")]
    Invalid(String),
    #[error("ui layout I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("ui layout JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("ui layout task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

impl UiLayout {
    pub fn validate(&self) -> Result<(), UiLayoutError> {
        check_schema_version(self.schema_version)?;
        for (name, value, minimum) in [
            ("left_width_px", self.left_width_px, MIN_LEFT_WIDTH_PX),
            (
                "inspector_width_px",
                self.inspector_width_px,
                MIN_INSPECTOR_WIDTH_PX,
            ),
            (
                "timeline_height_px",
                self.timeline_height_px,
                MIN_TIMELINE_HEIGHT_PX,
            ),
        ] {
            if !value.is_finite() || value < minimum {
                return Err(UiLayoutError::Invalid(format!(
                    "{name} must be finite and >= {minimum} px"
                )));
            }
        }
        if self
            .explorer_favorites
            .iter()
            .any(|path| path.as_os_str().is_empty())
        {
            return Err(UiLayoutError::Invalid(
                "explorer_favorites must contain non-empty paths".to_owned(),
            ));
        }
        Ok(())
    }

    /// Clamps finite positive dimensions that are below their panel minimums. Non-finite and
    /// non-positive values are left intact so [`Self::validate`] rejects them.
    pub fn clamp_sizes(&mut self) {
        clamp_positive_minimum(&mut self.left_width_px, MIN_LEFT_WIDTH_PX);
        clamp_positive_minimum(&mut self.inspector_width_px, MIN_INSPECTOR_WIDTH_PX);
        clamp_positive_minimum(&mut self.timeline_height_px, MIN_TIMELINE_HEIGHT_PX);
    }

    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.clamp_sizes();
        self
    }

    /// Clamps panel dimensions to the current window viewport in logical pixels (before UI
    /// scale). Keeps a minimum center area and footer/toolbar room; non-finite values are
    /// replaced by defaults.
    pub fn clamp_for_viewport(&mut self, viewport_width: f32, viewport_height: f32) {
        let (left, inspector, timeline) = clamp_layout_values(
            viewport_width,
            viewport_height,
            self.left_width_px,
            self.inspector_width_px,
            self.timeline_height_px,
        );
        self.left_width_px = left;
        self.inspector_width_px = inspector;
        self.timeline_height_px = timeline;
    }

    /// Returns a layout clamped to the given viewport dimensions without mutating `self`.
    #[must_use]
    pub fn clamped_for_viewport(mut self, viewport_width: f32, viewport_height: f32) -> Self {
        self.clamp_for_viewport(viewport_width, viewport_height);
        self
    }

    pub fn parse(text: &str) -> Result<Self, UiLayoutError> {
        let probe: VersionProbe = serde_json::from_str(text)?;
        check_schema_version(probe.schema_version)?;
        let mut layout: Self = serde_json::from_str(text)?;
        layout.clamp_sizes();
        layout.validate()?;
        Ok(layout)
    }

    pub fn load_from(path: &Path) -> Result<Self, UiLayoutError> {
        let text = std::fs::read_to_string(path)?;
        Self::parse(&text)
    }

    /// Loads the persisted layout; a missing or invalid file yields the default layout.
    #[must_use]
    pub fn load_or_default() -> Self {
        let Some(path) = ui_layout_path() else {
            tracing::warn!("ui layout config directory unavailable; using default layout");
            return Self::default();
        };
        Self::load_or_default_from(&path)
    }

    /// Missing layouts use defaults. Invalid layouts also emit a warning.
    #[must_use]
    pub fn load_or_default_from(path: &Path) -> Self {
        match Self::load_from(path) {
            Ok(layout) => layout,
            Err(UiLayoutError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!("ui layout file missing; using default layout");
                Self::default()
            }
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "using default ui layout"
                );
                Self::default()
            }
        }
    }

    /// Writes atomically through a unique sibling temporary file, syncing data before persist.
    ///
    /// Callers that own one layout path must serialize saves in change order (for example
    /// through a single UI controller task): [`Self::save_to_async`] uses `spawn_blocking`,
    /// which does not guarantee FIFO completion, so an older snapshot can otherwise win the
    /// final rename.
    pub fn save_to(&self, path: &Path) -> Result<(), UiLayoutError> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(path)
            .map_err(|error| UiLayoutError::Io(error.error))?;
        #[cfg(unix)]
        if let Err(error) = std::fs::File::open(parent).and_then(|directory| directory.sync_all()) {
            tracing::debug!(
                path = %parent.display(),
                %error,
                "ui layout directory fsync unavailable"
            );
        }
        Ok(())
    }

    /// Runs [`Self::load_from`] on the blocking pool for background UI tasks.
    pub async fn load_from_async(path: PathBuf) -> Result<Self, UiLayoutError> {
        tokio::task::spawn_blocking(move || Self::load_from(&path)).await?
    }

    /// Runs [`Self::save_to`] on the blocking pool for background UI tasks. The calling
    /// controller still has to sequence saves of the same path in change order because
    /// `spawn_blocking` does not preserve task completion order.
    pub async fn save_to_async(&self, path: PathBuf) -> Result<(), UiLayoutError> {
        let layout = self.clone();
        tokio::task::spawn_blocking(move || layout.save_to(&path)).await?
    }

    /// Runs [`Self::load_or_default_from`] on the blocking pool.
    #[must_use]
    pub async fn load_or_default_from_async(path: PathBuf) -> Self {
        match tokio::task::spawn_blocking(move || Self::load_or_default_from(&path)).await {
            Ok(layout) => layout,
            Err(error) => {
                tracing::warn!(%error, "ui layout load task failed; using default layout");
                Self::default()
            }
        }
    }

    /// Async counterpart of [`Self::load_or_default`].
    #[must_use]
    pub async fn load_or_default_async() -> Self {
        match ui_layout_path() {
            Some(path) => Self::load_or_default_from_async(path).await,
            None => {
                tracing::warn!("ui layout config directory unavailable; using default layout");
                Self::default()
            }
        }
    }
}

fn clamp_positive_minimum(value: &mut f32, minimum: f32) {
    if value.is_finite() && *value > 0.0 && *value < minimum {
        *value = minimum;
    }
}

/// `$XDG_CONFIG_HOME/kerframe/ui_layout.json` (falling back to
/// `$HOME/.config/kerframe/ui_layout.json` when `XDG_CONFIG_HOME` is unset) on Unix/macOS and
/// `%APPDATA%\kerframe\ui_layout.json` on Windows, matching [`config_dir`].
#[must_use]
pub fn ui_layout_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("ui_layout.json"))
}

pub(crate) const PANEL_HEADER_HEIGHT: f32 = 28.;

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        DEFAULT_INSPECTOR_WIDTH_PX, DEFAULT_LEFT_WIDTH_PX, DEFAULT_TIMELINE_HEIGHT_PX,
        InspectorTab, LeftTab, MIN_INSPECTOR_WIDTH_PX, MIN_LEFT_WIDTH_PX, MIN_TIMELINE_HEIGHT_PX,
        UI_LAYOUT_SCHEMA_VERSION, UiLayout, UiLayoutError,
    };

    fn sample_layout(dir: &Path) -> UiLayout {
        UiLayout {
            grid_columns: 4,
            schema_version: UI_LAYOUT_SCHEMA_VERSION,
            left_width_px: 412.5,
            inspector_width_px: 356.0,
            timeline_height_px: 318.0,
            left_collapsed: true,
            inspector_collapsed: true,
            timeline_collapsed: true,
            active_left_tab: LeftTab::History,
            active_inspector_tab: InspectorTab::FileInfo,
            explorer_favorites: vec![dir.join("Recordings OBS"), dir.join("Music").join("SFX")],
        }
    }

    #[test]
    fn defaults_match_v1_contract() {
        let layout = UiLayout::default();
        assert_eq!(layout.schema_version, 1);
        assert_eq!(layout.left_width_px, DEFAULT_LEFT_WIDTH_PX);
        assert_eq!(layout.inspector_width_px, DEFAULT_INSPECTOR_WIDTH_PX);
        assert_eq!(layout.timeline_height_px, DEFAULT_TIMELINE_HEIGHT_PX);
        assert!(!layout.left_collapsed);
        assert!(!layout.inspector_collapsed);
        assert!(!layout.timeline_collapsed);
        assert_eq!(layout.active_left_tab, LeftTab::Explorer);
        assert_eq!(layout.active_inspector_tab, InspectorTab::Video);
        assert!(layout.explorer_favorites.is_empty());
        assert!(layout.left_width_px >= MIN_LEFT_WIDTH_PX);
        assert!(layout.inspector_width_px >= MIN_INSPECTOR_WIDTH_PX);
        assert!(layout.timeline_height_px >= MIN_TIMELINE_HEIGHT_PX);
        assert!(layout.validate().is_ok());

        let parsed = UiLayout::parse("{}").unwrap();
        assert_eq!(parsed, layout);
    }

    #[test]
    fn tabs_serialize_as_snake_case_and_reject_unknown() {
        for (tab, expected) in [
            (LeftTab::Explorer, "explorer"),
            (LeftTab::Media, "media"),
            (LeftTab::Effects, "effects"),
            (LeftTab::History, "history"),
        ] {
            let json = serde_json::to_string(&tab).unwrap();
            assert_eq!(json, format!("\"{expected}\""));
            let decoded: LeftTab = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, tab);
        }
        for (tab, expected) in [
            (InspectorTab::Video, "video"),
            (InspectorTab::Color, "color"),
            (InspectorTab::Audio, "audio"),
            (InspectorTab::Effects, "effects"),
            (InspectorTab::FileInfo, "file_info"),
        ] {
            let json = serde_json::to_string(&tab).unwrap();
            assert_eq!(json, format!("\"{expected}\""));
            let decoded: InspectorTab = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, tab);
        }
        assert_eq!(
            serde_json::from_str::<InspectorTab>("\"fileinfo\"").unwrap(),
            InspectorTab::FileInfo
        );
        assert!(serde_json::from_str::<LeftTab>("\"unknown\"").is_err());
        assert!(serde_json::from_str::<InspectorTab>("\"Timeline\"").is_err());
    }

    #[test]
    fn tempdir_round_trip_preserves_all_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("ui_layout.json");
        let layout = sample_layout(dir.path());
        layout.save_to(&path).unwrap();
        let loaded = UiLayout::load_from(&path).unwrap();
        assert_eq!(loaded, layout);
        assert_eq!(loaded.explorer_favorites, layout.explorer_favorites);
        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0], "ui_layout.json");
    }

    #[test]
    fn missing_file_uses_default_and_reports_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui_layout.json");
        assert!(matches!(
            UiLayout::load_from(&path),
            Err(UiLayoutError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
        ));
        assert_eq!(UiLayout::load_or_default_from(&path), UiLayout::default());
        assert!(!path.exists());
    }

    #[test]
    fn corrupted_or_invalid_files_fall_back_to_default() {
        let dir = tempfile::tempdir().unwrap();
        for (name, contents) in [
            ("broken.json", "{"),
            ("empty.json", ""),
            ("wrong_type.json", r#"{"left_width_px":"wide"}"#),
            ("bad_tab.json", r#"{"active_left_tab":"timeline"}"#),
            ("bad_badge.json", r#"{"active_inspector_tab":"Zoom"}"#),
            ("negative.json", r#"{"left_width_px":-10.0}"#),
            ("zero.json", r#"{"timeline_height_px":0.0}"#),
            ("empty_favorite.json", r#"{"explorer_favorites":[""]}"#),
            ("version.json", r#"{"schema_version":2}"#),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, contents).unwrap();
            assert!(
                UiLayout::load_from(&path).is_err(),
                "{name} must be rejected"
            );
            assert_eq!(
                UiLayout::load_or_default_from(&path),
                UiLayout::default(),
                "{name}"
            );
        }
    }

    #[test]
    fn unknown_schema_version_is_rejected_but_missing_version_defaults() {
        let path = tempfile::tempdir().unwrap();
        let error = UiLayout::parse(r#"{"schema_version": 2, "left_width_px": 300.0}"#);
        assert!(matches!(error, Err(UiLayoutError::UnsupportedSchema(2))));
        let error = UiLayout::parse(r#"{"schema_version": 0}"#);
        assert!(matches!(error, Err(UiLayoutError::UnsupportedSchema(0))));
        let parsed = UiLayout::parse(r#"{"left_width_px": 300.0}"#).unwrap();
        assert_eq!(parsed.schema_version, UI_LAYOUT_SCHEMA_VERSION);
        assert_eq!(parsed.left_width_px, 300.0);

        let file = path.path().join("ui_layout.json");
        std::fs::write(&file, r#"{"schema_version": 7}"#).unwrap();
        assert_eq!(UiLayout::load_or_default_from(&file), UiLayout::default());
    }

    #[test]
    fn future_schema_version_is_probed_before_v2_payload() {
        for payload in [
            r#"{"schema_version":2,"active_left_tab":"future_tab"}"#,
            r#"{"schema_version":2,"active_inspector_tab":{"panel":"color"}}"#,
            r#"{"schema_version":2,"left_width_px":{"px":300},"explorer_favorites":"not-a-list"}"#,
        ] {
            let result = UiLayout::parse(payload);
            assert!(
                matches!(result, Err(UiLayoutError::UnsupportedSchema(2))),
                "{payload}: {result:?}"
            );
        }
    }

    #[test]
    fn unknown_optional_fields_are_ignored_in_v1() {
        let parsed = UiLayout::parse(
            r#"{
                "schema_version": 1,
                "left_width_px": 333.0,
                "active_left_tab": "media",
                "active_inspector_tab": "color",
                "explorer_favorites": ["/tmp/clips"],
                "future_panel": {"width": 123},
                "future_flag": true
            }"#,
        )
        .unwrap();
        assert_eq!(parsed.left_width_px, 333.0);
        assert_eq!(parsed.active_left_tab, LeftTab::Media);
        assert_eq!(parsed.active_inspector_tab, InspectorTab::Color);
        assert_eq!(parsed.explorer_favorites, vec![PathBuf::from("/tmp/clips")]);
    }

    #[test]
    fn below_minimum_sizes_clamp_and_invalid_dimensions_reject() {
        let parsed = UiLayout::parse(
            r#"{"left_width_px": 1.0, "inspector_width_px": 2.0, "timeline_height_px": 3.0}"#,
        )
        .unwrap();
        assert_eq!(parsed.left_width_px, MIN_LEFT_WIDTH_PX);
        assert_eq!(parsed.inspector_width_px, MIN_INSPECTOR_WIDTH_PX);
        assert_eq!(parsed.timeline_height_px, MIN_TIMELINE_HEIGHT_PX);

        for bad in [
            r#"{"left_width_px": -1.0}"#,
            r#"{"inspector_width_px": 0.0}"#,
            r#"{"timeline_height_px": -0.5}"#,
            r#"{"left_width_px": null}"#,
            r#"{"left_width_px": "200"}"#,
        ] {
            assert!(UiLayout::parse(bad).is_err(), "{bad}");
        }

        let bad_values = [0.0_f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
        for value in bad_values {
            let layout = UiLayout {
                left_width_px: value,
                ..UiLayout::default()
            };
            assert!(layout.validate().is_err(), "{value}");
            let layout = UiLayout {
                inspector_width_px: value,
                ..UiLayout::default()
            };
            assert!(layout.validate().is_err(), "{value}");
            let layout = UiLayout {
                timeline_height_px: value,
                ..UiLayout::default()
            };
            assert!(layout.validate().is_err(), "{value}");
        }

        let below = UiLayout {
            left_width_px: MIN_LEFT_WIDTH_PX - 1.0,
            ..UiLayout::default()
        };
        assert!(below.validate().is_err());
        assert_eq!(below.clamped().left_width_px, MIN_LEFT_WIDTH_PX);

        let empty_favorite = UiLayout {
            explorer_favorites: vec![PathBuf::new()],
            ..UiLayout::default()
        };
        assert!(empty_favorite.validate().is_err());
    }

    #[test]
    fn failed_saves_preserve_existing_file_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui_layout.json");
        let valid = sample_layout(dir.path());
        valid.save_to(&path).unwrap();
        let before = std::fs::read(&path).unwrap();

        let nan = UiLayout {
            left_width_px: f32::NAN,
            ..UiLayout::default()
        };
        assert!(matches!(nan.save_to(&path), Err(UiLayoutError::Invalid(_))));
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let empty_favorite = UiLayout {
            explorer_favorites: vec![PathBuf::new()],
            ..UiLayout::default()
        };
        assert!(matches!(
            empty_favorite.save_to(&path),
            Err(UiLayoutError::Invalid(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(UiLayout::load_from(&path).unwrap(), valid);
    }

    #[cfg(unix)]
    #[test]
    fn serialization_failure_does_not_create_missing_parent() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("ui_layout.json");
        let layout = UiLayout {
            explorer_favorites: vec![PathBuf::from(OsString::from_vec(vec![b'c', 0xff]))],
            ..UiLayout::default()
        };
        assert!(matches!(layout.save_to(&path), Err(UiLayoutError::Json(_))));
        assert!(!path.parent().unwrap().exists());
    }

    #[test]
    fn repeated_writes_replace_file_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui_layout.json");
        let first = sample_layout(dir.path());
        first.save_to(&path).unwrap();

        let second = UiLayout {
            left_width_px: MIN_LEFT_WIDTH_PX,
            inspector_width_px: 512.0,
            timeline_height_px: 444.0,
            left_collapsed: false,
            inspector_collapsed: true,
            timeline_collapsed: false,
            active_left_tab: LeftTab::Media,
            active_inspector_tab: InspectorTab::Audio,
            explorer_favorites: vec![dir.path().join("Favorites")],
            ..first
        };
        second.save_to(&path).unwrap();
        assert_eq!(UiLayout::load_from(&path).unwrap(), second);

        let third = UiLayout::default();
        third.save_to(&path).unwrap();
        assert_eq!(UiLayout::load_from(&path).unwrap(), third);

        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0], "ui_layout.json");
    }

    #[tokio::test]
    async fn async_helpers_round_trip_on_blocking_pool() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui_layout.json");
        let layout = sample_layout(dir.path());
        layout.save_to_async(path.clone()).await.unwrap();
        assert_eq!(
            UiLayout::load_from_async(path.clone()).await.unwrap(),
            layout
        );
        let missing = dir.path().join("missing.json");
        assert_eq!(
            UiLayout::load_or_default_from_async(missing).await,
            UiLayout::default()
        );
    }

    #[test]
    fn old_layout_defaults_to_two_columns() -> Result<(), serde_json::Error> {
        let layout: UiLayout = serde_json::from_str("{}")?;
        assert_eq!(layout.grid_columns, 2);
        Ok(())
    }
    #[test]
    fn layout_is_send_sync() {
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<UiLayout>();
    }

    #[test]
    fn clamp_layout_values_allow_tall_timeline_and_saturate_at_drag_limits() {
        use super::{MIN_PLAYER_HEIGHT_PX, clamp_layout_values};
        let viewport_width = 1280.0;
        let viewport_height = 900.0;
        let (_, _, max_timeline) = clamp_layout_values(
            viewport_width,
            viewport_height,
            DEFAULT_LEFT_WIDTH_PX,
            DEFAULT_INSPECTOR_WIDTH_PX,
            1_000_000.0,
        );
        assert_eq!(max_timeline, viewport_height - 95.0 - MIN_PLAYER_HEIGHT_PX);
        assert!(
            max_timeline >= viewport_height * 0.69,
            "timeline should reach ~70% of the window, got {max_timeline}"
        );
        let (_, _, clamped) = clamp_layout_values(
            viewport_width,
            viewport_height,
            DEFAULT_LEFT_WIDTH_PX,
            DEFAULT_INSPECTOR_WIDTH_PX,
            max_timeline + 200.0,
        );
        assert_eq!(
            clamped, max_timeline,
            "drag guide and commit share one bound"
        );
        let mut layout = UiLayout {
            timeline_height_px: 1_000_000.0,
            ..UiLayout::default()
        };
        layout.clamp_for_viewport(viewport_width, viewport_height);
        assert_eq!(layout.timeline_height_px, max_timeline);

        let (max_left, _, _) = clamp_layout_values(
            viewport_width,
            viewport_height,
            1_000_000.0,
            DEFAULT_INSPECTOR_WIDTH_PX,
            MIN_TIMELINE_HEIGHT_PX,
        );
        let (saturated_left, _, _) = clamp_layout_values(
            viewport_width,
            viewport_height,
            max_left + 100.0,
            DEFAULT_INSPECTOR_WIDTH_PX,
            MIN_TIMELINE_HEIGHT_PX,
        );
        assert_eq!(max_left, saturated_left);
    }
}
