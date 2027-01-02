//! Mutable export modal form state synchronized with `ExportConfig`.

pub use super::types::{BUILTIN_PRESETS, ExportField, ExportModalAction, ExportModalState};

use super::parse::{
    default_output_path, format_fps, parse_f32, parse_fps, parse_optional_u8, parse_optional_u16,
    parse_optional_u32, parse_positive_u32, project_has_audio,
};

use std::collections::BTreeMap;
use std::path::Path;

use kerframe_core::Project;
use kerframe_core::export::{
    EncoderInfo, ExportConfig, ExportContainer, ExportStage, ExportStatus, KeyframeInterval,
    RateControl, RateControlKind,
};
use kerframe_core::settings::ExportDefaults;

pub use crate::protocol::export::{ExportModalMessage, ExportTab};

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
            .map_or_else(
                || project.timeline_duration_us(),
                |(start, end)| end - start,
            )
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

    pub(crate) fn sync_text_from_config(&mut self, project: &Project) {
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
        self.keyframe_text = match self.config.keyframe_interval {
            KeyframeInterval::Frames(frames) => frames.to_string(),
            KeyframeInterval::Auto => String::new(),
        };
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

    pub(crate) fn sync_options_from_rows(&mut self) {
        let mut options = BTreeMap::new();
        for (key, value) in &self.encoder_options_rows {
            let key = key.trim();
            if !key.is_empty() {
                options.insert(key.to_owned(), value.clone());
            }
        }
        self.config.encoder_options = options;
    }

    pub(crate) fn parse_form(&mut self, encoders: &[EncoderInfo]) -> Result<(), String> {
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
}

impl ExportModalState {
    pub fn refresh_validation(&mut self, project: &Project, encoders: &[EncoderInfo]) {
        if let Err(error) = self.parse_form(encoders) {
            self.validation_error = Some(error);
            return;
        }
        self.validation_error = self.validate(project, encoders).err();
    }
}
