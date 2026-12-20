//! Media probing, decoding, caching, peaks and encoder detection.
//!
//! This crate owns all FFmpeg/`rsmpeg` FFI. It pins the frame hand-off contract between media and
//! render:
//! - [`VideoFrame`] (`FrameMeta` + `FramePayload::{Cpu(Arc<CpuPlanes>), Gpu(ExternalSurface)}`)
//!   carries frame geometry, color metadata and planes without nested `Arc` indirection;
//!   P010 words are raw FFmpeg MSB-aligned little-endian `u16` samples (`sample << 6`, low
//!   6 bits padding/0) passed through without CPU normalization;
//! - [`FrameRequest`] / [`FrameSet`] / [`FrameProvider`] let the renderer request 1–3 relative
//!   frame offsets at a target PTS from either the real decoder engine or a cache-free mock;
//! - [`MediaError`] is the single error type returned across that boundary.
//!
//! Probe/decode implementations normalize `yuvj420p` sources to `PixelFormat::Yuv420p` with
//! `ColorRange::Full`.
//!
//! Modules:
//! - [`probe`] — native FFmpeg import into [`ProbeResult`] / [`asset_from_probe`];
//! - [`decoder`](MediaEngine) — `rsmpeg` video/image/sequence decoder with LRU [`FrameCache`];
//! - [`audio`] / [`peaks`] — `f32` PCM chunks and `.peaks` waveform generation/cache;
//! - [`encoders`] — isolated, parallel one-frame [`detect_encoders`] probes.
//!
//! ```
//! use kerframe_core::{ColorMetadata, PixelFormat};
//! use kerframe_media::{Plane, VideoFrame};
//!
//! let frame = VideoFrame::new(
//!     4,
//!     4,
//!     PixelFormat::Nv12,
//!     vec![Plane::new(vec![0; 16], 4), Plane::new(vec![0; 8], 4)],
//!     ColorMetadata::default(),
//!     0,
//! );
//! assert!(frame.validate_layout().is_ok());
//! ```
/// Line prefix emitted by isolated `--internal-*` workers before their JSON payload.
pub const INTERNAL_WORKER_JSON_PREFIX: &str = "KERFRAME_JSON:";

pub mod audio;
pub mod cache;
mod conform;
pub mod encoders;
pub mod peaks;
pub mod probe;
mod stream_audio;
pub mod thumbnails;

mod buffer_pool;
mod codec_probe;
mod contract;
mod decoder;
mod frame_convert;
mod frame_limits;
mod frame_owner;
mod hwaccel;
mod media_encoder;
mod mp4_index;
mod native_codec;
mod packet_spool;
mod paths;
mod pts_index;
mod timeline;
mod util;

pub use audio::{AudioChunk, MixerAudioDecoder, decode_audio_chunk, decode_audio_chunk_in};
pub use buffer_pool::{BufferPoolStats, ByteBufferPool};
pub use cache::{CacheStats, FrameCache, FrameCacheConfig, FrameCacheKey};
pub use codec_probe::{
    CodecProbeIdentity, CodecProbeReport, CodecProbeTask, DecoderProbeInfo, decoder_candidate_ids,
    detect_decoder_candidate, preload_codec_cache, probe_decoders, spawn_codec_probe,
    spawn_codec_probe_with_refresh,
};
pub use conform::{
    AudioConformCache, AudioPreparation, ConformEncoding, ConformedAudio, prepare_audio,
    spawn_audio_prepare,
};
pub use contract::{
    CpuPlanes, ExternalSurface, FrameMeta, FrameOffsets, FramePayload, FrameProvider, FrameRequest,
    FrameSet, MAX_FRAME_OFFSETS, MediaError, Plane, PlaneIter, PlaneRef, VideoFrame,
};
pub use decoder::MediaEngine;
pub use encoders::{
    FfmpegRuntimeInfo, detect_encoder_candidate, detect_encoder_candidate_with_device,
    detect_encoders, detect_software_encoders, encoder_candidate_ids, encoder_capabilities,
    ffmpeg_runtime_info, probe_encoder_candidate, probe_encoders, probe_encoders_with_timeout,
};
pub use media_encoder::{
    AudioEncodeSpec, EncodeInputFrame, MediaEncoder, MoovPlacement, VideoEncodeSpec,
};
pub use native_codec::configure_internal_worker_process;
pub use paths::{
    AssetFingerprint, IMAGE_EXTENSIONS, asset_fingerprint, asset_fingerprint_path, is_image_path,
    resolve_asset_file, resolve_asset_file_in, sequence_frame_paths,
};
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
};
pub use probe::{
    DEFAULT_IMAGE_SEQUENCE_FPS, ProbeOptions, ProbeResult, asset_from_probe, probe_file,
    probe_file_isolated, probe_file_with_options, probe_file_with_sequence_fps,
    probe_summary_by_path, probe_summary_by_path_cancellable,
};
pub use pts_index::{FramePtsIndex, PtsIndexSource};
pub use stream_audio::{AudioStreamHub, AudioStreamSession, PreparedAudioWindow, ReadyAudioWindow};
pub use thumbnails::{
    DEFAULT_THUMBNAIL_QUOTA_BYTES, MAX_THUMBNAIL_BATCH_TARGETS, THUMBNAIL_BYTES, THUMBNAIL_HEIGHT,
    THUMBNAIL_WIDTH, ThumbnailBatchRequest, ThumbnailBatchResult, ThumbnailCache, ThumbnailEntry,
    ThumbnailFailure, ThumbnailJobHandle, ThumbnailTile, decode_thumbnail_tile,
    spawn_thumbnail_batch,
};
pub use timeline::DecodeStats;
