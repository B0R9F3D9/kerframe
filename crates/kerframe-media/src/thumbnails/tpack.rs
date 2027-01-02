//! Dedicated `.tpack` thumbnail cache and strict I-frame thumbnail batch decoding.

use crate::util::panic_message;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use directories::ProjectDirs;
use kerframe_core::{
    APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER, Asset, AssetId, AssetKind, TimeUs,
};
use rsmpeg::avformat::AVFormatContextInput;

use super::preview::KeyframeDecoder;
use super::{
    DEFAULT_THUMBNAIL_QUOTA_BYTES, MAX_THUMBNAIL_BATCH_TARGETS, MAX_THUMBNAIL_WORKERS,
    THUMBNAIL_BYTES, THUMBNAIL_HEIGHT, THUMBNAIL_QUEUE_CAPACITY, THUMBNAIL_WIDTH, cancelled_error,
};
use crate::contract::MediaError;
use crate::index::{FramePtsIndex, resolve_stream_in_format};
use crate::paths::{
    AssetFingerprint, SourceFingerprint, ensure_online, fingerprint_file, open_media_input,
    resolve_asset_file_in, source_fingerprint_id,
};

const TPACK_MAGIC: [u8; 4] = *b"KFTP";
const TPACK_VERSION: u16 = 1;
const TPACK_HEADER_SIZE: usize = 80;

static QUOTA_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static CRC_TABLE: OnceLock<[u32; 256]> = OnceLock::new();

fn crc_table() -> &'static [u32; 256] {
    CRC_TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = index as u32;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    0xedb8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        table
    })
}

fn crc32(bytes: &[u8]) -> u32 {
    let table = crc_table();
    let mut value = !0u32;
    for &byte in bytes {
        let index = ((value ^ u32::from(byte)) & 0xff) as usize;
        value = table[index] ^ (value >> 8);
    }
    !value
}

/// Dedicated `.tpack` thumbnail cache rooted at `<cache_root>/thumbnails`.
#[derive(Clone, Debug)]
pub struct ThumbnailCache {
    root: PathBuf,
    quota_bytes: u64,
}

impl ThumbnailCache {
    pub fn new(cache_root: impl Into<PathBuf>) -> Self {
        Self {
            root: cache_root.into(),
            quota_bytes: DEFAULT_THUMBNAIL_QUOTA_BYTES,
        }
    }

