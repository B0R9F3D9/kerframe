//! Headless media-library services shared by the GUI browser and future MCP tools.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kerframe_core::{AssetKind, AssetMetadata, TimeUs};
use kerframe_media::{
    ThumbnailBatchRequest, ThumbnailBatchResult, ThumbnailTile, probe_summary_by_path_cancellable,
};

/// Decoded thumbnail metadata returned by the session library service.
pub struct DecodedThumbnail {
    pub fingerprint: u64,
    pub duration_us: i64,
    pub keyframes: Arc<[TimeUs]>,
    pub tile: Option<Arc<ThumbnailTile>>,
}

/// Probes a media file summary while honoring cooperative cancellation.
pub fn probe_summary(
    path: &Path,
    cancel: &AtomicBool,
) -> Result<(AssetKind, Arc<AssetMetadata>), String> {
    let result =
        probe_summary_by_path_cancellable(path, cancel).map_err(|error| error.to_string())?;
    Ok((result.kind, Arc::new(result.metadata)))
}

/// Loads or decodes a paced thumbnail batch, letting the caller gate foreground work.
pub fn load_thumbnail_batch_paced<T>(
    request: &ThumbnailBatchRequest,
    cancel: &AtomicBool,
    pace: impl FnMut() -> Option<T>,
) -> Result<ThumbnailBatchResult, kerframe_media::MediaError> {
    kerframe_media::thumbnails::load_or_decode_batch_paced(request, cancel, pace)
}
