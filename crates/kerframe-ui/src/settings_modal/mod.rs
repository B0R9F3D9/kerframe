//! Modal `Settings` state, message contract and tab view dispatch (`DESIGN_SYSTEM.md` 4).
//!
//! State lives outside `Project`, `Undo/Redo` and `revision`; only validated values are copied
//! into `AppSettings` and persisted to `settings.json`. The per-session MCP token is generated
//! in memory and is intentionally absent from every serializable type in this module.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kerframe_audio::{AudioHostInfo, AudioOutputConfig};
use kerframe_core::{
    AppSettings, AutoProxyPolicy, CachePurgeReport, CacheScope, ColorSpace, EncoderInfo,
    EncoderSpeed, ExportPreset, HardwareSettings, HwDecodePolicy, KeymapLayout,
    MatchFirstClipPolicy, McpTransport, MemoryLimit, PreviewScale, ProxyCodec, ProxyScale,
    SessionLimit, StartupBehavior, ThreadLimit, WaveformStyle,
};
use kerframe_media::CacheUsageSnapshot;
use kerframe_render::device::GpuDiagnosticDetails;

pub mod layout;
pub mod tabs;
pub(crate) use tabs::keymaps::{action_label, conflict_for, effective_chord};

/// The eleven Settings tabs in sidebar order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
    Keymaps,
    GpuRender,
    Hardware,
    CacheStorage,
    Proxies,
    Audio,
    Export,
    Mcp,
    Diagnostics,
}

impl SettingsTab {
    pub const ALL: [Self; 11] = [
        Self::General,
        Self::Appearance,
        Self::Keymaps,
        Self::GpuRender,
        Self::Hardware,
        Self::CacheStorage,
        Self::Proxies,
        Self::Audio,
        Self::Export,
        Self::Mcp,
        Self::Diagnostics,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance & Typography",
            Self::Keymaps => "Keymaps",
            Self::GpuRender => "GPU & Render",
            Self::Hardware => "Hardware Decode & Encode",
            Self::CacheStorage => "Cache & Storage",
            Self::Proxies => "Proxies",
            Self::Audio => "Audio Hardware",
            Self::Export => "Export Defaults",
            Self::Mcp => "MCP & Agent",
            Self::Diagnostics => "Diagnostics",
        }
    }
}

/// Text/numeric/path field identifiers used for drafts, inline errors and input messages.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum SettingsField {
    AutosaveInterval,
    AutosaveDepth,
    DefaultWidth,
    DefaultHeight,
    DefaultFpsNum,
    DefaultFpsDen,
    DefaultSampleRate,
    UiLanguage,
    UiFont,
    MonoFont,
    BaseFontSize,
    UiScale,
    EffectFavoriteInput,
    KeymapSearch,
    KeymapAction,
    KeymapChord,
    ScrubDebounce,
    HwDecodeSessions,
    CpuDecodeThreads,
    CpuExportThreads,
    L1VramLimit,
    L2RamLimit,
    L3TotalLimit,
    L3QuotaAudio,
    L3QuotaProxies,
    L3QuotaThumbnails,
    L3CacheDir,
    ProxyDir,
    AudioSampleRate,
    AudioBufferFrames,
    AudioMicroFade,
    ExportOutputDir,
    ExportTargetLufs,
    McpLoopbackPort,
}

/// Memory-limit rows on Cache & Storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum LimitField {
    L1Vram,
    L2Ram,
    L3Total,
    AudioConform,
    Proxies,
    Thumbnails,
}

impl LimitField {
    #[must_use]
    pub const fn settings_field(self) -> SettingsField {
        match self {
            Self::L1Vram => SettingsField::L1VramLimit,
            Self::L2Ram => SettingsField::L2RamLimit,
            Self::L3Total => SettingsField::L3TotalLimit,
            Self::AudioConform => SettingsField::L3QuotaAudio,
            Self::Proxies => SettingsField::L3QuotaProxies,
            Self::Thumbnails => SettingsField::L3QuotaThumbnails,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::L1Vram => "L1 VRAM limit",
            Self::L2Ram => "L2 RAM limit",
            Self::L3Total => "L3 total limit",
            Self::AudioConform => "Audio Conform quota",
            Self::Proxies => "Proxies quota",
            Self::Thumbnails => "Thumbnails quota",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::L1Vram => "Converted-layer texture budget; 0 MiB is rejected.",
            Self::L2Ram => "Decoded-frame RAM cache; 0 MiB is rejected.",
            Self::L3Total => "Disk cache budget; 0 MiB disables L3 retention.",
            Self::AudioConform => "Separate audio conform/peaks disk quota; 0 disables it.",
            Self::Proxies => "Separate All-Intra proxies disk quota; 0 disables it.",
            Self::Thumbnails => "Separate filmstrip thumbnail disk quota; 0 disables it.",
        }
    }