    #[must_use]
    pub fn user() -> Option<Self> {
        ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_APPLICATION)
            .map(|dirs| Self::new(dirs.cache_dir().to_path_buf()))
    }

    #[must_use]
    pub fn with_quota_bytes(mut self, quota_bytes: u64) -> Self {
        self.quota_bytes = quota_bytes;
        self
    }

    #[must_use]
    pub fn quota_bytes(&self) -> u64 {
        self.quota_bytes
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("thumbnails")
    }

    #[must_use]
    pub fn tile_path(
        &self,
        asset_fingerprint: AssetFingerprint,
        stream_index: u32,
        pts_us: TimeUs,
    ) -> PathBuf {
        self.cache_dir().join(format!(
            "{:016x}-s{}-{}.tpack",
            asset_fingerprint.0,
            stream_index,
            pts_us.max(0)
        ))
    }

    /// Loads and verifies one cached tile. Corrupt/stale files are removed and reported as a miss.
    pub fn load_tile(
        &self,
        source_path: &Path,
        asset_fingerprint: AssetFingerprint,
        stream_index: u32,
        pts_us: TimeUs,
    ) -> Result<Option<Arc<[u8]>>, MediaError> {
        let current = fingerprint_file(source_path)
            .ok_or_else(|| MediaError::AssetOffline(AssetId::new("thumbnail")))?;
        if source_fingerprint_id(&current) != asset_fingerprint {
            return Ok(None);
        }
        let path = self.tile_path(asset_fingerprint, stream_index, pts_us);
        if !path.is_file() {
            return Ok(None);
        }
        match read_tpack(&path, &current, asset_fingerprint, stream_index, pts_us) {
            Ok(rgba) => Ok(Some(rgba)),
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "corrupt thumbnail .tpack; removing");
                let _ = std::fs::remove_file(&path);
                Ok(None)
            }
        }
    }

    /// Atomically writes one verified tile and enforces the Thumbnails quota.
    pub fn store_tile(
        &self,
        source_path: &Path,
        asset_fingerprint: AssetFingerprint,
        stream_index: u32,
        pts_us: TimeUs,
        rgba: &[u8],
    ) -> Result<(), MediaError> {
        if rgba.len() != THUMBNAIL_BYTES {
            return Err(MediaError::InvalidData(format!(
                "thumbnail tile must be {THUMBNAIL_BYTES} bytes, got {}",
                rgba.len()
            )));
        }
        let current = fingerprint_file(source_path)
            .ok_or_else(|| MediaError::AssetOffline(AssetId::new("thumbnail")))?;
        if source_fingerprint_id(&current) != asset_fingerprint {
            return Err(MediaError::InvalidData(
                "source changed while caching thumbnail".to_owned(),
            ));
        }
        let dir = self.cache_dir();
        std::fs::create_dir_all(&dir)?;
        let path = self.tile_path(asset_fingerprint, stream_index, pts_us);
        let header = TpackHeader::new(
            &current,
            asset_fingerprint,
            stream_index,
            pts_us,
            u32::try_from(rgba.len()).unwrap_or(u32::MAX),
            crc32(rgba),
        );
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        {
            temp.write_all(&header.to_bytes())?;
            temp.write_all(rgba)?;
            temp.flush()?;
        }
        temp.persist(&path)
            .map_err(|error| MediaError::Io(error.error))?;
        Ok(())
    }

    pub(crate) fn enforce_quota(&self, protected: Option<&Path>) -> Result<(), MediaError> {
        let lock = QUOTA_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = self.cache_dir();
        let mut files = Vec::new();
        let mut total = 0u64;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("tpack") {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_nanos());
            total = total.saturating_add(metadata.len());
            files.push((modified, path, metadata.len()));
        }
        if total <= self.quota_bytes {
            return Ok(());
        }
        files.sort_by_key(|(modified, path, _)| (*modified, path.clone()));
        for (_, path, len) in files {
            if total <= self.quota_bytes {
                break;
            }
            if protected.is_some_and(|protected| protected == path) {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct TpackHeader {
    width: u32,
    height: u32,
    stream_index: u32,
    payload_len: u32,
    pts_us: TimeUs,
    asset_fingerprint: AssetFingerprint,
    file_size: u64,
    mtime_ns: i64,
    dev: u64,
    ino: u64,
    checksum: u32,
}

impl TpackHeader {
    fn new(
        source: &SourceFingerprint,
        asset_fingerprint: AssetFingerprint,
        stream_index: u32,
        pts_us: TimeUs,
        payload_len: u32,
        checksum: u32,
    ) -> Self {
        Self {
            width: THUMBNAIL_WIDTH,
            height: THUMBNAIL_HEIGHT,
            stream_index,
            payload_len,
            pts_us,
            asset_fingerprint,
            file_size: source.size,
            mtime_ns: source.mtime_ns,
            dev: source.dev,
            ino: source.ino,
            checksum,
        }
    }

    fn to_bytes(self) -> [u8; TPACK_HEADER_SIZE] {
        let mut bytes = [0u8; TPACK_HEADER_SIZE];
        bytes[0..4].copy_from_slice(&TPACK_MAGIC);
        bytes[4..6].copy_from_slice(&TPACK_VERSION.to_le_bytes());
        bytes[6..8].copy_from_slice(&(TPACK_HEADER_SIZE as u16).to_le_bytes());
        bytes[8..12].copy_from_slice(&self.width.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.height.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.stream_index.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.payload_len.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.pts_us.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.asset_fingerprint.0.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.file_size.to_le_bytes());
        bytes[48..56].copy_from_slice(&self.mtime_ns.to_le_bytes());
        bytes[56..64].copy_from_slice(&self.dev.to_le_bytes());
        bytes[64..72].copy_from_slice(&self.ino.to_le_bytes());
        bytes[72..76].copy_from_slice(&self.checksum.to_le_bytes());
        bytes
    }

    fn from_bytes(bytes: &[u8; TPACK_HEADER_SIZE]) -> Result<Self, MediaError> {
        if bytes[0..4] != TPACK_MAGIC {
            return Err(MediaError::InvalidData(
                "invalid thumbnail .tpack magic".to_owned(),
            ));
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != TPACK_VERSION {
            return Err(MediaError::InvalidData(format!(
                "unsupported thumbnail .tpack version {version}"
            )));
        }
        let header_size = u16::from_le_bytes([bytes[6], bytes[7]]);
        if usize::from(header_size) != TPACK_HEADER_SIZE {
            return Err(MediaError::InvalidData(
                "invalid thumbnail .tpack header size".to_owned(),
            ));
        }
        Ok(Self {
            width: u32::from_le_bytes(
                bytes[8..12]
                    .try_into()
                    .map_err(|_| MediaError::InvalidData("invalid thumbnail width".to_owned()))?,
            ),
            height: u32::from_le_bytes(
                bytes[12..16]
                    .try_into()
                    .map_err(|_| MediaError::InvalidData("invalid thumbnail height".to_owned()))?,
            ),
            stream_index: u32::from_le_bytes(
                bytes[16..20]
                    .try_into()
                    .map_err(|_| MediaError::InvalidData("invalid thumbnail stream".to_owned()))?,
            ),
            payload_len: u32::from_le_bytes(bytes[20..24].try_into().map_err(|_| {
                MediaError::InvalidData("invalid thumbnail payload length".to_owned())
            })?),
            pts_us: i64::from_le_bytes(
                bytes[24..32]
                    .try_into()
                    .map_err(|_| MediaError::InvalidData("invalid thumbnail pts".to_owned()))?,
            ),
            asset_fingerprint: AssetFingerprint(u64::from_le_bytes(
                bytes[32..40].try_into().map_err(|_| {
                    MediaError::InvalidData("invalid thumbnail fingerprint".to_owned())
                })?,
            )),
            file_size: u64::from_le_bytes(
                bytes[40..48].try_into().map_err(|_| {
                    MediaError::InvalidData("invalid thumbnail file size".to_owned())
                })?,
            ),
            mtime_ns: i64::from_le_bytes(
                bytes[48..56]
                    .try_into()
                    .map_err(|_| MediaError::InvalidData("invalid thumbnail mtime".to_owned()))?,
            ),
            dev: u64::from_le_bytes(
                bytes[56..64]
                    .try_into()
                    .map_err(|_| MediaError::InvalidData("invalid thumbnail dev".to_owned()))?,
            ),
            ino: u64::from_le_bytes(
                bytes[64..72]
                    .try_into()
                    .map_err(|_| MediaError::InvalidData("invalid thumbnail ino".to_owned()))?,
            ),
            checksum: u32::from_le_bytes(
                bytes[72..76].try_into().map_err(|_| {
                    MediaError::InvalidData("invalid thumbnail checksum".to_owned())
                })?,
            ),
        })
    }

    fn matches_source(&self, source: &SourceFingerprint) -> bool {
        self.file_size == source.size
            && self.mtime_ns == source.mtime_ns
            && self.dev == source.dev
            && self.ino == source.ino
    }
}

fn read_tpack(
    path: &Path,
    source: &SourceFingerprint,
    asset_fingerprint: AssetFingerprint,
    stream_index: u32,
    pts_us: TimeUs,
) -> Result<Arc<[u8]>, MediaError> {
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let expected_len = u64::try_from(TPACK_HEADER_SIZE + THUMBNAIL_BYTES).unwrap_or(u64::MAX);
    if metadata.len() != expected_len {
        return Err(MediaError::InvalidData(format!(
            "thumbnail .tpack size {} does not match {expected_len}",
            metadata.len()
        )));
    }
    let mut header_bytes = [0u8; TPACK_HEADER_SIZE];
    file.read_exact(&mut header_bytes)?;
    let header = TpackHeader::from_bytes(&header_bytes)?;
    if header.width != THUMBNAIL_WIDTH
        || header.height != THUMBNAIL_HEIGHT
        || usize::try_from(header.payload_len).ok() != Some(THUMBNAIL_BYTES)
        || header.stream_index != stream_index
        || header.pts_us != pts_us
        || header.asset_fingerprint != asset_fingerprint
        || !header.matches_source(source)
    {
        return Err(MediaError::InvalidData(
            "thumbnail .tpack key/fingerprint mismatch".to_owned(),
        ));
    }
    let mut payload = vec![0u8; THUMBNAIL_BYTES];
    file.read_exact(&mut payload)?;
    if crc32(&payload) != header.checksum {
        return Err(MediaError::InvalidData(
            "thumbnail .tpack checksum mismatch".to_owned(),
        ));
    }
    Ok(Arc::from(payload.into_boxed_slice()))
}

/// One background thumbnail batch request: visible target timestamps of one asset stream.
#[derive(Clone, Debug)]
pub struct ThumbnailBatchRequest {
    pub asset: Asset,
    pub project_dir: Option<PathBuf>,
    /// Explicit video stream index, or `None` for the primary visual stream.
    pub stream_index: Option<u32>,
    pub target_pts_us: Vec<TimeUs>,
    pub cache: Option<ThumbnailCache>,
}

/// One decoded and cached `160×90` RGBA8 filmstrip tile.
#[derive(Clone, Debug)]
pub struct ThumbnailTile {
    pub asset_fingerprint: AssetFingerprint,
    pub stream_index: u32,
    pub pts_us: TimeUs,
    pub rgba: Arc<[u8]>,
}

/// Result for one requested timestamp, resolved to the preceding I-frame PTS.
#[derive(Clone, Debug)]
pub struct ThumbnailEntry {
    pub requested_pts_us: TimeUs,
    pub keyframe_pts_us: TimeUs,
    pub tile: Arc<ThumbnailTile>,
    pub from_cache: bool,
}

/// Per-target decode failure kept alongside successful entries in a batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThumbnailFailure {
    pub requested_pts_us: TimeUs,
    pub message: String,
}

/// Completed thumbnail batch ready for the UI atlas.
#[derive(Clone, Debug)]
pub struct ThumbnailBatchResult {
    pub asset_id: AssetId,
    pub asset_fingerprint: AssetFingerprint,
    pub stream_index: u32,
    pub entries: Vec<ThumbnailEntry>,
    pub failures: Vec<ThumbnailFailure>,
    /// Sorted keyframe PTS values of the resolved visual stream for local UI lookup.
    pub keyframe_pts: Vec<TimeUs>,
    pub decoded_keyframes: usize,
    pub cached_keyframes: usize,
}

/// Cancellation handle returned when a batch is queued.
#[derive(Clone, Debug)]
pub struct ThumbnailJobHandle {
    cancel: Arc<AtomicBool>,
}

impl ThumbnailJobHandle {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

type ThumbnailJob = Box<dyn FnOnce() + Send + 'static>;

struct ThumbnailPool {
    sender: crossbeam_channel::Sender<ThumbnailJob>,
    workers: usize,
}

fn thumbnail_pool() -> &'static ThumbnailPool {
    static POOL: OnceLock<ThumbnailPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let (sender, receiver) =
            crossbeam_channel::bounded::<ThumbnailJob>(THUMBNAIL_QUEUE_CAPACITY);
        let mut workers = 0usize;
        for index in 0..MAX_THUMBNAIL_WORKERS {
            let jobs = receiver.clone();
            match std::thread::Builder::new()
                .name(format!("kerframe-thumbnails-{index}"))
                .spawn(move || {
                    while let Ok(job) = jobs.recv() {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                            tracing::warn!("thumbnail worker job panicked");
                        }
                    }
                }) {
                Ok(_) => workers += 1,
                Err(error) => {
                    tracing::warn!(%error, "failed to spawn thumbnail worker");
                }
            }
        }
        ThumbnailPool { sender, workers }
    })
}

