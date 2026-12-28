//! Serializable application settings (`settings.json`) and hardware policies shared by the
//! GUI, CLI and headless MCP host (`CORE_SCHEMA.md` 3.7.2, `DESIGN_SYSTEM.md` 3).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::export::{EncoderSpeed, ExportPreset};
use crate::model::CanvasSettings;
use crate::time::TimeUs;

pub const SETTINGS_SCHEMA_VERSION: u32 = 1;
/// Maximum number of entries kept in `AppSettings.recent_projects`.
pub const MAX_RECENT_PROJECTS: usize = 10;

/// Adapter selection policy passed to `vendor/iced_wgpu` before `DeviceFactory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GpuAdapterPolicy {
    #[default]
    AutoHighPerformance,
    AdapterId {
        vendor_id: u32,
        device_id: u32,
        #[serde(default)]
        name: String,
    },
    SoftwareFallback,
}

/// Hardware decode backend constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HwDecodeBackend {
    #[serde(rename = "d3d12va", alias = "d3d12_va")]
    D3d12va,
    #[serde(rename = "d3d11va", alias = "d3d11_va")]
    D3d11va,
    #[serde(rename = "cuda")]
    Cuda,
    #[serde(rename = "videotoolbox", alias = "video_toolbox")]
    VideoToolbox,
    #[serde(rename = "vulkan")]
    Vulkan,
    #[serde(rename = "vaapi", alias = "va_api")]
    Vaapi,
}

impl HwDecodeBackend {
    /// Compatibility alias for the documented `D3D12VA` spelling.
    pub const D3D12VA: Self = Self::D3d12va;
    /// Compatibility alias for the documented `D3D11VA` spelling.
    pub const D3D11VA: Self = Self::D3d11va;
    /// Compatibility alias for the documented `CUDA` spelling.
    pub const CUDA: Self = Self::Cuda;
    /// Compatibility alias for the documented `VAAPI` spelling.
    pub const VAAPI: Self = Self::Vaapi;
}

/// Policy for selecting hardware or CPU decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HwDecodePolicy {
    #[default]
    Auto,
    Backend(HwDecodeBackend),
    CpuOnly,
}

/// User limit for concurrent hardware decoder sessions (`Auto` uses broker heuristics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionLimit {
    #[default]
    Auto,
    #[serde(alias = "manual", alias = "n")]
    Limit(u32),
}

/// User limit for CPU decoder threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThreadLimit {
    #[default]
    Auto,
    Manual(u16),
}

/// User limit for a VRAM/RAM policy in mebibytes (`Auto` uses adaptive budgets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLimit {
    #[default]
    Auto,
    #[serde(rename = "mib", alias = "mi_b")]
    MiB(u64),
}

impl MemoryLimit {
    /// Returns the explicit mebibyte count, or `None` for adaptive mode.
    #[must_use]
    pub const fn mib(self) -> Option<u64> {
        match self {
            Self::Auto => None,
            Self::MiB(value) => Some(value),
        }
    }
}

/// Per-category L3 cache quotas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct L3Quotas {
    pub audio_conform: MemoryLimit,
    pub proxies: MemoryLimit,
    pub thumbnails: MemoryLimit,
}

/// Automatic proxy generation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutoProxyPolicy {
    #[default]
    Off,
    #[serde(rename = "above_4k", alias = "above4k", alias = "above4_k")]
    Above4K,
    HeavyLongGop,
    Always,
}

/// All-Intra proxy codec family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyCodec {
    #[default]
    #[serde(rename = "prores_proxy", alias = "pro_res_proxy")]
    ProResProxy,
    #[serde(rename = "dnxhr_lb")]
    DnxhrLb,
    #[serde(rename = "h264_all_intra")]
    H264AllIntra,
}

/// Proxy downscale factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyScale {
    #[default]
    Half,
    Quarter,
}

/// Zero-copy vs RAM staging policy (`MEDIA_AND_RENDER.md` 2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ZeroCopyPolicy {
    #[default]
    Auto,
    ForceZeroCopy,
    ForceRamStaging,
}

/// Preview downscale floor for Dynamic Scrub Downscale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PreviewScale {
    Full,
    Half,
    Quarter,
    #[default]
    Eighth,
}

