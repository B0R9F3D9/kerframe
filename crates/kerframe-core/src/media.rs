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

/// L3 disk-cache category (`MEDIA_AND_RENDER.md` 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum L3Category {
    AudioConform,
    Proxies,
    Thumbnails,
    RenderCache,
}

/// Cache level targeted by cache purge maintenance operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheScope {
    L1,
    L2,
    L3(L3Category),
    AllL3,
}

/// Result of a cache purge request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CachePurgeReport {
    pub freed_bytes: u64,
    pub evicted_entries: u64,
    pub deferred_entries: u64,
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

#[cfg(test)]
mod tests {
    use super::{CachePurgeReport, CacheScope, L3Category};

    #[test]
    fn cache_scope_and_purge_report_roundtrip() {
        for scope in [
            CacheScope::L1,
            CacheScope::L2,
            CacheScope::L3(L3Category::AudioConform),
            CacheScope::L3(L3Category::Thumbnails),
            CacheScope::AllL3,
        ] {
            let json = serde_json::to_string(&scope).unwrap();
            assert_eq!(serde_json::from_str::<CacheScope>(&json).unwrap(), scope);
        }
        let report = CachePurgeReport {
            freed_bytes: 4096,
            evicted_entries: 3,
            deferred_entries: 1,
        };
        let json = serde_json::to_string(&report).unwrap();
        assert_eq!(
            serde_json::from_str::<CachePurgeReport>(&json).unwrap(),
            report
        );
    }
}