/// Queues one thumbnail batch on the bounded background pool and invokes `on_complete` from the
/// worker thread. Rejects immediately when the queue is full.
pub fn spawn_thumbnail_batch<F>(
    request: ThumbnailBatchRequest,
    on_complete: F,
) -> Result<ThumbnailJobHandle, MediaError>
where
    F: FnOnce(Result<ThumbnailBatchResult, MediaError>) + Send + 'static,
{
    spawn_thumbnail_batch_cancellable(request, Default::default(), on_complete)
}

pub fn spawn_thumbnail_batch_cancellable<F>(
    request: ThumbnailBatchRequest,
    cancel: Arc<AtomicBool>,
    on_complete: F,
) -> Result<ThumbnailJobHandle, MediaError>
where
    F: FnOnce(Result<ThumbnailBatchResult, MediaError>) + Send + 'static,
{
    let cancel_for_job = Arc::clone(&cancel);
    let job: ThumbnailJob = Box::new(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            load_or_decode_batch(&request, &cancel_for_job)
        }))
        .unwrap_or_else(|payload| {
            Err(MediaError::Other(format!(
                "thumbnail worker panicked: {}",
                panic_message(payload.as_ref())
            )))
        });
        on_complete(result);
    });
    let pool = thumbnail_pool();
    if pool.workers == 0 {
        return Err(MediaError::Other(
            "thumbnail worker pool is unavailable".to_owned(),
        ));
    }
    match pool.sender.try_send(job) {
        Ok(()) => Ok(ThumbnailJobHandle { cancel }),
        Err(crossbeam_channel::TrySendError::Full(_)) => Err(MediaError::Other(
            "thumbnail worker queue is full".to_owned(),
        )),
        Err(crossbeam_channel::TrySendError::Disconnected(_)) => Err(MediaError::Other(
            "thumbnail worker pool is unavailable".to_owned(),
        )),
    }
}

