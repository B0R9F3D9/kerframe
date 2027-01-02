//! Export modal capability validation and encoder selection.

use super::parse::{codec_canonical, profile_visible};
use kerframe_core::Project;
use kerframe_core::export::is_422_profile;
use kerframe_core::export::{
    EncoderInfo, EncoderKind, EncoderSelection, ExportPixelFormat, RateControlKind,
};

use super::types::{ExportField, ExportModalState};

impl ExportModalState {
    pub(crate) fn output_parts(&self) -> (&str, &str) {
        let path = &self.config.output_path;
        match path.rfind(std::path::is_separator) {
            Some(index) => path.split_at(index + 1),
            None => ("", path),
        }
    }

    pub(crate) fn validate(
        &self,
        project: &Project,
        encoders: &[EncoderInfo],
    ) -> Result<(), String> {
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

    pub(crate) fn missing_encoder_error(&self, encoders: &[EncoderInfo]) -> String {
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
            .min_by_key(|info| {
                let formats = &info.capabilities.supported_pixel_formats;
                (
                    !formats.is_empty() && !formats.contains(&self.config.pixel_format),
                    info.kind == EncoderKind::Software,
                    info.id == "libopenh264",
                )
            })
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
                let is_422 = self.config.pixel_format == ExportPixelFormat::Yuv422p10le;
                is_422 == is_422_profile(profile.as_str())
                    && profile_visible(profile, &info.id, codec, ten_bit, self.config.export_alpha)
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
}
