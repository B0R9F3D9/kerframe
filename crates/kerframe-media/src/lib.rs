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
//! - [`video`](MediaEngine) — `rsmpeg` video/image/sequence decoder with LRU [`FrameCache`];
//! - [`audio`] — `f32` PCM chunks, conforming, peaks and streaming sessions;
//! - [`probe::encoders`] — isolated, parallel one-frame [`detect_encoders`] probes.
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
mod cache_service;
mod contract;
mod encode;
mod ffmpeg_util;
mod index;
pub mod packet_ring;
mod paths;
pub mod probe;
pub mod scheduler;
pub mod thumbnails;
mod util;
mod video;

pub use audio::{
    AudioChunk, AudioConformCache, AudioPreparation, AudioStreamHub, AudioStreamSession,
    ConformEncoding, ConformedAudio, MixerAudioDecoder, PEAKS_HEADER_SIZE, PEAKS_MAGIC,
    PEAKS_VERSION, PeakBlock, PeaksHeader, PeaksLevel, PeaksLevelRequest, PreparedAudioWindow,
    ReadyAudioWindow, block_samples, compute_peaks, compute_peaks_in, decode_audio_chunk,
    decode_audio_chunk_in, dequantize_peak_sample, load_or_compute_peaks, load_or_compute_peaks_in,
    load_or_compute_peaks_in_cache_dir, load_or_compute_peaks_level,
    load_or_compute_peaks_level_in, load_or_compute_peaks_level_in_cache_dir, load_peaks_cache,
    load_peaks_header, load_peaks_level, load_peaks_level_i16, peaks_cache_dir, peaks_cache_path,
    peaks_cache_path_for, peaks_cache_path_in, peaks_cache_path_in_cache_dir, peaks_path_hash,
    prepare_audio, quantize_peak_sample, save_peaks_cache, select_peaks_level_for_span,
    select_peaks_level_for_viewport, spawn_audio_prepare, spawn_peaks_generation,
    spawn_peaks_generation_in, spawn_peaks_generation_in_cache_dir, spawn_peaks_level_generation,
    spawn_peaks_level_generation_cancellable,
};
pub use cache_service::{
    CacheUsageSnapshot, available_disk_space, cache_usage_snapshot, codec_probe_cache_path,
    default_cache_root, purge_caches, purge_caches_with_proxy_dir, reset_codec_probe_cache,
    resolve_cache_root,
};
pub use contract::{
    BufferPoolStats, ByteBufferPool, CacheStats, CpuPlanes, DEFAULT_IMAGE_SEQUENCE_FPS,
    DecodeStats, ExternalSurface, FrameError, FrameMeta, FrameOffsets, FramePayload, FrameProvider,
    FrameRequest, FrameSet, MAX_FRAME_OFFSETS, MediaError, Plane, PlaneRef, VideoFrame,
};
pub use encode::{
    AudioEncodeSpec, ChapterSpec, EncodeInputFrame, MediaEncoder, MoovPlacement, VideoEncodeSpec,
};
pub use index::{
    CPU_SEEK_PENALTY_FRAMES, FramePtsIndex, HW_SEEK_PENALTY_FRAMES, PtsIndexSource,
    SEEK_PENALTY_FRAMES, adaptive_seek_penalty_frames,
};
pub use packet_ring::{
    MAX_SHARED_PACKET_READERS, PACKET_RING_BYTE_LIMIT, PACKET_RING_PACKET_LIMIT,
    PACKET_RING_WINDOW_US, PACKET_TIME_CLUSTER_US, PacketRingKey, PacketRingStats, RingWindow,
    SharedPacketRing, SharedPacketRingCache, packet_time_cluster,
};
pub use paths::{
    AssetFingerprint, IMAGE_EXTENSIONS, MEDIA_IO_BUFFER_BYTES, MediaIoStats, asset_fingerprint,
    asset_fingerprint_path, first_sequence_frame, is_image_path, media_io_stats,
    resolve_asset_file, resolve_asset_file_in, sequence_frame_paths,
};
pub use probe::encoders;
pub use probe::{
    CodecProbeIdentity, CodecProbeReport, CodecProbeTask, DecoderProbeInfo, FfmpegRuntimeInfo,
    ProbeOptions, ProbeResult, asset_from_probe, configure_internal_worker_process,
    decoder_candidate_ids, detect_decoder_candidate, detect_encoder_candidate,
    detect_encoder_candidate_with_device, detect_encoders, detect_software_encoders,
    encoder_candidate_ids, encoder_capabilities, ffmpeg_runtime_info, preload_codec_cache,
    probe_decoders, probe_encoder_candidate, probe_encoders, probe_encoders_with_timeout,
    probe_file, probe_file_isolated, probe_file_with_options, probe_file_with_sequence_fps,
    probe_summary_by_path, probe_summary_by_path_cancellable, spawn_codec_probe,
    spawn_codec_probe_with_refresh,
};
pub use scheduler::{
    CUT_LOOKAHEAD_FRAMES, CUT_LOOKAHEAD_HORIZON_US, CUT_LOOKAHEAD_MAX_FRAMES,
    CUT_LOOKAHEAD_MIN_FRAMES, MediaDecodeMode, MediaPriority, MediaRequest, MediaRequestHandle,
    MediaScheduler, MediaSchedulerConfig, MediaSchedulerStats, MediaStreamKey,
};
pub use thumbnails::{
    DEFAULT_THUMBNAIL_QUOTA_BYTES, MAX_THUMBNAIL_BATCH_TARGETS, THUMBNAIL_BYTES, THUMBNAIL_HEIGHT,
    THUMBNAIL_WIDTH, ThumbnailBatchRequest, ThumbnailBatchResult, ThumbnailCache, ThumbnailEntry,
    ThumbnailFailure, ThumbnailJobHandle, ThumbnailTile, decode_thumbnail_tile,
    spawn_thumbnail_batch, spawn_thumbnail_batch_cancellable,
};
pub use video::cache;
pub use video::{FrameCache, FrameCacheConfig, FrameCacheKey, HwDecodeLimiter, MediaEngine};

mod logging;
pub use logging::install_ffmpeg_logging;