/// Runs a cancellable thumbnail request on the caller’s worker thread.
pub fn load_or_decode_batch(
    request: &ThumbnailBatchRequest,
    cancel: &AtomicBool,
) -> Result<ThumbnailBatchResult, MediaError> {
    load_or_decode_batch_paced(request, cancel, || ())
}

struct BatchSourceInfo {
    path: PathBuf,
    fingerprint: SourceFingerprint,
    asset_fingerprint: AssetFingerprint,
    unique_targets: Vec<TimeUs>,
}

struct BatchDecodePlan {
    source_format: Option<AVFormatContextInput>,
    stream_index: u32,
    is_video: bool,
    source_keyframes: Vec<TimeUs>,
    target_keyframe: BTreeMap<TimeUs, TimeUs>,
    unique_keyframes: Vec<TimeUs>,
}

struct BatchDecodeContext<'a> {
    request: &'a ThumbnailBatchRequest,
    source_path: &'a Path,
    source_fingerprint: &'a SourceFingerprint,
    asset_fingerprint: AssetFingerprint,
    stream_index: u32,
    is_video: bool,
}

#[derive(Default)]
struct BatchTileStore {
    tiles: BTreeMap<TimeUs, Arc<ThumbnailTile>>,
    failed_keyframes: BTreeMap<TimeUs, String>,
    decoded_keyframes: usize,
    cached_keyframes: usize,
    cache_hit_keyframes: BTreeSet<TimeUs>,
    decoder: Option<KeyframeDecoder>,
    last_stored: Option<PathBuf>,
}