    #[must_use]
    pub const fn default_mib(self) -> u64 {
        match self {
            Self::L1Vram => 512,
            Self::L2Ram => 1_024,
            Self::L3Total => 16_384,
            Self::AudioConform | Self::Proxies | Self::Thumbnails => 2_048,
        }
    }

    #[must_use]
    pub fn get(self, settings: &AppSettings) -> MemoryLimit {
        let hardware = &settings.hardware;
        match self {
            Self::L1Vram => hardware.l1_vram_limit,
            Self::L2Ram => hardware.l2_ram_limit,
            Self::L3Total => hardware.l3_total_limit,
            Self::AudioConform => hardware.l3_quotas.audio_conform,
            Self::Proxies => hardware.l3_quotas.proxies,
            Self::Thumbnails => hardware.l3_quotas.thumbnails,
        }
    }

    pub fn set(self, settings: &mut AppSettings, value: MemoryLimit) {
        let hardware = &mut settings.hardware;
        match self {
            Self::L1Vram => hardware.l1_vram_limit = value,
            Self::L2Ram => hardware.l2_ram_limit = value,
            Self::L3Total => hardware.l3_total_limit = value,
            Self::AudioConform => hardware.l3_quotas.audio_conform = value,
            Self::Proxies => hardware.l3_quotas.proxies = value,
            Self::Thumbnails => hardware.l3_quotas.thumbnails = value,
        }
    }
}

/// Export preset template file discovered under `export_presets/*.json`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportTemplateInfo {
    pub name: String,
    pub path: PathBuf,
}

/// Modal messages emitted by the Settings view and async maintenance tasks.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsMessage {
    Open,
    Close,
    SelectTab(SettingsTab),
    ResetTab,
    TextChanged(SettingsField, String),
    SetMatchFirstClip(MatchFirstClipPolicy),
    SetStartup(StartupBehavior),
    SetColorSpace(ColorSpace),
    SetTheme(String),
    SetLockViewportNeutral(bool),
    SetShowTimelineThumbnails(bool),
    SetShowClipBadges(bool),
    SetWaveformStyle(WaveformStyle),
    AddEffectFavorite,
    RemoveEffectFavorite(String),
    SetKeymapLayout(KeymapLayout),
    EditKeymapAction(String),
    SaveKeymapOverride,
    RemoveKeymapOverride(String),
    CancelKeymapEdit,
    SetGpuAdapter(kerframe_core::GpuAdapterPolicy),
    SetZeroCopyPolicy(kerframe_core::ZeroCopyPolicy),
    SetScrubDownscale(bool),
    SetScrubMinScale(PreviewScale),
    ResetPipelineCache,
    PipelineCacheReset(Result<(), String>),
    SetHwDecode(HwDecodePolicy),
    SetHwDecodeByCodec {
        codec: String,
        policy: Option<HwDecodePolicy>,
    },
    SetHwDecodeSessions(SessionLimit),
    SetCpuDecodeThreads(ThreadLimit),
    SetCpuExportThreads(ThreadLimit),
    RerunCodecProbes,
    CodecProbesFinished(Result<Vec<EncoderInfo>, String>),
    SetLimitMode {
        field: LimitField,
        manual: bool,
    },
    BrowseL3CacheDir,
    BrowseProxyDir,
    BrowseExportOutputDir,
    PathPicked {
        field: SettingsField,
        path: Option<PathBuf>,
    },
    PurgeCache(CacheScope),
    CachePurgeFinished {
        scope: CacheScope,
        report: Result<CachePurgeReport, String>,
    },
    CacheUsageLoaded(CacheUsageSnapshot),
    SetAutoProxyPolicy(AutoProxyPolicy),
    SetProxyCodec(ProxyCodec),
    SetProxyScale(ProxyScale),
    SetAudioHost(Option<String>),
    SetAudioDevice(Option<String>),
    ToggleTestTone,
    SetAudioReconnect(bool),
    ApplyAudio,
    AudioOutputsLoaded(Vec<AudioHostInfo>),
    SetDefaultPreset(ExportPreset),
    SetExportEncoderSpeed(EncoderSpeed),
    SetProgressiveDownload(bool),
    ReloadExportTemplates,
    ExportTemplatesLoaded(Vec<ExportTemplateInfo>),
    DeleteExportTemplate(PathBuf),
    ExportTemplateDeleted {
        path: PathBuf,
        result: Result<(), String>,
    },
    ToggleMcpEnabled(bool),
    SetMcpTransport(McpTransport),
    CopyMcpToken,
    CopyMcpSnippet,
    DiagnosticsRefresh,
    RevealLogs,
    ExportDiagnosticBundle,
}

