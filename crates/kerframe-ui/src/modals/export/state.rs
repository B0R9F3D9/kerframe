//! Mutable export modal form state synchronized with `ExportConfig`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kerframe_core::{
    AudioCodec, EncoderInfo, EncoderKind, EncoderSelection, EncoderSpeed, ExportConfig,
    ExportContainer, ExportDefaults, ExportPixelFormat, ExportPreset, ExportStage, ExportStatus,
    KeyframeInterval, Project, RateControl, RateControlKind, Rational, ResampleQuality, TimeUs,
    TrackKind,
};

use super::presets::ExportTemplate;

/// Built-in export presets.
pub const BUILTIN_PRESETS: [(ExportPreset, &str); 4] = [
    (ExportPreset::YouTube1080p60, "YouTube 1080p60"),
    (ExportPreset::YouTube4k60, "YouTube 4K60"),
    (ExportPreset::Discord10Mb, "Discord 10 MB"),
    (ExportPreset::Master10Bit, "Master 10-bit"),
];

/// Capability-gated field used by UI tooltips and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportField {
    BitDepth10,
    RateControl(RateControlKind),
    ExportAlpha,
    BFrames,
    Lookahead,
    AqStrength,
}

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

/// Side effect requested by a modal interaction; `App` executes disk/UI tasks.
#[derive(Clone, Debug, PartialEq)]
pub enum ExportModalAction {
    None,
    Close,
    StartExport(ExportConfig),
    CancelExport,
    CopyConfigJson(String),
    BrowseOutputPath { directory: PathBuf },
    LoadTemplates,
    SaveTemplate { name: String, config: ExportConfig },
    DeleteTemplate { path: PathBuf },
}

/// Form state for the export modal; never persisted in `Project`.
#[derive(Clone, Debug)]
pub struct ExportModalState {
    pub config: ExportConfig,
    pub active_tab: ExportTab,
    pub active_preset: Option<ExportPreset>,
    pub selected_template: Option<String>,
    pub templates: Vec<ExportTemplate>,
    pub template_notice: Option<String>,
    pub dropdown_open: bool,
    pub menu_epoch: u32,
    pub advanced_open: bool,
    pub match_project: bool,
    pub width_text: String,
    pub height_text: String,
    pub fps_text: String,
    pub bitrate_text: String,
    pub max_bitrate_text: String,
    pub crf_text: String,
    pub qp_text: String,
    pub audio_bitrate_text: String,
    pub lufs_text: String,
    pub keyframe_text: String,
    pub b_frames_text: String,
    pub lookahead_text: String,
    pub aq_text: String,
    pub custom_preset_name: String,
    pub encoder_options_rows: Vec<(String, String)>,
    pub validation_error: Option<String>,
    pub active_status: Option<ExportStatus>,
    pub start_pending: bool,
}

fn timeline_duration_us(project: &Project) -> TimeUs {
    project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .map(|clip| clip.timeline_end())
        .max()
        .unwrap_or(0)
        .max(0)
}

fn project_has_audio(project: &Project) -> bool {
    project
        .timeline
        .tracks
        .iter()
        .any(|track| track.kind == TrackKind::Audio && !track.clips.is_empty())
}

fn default_output_path(directory: Option<&Path>, container: ExportContainer) -> String {
    let file = format!("export.{}", container.extension());
    directory
        .filter(|dir| !dir.as_os_str().is_empty())
        .map_or(file.clone(), |dir| {
            dir.join(file).to_string_lossy().into_owned()
        })
}

fn format_fps(fps: Rational) -> String {
    if fps.den == 1 {
        fps.num.to_string()
    } else {
        format!("{}/{}", fps.num, fps.den)
    }
}

fn parse_fps(text: &str) -> Result<Rational, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("FPS is required".to_owned());
    }
    if let Some((num, den)) = trimmed.split_once('/') {
        let num = num
            .trim()
            .parse::<i64>()
            .map_err(|_| "FPS numerator must be an integer".to_owned())?;
        let den = den
            .trim()
            .parse::<i64>()
            .map_err(|_| "FPS denominator must be an integer".to_owned())?;
        let rate = Rational::new(num, den);
        if !rate.is_valid() {
            return Err("FPS must be a positive rational".to_owned());
        }
        return Ok(rate);
    }
    let value = trimmed
        .parse::<f64>()
        .map_err(|_| "FPS must be a number or num/den".to_owned())?;
    if !value.is_finite() || value <= 0.0 {
        return Err("FPS must be positive".to_owned());
    }
    if (value - value.round()).abs() < 1e-6 {
        return Ok(Rational::new(value.round() as i64, 1));
    }
    let scaled = (value * 1000.0).round() as i64;
    let rate = Rational::new(scaled, 1000);
    if !rate.is_valid() {
        return Err("FPS must be a positive rational".to_owned());
    }
    Ok(rate)
}

fn parse_positive_u32(text: &str, label: &str) -> Result<u32, String> {
    let value = text
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("{label} must be a non-negative integer"))?;
    if value == 0 {
        return Err(format!("{label} must be positive"));
    }
    Ok(value)
}

fn parse_optional_u32(text: &str, label: &str) -> Result<Option<u32>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    parse_positive_u32(text, label).map(Some)
}

fn parse_f32(text: &str, label: &str) -> Result<f32, String> {
    let value = text
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("{label} must be a number"))?;
    if !value.is_finite() {
        return Err(format!("{label} must be finite"));
    }
    Ok(value)
}

fn parse_optional_u8(text: &str, label: &str) -> Result<Option<u8>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    text.trim()
        .parse::<u8>()
        .map(Some)
        .map_err(|_| format!("{label} must be within 0..=255"))
}

fn parse_optional_u16(text: &str, label: &str) -> Result<Option<u16>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    text.trim()
        .parse::<u16>()
        .map(Some)
        .map_err(|_| format!("{label} must be within 0..=65535"))
}

fn codec_canonical(codec: &str) -> &str {
    match codec.trim().to_ascii_lowercase().as_str() {
        "h264" | "avc" | "h.264" => "h264",
        "hevc" | "h265" | "h.265" => "hevc",
        "av1" => "av1",
        "prores" => "prores",
        "dnxhr" => "dnxhr",
        "vp9" => "vp9",
        _ => "",
    }
}