impl BatchTileStore {
    fn try_load_cached(&mut self, ctx: &BatchDecodeContext<'_>, keyframe_pts: TimeUs) -> bool {
        let Some(cache) = ctx.request.cache.as_ref() else {
            return false;
        };
        match cache.load_tile(
            ctx.source_path,
            ctx.asset_fingerprint,
            ctx.stream_index,
            keyframe_pts,
        ) {
            Ok(Some(rgba)) => {
                self.cached_keyframes = self.cached_keyframes.saturating_add(1);
                self.cache_hit_keyframes.insert(keyframe_pts);
                self.tiles.insert(
                    keyframe_pts,
                    Arc::new(ThumbnailTile {
                        asset_fingerprint: ctx.asset_fingerprint,
                        stream_index: ctx.stream_index,
                        pts_us: keyframe_pts,
                        rgba,
                    }),
                );
                true
            }
            Ok(None) => false,
            Err(error) => {
                tracing::debug!(%error, "thumbnail cache read failed; decoding");
                false
            }
        }
    }

    fn ensure_decoder(
        &mut self,
        ctx: &BatchDecodeContext<'_>,
        source_format: &mut Option<AVFormatContextInput>,
        keyframe_pts: TimeUs,
    ) -> bool {
        if self.decoder.is_some() {
            return true;
        }
        let opened = match source_format.take() {
            Some(format) => KeyframeDecoder::from_format(
                ctx.source_path,
                format,
                ctx.request.stream_index,
                ctx.is_video,
            ),
            None => KeyframeDecoder::open(ctx.source_path, ctx.request.stream_index, ctx.is_video),
        };
        match opened {
            Ok(opened) => {
                self.decoder = Some(opened);
                true
            }
            Err(error) => {
                self.failed_keyframes
                    .insert(keyframe_pts, error.to_string());
                false
            }
        }
    }

