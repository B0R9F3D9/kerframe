use std::path::PathBuf;

use kerframe_audio::{AudioError, AudioSourceProvider};
use kerframe_core::frames::AudioChunk;
use kerframe_core::{Asset, TimeUs, TrackId};

use kerframe_media::{MediaError, MixerAudioDecoder};

/// Offline source adapter using the media crate's bounded FFmpeg readers.
#[derive(Debug, Default)]
pub struct MediaAudioSource {
    project_dir: Option<PathBuf>,
    decoder: MixerAudioDecoder,
}

impl MediaAudioSource {
    pub fn new(project_dir: Option<PathBuf>) -> Self {
        Self {
            project_dir,
            decoder: MixerAudioDecoder::default(),
        }
    }
}

impl AudioSourceProvider for MediaAudioSource {
    fn decode(
        &mut self,
        lane: &TrackId,
        asset: &Asset,
        stream_index: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        self.decoder
            .decode_for_lane(
                lane,
                asset,
                self.project_dir.as_deref(),
                stream_index,
                start_us,
                duration_us,
            )
            .map_err(|error| match error {
                MediaError::AssetOffline(id) => AudioError::AssetOffline(id),
                error => AudioError::Source(Box::new(error)),
            })
    }
}