/// Persistent `settings.json.hardware` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HardwareSettings {
    pub gpu_adapter: GpuAdapterPolicy,
    pub hw_decode: HwDecodePolicy,
    pub hw_decode_by_codec: BTreeMap<String, HwDecodePolicy>,
    pub zero_copy_policy: ZeroCopyPolicy,
    pub hw_decode_sessions: SessionLimit,
    pub cpu_decode_threads: ThreadLimit,
    pub cpu_export_threads: ThreadLimit,
    pub l1_vram_limit: MemoryLimit,
    pub l2_ram_limit: MemoryLimit,
    /// None lets each machine resolve its own platform cache directory at runtime.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l3_cache_dir: Option<PathBuf>,
    pub l3_total_limit: MemoryLimit,
    pub l3_quotas: L3Quotas,
    pub auto_proxy_policy: AutoProxyPolicy,
    pub proxy_codec: ProxyCodec,
    pub proxy_scale: ProxyScale,
    pub scrub_downscale_enabled: bool,
    pub scrub_debounce_ms: u32,
    pub scrub_min_scale: PreviewScale,
    pub proxy_dir: Option<PathBuf>,
    pub audio_host: Option<String>,
    pub audio_device: Option<String>,
    pub audio_sample_rate: Option<u32>,
    pub audio_buffer_frames: Option<u32>,
    pub audio_default_micro_fade_us: TimeUs,
    pub audio_reconnect: bool,
}

impl Default for HardwareSettings {
    fn default() -> Self {
        Self {
            gpu_adapter: GpuAdapterPolicy::default(),
            hw_decode: HwDecodePolicy::default(),
            hw_decode_by_codec: BTreeMap::new(),
            zero_copy_policy: ZeroCopyPolicy::Auto,
            hw_decode_sessions: SessionLimit::Auto,
            cpu_decode_threads: ThreadLimit::Auto,
            cpu_export_threads: ThreadLimit::Auto,
            l1_vram_limit: MemoryLimit::Auto,
            l2_ram_limit: MemoryLimit::Auto,
            l3_cache_dir: None,
            l3_total_limit: MemoryLimit::Auto,
            l3_quotas: L3Quotas::default(),
            auto_proxy_policy: AutoProxyPolicy::Off,
            proxy_codec: ProxyCodec::ProResProxy,
            proxy_scale: ProxyScale::Half,
            scrub_downscale_enabled: true,
            scrub_debounce_ms: 60,
            scrub_min_scale: PreviewScale::Eighth,
            proxy_dir: None,
            audio_host: None,
            audio_device: None,
            audio_sample_rate: None,
            audio_buffer_frames: None,
            audio_default_micro_fade_us: 5_000,
            audio_reconnect: true,
        }
    }
}

