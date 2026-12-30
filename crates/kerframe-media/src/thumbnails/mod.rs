//! Strict I-frame filmstrip thumbnails, `160×90` RGBA8 scaling and `.tpack` L3 cache.
//!
//! Video thumbnails are resolved through [`crate::FramePtsIndex`] and decoded only from the preceding
//! keyframe with `AVDISCARD_NONKEY`; packets flagged as non-key are never sent to the decoder.
//! Decorated tiles are cached as checksummed `.tpack` files keyed by
//! `(asset_fingerprint, stream_index, pts_us)` under a dedicated Thumbnails quota so reopening a
//! project reuses tiles without decoding video again. All FFmpeg I/O and decode run on a bounded
//! background pool; corrupt files and failed frames are logged and skipped.
#![expect(
    unsafe_code,
    reason = "AVCodecContext skip_frame configuration and FFmpeg frame/packet access are isolated in kerframe-media"
)]

use crate::contract::MediaError;

mod preview;
mod tpack;

pub use preview::preview_rgba;
pub use tpack::{
    ThumbnailBatchRequest, ThumbnailBatchResult, ThumbnailCache, ThumbnailEntry, ThumbnailFailure,
    ThumbnailJobHandle, ThumbnailTile, decode_thumbnail_tile, load_or_decode_batch,
    load_or_decode_batch_paced, spawn_thumbnail_batch, spawn_thumbnail_batch_cancellable,
};

/// Width of one filmstrip atlas tile in pixels.
pub const THUMBNAIL_WIDTH: u32 = 160;
/// Height of one filmstrip atlas tile in pixels.
pub const THUMBNAIL_HEIGHT: u32 = 90;
/// RGBA8 byte length of one filmstrip atlas tile.
pub const THUMBNAIL_BYTES: usize = THUMBNAIL_WIDTH as usize * THUMBNAIL_HEIGHT as usize * 4;
/// Default L3 Thumbnails quota for `.tpack` files.
pub const DEFAULT_THUMBNAIL_QUOTA_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum target timestamps in one background thumbnail batch.
pub const MAX_THUMBNAIL_BATCH_TARGETS: usize = 64;
pub(super) const MAX_THUMBNAIL_WORKERS: usize = 2;
pub(super) const THUMBNAIL_QUEUE_CAPACITY: usize = 64;
pub(super) const MAX_PACKET_SCAN_PER_KEYFRAME: usize = 4096;
pub(super) const MAX_KEYFRAMES_SCAN_PER_SEEK: usize = 64;

fn cancelled_error() -> MediaError {
    MediaError::Other("thumbnail job cancelled".to_owned())
}