    fn decode_keyframe(
        &mut self,
        ctx: &BatchDecodeContext<'_>,
        keyframe_pts: TimeUs,
        cancel: &AtomicBool,
    ) -> Result<(), MediaError> {
        let Some(session) = self.decoder.as_mut() else {
            return Ok(());
        };
        let decoded = if ctx.is_video {
            session.decode_iframe(
                keyframe_pts,
                ctx.request.asset.metadata.color,
                ctx.request.asset.metadata.rotation_deg,
                cancel,
            )
        } else {
            session.decode_still(
                ctx.request.asset.metadata.color,
                ctx.request.asset.metadata.rotation_deg,
                cancel,
            )
        };
        match decoded {
            Ok(rgba) => {
                if fingerprint_file(ctx.source_path)
                    .as_ref()
                    .map(|current| current.same_content_identity(ctx.source_fingerprint))
                    != Some(true)
                {
                    return Err(MediaError::InvalidData(
                        "source changed during thumbnail decode".to_owned(),
                    ));
                }
                let tile_rgba: Arc<[u8]> = Arc::from(rgba.into_boxed_slice());
                if let Some(cache) = ctx.request.cache.as_ref() {
                    match cache.store_tile(
                        ctx.source_path,
                        ctx.asset_fingerprint,
                        ctx.stream_index,
                        keyframe_pts,
                        &tile_rgba,
                    ) {
                        Ok(()) => {
                            self.last_stored = Some(cache.tile_path(
                                ctx.asset_fingerprint,
                                ctx.stream_index,
                                keyframe_pts,
                            ));
                        }
                        Err(error) => {
                            tracing::warn!(%error, "could not write thumbnail .tpack");
                        }
                    }
                }
                self.decoded_keyframes = self.decoded_keyframes.saturating_add(1);
                self.tiles.insert(
                    keyframe_pts,
                    Arc::new(ThumbnailTile {
                        asset_fingerprint: ctx.asset_fingerprint,
                        stream_index: ctx.stream_index,
                        pts_us: keyframe_pts,
                        rgba: tile_rgba,
                    }),
                );
                Ok(())
            }
            Err(error)
                if matches!(error, MediaError::Other(_)) && cancel.load(Ordering::Relaxed) =>
            {
                Err(cancelled_error())
            }
            Err(error) => {
                tracing::warn!(pts_us = keyframe_pts, %error, "thumbnail keyframe decode failed");
                self.failed_keyframes
                    .insert(keyframe_pts, error.to_string());
                Ok(())
            }
        }
    }

    fn build_entries(
        &self,
        target_keyframe: &BTreeMap<TimeUs, TimeUs>,
        unique_targets: &[TimeUs],
    ) -> (Vec<ThumbnailEntry>, Vec<ThumbnailFailure>) {
        let mut entries = Vec::new();
        let mut failures = Vec::new();
        for &target in unique_targets {
            let keyframe_pts = target_keyframe.get(&target).copied().unwrap_or(target);
            if let Some(tile) = self.tiles.get(&keyframe_pts) {
                entries.push(ThumbnailEntry {
                    requested_pts_us: target,
                    keyframe_pts_us: keyframe_pts,
                    tile: Arc::clone(tile),
                    from_cache: self.cache_hit_keyframes.contains(&keyframe_pts),
                });
            } else {
                let message = self
                    .failed_keyframes
                    .get(&keyframe_pts)
                    .cloned()
                    .unwrap_or_else(|| "thumbnail keyframe unavailable".to_owned());
                failures.push(ThumbnailFailure {
                    requested_pts_us: target,
                    message,
                });
            }
        }
        (entries, failures)
    }
}