impl HardwareSettings {
    /// Validates explicit hardware, thread, and cache limits.
    pub fn validate(&self) -> Result<(), SettingsError> {
        if matches!(self.hw_decode_sessions, SessionLimit::Limit(0)) {
            return Err(SettingsError::Invalid(
                "hardware.hw_decode_sessions limit must be >= 1".to_owned(),
            ));
        }
        if matches!(self.cpu_decode_threads, ThreadLimit::Manual(0)) {
            return Err(SettingsError::Invalid(
                "hardware.cpu_decode_threads must be >= 1".to_owned(),
            ));
        }
        if matches!(self.cpu_export_threads, ThreadLimit::Manual(0)) {
            return Err(SettingsError::Invalid(
                "hardware.cpu_export_threads must be >= 1".to_owned(),
            ));
        }
        if self.l1_vram_limit.mib() == Some(0) {
            return Err(SettingsError::Invalid(
                "hardware.l1_vram_limit MiB must be positive".to_owned(),
            ));
        }
        if self.l2_ram_limit.mib() == Some(0) {
            return Err(SettingsError::Invalid(
                "hardware.l2_ram_limit MiB must be positive".to_owned(),
            ));
        }
        for (codec, policy) in &self.hw_decode_by_codec {
            if !matches!(codec.as_str(), "h264" | "hevc" | "av1")
                || *codec != codec.to_ascii_lowercase()
            {
                return Err(SettingsError::Invalid(format!(
                    "hardware.hw_decode_by_codec has unsupported codec key {codec:?}"
                )));
            }
            let _ = policy;
        }
        if self
            .l3_cache_dir
            .as_deref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(SettingsError::Invalid(
                "hardware.l3_cache_dir must not be empty".to_owned(),
            ));
        }
        if self
            .proxy_dir
            .as_deref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(SettingsError::Invalid(
                "hardware.proxy_dir must not be empty".to_owned(),
            ));
        }
        if self
            .audio_host
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            return Err(SettingsError::Invalid(
                "hardware.audio_host must not be empty".to_owned(),
            ));
        }
        if self
            .audio_device
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            return Err(SettingsError::Invalid(
                "hardware.audio_device must not be empty".to_owned(),
            ));
        }
        if self
            .audio_sample_rate
            .is_some_and(|rate| !(8_000..=192_000).contains(&rate))
        {
            return Err(SettingsError::Invalid(
                "hardware.audio_sample_rate must be within [8000; 192000]".to_owned(),
            ));
        }
        if self
            .audio_buffer_frames
            .is_some_and(|frames| !(32..=8192).contains(&frames))
        {
            return Err(SettingsError::Invalid(
                "hardware.audio_buffer_frames must be within [32; 8192]".to_owned(),
            ));
        }
        if self.audio_default_micro_fade_us != 0
            && !(5_000..=20_000).contains(&self.audio_default_micro_fade_us)
        {
            return Err(SettingsError::Invalid(
                "hardware.audio_default_micro_fade_us must be 0 or within [5000; 20000]".to_owned(),
            ));
        }
        if !(16..=1000).contains(&self.scrub_debounce_ms) {
            return Err(SettingsError::Invalid(
                "hardware.scrub_debounce_ms must be within [16; 1000]".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Partial token overrides stored in `settings.json` as `section.field` strings.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ThemeOverrides {
    #[serde(flatten)]
    pub values: BTreeMap<String, String>,
}

impl ThemeOverrides {
    pub fn validate(&self) -> Result<(), SettingsError> {
        for (key, value) in &self.values {
            let Some((section, field)) = key.split_once('.') else {
                return Err(SettingsError::Invalid(format!(
                    "theme override key {key:?} must be section.field"
                )));
            };
            if field.is_empty() || value.trim().is_empty() {
                return Err(SettingsError::Invalid(format!(
                    "theme override {key:?} must have a non-empty value"
                )));
            }
            match section {
                "ui" | "nle" => validate_hex_color(value).map_err(|message| {
                    SettingsError::Invalid(format!("theme override {key:?}: {message}"))
                })?,
                "metrics" => {
                    if field == "ui_scale" {
                        return Err(SettingsError::Invalid(
                            "theme_overrides must not contain metrics.ui_scale".to_owned(),
                        ));
                    }
                    let parsed = value.parse::<f32>().map_err(|_| {
                        SettingsError::Invalid(format!(
                            "theme override {key:?} must be a decimal number"
                        ))
                    })?;
                    if !parsed.is_finite() {
                        return Err(SettingsError::Invalid(format!(
                            "theme override {key:?} must be finite"
                        )));
                    }
                }
                _ => {
                    return Err(SettingsError::Invalid(format!(
                        "theme override {key:?} has unknown section"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn validate_hex_color(value: &str) -> Result<(), &'static str> {
    let Some(hex) = value.strip_prefix('#') else {
        return Err("expected #hex color");
    };
    if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid hex color");
    }
    Ok(())
}

/// Keyboard shortcut preset (`DESIGN_SYSTEM.md` 2.1).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeymapLayout {
    #[default]
    PremiereResolve,
    Vegas,
}

/// Behavior for the "Match First Clip" prompt.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchFirstClipPolicy {
    #[default]
    Ask,
    Always,
    Never,
}

/// Initial screen shown when no explicit project path is supplied on the command line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupBehavior {
    #[default]
    Welcome,
    LastProject,
}

/// One entry in the "Open Recent" list.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecentProject {
    pub path: PathBuf,
    #[serde(default)]
    pub opened_at_unix_s: u64,
}

impl RecentProject {
    /// Returns whether the project file currently exists on disk.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.path.is_file()
    }
}

/// Project-wide behavior defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralSettings {
    pub autosave_interval_s: u32,
    pub autosave_depth: u32,
    pub default_canvas: CanvasSettings,
    pub match_first_clip: MatchFirstClipPolicy,
    pub ui_language: Option<String>,
    pub startup: StartupBehavior,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            autosave_interval_s: 60,
            autosave_depth: 10,
            default_canvas: CanvasSettings::default(),
            match_first_clip: MatchFirstClipPolicy::Ask,
            ui_language: None,
            startup: StartupBehavior::Welcome,
        }
    }
}

impl GeneralSettings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if !(5..=3600).contains(&self.autosave_interval_s) {
            return Err(SettingsError::Invalid(
                "general.autosave_interval_s must be within [5; 3600]".to_owned(),
            ));
        }
        if !(1..=100).contains(&self.autosave_depth) {
            return Err(SettingsError::Invalid(
                "general.autosave_depth must be within [1; 100]".to_owned(),
            ));
        }
        self.default_canvas
            .validate()
            .map_err(|error| SettingsError::Invalid(format!("general.default_canvas: {error}")))?;
        if self
            .ui_language
            .as_deref()
            .is_some_and(|language| language.trim().is_empty())
        {
            return Err(SettingsError::Invalid(
                "general.ui_language must be non-empty when present".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Timeline waveform rendering style (`DESIGN_SYSTEM.md` 4).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaveformStyle {
    /// Symmetrical waveform around the clip midline.
    #[default]
    Bipolar,
    /// Rectified waveform anchored to the bottom of the waveform area (Vegas style).
    Rectified,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastPosition {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    #[default]
    BottomRight,
}

/// Typography and timeline display preferences.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceSettings {
    pub ui_font: Option<String>,
    pub mono_font: Option<String>,
    pub base_font_size: f32,
    pub ui_scale: f32,
    #[serde(default)]
    pub toast_position: ToastPosition,
    pub show_timeline_thumbnails: bool,
    pub show_clip_badges: bool,
    pub waveform_style: WaveformStyle,
    pub effect_favorites: Vec<String>,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            ui_font: None,
            mono_font: None,
            base_font_size: 12.0,
            ui_scale: 1.0,
            toast_position: ToastPosition::default(),
            show_timeline_thumbnails: true,
            show_clip_badges: true,
            waveform_style: WaveformStyle::default(),
            effect_favorites: Vec::new(),
        }
    }
}

impl AppearanceSettings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if !self.base_font_size.is_finite() || !(9.0..=24.0).contains(&self.base_font_size) {
            return Err(SettingsError::Invalid(
                "appearance.base_font_size must be within [9.0; 24.0]".to_owned(),
            ));
        }
        if !self.ui_scale.is_finite() || !(0.5..=4.0).contains(&self.ui_scale) {
            return Err(SettingsError::Invalid(
                "appearance.ui_scale must be within [0.5; 4.0]".to_owned(),
            ));
        }
        if self
            .ui_font
            .as_deref()
            .is_some_and(|font| font.trim().is_empty())
            || self
                .mono_font
                .as_deref()
                .is_some_and(|font| font.trim().is_empty())
        {
            return Err(SettingsError::Invalid(
                "appearance font names must be non-empty when present".to_owned(),
            ));
        }
        let mut favorites = std::collections::BTreeSet::new();
        for id in &self.effect_favorites {
            if id.trim().is_empty() {
                return Err(SettingsError::Invalid(
                    "appearance.effect_favorites must contain non-empty IDs".to_owned(),
                ));
            }
            if !favorites.insert(id.as_str()) {
                return Err(SettingsError::Invalid(
                    "appearance.effect_favorites must not contain duplicates".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// Default export options stored in `settings.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportDefaults {
    pub default_preset: ExportPreset,
    pub output_dir: Option<PathBuf>,
    pub target_lufs: Option<f32>,
    pub progressive_download: bool,
    pub encoder_speed: EncoderSpeed,
}

impl Default for ExportDefaults {
    fn default() -> Self {
        Self {
            default_preset: ExportPreset::YouTube1080p60,
            output_dir: None,
            target_lufs: Some(-14.0),
            progressive_download: true,
            encoder_speed: EncoderSpeed::Fast,
        }
    }
}

impl ExportDefaults {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if self
            .output_dir
            .as_deref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(SettingsError::Invalid(
                "export_defaults.output_dir must not be empty".to_owned(),
            ));
        }
        if let Some(lufs) = self.target_lufs
            && (!lufs.is_finite() || !(-70.0..=0.0).contains(&lufs))
        {
            return Err(SettingsError::Invalid(
                "export_defaults.target_lufs must be within [-70.0; 0.0]".to_owned(),
            ));
        }
        Ok(())
    }
}

/// MCP bridge transport.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    #[default]
    Socket,
    LoopbackTcp,
}

/// MCP bridge settings (per-session bearer tokens are never persisted).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSettings {
    pub enabled: bool,
    pub transport: McpTransport,
    pub loopback_port: u16,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            transport: McpTransport::Socket,
            loopback_port: 9_420,
        }
    }
}

