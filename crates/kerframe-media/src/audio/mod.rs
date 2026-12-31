//! Audio decoding, PCM conforming, peaks generation and streaming audio sessions.

pub mod conform;
pub mod decoder;
pub(crate) mod packet_spool;
pub mod peaks;
pub mod rms;
pub mod stream_audio;

pub use conform::{
    AudioConformCache, AudioPreparation, ConformEncoding, ConformedAudio, prepare_audio,
    spawn_audio_prepare,
};
pub use decoder::{AudioChunk, MixerAudioDecoder, decode_audio_chunk, decode_audio_chunk_in};
pub(crate) use decoder::{PcmFrame, decode_audio_chunk_in_with_stats, decode_audio_frames};
pub use peaks::{
    PEAKS_HEADER_SIZE, PEAKS_MAGIC, PEAKS_VERSION, PeakBlock, PeaksHeader, PeaksLevel,
    PeaksLevelRequest, block_samples, compute_peaks, compute_peaks_in, dequantize_peak_sample,
    load_or_compute_peaks, load_or_compute_peaks_in, load_or_compute_peaks_in_cache_dir,
    load_or_compute_peaks_level, load_or_compute_peaks_level_in,
    load_or_compute_peaks_level_in_cache_dir, load_peaks_cache, load_peaks_header,
    load_peaks_level, load_peaks_level_i16, peaks_cache_dir, peaks_cache_path,
    peaks_cache_path_for, peaks_cache_path_in, peaks_cache_path_in_cache_dir, peaks_path_hash,
    quantize_peak_sample, save_peaks_cache, select_peaks_level_for_span,
    select_peaks_level_for_viewport, spawn_peaks_generation, spawn_peaks_generation_in,
    spawn_peaks_generation_in_cache_dir, spawn_peaks_level_generation,
    spawn_peaks_level_generation_cancellable,
};
pub use stream_audio::{AudioStreamHub, AudioStreamSession, PreparedAudioWindow, ReadyAudioWindow};
