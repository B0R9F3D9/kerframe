//! Deterministic offline stereo mixing of decoded planar PCM at the project sample rate.

#![forbid(unsafe_code)]

mod clock;
mod device_render;
mod fade;
mod fx;
mod live;
mod loudness;
mod meters;
mod mixer;
#[cfg(feature = "playback")]
mod playback;
mod project_source;
mod realtime;
mod resample;
mod source;
mod stretch;

use std::collections::TryReserveError;

use kerframe_core::{AssetId, ClipId, CoreError};
use thiserror::Error;

pub use clock::{ClockSeqlock, ClockSnapshot, ClockState, ShuttleRate};
pub use device_render::{DeviceRenderer, PlaybackSource, ProjectUpdate};
pub use kerframe_core::frames::AudioChunk;
pub use live::LiveAudioOverride;
pub use loudness::{
    LoudnessMeter, LoudnessReading, NormalizationOptions, NormalizedAudio, normalize_peak_gain,
};
pub use meters::PlaybackMeters;
pub use mixer::{OfflineMixer, PcmBlock};
#[cfg(feature = "playback")]
pub use playback::{
    AudioDeviceInfo, AudioHostInfo, AudioOutputConfig, DevicePlayback, PlaybackCommand,
    PlaybackError, PlaybackEvent, PlaybackEventEnvelope, PlaybackSync, enumerate_audio_outputs,
};
pub use project_source::ProjectPcmSource;
pub use realtime::{AudioDeviceReader, AudioDeviceWriter, DeviceTiming, device_audio_ring};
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
    #[error("loudness measurement failed: {0}")]
    Loudness(#[from] ebur128::Error),
    #[error("premaster PCM I/O failed: {0}")]
    PremasterIo(#[from] std::io::Error),
    #[error("audio preparation cancelled")]
    Cancelled,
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
