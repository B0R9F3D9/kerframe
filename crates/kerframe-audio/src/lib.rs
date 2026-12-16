//! Deterministic offline stereo mixing of decoded planar PCM at the project sample rate.

#![forbid(unsafe_code)]

mod mixer;
mod resample;
mod source;

use std::collections::TryReserveError;

use kerframe_core::{AssetId, ClipId, CoreError};
use thiserror::Error;

pub use kerframe_core::AudioChunk;
pub use mixer::{OfflineMixer, PcmBlock};
pub use source::AudioSourceProvider;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error(transparent)]
    Project(#[from] CoreError),
    #[error("audio asset {0} is offline")]
    AssetOffline(AssetId),
    #[error("audio source failed: {0}")]
    Source(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("clip {clip_id}: {feature} is not supported by the offline mixer")]
    Unsupported {
        clip_id: ClipId,
        feature: &'static str,
    },
    #[error("invalid PCM: {0}")]
    InvalidPcm(&'static str),
    #[error("audio frame count does not fit in memory")]
    SizeOverflow,
    #[error("cannot allocate PCM: {0}")]
    Allocation(#[from] TryReserveError),
    #[error("cannot mix {channels} channels without a known channel layout")]
    UnsupportedChannelLayout { channels: u16 },
    #[error("offline mix output planes must have equal length")]
    UnequalOutputPlanes,
    #[error("invalid offline mix range: expected 0 <= start <= end")]
    InvalidRange,
    #[error("unsupported offline resampling rates: {source_rate} Hz to {target_rate} Hz")]
    ResampleRates { source_rate: u32, target_rate: u32 },
    #[error("cannot create audio resampler: {0}")]
    ResamplerConstruction(#[from] rubato::ResamplerConstructionError),
    #[error("audio resampling failed: {0}")]
    Resampling(#[from] rubato::ResampleError),
    #[error("cannot continue a mixer after a rendering error")]
    MixerFailed,
}

const STEREO_CHANNELS: usize = 2;

fn silent_samples(len: usize) -> Result<Vec<f32>, AudioError> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(len)?;
    buffer.resize(len, 0.0);
    Ok(buffer)
}

fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}