/// Full mutable state of the open Settings modal (never persisted directly).
#[derive(Clone, Debug)]
pub struct SettingsModalState {
    pub tab: SettingsTab,
    pub draft: AppSettings,
    pub text: BTreeMap<SettingsField, String>,
    pub errors: BTreeMap<SettingsField, String>,
    pub boot_hardware: HardwareSettings,
    pub theme_ids: Vec<String>,
    pub gpu_diagnostics: Option<GpuDiagnosticDetails>,
    pub audio_hosts: Vec<AudioHostInfo>,
    pub audio_loading: bool,
    pub cache_usage: Option<CacheUsageSnapshot>,
    pub cache_loading: bool,
    pub cache_status: Option<String>,
    pub cache_error: Option<String>,
    pub codec_probes: Vec<EncoderInfo>,
    pub probes_running: bool,
    pub probes_status: Option<String>,
    pub export_templates: Vec<ExportTemplateInfo>,
    pub keymap_editing: Option<String>,
    pub mcp_token: String,
    pub test_tone_active: bool,
    pub status: Option<String>,
    pub pipeline_status: Option<String>,
    pub diagnostics_banner: Option<String>,
}

impl SettingsModalState {
    #[must_use]
    pub fn new(
        settings: &AppSettings,
        theme_ids: Vec<String>,
        mcp_token: String,
        gpu_diagnostics: Option<GpuDiagnosticDetails>,
    ) -> Self {
        let mut state = Self {
            tab: SettingsTab::General,
            draft: settings.clone(),
            text: BTreeMap::new(),
            errors: BTreeMap::new(),
            boot_hardware: settings.hardware.clone(),
            theme_ids,
            gpu_diagnostics,
            audio_hosts: Vec::new(),
            audio_loading: false,
            cache_usage: None,
            cache_loading: false,
            cache_status: None,
            cache_error: None,
            codec_probes: Vec::new(),
            probes_running: false,
            probes_status: None,
            export_templates: Vec::new(),
            keymap_editing: None,
            mcp_token,
            test_tone_active: false,
            status: None,
            pipeline_status: None,
            diagnostics_banner: None,
        };
        state.sync_text_all();
        state
            .text
            .insert(SettingsField::EffectFavoriteInput, String::new());
        state
            .text
            .insert(SettingsField::KeymapSearch, String::new());
        state
            .text
            .insert(SettingsField::KeymapAction, String::new());
        state.text.insert(SettingsField::KeymapChord, String::new());
        state
    }

    #[must_use]
    pub fn text(&self, field: SettingsField) -> &str {
        self.text.get(&field).map_or("", String::as_str)
    }

    #[must_use]
    pub fn error(&self, field: SettingsField) -> Option<&str> {
        self.errors.get(&field).map(String::as_str)
    }

    pub fn set_error(&mut self, field: SettingsField, message: impl Into<String>) {
        self.errors.insert(field, message.into());
    }

    pub fn clear_error(&mut self, field: SettingsField) {
        self.errors.remove(&field);
    }

    pub fn clear_errors(&mut self) {
        self.errors.clear();
    }

    pub fn set_text(&mut self, field: SettingsField, value: impl Into<String>) {
        self.text.insert(field, value.into());
    }

    /// Refreshes every persisted text draft from `draft`; transient keymap/favorite inputs stay.
    pub fn sync_text_all(&mut self) {
        for field in PERSISTED_TEXT_FIELDS {
            self.sync_text_field(*field);
        }
    }

