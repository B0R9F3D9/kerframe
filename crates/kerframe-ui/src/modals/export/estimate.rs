//! Export duration, size estimate and byte formatting.

use kerframe_core::export::RateControl;
use kerframe_core::{Project, TimeUs};

use super::parse::timeline_duration_us;
use super::state::ExportModalState;

impl ExportModalState {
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