fn validate_batch_request(request: &ThumbnailBatchRequest) -> Result<BatchSourceInfo, MediaError> {
    ensure_online(&request.asset)?;
    if !matches!(request.asset.kind, AssetKind::Video | AssetKind::Image) {
        return Err(MediaError::Unsupported(format!(
            "asset {} ({:?}) has no video thumbnails",
            request.asset.id, request.asset.kind
        )));
    }
    if request.target_pts_us.len() > MAX_THUMBNAIL_BATCH_TARGETS {
        return Err(MediaError::InvalidData(format!(
            "thumbnail batch contains {} targets, maximum is {MAX_THUMBNAIL_BATCH_TARGETS}",
            request.target_pts_us.len()
        )));
    }
    let path = resolve_asset_file_in(&request.asset, request.project_dir.as_deref())
        .ok_or_else(|| MediaError::AssetOffline(request.asset.id.clone()))?;
    let fingerprint = fingerprint_file(&path)
        .ok_or_else(|| MediaError::AssetOffline(request.asset.id.clone()))?;
    let asset_fingerprint = source_fingerprint_id(&fingerprint);
    let mut unique_targets: Vec<TimeUs> = request
        .target_pts_us
        .iter()
        .map(|time| (*time).max(0))
        .collect();
    unique_targets.sort_unstable();
    unique_targets.dedup();
    Ok(BatchSourceInfo {
        path,
        fingerprint,
        asset_fingerprint,
        unique_targets,
    })
}

fn batch_stream_keyframes(points_index: Option<&FramePtsIndex>) -> Vec<TimeUs> {
    match points_index {
        Some(index) => {
            let mut keyframes: Vec<TimeUs> = (0..index.keyframe_indices().len())
                .filter_map(|ordinal| index.keyframe_pts(ordinal))
                .collect();
            keyframes.sort_unstable();
            keyframes.dedup();
            keyframes
        }
        None => vec![0],
    }
}

fn batch_target_keyframes(
    unique_targets: &[TimeUs],
    points_index: Option<&FramePtsIndex>,
) -> BTreeMap<TimeUs, TimeUs> {
    let mut target_keyframe = BTreeMap::<TimeUs, TimeUs>::new();
    for &target in unique_targets {
        let keyframe_pts = match points_index {
            Some(index) => index
                .nearest_keyframe_pts_le(target)
                .or_else(|| index.frame_pts(0))
                .unwrap_or(target),
            None => 0,
        };
        target_keyframe.insert(target, keyframe_pts);
    }
    target_keyframe
}

fn plan_batch_decode(
    request: &ThumbnailBatchRequest,
    source: &BatchSourceInfo,
    cancel: &AtomicBool,
) -> Result<BatchDecodePlan, MediaError> {
    let index_dir = request
        .cache
        .as_ref()
        .map(|cache| cache.root().join("ptsidx"));
    let is_video = request.asset.kind == AssetKind::Video;
    let (source_format, stream_index, points_index) = if is_video {
        let format = open_media_input(&source.path)?;
        let (_, resolved_stream) = resolve_stream_in_format(&format, request.stream_index)?;
        let stream_index = u32::try_from(resolved_stream.index)
            .map_err(|_| MediaError::Unsupported("video stream index is negative".to_owned()))?;
        let index = FramePtsIndex::for_stream(
            &source.path,
            &source.fingerprint,
            resolved_stream,
            index_dir.as_deref(),
            Some(cancel),
        )?;
        if index.keyframe_indices().is_empty() {
            return Err(MediaError::Unsupported(
                "video stream has no keyframe index entries".to_owned(),
            ));
        }
        (Some(format), stream_index, Some(index))
    } else {
        (None, request.stream_index.unwrap_or(0), None)
    };
    let source_keyframes = batch_stream_keyframes(points_index.as_ref());
    let target_keyframe = batch_target_keyframes(&source.unique_targets, points_index.as_ref());
    let mut unique_keyframes: Vec<TimeUs> = target_keyframe.values().copied().collect();
    unique_keyframes.sort_unstable();
    unique_keyframes.dedup();
    Ok(BatchDecodePlan {
        source_format,
        stream_index,
        is_video,
        source_keyframes,
        target_keyframe,
        unique_keyframes,
    })
}