    pub fn sync_text_field(&mut self, field: SettingsField) {
        if let Some(value) = format_field(&self.draft, field) {
            self.text.insert(field, value);
        }
    }

    /// Restart warnings required for GPU adapter / zero-copy policy changes.
    #[must_use]
    pub fn restart_reasons(&self) -> Vec<&'static str> {
        let mut reasons = Vec::new();
        if self.draft.hardware.gpu_adapter != self.boot_hardware.gpu_adapter {
            reasons.push("GPU adapter changes take effect after restarting the window.");
        }
        if self.draft.hardware.zero_copy_policy != self.boot_hardware.zero_copy_policy {
            reasons.push("Zero-copy policy changes take effect on the next window/device session.");
        }
        reasons
    }

    #[must_use]
    pub fn audio_config(&self) -> AudioOutputConfig {
        AudioOutputConfig::from_hardware(&self.draft.hardware)
    }

    /// Read-only MCP client snippet containing the in-memory session token.
    #[must_use]
    pub fn mcp_snippet(&self) -> String {
        let (transport, port_args) = match self.draft.mcp.transport {
            McpTransport::Socket => ("socket", String::new()),
            McpTransport::LoopbackTcp => (
                "tcp",
                format!(
                    ",\n        \"--port\", \"{}\"",
                    self.draft.mcp.loopback_port
                ),
            ),
        };
        format!(
            "{{\n  \"mcpServers\": {{\n    \"kerframe\": {{\n      \"command\": \"kerframe\",\n      \"args\": [\"mcp\", \"--transport\", \"{transport}\"{port_args}],\n      \"env\": {{\n        \"KERFRAME_MCP_TOKEN\": \"{}\"\n      }}\n    }}\n  }}\n}}",
            self.mcp_token
        )
    }
}

const PERSISTED_TEXT_FIELDS: &[SettingsField] = &[
    SettingsField::AutosaveInterval,
    SettingsField::AutosaveDepth,
    SettingsField::DefaultWidth,
    SettingsField::DefaultHeight,
    SettingsField::DefaultFpsNum,
    SettingsField::DefaultFpsDen,
    SettingsField::DefaultSampleRate,
    SettingsField::UiLanguage,
    SettingsField::UiFont,
    SettingsField::MonoFont,
    SettingsField::BaseFontSize,
    SettingsField::UiScale,
    SettingsField::ScrubDebounce,
    SettingsField::HwDecodeSessions,
    SettingsField::CpuDecodeThreads,
    SettingsField::CpuExportThreads,
    SettingsField::L1VramLimit,
    SettingsField::L2RamLimit,
    SettingsField::L3TotalLimit,
    SettingsField::L3QuotaAudio,
    SettingsField::L3QuotaProxies,
    SettingsField::L3QuotaThumbnails,
    SettingsField::L3CacheDir,
    SettingsField::ProxyDir,
    SettingsField::AudioSampleRate,
    SettingsField::AudioBufferFrames,
    SettingsField::AudioMicroFade,
    SettingsField::ExportOutputDir,
    SettingsField::ExportTargetLufs,
    SettingsField::McpLoopbackPort,
];

fn format_f32(value: f32) -> String {
    if value.fract() == 0.0 && value.is_finite() {
        format!("{value:.1}")
    } else {
        value.to_string()
    }
}

fn format_limit(limit: MemoryLimit) -> String {
    limit.mib().map_or_else(String::new, |mib| mib.to_string())
}

fn format_optional_f32(value: Option<f32>) -> String {
    value.map_or_else(String::new, format_f32)
}

fn format_path(path: Option<&PathBuf>) -> String {
    path.map_or_else(String::new, |path| path.to_string_lossy().into_owned())
}