impl McpSettings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if self.loopback_port == 0 {
            return Err(SettingsError::Invalid(
                "mcp.loopback_port must be within [1; 65535]".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Root `settings.json` DTO (`schema_version = 1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub schema_version: u32,
    pub theme: String,
    pub lock_viewport_neutral: bool,
    pub theme_overrides: ThemeOverrides,
    pub keymap_layout: KeymapLayout,
    pub keymap_overrides: BTreeMap<String, String>,
    pub recent_projects: Vec<RecentProject>,
    pub general: GeneralSettings,
    pub appearance: AppearanceSettings,
    pub export_defaults: ExportDefaults,
    pub mcp: McpSettings,
    pub hardware: HardwareSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            theme: "shadcn-zinc".to_owned(),
            lock_viewport_neutral: true,
            theme_overrides: ThemeOverrides::default(),
            keymap_layout: KeymapLayout::default(),
            keymap_overrides: BTreeMap::new(),
            recent_projects: Vec::new(),
            general: GeneralSettings::default(),
            appearance: AppearanceSettings::default(),
            export_defaults: ExportDefaults::default(),
            mcp: McpSettings::default(),
            hardware: HardwareSettings::default(),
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
}

static SETTINGS_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl AppSettings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        if self.schema_version != SETTINGS_SCHEMA_VERSION {
            return Err(SettingsError::UnsupportedSchema(self.schema_version));
        }
        if self.theme.trim().is_empty() {
            return Err(SettingsError::Invalid("theme must not be empty".to_owned()));
        }
        self.theme_overrides.validate()?;
        for (action, chord) in &self.keymap_overrides {
            if action.trim().is_empty() || chord.trim().is_empty() {
                return Err(SettingsError::Invalid(
                    "keymap_overrides keys and values must not be empty".to_owned(),
                ));
            }
        }
        if self.recent_projects.len() > MAX_RECENT_PROJECTS {
            return Err(SettingsError::Invalid(format!(
                "recent_projects must contain at most {MAX_RECENT_PROJECTS} entries"
            )));
        }
        let mut seen = std::collections::BTreeSet::new();
        for recent in &self.recent_projects {
            if recent.path.as_os_str().is_empty() {
                return Err(SettingsError::Invalid(
                    "recent_projects paths must not be empty".to_owned(),
                ));
            }
            if !seen.insert(recent.path.clone()) {
                return Err(SettingsError::Invalid(
                    "recent_projects must not contain duplicate paths".to_owned(),
                ));
            }
        }
        self.general.validate()?;
        self.appearance.validate()?;
        self.export_defaults.validate()?;
        self.mcp.validate()?;
        self.hardware.validate()?;
        Ok(())
    }

    /// Parses `settings.json`, filling missing sections and fields with defaults.
    pub fn parse(text: &str) -> Result<Self, SettingsError> {
        let settings: Self = serde_json::from_str(text)?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn load_from(path: &Path) -> Result<Self, SettingsError> {
        let text = std::fs::read_to_string(path)?;
        Self::parse(&text)
    }

    /// Loads settings from an explicit path; a missing or invalid file yields defaults.
    #[must_use]
    pub fn load_or_default_from(path: &Path) -> Self {
        match Self::load_from(path) {
            Ok(settings) => settings,
            Err(SettingsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::default()
            }
            Err(_) => Self::default(),
        }
    }

    /// Returns the platform `settings.json` path (`~/.config/kerframe/settings.json` on
    /// Unix/macOS, `%APPDATA%\kerframe\settings.json` on Windows).
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .map(|base| base.join("kerframe").join("settings.json"))
        }
        #[cfg(not(windows))]
        {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .map(|home| home.join(".config"))
                })?;
            Some(base.join("kerframe").join("settings.json"))
        }
    }

    /// Backwards-compatible loader using the platform config directory.
    #[must_use]
    pub fn load_or_default() -> Self {
        match Self::default_path() {
            Some(path) => Self::load_or_default_from(&path),
            None => Self::default(),
        }
    }

    /// Records a recent project path (alias for [`Self::record_recent_project`]).
    pub fn add_recent_project(&mut self, path: PathBuf, opened_at_unix_s: u64) {
        self.record_recent_project(path, opened_at_unix_s);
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
        let file_name = path
            .file_name()
            .ok_or_else(|| {
                SettingsError::Invalid("settings path must have a file name".to_owned())
            })?
            .to_string_lossy()
            .into_owned();
        let sequence = SETTINGS_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(
            ".{file_name}.tmp-{}-{sequence}",
            std::process::id()
        ));
        let write_result = (|| -> Result<(), SettingsError> {
            let mut file = std::fs::File::create(&temp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temp_path, path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&temp_path);
        }
        write_result?;
        #[cfg(unix)]
        let _ = std::fs::File::open(parent).and_then(|directory| directory.sync_all());
        Ok(())
    }

    /// Adds or promotes a project path in the recent history (newest first, max 10).
    pub fn record_recent_project(&mut self, path: PathBuf, opened_at_unix_s: u64) {
        if path.as_os_str().is_empty() {
            return;
        }
        let canonical = path;
        self.recent_projects.retain(|entry| entry.path != canonical);
        self.recent_projects.insert(
            0,
            RecentProject {
                path: canonical,
                opened_at_unix_s,
            },
        );
        self.recent_projects.truncate(MAX_RECENT_PROJECTS);
    }

    /// Removes a path from the recent history (for example after the user deletes the file).
    pub fn remove_recent_project(&mut self, path: &Path) {
        self.recent_projects.retain(|entry| entry.path != path);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        AppSettings, AutoProxyPolicy, HardwareSettings, HwDecodeBackend, HwDecodePolicy, L3Quotas,
        MatchFirstClipPolicy, MemoryLimit, ProxyCodec, ProxyScale, SessionLimit, SettingsError,
        StartupBehavior, ThreadLimit, WaveformStyle,
    };

    #[test]
    fn toast_position_legacy_and_roundtrip() -> Result<(), serde_json::Error> {
        use super::{AppearanceSettings, ToastPosition};
        let mut a: AppearanceSettings = serde_json::from_str("{}")?;
        assert_eq!(a.toast_position, ToastPosition::BottomRight);
        assert_eq!(serde_json::to_value(&a)?["toast_position"], "bottom_right");
        a.toast_position = ToastPosition::TopCenter;
        assert_eq!(
            serde_json::from_value::<AppearanceSettings>(serde_json::to_value(&a)?)?,
            a
        );
        Ok(())
    }

    #[test]
    fn defaults_and_roundtrip_match_settings_contract() {
        let settings = HardwareSettings::default();
        assert_eq!(settings.hw_decode, HwDecodePolicy::Auto);
        assert_eq!(settings.hw_decode_sessions, SessionLimit::Auto);
        assert_eq!(settings.cpu_decode_threads, ThreadLimit::Auto);
        assert_eq!(settings.l1_vram_limit, MemoryLimit::Auto);
        assert_eq!(settings.l3_quotas, L3Quotas::default());
        assert_eq!(settings.auto_proxy_policy, AutoProxyPolicy::Off);
        assert_eq!(settings.proxy_codec, ProxyCodec::ProResProxy);
        assert_eq!(settings.proxy_scale, ProxyScale::Half);
        assert_eq!(settings.l3_cache_dir, None);
        assert!(settings.scrub_downscale_enabled);
        assert_eq!(settings.scrub_debounce_ms, 60);
        assert_eq!(settings.audio_default_micro_fade_us, 5_000);
        assert!(settings.audio_reconnect);
        let json = serde_json::to_string(&settings).unwrap();
        let parsed: HardwareSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, settings);
        let from_empty: HardwareSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(from_empty, settings);
    }

    #[test]
    fn rejects_invalid_zero_limits_and_accepts_special_l3_zero() {
        let settings = HardwareSettings {
            hw_decode: HwDecodePolicy::Backend(HwDecodeBackend::Cuda),
            hw_decode_sessions: SessionLimit::Limit(4),
            cpu_decode_threads: ThreadLimit::Manual(4),
            l1_vram_limit: MemoryLimit::MiB(512),
            l2_ram_limit: MemoryLimit::MiB(1024),
            l3_total_limit: MemoryLimit::MiB(0),
            l3_quotas: L3Quotas {
                audio_conform: MemoryLimit::MiB(0),
                proxies: MemoryLimit::MiB(0),
                thumbnails: MemoryLimit::MiB(0),
            },
            ..HardwareSettings::default()
        };
        assert!(settings.validate().is_ok());

        let mut bad = settings.clone();
        bad.hw_decode_sessions = SessionLimit::Limit(0);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.cpu_decode_threads = ThreadLimit::Manual(0);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.l1_vram_limit = MemoryLimit::MiB(0);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.l2_ram_limit = MemoryLimit::MiB(0);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.hw_decode_by_codec
            .insert("vp9".to_owned(), HwDecodePolicy::Auto);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.audio_sample_rate = Some(1_000);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.audio_buffer_frames = Some(16);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.audio_default_micro_fade_us = 1_000;
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.scrub_debounce_ms = 10;
        assert!(bad.validate().is_err());
        let mut bad = settings;
        bad.l3_cache_dir = Some(std::path::PathBuf::new());
        assert!(bad.validate().is_err());
    }

    #[test]
    fn app_settings_defaults_migration_and_legacy_fields() {
        let defaults = AppSettings::default();
        assert_eq!(defaults.schema_version, 1);
        assert_eq!(defaults.theme, "shadcn-zinc");
        assert!(defaults.lock_viewport_neutral);
        assert_eq!(defaults.general.startup, StartupBehavior::Welcome);
        assert_eq!(defaults.general.match_first_clip, MatchFirstClipPolicy::Ask);
        assert_eq!(defaults.general.autosave_interval_s, 60);
        assert_eq!(defaults.general.autosave_depth, 10);
        assert_eq!(defaults.appearance.ui_scale, 1.0);
        assert!(defaults.mcp.enabled);
        assert_eq!(defaults.mcp.loopback_port, 9420);

        let legacy = r##"{
            "theme": "catppuccin-mocha",
            "lock_viewport_neutral": false,
            "theme_overrides": {"nle.playhead": "#00ff00"},
            "keymap_layout": "vegas"
        }"##;
        let parsed = AppSettings::parse(legacy).unwrap();
        assert_eq!(parsed.schema_version, 1);
        assert!(!parsed.lock_viewport_neutral);
        assert_eq!(parsed.keymap_layout, super::KeymapLayout::Vegas);
        assert_eq!(
            parsed
                .theme_overrides
                .values
                .get("nle.playhead")
                .map(String::as_str),
            Some("#00ff00")
        );
        assert_eq!(parsed.hardware, HardwareSettings::default());
        assert!(AppSettings::parse(r#"{"schema_version":9}"#).is_err());
        assert!(AppSettings::parse("{").is_err());
    }

    #[test]
    fn app_settings_validate_contract_fields() {
        for bad in [
            r#"{"schema_version":1,"theme":""}"#,
            r#"{"schema_version":1,"general":{"autosave_interval_s":4}}"#,
            r#"{"schema_version":1,"general":{"autosave_depth":0}}"#,
            r#"{"schema_version":1,"general":{"default_canvas":{"width":641}}}"#,
            r#"{"schema_version":1,"general":{"ui_language":"  "}}"#,
            r#"{"schema_version":1,"appearance":{"ui_scale":0.4}}"#,
            r#"{"schema_version":1,"appearance":{"base_font_size":8.0}}"#,
            r#"{"schema_version":1,"appearance":{"effect_favorites":["a","a"]}}"#,
            r#"{"schema_version":1,"export_defaults":{"target_lufs":1.0}}"#,
            r#"{"schema_version":1,"export_defaults":{"output_dir":""}}"#,
            r#"{"schema_version":1,"mcp":{"loopback_port":0}}"#,
            r#"{"schema_version":1,"keymap_overrides":{"a":""}}"#,
            r#"{"schema_version":1,"theme_overrides":{"metrics.ui_scale":"2.0"}}"#,
            r#"{"schema_version":1,"theme_overrides":{"ui.bg_base":"red"}}"#,
            r#"{"schema_version":1,"recent_projects":[{"path":""}]}"#,
        ] {
            assert!(AppSettings::parse(bad).is_err(), "{bad}");
        }
        let mut settings = AppSettings::default();
        settings.general.match_first_clip = MatchFirstClipPolicy::Always;
        settings.general.startup = StartupBehavior::LastProject;
        assert_eq!(settings.appearance.waveform_style, WaveformStyle::Bipolar);
        settings.appearance.waveform_style = WaveformStyle::Rectified;
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(AppSettings::parse(&json).unwrap(), settings);
        assert_eq!(
            AppSettings::parse(r#"{"appearance":{"waveform_style":"bipolar"}}"#)
                .unwrap()
                .appearance
                .waveform_style,
            WaveformStyle::Bipolar
        );
        assert!(AppSettings::parse(r#"{"appearance":{"waveform_style":"invalid"}}"#).is_err());
    }

    #[test]
    fn recent_projects_are_bounded_deduplicated_and_ordered() {
        let mut settings = AppSettings::default();
        for index in 0..12 {
            settings.record_recent_project(
                std::path::PathBuf::from(format!("/tmp/project-{index}.kerframe.json")),
                index as u64,
            );
        }
        assert_eq!(settings.recent_projects.len(), 10);
        assert_eq!(
            settings.recent_projects[0].path,
            std::path::PathBuf::from("/tmp/project-11.kerframe.json")
        );
        assert_eq!(
            settings.recent_projects[9].path,
            std::path::PathBuf::from("/tmp/project-2.kerframe.json")
        );
        settings
            .record_recent_project(std::path::PathBuf::from("/tmp/project-5.kerframe.json"), 99);
        assert_eq!(settings.recent_projects.len(), 10);
        assert_eq!(
            settings.recent_projects[0].path,
            std::path::PathBuf::from("/tmp/project-5.kerframe.json")
        );
        assert_eq!(settings.recent_projects[0].opened_at_unix_s, 99);
        assert!(settings.validate().is_ok());

        let too_many = AppSettings {
            recent_projects: (0..11)
                .map(|index| super::RecentProject {
                    path: std::path::PathBuf::from(format!("/tmp/{index}")),
                    opened_at_unix_s: 0,
                })
                .collect(),
            ..AppSettings::default()
        };
        assert!(too_many.validate().is_err());
        let duplicate = AppSettings {
            recent_projects: vec![
                super::RecentProject {
                    path: std::path::PathBuf::from("/tmp/a"),
                    opened_at_unix_s: 0,
                },
                super::RecentProject {
                    path: std::path::PathBuf::from("/tmp/a"),
                    opened_at_unix_s: 1,
                },
            ],
            ..AppSettings::default()
        };
        assert!(duplicate.validate().is_err());

        let dups = AppSettings {
            keymap_overrides: BTreeMap::from([("x".to_owned(), "Ctrl+X".to_owned())]),
            appearance: super::AppearanceSettings {
                effect_favorites: vec!["blur".to_owned()],
                ..super::AppearanceSettings::default()
            },
            ..AppSettings::default()
        };
        assert!(dups.validate().is_ok());
    }

    #[test]
    fn configured_hardware_section_roundtrips_legacy_aliases() {
        let configured = r#"{
            "schema_version": 1,
            "theme": "shadcn-zinc",
            "hardware": {
                "hw_decode": {"backend": "cuda"},
                "hw_decode_sessions": {"limit": 3},
                "cpu_decode_threads": {"manual": 4},
                "cpu_export_threads": {"manual": 6},
                "l1_vram_limit": {"mib": 512},
                "l2_ram_limit": {"mib": 1024},
                "l3_total_limit": {"mib": 0},
                "auto_proxy_policy": "heavy_long_gop",
                "proxy_codec": "h264_all_intra",
                "proxy_scale": "quarter"
            }
        }"#;
        let parsed = AppSettings::parse(configured).unwrap();
        assert_eq!(parsed.hardware.hw_decode_sessions, SessionLimit::Limit(3));
        assert_eq!(parsed.hardware.cpu_decode_threads, ThreadLimit::Manual(4));
        assert_eq!(parsed.hardware.cpu_export_threads, ThreadLimit::Manual(6));
        assert_eq!(parsed.hardware.l1_vram_limit, MemoryLimit::MiB(512));
        assert_eq!(parsed.hardware.l2_ram_limit, MemoryLimit::MiB(1024));
        assert_eq!(parsed.hardware.l3_total_limit.mib(), Some(0));
        assert_eq!(
            parsed.hardware.auto_proxy_policy,
            AutoProxyPolicy::HeavyLongGop
        );
        assert_eq!(parsed.hardware.proxy_codec, ProxyCodec::H264AllIntra);
        assert_eq!(parsed.hardware.proxy_scale, ProxyScale::Quarter);
    }

    #[test]
    fn broken_settings_fall_back_and_atomic_save_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(
            AppSettings::load_or_default_from(&path),
            AppSettings::default()
        );
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(
            AppSettings::load_or_default_from(&path),
            AppSettings::default()
        );
        std::fs::write(
            &path,
            r#"{"schema_version":1,"hardware":{"l1_vram_limit":{"mib":0}}}"#,
        )
        .unwrap();
        assert_eq!(
            AppSettings::load_or_default_from(&path),
            AppSettings::default()
        );

        let mut settings = AppSettings {
            theme: "tokyo-night".to_owned(),
            general: super::GeneralSettings {
                match_first_clip: MatchFirstClipPolicy::Never,
                ..super::GeneralSettings::default()
            },
            ..AppSettings::default()
        };
        settings.record_recent_project(std::path::PathBuf::from("/tmp/a.kerframe.json"), 1);
        let nested = dir.path().join("nested").join("settings.json");
        settings.save_to(&nested).unwrap();
        assert_eq!(AppSettings::load_from(&nested).unwrap(), settings);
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
            invalid.save_to(&nested),
            Err(SettingsError::Invalid(_))
        ));
        assert_eq!(AppSettings::load_from(&nested).unwrap(), settings);
    }
}
