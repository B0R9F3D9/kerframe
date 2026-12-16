//! Shared planar PCM and media-analysis DTOs: `AudioPeak` and `AudioPeaks` produced by the `.peaks` cache in
//! `kerframe-media` and consumed by the timeline UI and MCP `get_audio_peaks`.
//!
//! ```
//! use kerframe_core::{AssetId, AudioPeak, AudioPeaks};
//!
//! let peaks = AudioPeaks::new(
//!     AssetId::from("a1"),
//!     100,
//!     1_000_000,
//!     vec![AudioPeak { min: -0.5, max: 0.75 }],
//! );
//! assert_eq!(peaks.peaks.len(), 1);
//! ```
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::ids::AssetId;
use crate::time::TimeUs;

/// Decoded planar `f32` PCM block of one audio stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub sample_rate: u32,
    pub channels: u16,
    /// Contiguous channel planes; the total length is `channels * channel_stride`.
    pub samples: Arc<[f32]>,
    /// Number of frames per channel.
    pub channel_stride: usize,
    /// Requested chunk start timestamp in microseconds (normalized to the container timeline,
    /// clamped to `>= 0`). Returned samples are aligned to this timestamp.
    pub start_us: TimeUs,
}

impl AudioChunk {
    /// Returns the samples of one zero-based channel, or `None` if it is out of range.
    #[must_use]
    pub fn channel(&self, index: usize) -> Option<&[f32]> {
        if index >= usize::from(self.channels) {
            return None;
        }
        let start = index.checked_mul(self.channel_stride)?;
        self.samples
            .get(start..start.checked_add(self.channel_stride)?)
    }
}

/// Min/max amplitude of one waveform block.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AudioPeak {
    pub min: f32,
    pub max: f32,
}

/// Waveform peaks of an asset with a fixed `step_ms` resolution (`.peaks` cache DTO).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioPeaks {
    pub asset_id: AssetId,
    pub step_ms: u32,
    #[serde(default)]
    pub duration_us: TimeUs,
    #[serde(default)]
    pub peaks: Vec<AudioPeak>,
}

impl AudioPeaks {
    pub fn new(
        asset_id: AssetId,
        step_ms: u32,
        duration_us: TimeUs,
        peaks: Vec<AudioPeak>,
    ) -> Self {
        Self {
            asset_id,
            step_ms,
            duration_us,
            peaks,
        }
    }
}
