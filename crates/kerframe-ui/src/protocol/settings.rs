//! Settings modal message contract and shared field identifiers.

use kerframe_audio::AudioHostInfo;
use kerframe_core::{
    AutoProxyPolicy, CachePurgeReport, CacheScope, ColorSpace, EncoderInfo, EncoderSpeed,
    ExportPreset, HwDecodePolicy, KeymapLayout, MatchFirstClipPolicy, McpTransport, PreviewScale,
    ProxyCodec, ProxyScale, SessionLimit, StartupBehavior, ThreadLimit, WaveformStyle,
};
use kerframe_media::CacheUsageSnapshot;
use std::path::PathBuf;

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
    Search(String),
    FocusSearch,
    Escape,
    Dropdown(bool),
    Selected(Box<SettingsMessage>),
    OpenFile,
    RevertGpu,
    Dimensions(Option<(u32, u32)>),
    Fps(Option<(i64, i64)>),
    ClearFavorites,
    Record(String),
    HoverEncoder(Option<String>),
    ToggleShortcutSearch,
    RefreshCache,
    LoadingFrame,
    CopySummary,
    ClearCopyNotice(std::time::Instant),
    SystemSummary(String),
    FileOpened(Result<(), String>),
    FontNames(Vec<(String, bool)>),

    Close,
    SelectTab(SettingsTab),
    ResetTab,
    TextChanged(SettingsField, String),
    CommitMcpPort(String),
    SetMatchFirstClip(MatchFirstClipPolicy),
    SetStartup(StartupBehavior),
    SetColorSpace(ColorSpace),
    SetTheme(String),
    SetLockViewportNeutral(bool),
    SetShowTimelineThumbnails(bool),
    SetShowClipBadges(bool),
    SetToastPosition(kerframe_core::ToastPosition),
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