fn profile_visible(
    profile: &str,
    encoder_id: &str,
    codec: &str,
    ten_bit: bool,
    export_alpha: bool,
) -> bool {
    let lower = profile.trim().to_ascii_lowercase();
    if encoder_id.eq_ignore_ascii_case("prores_ks") && export_alpha && lower != "4444" {
        return false;
    }
    match codec {
        "hevc" => {
            if ten_bit {
                !matches!(lower.as_str(), "main" | "mainstillpicture")
            } else {
                lower != "main10"
            }
        }
        "h264" => {
            if ten_bit {
                !matches!(
                    lower.as_str(),
                    "baseline" | "constrained_baseline" | "main" | "high"
                )
            } else {
                lower != "high10"
            }
        }
        "vp9" => {
            if ten_bit {
                lower == "2"
            } else {
                lower == "0"
            }
        }
        _ => true,
    }
}

impl ExportModalState {
    /// Opens the modal prefilled from settings, project work area and encoder cache.
    #[must_use]
    pub fn open(
        project: &Project,
        project_dir: Option<&Path>,
        defaults: &ExportDefaults,
        encoders: &[EncoderInfo],
    ) -> Self {
        let preset = defaults.default_preset;
        let range = project.timeline.work_area;
        let duration = range
            .map_or_else(|| timeline_duration_us(project), |(start, end)| end - start)
            .max(1);
        let output_path = default_output_path(
            defaults.output_dir.as_deref().or(project_dir),
            ExportContainer::Mp4,
        );
        let include_audio = project_has_audio(project);
        let mut config = preset
            .build_config(output_path, duration, include_audio)
            .unwrap_or_else(|_| ExportConfig {
                output_path: default_output_path(
                    defaults.output_dir.as_deref().or(project_dir),
                    ExportContainer::Mp4,
                ),
                include_audio,
                export_preset: Some(preset),
                ..ExportConfig::default()
            });
        config.range = range;
        config.progressive_download = defaults.progressive_download;
        config.encoder_speed = defaults.encoder_speed;
        config.target_lufs = defaults.target_lufs;
        config.export_preset = Some(preset);
        config.export_alpha = false;
        config.chapters_from_markers = false;
        config.use_render_cache = false;
        config.smart_cut = true;

        let mut state = Self {
            config,
            active_tab: ExportTab::default(),
            active_preset: Some(preset),
            selected_template: None,
            templates: Vec::new(),
            template_notice: None,
            dropdown_open: false,
            menu_epoch: 0,
            advanced_open: false,
            match_project: false,
            width_text: String::new(),
            height_text: String::new(),
            fps_text: String::new(),
            bitrate_text: String::new(),
            max_bitrate_text: String::new(),
            crf_text: String::new(),
            qp_text: String::new(),
            audio_bitrate_text: String::new(),
            lufs_text: String::new(),
            keyframe_text: String::new(),
            b_frames_text: String::new(),
            lookahead_text: String::new(),
            aq_text: String::new(),
            custom_preset_name: String::new(),
            encoder_options_rows: Vec::new(),
            validation_error: None,
            active_status: None,
            start_pending: false,
        };
        state.sync_text_from_config(project);
        state.refresh_validation(project, encoders);
        state
    }

    fn sync_text_from_config(&mut self, project: &Project) {
        self.match_project = self.config.output_width.is_none()
            && self.config.output_height.is_none()
            && self.config.output_fps.is_none();
        let (width, height) = self
            .config
            .resolved_dimensions(project.canvas.width, project.canvas.height);
        self.width_text = width.to_string();
        self.height_text = height.to_string();
        self.fps_text = format_fps(self.config.resolved_fps(project.canvas.fps));
        self.bitrate_text = match &self.config.rate_control {
            RateControl::Cbr { bitrate_kbps } => bitrate_kbps.to_string(),
            RateControl::Vbr { target_kbps, .. } => target_kbps.to_string(),
            _ => "8000".to_owned(),
        };
        self.max_bitrate_text = match &self.config.rate_control {
            RateControl::Vbr {
                max_kbps: Some(max),
                ..
            } => max.to_string(),
            _ => String::new(),
        };
        self.crf_text = match &self.config.rate_control {
            RateControl::Crf { crf } => format!("{crf}"),
            _ => "18".to_owned(),
        };
        self.qp_text = match &self.config.rate_control {
            RateControl::Cqp { qp } => qp.to_string(),
            _ => "23".to_owned(),
        };
        self.audio_bitrate_text = self
            .config
            .audio_bitrate_kbps
            .unwrap_or_else(|| self.config.resolved_audio_bitrate_kbps())
            .to_string();
        self.lufs_text = self
            .config
            .target_lufs
            .map_or_else(|| "-14".to_owned(), |lufs| format!("{lufs}"));
        self.keyframe_text = self
            .config
            .keyframe_interval
            .frames()
            .map_or_else(String::new, |frames| frames.to_string());
        self.b_frames_text = self
            .config
            .b_frames
            .map_or_else(String::new, |value| value.to_string());
        self.lookahead_text = self
            .config
            .lookahead_frames
            .map_or_else(String::new, |value| value.to_string());
        self.aq_text = self
            .config
            .aq_strength
            .map_or_else(String::new, |value| value.to_string());
        self.encoder_options_rows = self
            .config
            .encoder_options
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
    }

    fn sync_options_from_rows(&mut self) {
        let mut options = BTreeMap::new();
        for (key, value) in &self.encoder_options_rows {
            let key = key.trim();
            if !key.is_empty() {
                options.insert(key.to_owned(), value.clone());
            }
        }
        self.config.encoder_options = options;
    }

