//! Export modal message handling and form mutations.

use super::parse::{
    codec_canonical, format_fps, parse_f32, parse_optional_u32, parse_positive_u32,
};
use crate::protocol::export_presets::sanitize_template_name;
use kerframe_core::Project;
use kerframe_core::export::{
    EncoderInfo, EncoderSelection, ExportContainer, ExportPixelFormat, ExportPreset,
    KeyframeInterval, RateControl, RateControlKind,
};
use std::path::PathBuf;

use super::types::{ExportModalAction, ExportModalState};
use crate::protocol::ExportModalMessage;
impl ExportModalState {
    pub(crate) fn apply_builtin_preset(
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

    pub(crate) fn select_template(
        &mut self,
        name: &str,
        project: &Project,
        encoders: &[EncoderInfo],
    ) {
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

    pub(crate) fn set_container(&mut self, container: ExportContainer, encoders: &[EncoderInfo]) {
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

    pub(crate) fn set_codec(&mut self, codec: &str, encoders: &[EncoderInfo]) {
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

    pub(crate) fn set_rate_control_kind(&mut self, kind: RateControlKind) {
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

    pub(crate) fn set_bit_depth(&mut self, ten_bit: bool, encoders: &[EncoderInfo]) {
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

    pub(crate) fn update_capability_cleanup(&mut self, encoders: &[EncoderInfo]) {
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

    pub(crate) fn handle_template_message(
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
            | ExportModalMessage::Select422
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

    pub(crate) fn handle_preset_update(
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

    pub(crate) fn handle_path_update(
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

    pub(crate) fn handle_video_update(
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
            ExportModalMessage::Select422 => {
                self.config.pixel_format = ExportPixelFormat::Yuv422p10le;
                self.update_capability_cleanup(encoders);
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

    pub(crate) fn handle_audio_update(&mut self, message: ExportModalMessage) {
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
                            .unwrap_or(kerframe_core::export::DEFAULT_TARGET_LUFS),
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

    pub(crate) fn handle_advanced_update(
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
    sanitize_template_name(name)
}
