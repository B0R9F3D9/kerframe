//! Native probe, codec/encoder detection and isolated worker entry points.

pub mod codecs;
mod encoder_options;
pub mod encoders;
pub mod file;
pub mod native_codec;

pub use crate::contract::DEFAULT_IMAGE_SEQUENCE_FPS;
use crate::contract::MediaError;
pub use codecs::{
    CodecProbeIdentity, CodecProbeReport, CodecProbeTask, DecoderProbeInfo, decoder_candidate_ids,
    detect_decoder_candidate, preload_codec_cache, probe_decoders, spawn_codec_probe,
    spawn_codec_probe_with_refresh,
};
pub use encoders::{
    FfmpegRuntimeInfo, detect_encoder_candidate, detect_encoder_candidate_with_device,
    detect_encoders, detect_software_encoders, encoder_candidate_ids, encoder_capabilities,
    ffmpeg_runtime_info, probe_encoder_candidate, probe_encoders, probe_encoders_with_timeout,
};
pub use file::{
    ProbeOptions, ProbeResult, asset_from_probe, probe_file, probe_file_isolated,
    probe_file_with_options, probe_file_with_sequence_fps, probe_summary_by_path,
    probe_summary_by_path_cancellable,
};
pub use native_codec::configure_internal_worker_process;

impl crate::video::MediaEngine {
    /// Convenience wrapper around [`probe_file`].
    pub fn probe(&self, path: &std::path::Path) -> Result<ProbeResult, MediaError> {
        probe_file(path)
    }

    /// Convenience wrapper around [`detect_encoders`].
    pub fn detect_encoders(&self) -> Vec<kerframe_core::export::EncoderInfo> {
        detect_encoders()
    }
}
