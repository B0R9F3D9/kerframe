//! Video-only H.264 configurations for pre-FX playback and editing proxies.

use kerframe_core::Rational;
use kerframe_core::export::{
    EncoderInfo, EncoderKind, EncoderSelection, ExportConfig, KeyframeInterval, RateControl,
};

/// Encoding policy for opaque, SDR preview frames.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PreviewEncoding {
    Retime,
    AllIntra,
}

impl PreviewEncoding {
    /// Try each compatible configuration in order. An empty list requires original media.
    pub fn candidates(
        self,
        encoders: &[EncoderInfo],
        width: u32,
        height: u32,
        fps: Rational,
        has_alpha: bool,
    ) -> Vec<ExportConfig> {
        if has_alpha
            || !fps.is_valid()
            || width == 0
            || height == 0
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return Vec::new();
        }

        let mut results = Vec::new();
        for info in encoders
            .iter()
            .filter(|info| info.available && info.codec == "h264")
        {
            let hardware = info.kind == EncoderKind::Hardware;
            let x264 = info.id == "libx264";
            if !hardware && !x264 && info.id != "libopenh264" {
                continue;
            }

            let intra = self == Self::AllIntra || (!hardware && !x264);
            let mut config = ExportConfig {
                encoder_id: EncoderSelection::Specific(info.id.clone()),
                output_width: Some(width),
                output_height: Some(height),
                output_fps: Some(fps),
                keyframe_interval: KeyframeInterval::Frames(if intra {
                    1
                } else {
                    fps.frames_ceil(250_000).clamp(1, i64::from(u32::MAX)) as u32
                }),
                b_frames: info.capabilities.supports_b_frames.then_some(0),
                target_lufs: None,
                progressive_download: false,
                smart_cut: false,
                ..ExportConfig::default()
            };
            if x264 {
                config.preset = Some("ultrafast".into());
                config
                    .encoder_options
                    .insert("tune".into(), "fastdecode".into());
            } else if !hardware {
                config.rate_control = RateControl::Vbr {
                    target_kbps: 16_000,
                    max_kbps: None,
                };
            }
            if config.validate_against_encoder(info, width, height).is_ok() {
                results.push(((!hardware, !x264), config));
            }
        }
        results.sort_by_key(|(priority, _)| *priority);
        results.into_iter().map(|(_, config)| config).collect()
    }
}

#[cfg(test)]
mod tests {
    use kerframe_core::{CanvasSettings, Project};
    use kerframe_media::encoder_capabilities;

    use super::*;
    use crate::export::plan_export;

    #[test]
    fn retime_prefers_hardware_then_fastdecode_then_intra() -> Result<(), Box<dyn std::error::Error>>
    {
        let encoders = ["libopenh264", "libx264", "h264_nvenc"].map(|id| EncoderInfo {
            id: id.into(),
            codec: "h264".into(),
            kind: if id == "h264_nvenc" {
                EncoderKind::Hardware
            } else {
                EncoderKind::Software
            },
            available: true,
            reason: None,
            measured_ms: None,
            capabilities: encoder_capabilities(id).unwrap_or_default(),
        });
        let fps = Rational::new(30, 1);
        let candidates =
            |policy: PreviewEncoding, alpha| policy.candidates(&encoders, 640, 360, fps, alpha);

        let mut configs = candidates(PreviewEncoding::Retime, false);
        assert_eq!(configs.len(), 3);
        configs[1].output_path = "preview.mp4".into();
        let project = Project::new(CanvasSettings::default());
        let video = plan_export(&project, &configs[1])?
            .video
            .ok_or("no video")?;

        assert_eq!(
            configs[0].encoder_id,
            EncoderSelection::Specific("h264_nvenc".into())
        );
        assert_eq!(video.encoder, "libx264");
        assert_eq!(video.internal_options["g"], "8");
        assert_eq!(video.internal_options["bf"], "0");
        assert_eq!(video.internal_options["preset"], "ultrafast");
        assert_eq!(video.user_options["tune"], "fastdecode");
        assert!(!configs[1].include_audio);
        assert_eq!(configs[2].keyframe_interval, KeyframeInterval::Frames(1));
        assert!(candidates(PreviewEncoding::Retime, true).is_empty());
        assert!(
            candidates(PreviewEncoding::AllIntra, false)
                .iter()
                .all(|c| c.keyframe_interval == KeyframeInterval::Frames(1))
        );
        Ok(())
    }
}
