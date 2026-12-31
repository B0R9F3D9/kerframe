//! Export modal message contract.

use crate::protocol::export_presets::ExportTemplate;
use kerframe_core::export::{
    AudioCodec, EncoderSelection, EncoderSpeed, ExportContainer, ExportPreset, RateControlKind,
    ResampleQuality,
};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportTab {
    #[default]
    Video,
    Audio,
    File,
}

/// User interactions emitted by the export modal view.
#[expect(
    clippy::large_enum_variant,
    reason = "TemplateSaved carries a full ExportConfig template used once per save"
)]
#[derive(Clone, Debug, PartialEq)]
pub enum ExportModalMessage {
    Noop,
    Close,
    SelectPreset(ExportPreset),
    SelectCustom,
    SelectTemplate(String),
    CustomPresetName(String),
    SaveTemplate,
    DeleteTemplate,
    Dropdown(bool),
    TemplatesLoaded(Vec<ExportTemplate>),
    TemplateSaved(Result<ExportTemplate, String>),
    TemplateDeleted {
        path: PathBuf,
        result: Result<(), String>,
    },
    TabChanged(ExportTab),
    FileNameChanged(String),
    LocationChanged(PathBuf),
    OutputPathChanged(String),
    BrowseOutputPath,
    OutputPathPicked(Option<PathBuf>),
    ContainerChanged(ExportContainer),
    CodecChanged(String),
    EncoderChanged(EncoderSelection),
    WidthChanged(String),
    HeightChanged(String),
    FpsChanged(String),
    MatchProjectToggled(bool),
    BitDepthChanged(bool),
    Select422,
    RateControlKindChanged(RateControlKind),
    BitrateChanged(String),
    MaxBitrateChanged(String),
    CrfChanged(String),
    QpChanged(String),
    RangeWhole,
    RangeWorkArea,
    IncludeVideoToggled(bool),
    IncludeAudioToggled(bool),
    ExportAlphaToggled(bool),
    AudioCodecChanged(AudioCodec),
    AudioBitrateChanged(String),
    NormalizeLufsToggled(bool),
    LufsChanged(String),
    ChaptersToggled(bool),
    UseRenderCacheToggled(bool),
    ToggleAdvanced,
    ProfileChanged(String),
    LevelChanged(String),
    EncoderSpeedChanged(EncoderSpeed),
    ResampleQualityChanged(ResampleQuality),
    ProgressiveDownloadToggled(bool),
    KeyframeEnabledToggled(bool),
    KeyframeChanged(String),
    BFramesChanged(String),
    LookaheadChanged(String),
    AqChanged(String),
    EncoderOptionKeyChanged(usize, String),
    EncoderOptionValueChanged(usize, String),
    AddEncoderOption,
    RemoveEncoderOption(usize),
    CopyConfigJson,
    StartExport,
    CancelExport,
}