fn format_field(settings: &AppSettings, field: SettingsField) -> Option<String> {
    let value = match field {
        SettingsField::AutosaveInterval => settings.general.autosave_interval_s.to_string(),
        SettingsField::AutosaveDepth => settings.general.autosave_depth.to_string(),
        SettingsField::DefaultWidth => settings.general.default_canvas.width.to_string(),
        SettingsField::DefaultHeight => settings.general.default_canvas.height.to_string(),
        SettingsField::DefaultFpsNum => settings.general.default_canvas.fps.num.to_string(),
        SettingsField::DefaultFpsDen => settings.general.default_canvas.fps.den.to_string(),
        SettingsField::DefaultSampleRate => settings.general.default_canvas.sample_rate.to_string(),
        SettingsField::UiLanguage => settings.general.ui_language.clone().unwrap_or_default(),
        SettingsField::UiFont => settings.appearance.ui_font.clone().unwrap_or_default(),
        SettingsField::MonoFont => settings.appearance.mono_font.clone().unwrap_or_default(),
        SettingsField::BaseFontSize => format_f32(settings.appearance.base_font_size),
        SettingsField::UiScale => format_f32(settings.appearance.ui_scale),
        SettingsField::ScrubDebounce => settings.hardware.scrub_debounce_ms.to_string(),
        SettingsField::HwDecodeSessions => match settings.hardware.hw_decode_sessions {
            SessionLimit::Auto => "auto".to_owned(),
            SessionLimit::Limit(value) => value.to_string(),
        },
        SettingsField::CpuDecodeThreads => match settings.hardware.cpu_decode_threads {
            ThreadLimit::Auto => "auto".to_owned(),
            ThreadLimit::Manual(value) => value.to_string(),
        },
        SettingsField::CpuExportThreads => match settings.hardware.cpu_export_threads {
            ThreadLimit::Auto => "auto".to_owned(),
            ThreadLimit::Manual(value) => value.to_string(),
        },
        SettingsField::L1VramLimit => format_limit(settings.hardware.l1_vram_limit),
        SettingsField::L2RamLimit => format_limit(settings.hardware.l2_ram_limit),
        SettingsField::L3TotalLimit => format_limit(settings.hardware.l3_total_limit),
        SettingsField::L3QuotaAudio => format_limit(settings.hardware.l3_quotas.audio_conform),
        SettingsField::L3QuotaProxies => format_limit(settings.hardware.l3_quotas.proxies),
        SettingsField::L3QuotaThumbnails => format_limit(settings.hardware.l3_quotas.thumbnails),
        SettingsField::L3CacheDir => format_path(settings.hardware.l3_cache_dir.as_ref()),
        SettingsField::ProxyDir => format_path(settings.hardware.proxy_dir.as_ref()),
        SettingsField::AudioSampleRate => settings
            .hardware
            .audio_sample_rate
            .map_or_else(String::new, |rate| rate.to_string()),
        SettingsField::AudioBufferFrames => settings
            .hardware
            .audio_buffer_frames
            .map_or_else(String::new, |frames| frames.to_string()),
        SettingsField::AudioMicroFade => settings.hardware.audio_default_micro_fade_us.to_string(),
        SettingsField::ExportOutputDir => format_path(settings.export_defaults.output_dir.as_ref()),
        SettingsField::ExportTargetLufs => {
            format_optional_f32(settings.export_defaults.target_lufs)
        }
        SettingsField::McpLoopbackPort => settings.mcp.loopback_port.to_string(),
        SettingsField::EffectFavoriteInput
        | SettingsField::KeymapSearch
        | SettingsField::KeymapAction
        | SettingsField::KeymapChord => return None,
    };
    Some(value)
}

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generates a per-session bearer token held exclusively in memory.
#[must_use]
pub fn fresh_mcp_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos() as u64);
    let counter = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut a = nanos ^ (u64::from(std::process::id()) << 32) ^ counter.rotate_left(17);
    let mut b = a.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let splitmix = |mut value: u64| {
        value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    };
    a = splitmix(a);
    b = splitmix(b ^ a);
    format!("kf_{a:016x}{b:016x}")
}

/// Maps core scrub preview scale into the renderer's preview scale enum.
#[must_use]
pub fn render_scrub_scale(scale: PreviewScale) -> kerframe_render::PreviewScale {
    match scale {
        PreviewScale::Full => kerframe_render::PreviewScale::Full,
        PreviewScale::Half => kerframe_render::PreviewScale::Half,
        PreviewScale::Quarter => kerframe_render::PreviewScale::Quarter,
        PreviewScale::Eighth => kerframe_render::PreviewScale::Eighth,
    }
}

/// Renders the complete modal card for the current tab and grouped state.
#[must_use]
pub fn view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a crate::theme::ThemeTokens,
    window_size: iced::Size,
) -> iced::Element<'a, SettingsMessage> {
    let tab_content = tabs::tab_content(state, tokens);
    layout::modal_shell(state, tokens, window_size, tab_content)
}