/// Acquires the caller's decode permit only after a tile misses the disk cache.
pub fn load_or_decode_batch_paced<G>(
    request: &ThumbnailBatchRequest,
    cancel: &AtomicBool,
    acquire: impl FnOnce() -> G,
) -> Result<ThumbnailBatchResult, MediaError> {
    let mut acquire = Some(acquire);
    let permit = std::cell::OnceCell::new();
    if cancel.load(Ordering::Relaxed) {
        return Err(cancelled_error());
    }
    let source = validate_batch_request(request)?;
    if source.unique_targets.is_empty() {
        return Ok(ThumbnailBatchResult {
            asset_id: request.asset.id.clone(),
            asset_fingerprint: source.asset_fingerprint,
            stream_index: request.stream_index.unwrap_or(0),
            entries: Vec::new(),
            failures: Vec::new(),
            keyframe_pts: Vec::new(),
            decoded_keyframes: 0,
            cached_keyframes: 0,
        });
    }
    let mut plan = plan_batch_decode(request, &source, cancel)?;
    let ctx = BatchDecodeContext {
        request,
        source_path: &source.path,
        source_fingerprint: &source.fingerprint,
        asset_fingerprint: source.asset_fingerprint,
        stream_index: plan.stream_index,
        is_video: plan.is_video,
    };
    let mut store = BatchTileStore::default();
    for &keyframe_pts in &plan.unique_keyframes {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled_error());
        }
        if store.try_load_cached(&ctx, keyframe_pts) {
            continue;
        }
        if let Some(acquire) = acquire.take() {
            permit.get_or_init(acquire);
            if cancel.load(Ordering::Acquire) {
                return Err(cancelled_error());
            }
        }
        if !store.ensure_decoder(&ctx, &mut plan.source_format, keyframe_pts) {
            continue;
        }
        store.decode_keyframe(&ctx, keyframe_pts, cancel)?;
    }
    if store.decoded_keyframes > 0
        && let Some(cache) = request.cache.as_ref()
        && let Err(error) = cache.enforce_quota(store.last_stored.as_deref())
    {
        tracing::warn!(%error, "could not enforce thumbnail .tpack quota");
    }
    let (entries, failures) = store.build_entries(&plan.target_keyframe, &source.unique_targets);
    Ok(ThumbnailBatchResult {
        asset_id: request.asset.id.clone(),
        asset_fingerprint: source.asset_fingerprint,
        stream_index: plan.stream_index,
        entries,
        failures,
        keyframe_pts: plan.source_keyframes,
        decoded_keyframes: store.decoded_keyframes,
        cached_keyframes: store.cached_keyframes,
    })
}

/// Decodes one thumbnail synchronously through the same strict I-frame path (for tests/tools).
pub fn decode_thumbnail_tile(
    asset: &Asset,
    project_dir: Option<&Path>,
    stream_index: u32,
    target_pts_us: TimeUs,
    cache: Option<ThumbnailCache>,
) -> Result<ThumbnailBatchResult, MediaError> {
    let cancel = AtomicBool::new(false);
    load_or_decode_batch(
        &ThumbnailBatchRequest {
            asset: asset.clone(),
            project_dir: project_dir.map(Path::to_path_buf),
            stream_index: Some(stream_index),
            target_pts_us: vec![target_pts_us],
            cache,
        },
        &cancel,
    )
}

#[cfg(test)]
mod tests {
    use super::{TPACK_HEADER_SIZE, TpackHeader, crc32};
    use crate::paths::AssetFingerprint;
    use crate::paths::SourceFingerprint;
    use crate::thumbnails::{THUMBNAIL_BYTES, THUMBNAIL_HEIGHT, THUMBNAIL_WIDTH};

    #[test]
    fn tpack_header_roundtrip_and_crc_detect_corruption() {
        let source = SourceFingerprint {
            path: "/virtual/clip.mp4".to_owned(),
            size: 99,
            mtime_ns: 123,
            dev: 4,
            ino: 9,
        };
        let payload = vec![7u8; THUMBNAIL_BYTES];
        let header = TpackHeader::new(
            &source,
            AssetFingerprint(0x1234),
            2,
            33_333,
            THUMBNAIL_BYTES as u32,
            crc32(&payload),
        );
        let bytes = header.to_bytes();
        assert_eq!(bytes.len(), TPACK_HEADER_SIZE);
        let decoded = TpackHeader::from_bytes(&bytes).expect("valid header");
        assert_eq!(decoded.width, THUMBNAIL_WIDTH);
        assert_eq!(decoded.height, THUMBNAIL_HEIGHT);
        assert_eq!(decoded.stream_index, 2);
        assert_eq!(decoded.pts_us, 33_333);
        assert_eq!(decoded.asset_fingerprint, AssetFingerprint(0x1234));
        assert!(decoded.matches_source(&source));
        let mut bad = payload;
        bad[100] ^= 0xff;
        assert_ne!(crc32(&bad), decoded.checksum);
    }
}
