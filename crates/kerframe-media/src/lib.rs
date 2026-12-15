//! Media probing, decoding, caching, peaks and encoder detection.
//!
//! This crate owns all FFmpeg/`rsmpeg` FFI. It pins the frame hand-off contract between media and
//! render:
//! - [`Plane`] / [`DecodedFrame`] carry frame planes, strides, source [`kerframe_core::PixelFormat`]
//!   and [`kerframe_core::ColorMetadata`] (NV12, YUV420P, P010, YUVA420P, RGBA8/BGRA8, Gray);
//!   P010 words are raw FFmpeg MSB-aligned little-endian `u16` samples (`sample << 6`, low
//!   6 bits padding/0) passed through without CPU normalization;
//! - [`FrameRequest`] / [`FrameProvider`] let the renderer request a frame for a clip at a
//!   source timestamp from either the real decoder engine or a cache-free mock;
//! - [`MediaError`] is the single error type returned across that boundary.
//!
//! Probe/decode implementations normalize `yuvj420p` sources to `PixelFormat::Yuv420p` with
//! `ColorRange::Full`.
//!
//! Modules:
//! - [`probe`] — `ffprobe` CLI import into [`ProbeResult`] / [`asset_from_probe`];
//! - [`decoder`](MediaEngine) — `rsmpeg` video/image/sequence decoder with LRU [`FrameCache`];
//! - [`audio`] / [`peaks`] — `f32` PCM chunks and `.peaks` waveform generation/cache;
//! - [`encoders`] — parallel one-frame [`detect_encoders`] autodetect for the active `ffmpeg`.
//!
//! ```
//! use kerframe_core::{ColorMetadata, PixelFormat};
//! use kerframe_media::{DecodedFrame, Plane};
//!
//! let frame = DecodedFrame::new(
//!     4,
//!     4,
//!     PixelFormat::Nv12,
//!     vec![Plane::new(vec![0; 16], 4), Plane::new(vec![0; 8], 4)],
//!     ColorMetadata::default(),
//!     0,
//! );
//! assert!(frame.validate_layout().is_ok());
//! ```
pub mod audio;
pub mod cache;
pub mod encoders;
pub mod peaks;
pub mod probe;

mod contract;
mod decoder;
mod frame_convert;
mod hwaccel;
mod paths;
mod timeline;
mod util;

pub use audio::{AudioChunk, decode_audio_chunk, decode_audio_chunk_in};
pub use cache::{CacheStats, FrameCache, FrameCacheConfig, FrameCacheKey};
pub use contract::{DecodedFrame, FrameProvider, FrameRequest, MediaError, Plane};
pub use decoder::MediaEngine;
pub use encoders::{detect_encoders, probe_encoders, probe_encoders_with_timeout};
pub use paths::{
    IMAGE_EXTENSIONS, is_image_path, resolve_asset_file, resolve_asset_file_in,
    sequence_frame_paths,
};
pub use peaks::{
    block_samples, compute_peaks, compute_peaks_in, load_or_compute_peaks,
    load_or_compute_peaks_in, load_peaks_cache, peaks_cache_path, peaks_cache_path_for,
    peaks_cache_path_in, save_peaks_cache, spawn_peaks_generation, spawn_peaks_generation_in,
};
pub use probe::{
    DEFAULT_IMAGE_SEQUENCE_FPS, ProbeOptions, ProbeResult, asset_from_probe, probe_file,
    probe_file_with_options, probe_file_with_sequence_fps,
};
pub use timeline::DecodeStats;