    fn parse_form(&mut self, encoders: &[EncoderInfo]) -> Result<(), String> {
        if self.config.include_audio {
            self.config.audio_bitrate_kbps =
                parse_optional_u32(&self.audio_bitrate_text, "Audio bitrate")?;
            if self.config.target_lufs.is_some() {
                self.config.target_lufs = Some(parse_f32(&self.lufs_text, "Target LUFS")?);
            }
        }

        if !self.config.include_video {
            self.config.output_width = None;
            self.config.output_height = None;
            self.config.output_fps = None;
            return Ok(());
        }

        self.sync_options_from_rows();
        if self.match_project {
            self.config.output_width = None;
            self.config.output_height = None;
            self.config.output_fps = None;
        } else {
            let width = parse_positive_u32(&self.width_text, "Width")?;
            let height = parse_positive_u32(&self.height_text, "Height")?;
            if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
                return Err("Output width and height must be even".to_owned());
            }
            self.config.output_width = Some(width);
            self.config.output_height = Some(height);
            self.config.output_fps = Some(parse_fps(&self.fps_text)?);
        }
        self.config.rate_control = match self.config.rate_control.kind() {
            RateControlKind::Cbr => RateControl::Cbr {
                bitrate_kbps: parse_positive_u32(&self.bitrate_text, "Bitrate")?,
            },
            RateControlKind::Vbr => {
                let target_kbps = parse_positive_u32(&self.bitrate_text, "Target bitrate")?;
                let max_kbps = if self.target_only_vbr(encoders) {
                    None
                } else {
                    parse_optional_u32(&self.max_bitrate_text, "Max bitrate")?
                };
                if let Some(max) = max_kbps
                    && max < target_kbps
                {
                    return Err(format!(
                        "Max bitrate {max} must be >= target bitrate {target_kbps}"
                    ));
                }
                RateControl::Vbr {
                    target_kbps,
                    max_kbps,
                }
            }
            RateControlKind::Cqp => RateControl::Cqp {
                qp: self
                    .qp_text
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| "QP must be an integer".to_owned())?,
            },
            RateControlKind::Crf => RateControl::Crf {
                crf: parse_f32(&self.crf_text, "CRF")?,
            },
        };

        self.config.keyframe_interval = match self.config.keyframe_interval {
            KeyframeInterval::Auto => KeyframeInterval::Auto,
            KeyframeInterval::Frames(_) => KeyframeInterval::Frames(parse_positive_u32(
                &self.keyframe_text,
                "Keyframe interval",
            )?),
        };
        self.config.b_frames = parse_optional_u8(&self.b_frames_text, "B-frames")?;
        self.config.lookahead_frames =
            parse_optional_u16(&self.lookahead_text, "Lookahead frames")?;
        self.config.aq_strength = parse_optional_u8(&self.aq_text, "AQ strength")?;
        Ok(())
    }

    /// Re-parses numeric buffers and refreshes `validation_error`.
    pub fn refresh_validation(&mut self, project: &Project, encoders: &[EncoderInfo]) {
        if let Err(error) = self.parse_form(encoders) {
            self.validation_error = Some(error);
            return;
        }
        self.validation_error = self.validate(project, encoders).err();
    }

    pub(crate) fn output_parts(&self) -> (&str, &str) {
        let path = &self.config.output_path;
        match path.rfind(std::path::is_separator) {
            Some(index) => path.split_at(index + 1),
            None => ("", path),
        }
    }

    fn validate(&self, project: &Project, encoders: &[EncoderInfo]) -> Result<(), String> {
        self.config.validate().map_err(|error| error.to_string())?;
        if matches!(self.output_parts().1.trim(), "" | "." | "..") {
            return Err("File name is required".to_owned());
        }
        if self.config.include_video {
            let info = self
                .effective_encoder(encoders)
                .ok_or_else(|| self.missing_encoder_error(encoders))?;
            self.config
                .validate_against_encoder(info, project.canvas.width, project.canvas.height)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn missing_encoder_error(&self, encoders: &[EncoderInfo]) -> String {
        match &self.config.encoder_id {
            EncoderSelection::Specific(id) => format!("Encoder '{id}' is not available"),
            EncoderSelection::AutoHw => {
                if encoders.is_empty() {
                    "No encoder probe results are available yet".to_owned()
                } else {
                    format!("No available encoder for codec '{}'", self.config.codec)
                }
            }
        }
    }

    /// Effective encoder for display and capability checks.
    #[must_use]
    pub fn effective_encoder<'a>(&self, encoders: &'a [EncoderInfo]) -> Option<&'a EncoderInfo> {
        match &self.config.encoder_id {
            EncoderSelection::Specific(id) => encoders
                .iter()
                .find(|info| info.id.eq_ignore_ascii_case(id.trim())),
            EncoderSelection::AutoHw => self.auto_encoder(encoders),
        }
    }

    pub(crate) fn auto_encoder<'a>(&self, encoders: &'a [EncoderInfo]) -> Option<&'a EncoderInfo> {
        encoders
            .iter()
            .filter(|info| {
                info.available
                    && info.codec.eq_ignore_ascii_case(self.config.codec.trim())
                    && !info.id.ends_with("_vaapi")
            })
            .min_by_key(|info| info.kind == EncoderKind::Software)
    }

    pub(crate) fn target_only_vbr(&self, encoders: &[EncoderInfo]) -> bool {
        self.effective_encoder(encoders)
            .is_some_and(|info| info.id == "libsvtav1")
    }

    /// Selectable profile values for the active encoder, bit depth and alpha mode.
    #[must_use]
    pub fn profile_options(&self, encoders: &[EncoderInfo]) -> Vec<String> {
        let Some(info) = self.effective_encoder(encoders) else {
            return Vec::new();
        };
        let codec = codec_canonical(&self.config.codec);
        let ten_bit = self.config.pixel_format.is_10bit();
        info.capabilities
            .supported_profiles
            .iter()
            .filter(|profile| {
                profile_visible(profile, &info.id, codec, ten_bit, self.config.export_alpha)
            })
            .cloned()
            .collect()
    }

    /// Selectable level values exposed by the active encoder.
    #[must_use]
    pub fn level_options(&self, encoders: &[EncoderInfo]) -> Vec<String> {
        self.effective_encoder(encoders)
            .map(|info| info.capabilities.supported_levels.clone())
            .unwrap_or_default()
    }

    /// Non-empty tooltip reason when the profile selector is disabled.
    #[must_use]
    pub fn profile_disabled_reason(&self, encoders: &[EncoderInfo]) -> Option<String> {
        if !self.config.include_video {
            return Some("Video stream is disabled".to_owned());
        }
        let Some(info) = self.effective_encoder(encoders) else {
            return Some(self.missing_encoder_error(encoders));
        };
        if !info.available {
            return Some(format!(
                "{} is unavailable: {}",
                info.id,
                info.reason.as_deref().unwrap_or("unknown reason")
            ));
        }
        if !self.profile_options(encoders).is_empty() {
            return None;
        }
        if info.capabilities.supported_profiles.is_empty() {
            Some(format!("{} does not expose profile options", info.id))
        } else {
            Some(format!(
                "No {} profiles are available for this output",
                info.id
            ))
        }
    }

    /// Non-empty tooltip reason when the level selector is disabled.
    #[must_use]
    pub fn level_disabled_reason(&self, encoders: &[EncoderInfo]) -> Option<String> {
        if !self.config.include_video {
            return Some("Video stream is disabled".to_owned());
        }
        let Some(info) = self.effective_encoder(encoders) else {
            return Some(self.missing_encoder_error(encoders));
        };
        if !info.available {
            return Some(format!(
                "{} is unavailable: {}",
                info.id,
                info.reason.as_deref().unwrap_or("unknown reason")
            ));
        }
        if !self.level_options(encoders).is_empty() {
            return None;
        }
        Some(format!("{} does not expose level options", info.id))
    }

    #[must_use]
    pub fn is_10bit_allowed(&self, encoders: &[EncoderInfo]) -> bool {
        let Some(info) = self.effective_encoder(encoders) else {
            return false;
        };
        info.capabilities.supported_pixel_formats.is_empty()
            || info
                .capabilities
                .supported_pixel_formats
                .iter()
                .any(|format| format.is_10bit())
    }

    #[must_use]
    pub fn is_rate_control_allowed(&self, kind: RateControlKind, encoders: &[EncoderInfo]) -> bool {
        let Some(info) = self.effective_encoder(encoders) else {
            return false;
        };
        info.capabilities.supported_rate_controls.is_empty()
            || info.capabilities.supported_rate_controls.contains(&kind)
    }

    #[must_use]
    pub fn is_alpha_allowed(&self, encoders: &[EncoderInfo]) -> bool {
        let Some(info) = self.effective_encoder(encoders) else {
            return false;
        };
        let codec = codec_canonical(&self.config.codec);
        info.available
            && info.capabilities.supports_alpha
            && self.config.container.supports_alpha_codec(codec)
    }

    /// Non-empty tooltip reason when a field is disabled for the active encoder.
    #[must_use]
    pub fn disabled_reason(&self, field: ExportField, encoders: &[EncoderInfo]) -> Option<String> {
        if !self.config.include_video {
            return Some("Video stream is disabled".to_owned());
        }
        let Some(info) = self.effective_encoder(encoders) else {
            return Some(self.missing_encoder_error(encoders));
        };
        if !info.available {
            return Some(format!(
                "{} is unavailable: {}",
                info.id,
                info.reason.as_deref().unwrap_or("unknown reason")
            ));
        }
        match field {
            ExportField::BitDepth10 if !self.is_10bit_allowed(encoders) => {
                Some(format!("{} does not support 10-bit output", info.id))
            }
            ExportField::RateControl(kind) if !self.is_rate_control_allowed(kind, encoders) => {
                Some(format!(
                    "{} does not support {kind:?} rate control",
                    info.id
                ))
            }
            ExportField::ExportAlpha if !self.is_alpha_allowed(encoders) => {
                if info.capabilities.supports_alpha {
                    Some("Container/codec does not support alpha".to_owned())
                } else {
                    Some(format!("{} does not support alpha", info.id))
                }
            }
            ExportField::BFrames if !info.capabilities.supports_b_frames => {
                Some(format!("{} does not support B-frame override", info.id))
            }
            ExportField::Lookahead if !info.capabilities.supports_lookahead => {
                Some(format!("{} does not support lookahead override", info.id))
            }
            ExportField::AqStrength if !info.capabilities.supports_aq => {
                Some(format!("{} does not support AQ strength", info.id))
            }
            _ => None,
        }
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.start_pending
            || self.active_status.as_ref().is_some_and(|status| {
                matches!(
                    status.stage,
                    ExportStage::Preparing | ExportStage::Rendering | ExportStage::Finalizing
                )
            })
    }

    pub fn apply_status(&mut self, status: ExportStatus) {
        self.start_pending = false;
        self.active_status = Some(status);
    }

    /// Duration represented by the active range or the whole timeline.
    #[must_use]
    pub fn duration_us(&self, project: &Project) -> TimeUs {
        self.config.range.map_or_else(
            || timeline_duration_us(project),
            |(start, end)| (end - start).max(0),
        )
    }

    /// Estimated output size for CBR/VBR bitrates; `None` for CRF/CQP variable size.
    #[must_use]
    pub fn estimated_file_size_bytes(&self, project: &Project) -> Option<u64> {
        let duration_us = self.duration_us(project);
        if duration_us <= 0 {
            return Some(0);
        }
        let video_kbps = if self.config.include_video {
            match self.config.rate_control {
                RateControl::Cbr { bitrate_kbps } => u64::from(bitrate_kbps),
                RateControl::Vbr { target_kbps, .. } => u64::from(target_kbps),
                RateControl::Cqp { .. } | RateControl::Crf { .. } => return None,
            }
        } else {
            0
        };
        let audio_kbps = if self.config.include_audio {
            u64::from(self.config.resolved_audio_bitrate_kbps())
        } else {
            0
        };
        let total_bits = u128::from(video_kbps + audio_kbps)
            .saturating_mul(1000)
            .saturating_mul(duration_us as u128);
        Some((total_bits / 8_000_000).min(u128::from(u64::MAX)) as u64)
    }

    #[must_use]
    pub fn estimated_file_size_label(&self, project: &Project) -> String {
        if let Some(bytes) = self.estimated_file_size_bytes(project) {
            return format!("~{}", format_bytes(bytes));
        }
        match self.config.rate_control {
            RateControl::Crf { .. } => "~Variable (CRF)".to_owned(),
            RateControl::Cqp { .. } => "~Variable (CQP)".to_owned(),
            _ => "~Variable".to_owned(),
        }
    }

    fn apply_builtin_preset(
        &mut self,
        preset: ExportPreset,
        project: &Project,
        encoders: &[EncoderInfo],
    ) {
        let duration = self.duration_us(project).max(1);
        let output_path = self.config.output_path.clone();
        let container = self.config.container;
        let range = self.config.range;
        let include_audio = self.config.include_audio;
        let target_lufs = self.config.target_lufs;
        let progressive = self.config.progressive_download;
        let chapters = self.config.chapters_from_markers;
        let render_cache = self.config.use_render_cache;
        let Ok(mut config) = preset.build_config(output_path, duration, include_audio) else {
            self.validation_error = Some("Preset cannot be built for this duration".to_owned());
            return;
        };
        config.container = container;
        config.range = range;
        config.include_audio = include_audio;
        config.target_lufs = target_lufs;
        config.progressive_download = progressive;
        config.chapters_from_markers = chapters;
        config.use_render_cache = render_cache;
        config.export_preset = Some(preset);
        self.config = config;
        self.active_preset = Some(preset);
        self.selected_template = None;
        self.template_notice = None;
        self.sync_text_from_config(project);
        self.update_capability_cleanup(encoders);
        self.refresh_validation(project, encoders);
    }

    fn select_template(&mut self, name: &str, project: &Project, encoders: &[EncoderInfo]) {
        let Some(template) = self
            .templates
            .iter()
            .find(|template| template.name == name)
            .cloned()
        else {
            return;
        };
        self.config = template.config;
        self.active_preset = self.config.export_preset;
        self.selected_template = Some(template.name);
        self.template_notice = None;
        self.sync_text_from_config(project);
        self.update_capability_cleanup(encoders);
        self.refresh_validation(project, encoders);
    }

    fn set_container(&mut self, container: ExportContainer, encoders: &[EncoderInfo]) {
        let old = self.config.container;
        if old == container {
            return;
        }
        if !self.output_parts().1.is_empty() {
            let mut path = PathBuf::from(&self.config.output_path);
            let matches_old = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case(old.extension()));
            let missing_extension = path.extension().is_none();
            if matches_old || missing_extension {
                path.set_extension(container.extension());
                self.config.output_path = path.to_string_lossy().into_owned();
            }
        }
        self.config.container = container;
        self.config.audio_codec = None;
        let audio_codec = container.default_audio_codec();
        self.audio_bitrate_text = self.config.audio_bitrate_kbps.map_or_else(
            || audio_codec.default_bitrate_kbps().to_string(),
            |v| v.to_string(),
        );

        if !container.supports_video_codec(codec_canonical(&self.config.codec)) {
            let codec = if container == ExportContainer::Webm {
                "vp9"
            } else {
                "h264"
            };
            self.set_codec(codec, encoders);
        }
        self.update_capability_cleanup(encoders);
    }

    fn set_codec(&mut self, codec: &str, encoders: &[EncoderInfo]) {
        if self.config.codec != codec {
            self.config.profile = None;
            self.config.level = None;
        }
        self.config.codec = codec.to_owned();

        if let EncoderSelection::Specific(id) = &self.config.encoder_id
            && !encoders.iter().any(|info| {
                info.id.eq_ignore_ascii_case(id) && info.codec.eq_ignore_ascii_case(codec)
            })
        {
            self.config.encoder_id = EncoderSelection::AutoHw;
        }
    }

    fn set_rate_control_kind(&mut self, kind: RateControlKind) {
        let bitrate = parse_positive_u32(&self.bitrate_text, "Bitrate")
            .ok()
            .filter(|value| *value > 0)
            .unwrap_or(8_000);
        let max = parse_optional_u32(&self.max_bitrate_text, "Max bitrate")
            .ok()
            .flatten();
        let crf = parse_f32(&self.crf_text, "CRF")
            .ok()
            .filter(|value| *value >= 0.0)
            .unwrap_or(18.0);
        let qp = parse_positive_u32(&self.qp_text, "QP").unwrap_or(23);
        self.config.rate_control = match kind {
            RateControlKind::Cbr => RateControl::Cbr {
                bitrate_kbps: bitrate,
            },
            RateControlKind::Vbr => RateControl::Vbr {
                target_kbps: bitrate,
                max_kbps: max,
            },
            RateControlKind::Cqp => RateControl::Cqp { qp: qp.min(63) },
            RateControlKind::Crf => RateControl::Crf { crf },
        };
    }

    fn set_bit_depth(&mut self, ten_bit: bool, encoders: &[EncoderInfo]) {
        let formats = self
            .effective_encoder(encoders)
            .map(|info| info.capabilities.supported_pixel_formats.clone())
            .unwrap_or_default();
        self.config.pixel_format = if ten_bit {
            if formats.is_empty() || formats.contains(&ExportPixelFormat::Yuv420p10le) {
                ExportPixelFormat::Yuv420p10le
            } else {
                ExportPixelFormat::P010le
            }
        } else if formats.is_empty() || formats.contains(&ExportPixelFormat::Yuv420p) {
            ExportPixelFormat::Yuv420p
        } else {
            ExportPixelFormat::Nv12
        };
    }

    fn update_capability_cleanup(&mut self, encoders: &[EncoderInfo]) {
        let container = self.config.container;
        self.config.chapters_from_markers &= container.supports_chapters();
        self.config.progressive_download &=
            matches!(container, ExportContainer::Mp4 | ExportContainer::Mov);
        self.config.export_alpha &= self.is_alpha_allowed(encoders);

        let Some(info) = self.effective_encoder(encoders) else {
            return;
        };
        let caps = &info.capabilities;

        if !caps.supported_pixel_formats.is_empty()
            && !caps
                .supported_pixel_formats
                .contains(&self.config.pixel_format)
        {
            let ten_bit = self.config.pixel_format.is_10bit() && self.is_10bit_allowed(encoders);
            self.set_bit_depth(ten_bit, encoders);
        }

        if let Some(&first) = caps.supported_rate_controls.first()
            && !caps
                .supported_rate_controls
                .contains(&self.config.rate_control.kind())
        {
            self.set_rate_control_kind(first);
        }

        if !caps.supports_b_frames {
            self.config.b_frames = None;
            self.b_frames_text.clear();
        }
        if !caps.supports_lookahead {
            self.config.lookahead_frames = None;
            self.lookahead_text.clear();
        }
        if !caps.supports_aq {
            self.config.aq_strength = None;
            self.aq_text.clear();
        }
        if self.config.include_video {
            let profiles = self.profile_options(encoders);
            if let Some(profile) = self.config.profile.clone() {
                self.config.profile = profiles
                    .iter()
                    .find(|allowed| allowed.eq_ignore_ascii_case(profile.trim()))
                    .cloned();
            }
            let levels = self.level_options(encoders);
            if let Some(level) = self.config.level.clone() {
                self.config.level = levels
                    .iter()
                    .find(|allowed| allowed.eq_ignore_ascii_case(level.trim()))
                    .cloned();
            }
        }
    }

    fn handle_template_message(
        &mut self,
        message: ExportModalMessage,
    ) -> Option<ExportModalAction> {
        match message {
            ExportModalMessage::TemplatesLoaded(templates) => {
                self.templates = templates;
                if let Some(selected) = self.selected_template.clone()
                    && !self.templates.iter().any(|t| t.name == selected)
                {
                    self.selected_template = None;
                }
                Some(ExportModalAction::None)
            }
            ExportModalMessage::TemplateSaved(result) => {
                match result {
                    Ok(template) => {
                        self.template_notice = Some(format!("Saved '{}'", template.name));
                        self.templates.retain(|t| t.name != template.name);
                        self.templates.push(template.clone());
                        self.templates.sort_by(|a, b| a.name.cmp(&b.name));
                        self.selected_template = Some(template.name);
                    }
                    Err(error) => {
                        self.template_notice = Some(error);
                    }
                }
                Some(ExportModalAction::None)
            }
            ExportModalMessage::TemplateDeleted { path, result } => {
                match result {
                    Ok(()) => {
                        self.templates.retain(|t| t.path != path);
                        if self.selected_template.as_ref().is_some_and(|name| {
                            !self.templates.iter().any(|template| &template.name == name)
                        }) {
                            self.selected_template = None;
                        }
                        self.template_notice = Some("Template deleted".to_owned());
                    }
                    Err(error) => self.template_notice = Some(error),
                }
                Some(ExportModalAction::None)
            }
            _ => None,
        }
    }

    /// Closes an open dropdown before the modal itself handles Escape.
    pub(crate) fn dismiss_dropdown(&mut self) -> bool {
        if !self.dropdown_open {
            return false;
        }
        self.dropdown_open = false;
        self.menu_epoch = self.menu_epoch.wrapping_add(1);
        true
    }

    /// Applies a view message and returns any side effect for `App`.
    pub fn update(
        &mut self,
        message: ExportModalMessage,
        project: &Project,
        encoders: &[EncoderInfo],
    ) -> ExportModalAction {
        if let ExportModalMessage::Dropdown(open) = &message {
            self.dropdown_open = *open;
            return ExportModalAction::None;
        }
        self.dropdown_open = false;
        if let Some(action) = self.handle_template_message(message.clone()) {
            return action;
        }
        let editing_path = matches!(
            message,
            ExportModalMessage::FileNameChanged(_)
                | ExportModalMessage::LocationChanged(_)
                | ExportModalMessage::OutputPathChanged(_)
        );
        match message {
            ExportModalMessage::Noop => return ExportModalAction::None,
            ExportModalMessage::Close => return ExportModalAction::Close,
            message @ (ExportModalMessage::SelectCustom
            | ExportModalMessage::SelectPreset(_)
            | ExportModalMessage::SelectTemplate(_)
            | ExportModalMessage::CustomPresetName(_)
            | ExportModalMessage::SaveTemplate
            | ExportModalMessage::DeleteTemplate) => {
                if let Some(action) = self.handle_preset_update(message, project, encoders) {
                    return action;
                }
            }
            message @ (ExportModalMessage::OutputPathChanged(_)
            | ExportModalMessage::TabChanged(_)
            | ExportModalMessage::FileNameChanged(_)
            | ExportModalMessage::LocationChanged(_)
            | ExportModalMessage::BrowseOutputPath
            | ExportModalMessage::OutputPathPicked(_)
            | ExportModalMessage::ContainerChanged(_)
            | ExportModalMessage::CodecChanged(_)
            | ExportModalMessage::EncoderChanged(_)) => {
                if let Some(action) = self.handle_path_update(message, encoders) {
                    return action;
                }
            }
            message @ (ExportModalMessage::WidthChanged(_)
            | ExportModalMessage::HeightChanged(_)
            | ExportModalMessage::FpsChanged(_)
            | ExportModalMessage::MatchProjectToggled(_)
            | ExportModalMessage::BitDepthChanged(_)
            | ExportModalMessage::RateControlKindChanged(_)
            | ExportModalMessage::BitrateChanged(_)
            | ExportModalMessage::MaxBitrateChanged(_)
            | ExportModalMessage::CrfChanged(_)
            | ExportModalMessage::QpChanged(_)
            | ExportModalMessage::RangeWhole
            | ExportModalMessage::RangeWorkArea
            | ExportModalMessage::IncludeVideoToggled(_)
            | ExportModalMessage::ExportAlphaToggled(_)) => {
                self.handle_video_update(message, project, encoders);
            }
            message @ (ExportModalMessage::IncludeAudioToggled(_)
            | ExportModalMessage::AudioCodecChanged(_)
            | ExportModalMessage::AudioBitrateChanged(_)
            | ExportModalMessage::NormalizeLufsToggled(_)
            | ExportModalMessage::LufsChanged(_)
            | ExportModalMessage::ChaptersToggled(_)
            | ExportModalMessage::UseRenderCacheToggled(_)) => {
                self.handle_audio_update(message);
            }
            message @ (ExportModalMessage::ToggleAdvanced
            | ExportModalMessage::ProfileChanged(_)
            | ExportModalMessage::LevelChanged(_)
            | ExportModalMessage::EncoderSpeedChanged(_)
            | ExportModalMessage::ResampleQualityChanged(_)
            | ExportModalMessage::ProgressiveDownloadToggled(_)
            | ExportModalMessage::KeyframeEnabledToggled(_)
            | ExportModalMessage::KeyframeChanged(_)
            | ExportModalMessage::BFramesChanged(_)
            | ExportModalMessage::LookaheadChanged(_)
            | ExportModalMessage::AqChanged(_)
            | ExportModalMessage::EncoderOptionKeyChanged(..)
            | ExportModalMessage::EncoderOptionValueChanged(..)
            | ExportModalMessage::AddEncoderOption
            | ExportModalMessage::RemoveEncoderOption(_)
            | ExportModalMessage::CopyConfigJson
            | ExportModalMessage::StartExport
            | ExportModalMessage::CancelExport
            | ExportModalMessage::TemplatesLoaded(_)
            | ExportModalMessage::TemplateSaved(_)
            | ExportModalMessage::TemplateDeleted { .. }) => {
                if let Some(action) = self.handle_advanced_update(message, project, encoders) {
                    return action;
                }
            }
            ExportModalMessage::Dropdown(_) => {}
        }
        if !editing_path {
            self.active_preset = None;
            self.config.export_preset = None;
        }
        self.refresh_validation(project, encoders);
        ExportModalAction::None
    }

    fn handle_preset_update(
        &mut self,
        message: ExportModalMessage,
        project: &Project,
        encoders: &[EncoderInfo],
    ) -> Option<ExportModalAction> {
        match message {
            ExportModalMessage::SelectCustom => {
                self.selected_template = None;
                self.template_notice = None;
                return None;
            }
            ExportModalMessage::SelectPreset(preset) => {
                self.apply_builtin_preset(preset, project, encoders);
                return Some(ExportModalAction::None);
            }
            ExportModalMessage::SelectTemplate(name) => {
                self.select_template(&name, project, encoders);
                return Some(ExportModalAction::None);
            }
            ExportModalMessage::CustomPresetName(name) => {
                self.custom_preset_name = name;
                return Some(ExportModalAction::None);
            }
            ExportModalMessage::SaveTemplate => {
                if sanitize_name(&self.custom_preset_name).is_none() {
                    self.validation_error = Some("Template name is required".to_owned());
                    return Some(ExportModalAction::None);
                }
                if let Err(error) = self.parse_form(encoders) {
                    self.validation_error = Some(error);
                    return Some(ExportModalAction::None);
                }
                return Some(ExportModalAction::SaveTemplate {
                    name: self.custom_preset_name.trim().to_owned(),
                    config: self.config.clone(),
                });
            }
            ExportModalMessage::DeleteTemplate => {
                let Some(name) = self.selected_template.clone() else {
                    return Some(ExportModalAction::None);
                };
                if let Some(template) = self.templates.iter().find(|t| t.name == name) {
                    return Some(ExportModalAction::DeleteTemplate {
                        path: template.path.clone(),
                    });
                }
                return Some(ExportModalAction::None);
            }
            _ => {}
        }
        None
    }

    fn handle_path_update(
        &mut self,
        message: ExportModalMessage,
        encoders: &[EncoderInfo],
    ) -> Option<ExportModalAction> {
        match message {
            ExportModalMessage::OutputPathChanged(path) => {
                self.config.output_path = path;
            }
            ExportModalMessage::TabChanged(tab) => {
                self.active_tab = tab;
                return Some(ExportModalAction::None);
            }
            ExportModalMessage::FileNameChanged(name) => {
                if name.contains(std::path::is_separator) {
                    return Some(ExportModalAction::None);
                }
                self.config.output_path = format!("{}{name}", self.output_parts().0);
            }
            ExportModalMessage::LocationChanged(directory) => {
                self.config.output_path = directory
                    .join(self.output_parts().1)
                    .to_string_lossy()
                    .into_owned();
            }
            ExportModalMessage::BrowseOutputPath => {
                return Some(ExportModalAction::BrowseOutputPath {
                    directory: self.output_parts().0.into(),
                });
            }
            ExportModalMessage::OutputPathPicked(Some(path)) => {
                self.config.output_path = path.to_string_lossy().into_owned();
                let inferred = ExportContainer::from_output_path(&self.config.output_path);
                if !self.config.output_path.trim().is_empty() {
                    self.set_container(inferred, encoders);
                }
            }
            ExportModalMessage::OutputPathPicked(None) => return Some(ExportModalAction::None),
            ExportModalMessage::ContainerChanged(container) => {
                self.set_container(container, encoders);
            }
            ExportModalMessage::CodecChanged(codec) => {
                self.set_codec(&codec, encoders);
                self.update_capability_cleanup(encoders);
            }
            ExportModalMessage::EncoderChanged(selection) => {
                self.config.encoder_id = selection;
                self.update_capability_cleanup(encoders);
            }
            _ => {}
        }
        None
    }

    fn handle_video_update(
        &mut self,
        message: ExportModalMessage,
        project: &Project,
        encoders: &[EncoderInfo],
    ) {
        match message {
            ExportModalMessage::WidthChanged(text) => {
                self.width_text = text;
            }
            ExportModalMessage::HeightChanged(text) => {
                self.height_text = text;
            }
            ExportModalMessage::FpsChanged(text) => {
                self.fps_text = text;
            }
            ExportModalMessage::MatchProjectToggled(match_project) => {
                self.match_project = match_project;
                if match_project {
                    self.width_text = project.canvas.width.to_string();
                    self.height_text = project.canvas.height.to_string();
                    self.fps_text = format_fps(project.canvas.fps);
                }
            }
            ExportModalMessage::BitDepthChanged(ten_bit) => {
                self.set_bit_depth(ten_bit, encoders);
                self.update_capability_cleanup(encoders);
            }
            ExportModalMessage::RateControlKindChanged(kind) => {
                self.set_rate_control_kind(kind);
            }
            ExportModalMessage::BitrateChanged(text) => {
                self.bitrate_text = text;
            }
            ExportModalMessage::MaxBitrateChanged(text) => {
                self.max_bitrate_text = text;
            }
            ExportModalMessage::CrfChanged(text) => {
                self.crf_text = text;
            }
            ExportModalMessage::QpChanged(text) => {
                self.qp_text = text;
            }
            ExportModalMessage::RangeWhole => {
                self.config.range = None;
            }
            ExportModalMessage::RangeWorkArea => {
                self.config.range = project.timeline.work_area;
            }
            ExportModalMessage::IncludeVideoToggled(enabled) => {
                self.config.include_video = enabled;
                if !enabled {
                    self.config.export_alpha = false;
                }
            }
            ExportModalMessage::ExportAlphaToggled(enabled) => {
                self.config.export_alpha = enabled;
                self.update_capability_cleanup(encoders);
            }
            _ => {}
        }
    }

    fn handle_audio_update(&mut self, message: ExportModalMessage) {
        match message {
            ExportModalMessage::IncludeAudioToggled(enabled) => {
                self.config.include_audio = enabled;
                if enabled {
                    self.audio_bitrate_text = self
                        .config
                        .audio_bitrate_kbps
                        .unwrap_or_else(|| {
                            self.config.resolved_audio_codec().default_bitrate_kbps()
                        })
                        .to_string();
                }
            }
            ExportModalMessage::AudioCodecChanged(codec) => {
                self.config.audio_codec = Some(codec);
                if self.config.audio_bitrate_kbps.is_none() {
                    self.audio_bitrate_text = codec.default_bitrate_kbps().to_string();
                }
            }
            ExportModalMessage::AudioBitrateChanged(text) => {
                self.audio_bitrate_text = text;
            }
            ExportModalMessage::NormalizeLufsToggled(enabled) => {
                self.config.target_lufs = if enabled {
                    Some(
                        parse_f32(&self.lufs_text, "Target LUFS")
                            .unwrap_or(kerframe_core::DEFAULT_TARGET_LUFS),
                    )
                } else {
                    None
                };
            }
            ExportModalMessage::LufsChanged(text) => {
                self.lufs_text = text;
            }
            ExportModalMessage::ChaptersToggled(enabled) => {
                self.config.chapters_from_markers = enabled;
            }
            ExportModalMessage::UseRenderCacheToggled(enabled) => {
                self.config.use_render_cache = enabled;
            }
            _ => {}
        }
    }

    fn handle_advanced_update(
        &mut self,
        message: ExportModalMessage,
        project: &Project,
        encoders: &[EncoderInfo],
    ) -> Option<ExportModalAction> {
        match message {
            ExportModalMessage::ToggleAdvanced => {
                self.advanced_open = !self.advanced_open;
                return Some(ExportModalAction::None);
            }
            ExportModalMessage::ProfileChanged(text) => {
                let trimmed = text.trim();
                self.config.profile = (!trimmed.is_empty()
                    && !trimmed.eq_ignore_ascii_case("auto"))
                .then(|| trimmed.to_owned());
            }
            ExportModalMessage::LevelChanged(text) => {
                let trimmed = text.trim();
                self.config.level = (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto"))
                    .then(|| trimmed.to_owned());
            }
            ExportModalMessage::EncoderSpeedChanged(speed) => {
                self.config.encoder_speed = speed;
            }
            ExportModalMessage::ResampleQualityChanged(quality) => {
                self.config.resample_quality = quality;
            }
            ExportModalMessage::ProgressiveDownloadToggled(enabled) => {
                self.config.progressive_download = enabled;
            }
            ExportModalMessage::KeyframeEnabledToggled(enabled) => {
                self.config.keyframe_interval = if enabled {
                    let frames = parse_positive_u32(&self.keyframe_text, "Keyframe interval")
                        .unwrap_or_else(|_| {
                            u32::try_from(project.canvas.fps.num.max(1)).unwrap_or(1)
                        });
                    if self.keyframe_text.trim().is_empty() {
                        self.keyframe_text = frames.to_string();
                    }
                    KeyframeInterval::Frames(frames)
                } else {
                    KeyframeInterval::Auto
                };
            }
            ExportModalMessage::KeyframeChanged(text) => {
                self.keyframe_text = text;
            }
            ExportModalMessage::BFramesChanged(text) => {
                self.b_frames_text = text;
            }
            ExportModalMessage::LookaheadChanged(text) => {
                self.lookahead_text = text;
            }
            ExportModalMessage::AqChanged(text) => {
                self.aq_text = text;
            }
            ExportModalMessage::EncoderOptionKeyChanged(index, key) => {
                if let Some(row) = self.encoder_options_rows.get_mut(index) {
                    row.0 = key;
                }
                self.sync_options_from_rows();
            }
            ExportModalMessage::EncoderOptionValueChanged(index, value) => {
                if let Some(row) = self.encoder_options_rows.get_mut(index) {
                    row.1 = value;
                }
                self.sync_options_from_rows();
            }
            ExportModalMessage::AddEncoderOption => {
                self.encoder_options_rows
                    .push((String::new(), String::new()));
            }
            ExportModalMessage::RemoveEncoderOption(index) => {
                if index < self.encoder_options_rows.len() {
                    self.encoder_options_rows.remove(index);
                }
                self.sync_options_from_rows();
            }
            ExportModalMessage::CopyConfigJson => {
                if let Err(error) = self.parse_form(encoders) {
                    self.validation_error = Some(error);
                    return Some(ExportModalAction::None);
                }
                match serde_json::to_string_pretty(&self.config) {
                    Ok(json) => return Some(ExportModalAction::CopyConfigJson(json)),
                    Err(error) => {
                        self.validation_error = Some(error.to_string());
                        return Some(ExportModalAction::None);
                    }
                }
            }
            ExportModalMessage::StartExport => {
                self.refresh_validation(project, encoders);
                if self.validation_error.is_some() || self.is_running() {
                    return Some(ExportModalAction::None);
                }
                self.start_pending = true;
                return Some(ExportModalAction::StartExport(self.config.clone()));
            }
            ExportModalMessage::CancelExport => return Some(ExportModalAction::CancelExport),
            _ => {}
        }
        None
    }
}

fn sanitize_name(name: &str) -> Option<String> {
    super::presets::sanitize_template_name(name)
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}
