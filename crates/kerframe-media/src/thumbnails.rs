//! Strict I-frame filmstrip thumbnails, `160×90` RGBA8 scaling and `.tpack` L3 cache.
//!
//! Video thumbnails are resolved through [`FramePtsIndex`] and decoded only from the preceding
//! keyframe with `AVDISCARD_NONKEY`; packets flagged as non-key are never sent to the decoder.
//! Decorated tiles are cached as checksummed `.tpack` files keyed by
//! `(asset_fingerprint, stream_index, pts_us)` under a dedicated Thumbnails quota so reopening a
//! project reuses tiles without decoding video again. All FFmpeg I/O and decode run on a bounded
//! background pool; corrupt files and failed frames are logged and skipped.
#![expect(
    unsafe_code,
    reason = "AVCodecContext skip_frame configuration and FFmpeg frame/packet access are isolated in kerframe-media"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use directories::ProjectDirs;
use kerframe_core::{
    APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER, Asset, AssetId, AssetKind, ColorMetadata,
    TimeUs,
};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::avutil::{AVFrame, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;

use crate::contract::MediaError;
use crate::frame_convert::RgbaScaler;
use crate::hwaccel::open_cpu_video_decoder_single_thread;
use crate::paths::{
    AssetFingerprint, SourceFingerprint, ensure_online, fingerprint_file, open_media_input,
    resolve_asset_file_in, source_fingerprint_id,
};
use crate::pts_index::{FramePtsIndex, resolve_stream_in_format, select_video_stream};
use crate::timeline::{
    base_stream_ts, container_base_us, normalized_pts_us, seek_target_ts, stream_start_us,
    stream_ts_to_us, tick_us,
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
const MAX_THUMBNAIL_WORKERS: usize = 2;
const THUMBNAIL_QUEUE_CAPACITY: usize = 64;
const MAX_PACKET_SCAN_PER_KEYFRAME: usize = 4096;
const MAX_KEYFRAMES_SCAN_PER_SEEK: usize = 64;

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
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_for_job = Arc::clone(&cancel);
    let job: ThumbnailJob = Box::new(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            load_or_decode_batch(&request, &cancel_for_job)
        }))
        .unwrap_or_else(|payload| {
            Err(MediaError::Other(format!(
                "thumbnail worker panicked: {}",
                crate::peaks::panic_message(payload.as_ref())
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

fn cancelled_error() -> MediaError {
    MediaError::Other("thumbnail job cancelled".to_owned())
}

/// Runs a cancellable thumbnail request on the caller’s worker thread.
pub fn load_or_decode_batch(
    request: &ThumbnailBatchRequest,
    cancel: &AtomicBool,
) -> Result<ThumbnailBatchResult, MediaError> {
    load_or_decode_batch_paced(request, cancel, || ())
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
    let source_path = resolve_asset_file_in(&request.asset, request.project_dir.as_deref())
        .ok_or_else(|| MediaError::AssetOffline(request.asset.id.clone()))?;
    let source_fingerprint = fingerprint_file(&source_path)
        .ok_or_else(|| MediaError::AssetOffline(request.asset.id.clone()))?;
    let asset_fingerprint = source_fingerprint_id(&source_fingerprint);

    let mut unique_targets: Vec<TimeUs> = request
        .target_pts_us
        .iter()
        .map(|time| (*time).max(0))
        .collect();
    unique_targets.sort_unstable();
    unique_targets.dedup();
    if unique_targets.is_empty() {
        return Ok(ThumbnailBatchResult {
            asset_id: request.asset.id.clone(),
            asset_fingerprint,
            stream_index: request.stream_index.unwrap_or(0),
            entries: Vec::new(),
            failures: Vec::new(),
            keyframe_pts: Vec::new(),
            decoded_keyframes: 0,
            cached_keyframes: 0,
        });
    }

    let index_dir = request
        .cache
        .as_ref()
        .map(|cache| cache.root().join("ptsidx"));
    let is_video = request.asset.kind == AssetKind::Video;
    let (mut source_format, stream_index, points_index) = if is_video {
        let format = open_media_input(&source_path)?;
        let (_, resolved_stream) = resolve_stream_in_format(&format, request.stream_index)?;
        let stream_index = u32::try_from(resolved_stream.index)
            .map_err(|_| MediaError::Unsupported("video stream index is negative".to_owned()))?;
        let index = FramePtsIndex::for_stream(
            &source_path,
            &source_fingerprint,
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
    let stream_keyframes: Vec<TimeUs> = match &points_index {
        Some(index) => {
            let pts = index.pts_us();
            let mut keyframes: Vec<TimeUs> = index
                .keyframe_indices()
                .iter()
                .filter_map(|&frame_index| pts.get(frame_index).copied())
                .collect();
            keyframes.sort_unstable();
            keyframes.dedup();
            keyframes
        }
        None => vec![0],
    };

    let mut target_keyframe = BTreeMap::<TimeUs, TimeUs>::new();
    for &target in &unique_targets {
        let keyframe_pts = match &points_index {
            Some(index) => {
                let ordinal = index.index_at(target).unwrap_or(0);
                let keyframe_index = index
                    .previous_keyframe(ordinal)
                    .or_else(|| index.keyframe_indices().first().copied())
                    .unwrap_or(0);
                index
                    .pts_us()
                    .get(keyframe_index)
                    .copied()
                    .unwrap_or(target)
            }
            None => 0,
        };
        target_keyframe.insert(target, keyframe_pts);
    }

    let mut unique_keyframes: Vec<TimeUs> = target_keyframe.values().copied().collect();
    unique_keyframes.sort_unstable();
    unique_keyframes.dedup();

    let mut tiles = BTreeMap::<TimeUs, Arc<ThumbnailTile>>::new();
    let mut failed_keyframes = BTreeMap::<TimeUs, String>::new();
    let mut decoded_keyframes = 0usize;
    let mut cached_keyframes = 0usize;
    let mut cache_hit_keyframes = BTreeSet::new();
    let mut decoder: Option<KeyframeDecoder> = None;
    let mut last_stored: Option<PathBuf> = None;

    for keyframe_pts in unique_keyframes {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled_error());
        }
        if let Some(cache) = request.cache.as_ref() {
            match cache.load_tile(&source_path, asset_fingerprint, stream_index, keyframe_pts) {
                Ok(Some(rgba)) => {
                    cached_keyframes = cached_keyframes.saturating_add(1);
                    cache_hit_keyframes.insert(keyframe_pts);
                    tiles.insert(
                        keyframe_pts,
                        Arc::new(ThumbnailTile {
                            asset_fingerprint,
                            stream_index,
                            pts_us: keyframe_pts,
                            rgba,
                        }),
                    );
                    continue;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(%error, "thumbnail cache read failed; decoding");
                }
            }
        }
        if let Some(acquire) = acquire.take() {
            permit.get_or_init(acquire);
            if cancel.load(Ordering::Acquire) {
                return Err(cancelled_error());
            }
        }
        if decoder.is_none() {
            let opened = match source_format.take() {
                Some(format) => KeyframeDecoder::from_format(
                    &source_path,
                    format,
                    request.stream_index,
                    is_video,
                ),
                None => KeyframeDecoder::open(&source_path, request.stream_index, is_video),
            };
            match opened {
                Ok(opened) => decoder = Some(opened),
                Err(error) => {
                    failed_keyframes.insert(keyframe_pts, error.to_string());
                    continue;
                }
            }
        }
        let Some(session) = decoder.as_mut() else {
            continue;
        };
        let decoded = if is_video {
            session.decode_iframe(
                keyframe_pts,
                request.asset.metadata.color,
                request.asset.metadata.rotation_deg,
                cancel,
            )
        } else {
            session.decode_still(
                request.asset.metadata.color,
                request.asset.metadata.rotation_deg,
                cancel,
            )
        };
        match decoded {
            Ok(rgba) => {
                if fingerprint_file(&source_path)
                    .as_ref()
                    .map(|current| current.same_content_identity(&source_fingerprint))
                    != Some(true)
                {
                    return Err(MediaError::InvalidData(
                        "source changed during thumbnail decode".to_owned(),
                    ));
                }
                let tile_rgba: Arc<[u8]> = Arc::from(rgba.into_boxed_slice());
                if let Some(cache) = request.cache.as_ref() {
                    match cache.store_tile(
                        &source_path,
                        asset_fingerprint,
                        stream_index,
                        keyframe_pts,
                        &tile_rgba,
                    ) {
                        Ok(()) => {
                            last_stored = Some(cache.tile_path(
                                asset_fingerprint,
                                stream_index,
                                keyframe_pts,
                            ));
                        }
                        Err(error) => {
                            tracing::warn!(%error, "could not write thumbnail .tpack");
                        }
                    }
                }
                decoded_keyframes = decoded_keyframes.saturating_add(1);
                tiles.insert(
                    keyframe_pts,
                    Arc::new(ThumbnailTile {
                        asset_fingerprint,
                        stream_index,
                        pts_us: keyframe_pts,
                        rgba: tile_rgba,
                    }),
                );
            }
            Err(error)
                if matches!(error, MediaError::Other(_)) && cancel.load(Ordering::Relaxed) =>
            {
                return Err(cancelled_error());
            }
            Err(error) => {
                tracing::warn!(pts_us = keyframe_pts, %error, "thumbnail keyframe decode failed");
                failed_keyframes.insert(keyframe_pts, error.to_string());
            }
        }
    }
    if decoded_keyframes > 0
        && let Some(cache) = request.cache.as_ref()
        && let Err(error) = cache.enforce_quota(last_stored.as_deref())
    {
        tracing::warn!(%error, "could not enforce thumbnail .tpack quota");
    }

    let mut entries = Vec::new();
    let mut failures = Vec::new();
    for target in unique_targets {
        let keyframe_pts = target_keyframe.get(&target).copied().unwrap_or(target);
        if let Some(tile) = tiles.get(&keyframe_pts) {
            entries.push(ThumbnailEntry {
                requested_pts_us: target,
                keyframe_pts_us: keyframe_pts,
                tile: Arc::clone(tile),
                from_cache: cache_hit_keyframes.contains(&keyframe_pts),
            });
        } else {
            let message = failed_keyframes
                .get(&keyframe_pts)
                .cloned()
                .unwrap_or_else(|| "thumbnail keyframe unavailable".to_owned());
            failures.push(ThumbnailFailure {
                requested_pts_us: target,
                message,
            });
        }
    }
    Ok(ThumbnailBatchResult {
        asset_id: request.asset.id.clone(),
        asset_fingerprint,
        stream_index,
        entries,
        failures,
        keyframe_pts: stream_keyframes,
        decoded_keyframes,
        cached_keyframes,
    })
}

struct DecoderStreamInfo {
    index: i32,
    time_base: AVRational,
    base_us: TimeUs,
    base_stream_ts: i64,
    seek_start_ts: i64,
    video_delay: i32,
}

struct KeyframeDecoder {
    format: AVFormatContextInput,
    decoder: AVCodecContext,
    stream: DecoderStreamInfo,
    strict_iframe: bool,
    scaler: RgbaScaler,
}

impl KeyframeDecoder {
    fn open(
        path: &Path,
        requested_stream: Option<u32>,
        strict_iframe: bool,
    ) -> Result<Self, MediaError> {
        let format = open_media_input(path)?;
        Self::from_format(path, format, requested_stream, strict_iframe)
    }

    fn from_format(
        path: &Path,
        mut format: AVFormatContextInput,
        requested_stream: Option<u32>,
        strict_iframe: bool,
    ) -> Result<Self, MediaError> {
        let format_start_time = format.start_time;
        let (
            index,
            time_base,
            codec_id,
            codecpar,
            base_us,
            base_stream_ts_value,
            seek_start_ts,
            video_delay,
        ) = {
            let streams = format.streams();
            let picked = match requested_stream {
                Some(wanted) => streams.iter().find(|stream| {
                    u32::try_from(stream.index).ok() == Some(wanted)
                        && stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO
                }),
                None => select_video_stream(streams),
            };
            let Some(stream) = picked else {
                return Err(MediaError::Decode(format!(
                    "{} has no matching video stream",
                    path.display()
                )));
            };
            let time_base = sane_time_base(stream.time_base);
            let starts_us: Vec<Option<TimeUs>> = streams
                .iter()
                .map(|candidate| {
                    stream_start_us(candidate.start_time, sane_time_base(candidate.time_base))
                })
                .collect();
            let base_us = container_base_us(format_start_time, starts_us);
            let base_ts = base_stream_ts(base_us, time_base);
            let stream_start_ts = if stream.start_time != ffi::AV_NOPTS_VALUE {
                stream.start_time
            } else {
                base_ts
            };
            let seek_start_ts = base_ts.min(stream_start_ts).min(0);
            let codecpar: AVCodecParameters = (*stream.codecpar()).clone();
            let video_delay = codecpar.video_delay;
            (
                stream.index,
                time_base,
                codecpar.codec_id,
                codecpar,
                base_us,
                base_ts,
                seek_start_ts,
                video_delay,
            )
        };
        let codec = AVCodec::find_decoder(codec_id).ok_or_else(|| {
            MediaError::Unsupported(format!(
                "no FFmpeg video decoder for codec id {codec_id} in {}",
                path.display()
            ))
        })?;
        let mut decoder = open_cpu_video_decoder_single_thread(&codec, &codecpar, time_base)
            .map_err(|error| MediaError::Decode(format!("thumbnail decoder open: {error}")))?;
        if strict_iframe {
            // SAFETY: `decoder` is an owned, opened AVCodecContext not shared across threads;
            // FFmpeg reads skip_frame when packets are submitted.
            unsafe {
                (*decoder.as_mut_ptr()).skip_frame = ffi::AVDISCARD_NONKEY;
            }
        }
        for candidate in format.streams_mut() {
            if candidate.index != index {
                candidate.set_discard(ffi::AVDISCARD_ALL);
            }
        }
        Ok(Self {
            format,
            decoder,
            stream: DecoderStreamInfo {
                index,
                time_base,
                base_us,
                base_stream_ts: base_stream_ts_value,
                seek_start_ts,
                video_delay,
            },
            strict_iframe,
            scaler: RgbaScaler::new(),
        })
    }

    fn decode_iframe(
        &mut self,
        expected_pts_us: TimeUs,
        color: ColorMetadata,
        rotation_deg: i32,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, MediaError> {
        if !self.strict_iframe {
            return Err(MediaError::Decode(
                "thumbnail decoder is not configured for I-frame decoding".to_owned(),
            ));
        }
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        let seek_ts = if expected_pts_us <= 0 && self.stream.seek_start_ts < 0 {
            self.stream.seek_start_ts
        } else {
            seek_target_ts(
                self.stream.base_us,
                self.stream.time_base,
                expected_pts_us.saturating_add(1),
            )
        };
        if self.format.seek(self.stream.index, seek_ts, flags).is_err() {
            let fallback = if self.stream.seek_start_ts != self.stream.base_stream_ts {
                self.stream.base_stream_ts
            } else {
                0
            };
            self.format
                .seek(self.stream.index, fallback, flags)
                .map_err(|error| {
                    MediaError::Decode(format!("thumbnail keyframe seek failed: {error}"))
                })?;
        }
        self.decoder.flush_buffers();
        let tick = tick_us(
            i64::from(self.stream.time_base.num),
            i64::from(self.stream.time_base.den),
        );
        let tolerance = tick.saturating_mul(2).saturating_add(2);
        let mut packets_scanned = 0usize;
        let mut prior_keyframes = 0usize;
        'packets: loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled_error());
            }
            let packet = match self.format.read_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(%error, "thumbnail packet read failed");
                    return Err(MediaError::Decode(format!(
                        "thumbnail packet read failed: {error}"
                    )));
                }
            };
            if packet.stream_index != self.stream.index {
                continue;
            }
            packets_scanned = packets_scanned.saturating_add(1);
            if packets_scanned > MAX_PACKET_SCAN_PER_KEYFRAME {
                return Err(MediaError::Decode(
                    "thumbnail keyframe scan exceeded packet budget".to_owned(),
                ));
            }
            if i64::from(packet.flags) & i64::from(ffi::AV_PKT_FLAG_KEY) == 0 {
                continue;
            }
            let packet_pts = packet_timestamp_us(&packet, &self.stream);
            if let Some(pts) = packet_pts
                && pts.saturating_add(tolerance) < expected_pts_us
            {
                prior_keyframes = prior_keyframes.saturating_add(1);
                if prior_keyframes > MAX_KEYFRAMES_SCAN_PER_SEEK {
                    return Err(MediaError::Decode(format!(
                        "could not seek near keyframe {expected_pts_us}us"
                    )));
                }
                continue;
            }
            let mut frame_retries = 0u8;
            let sent = loop {
                match self.decoder.send_packet(Some(&packet)) {
                    Ok(()) => break true,
                    Err(RsmpegError::DecoderFullError) => {
                        frame_retries = frame_retries.saturating_add(1);
                        if frame_retries > 16 {
                            return Err(MediaError::Decode(
                                "thumbnail decoder did not accept keyframe packet".to_owned(),
                            ));
                        }
                        match self.receive_frame(cancel)? {
                            Some(frame) => {
                                if let Some(tile) = self.frame_candidate(
                                    &frame,
                                    expected_pts_us,
                                    tolerance,
                                    color,
                                    rotation_deg,
                                )? {
                                    return Ok(tile);
                                }
                            }
                            None => self.decoder.flush_buffers(),
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "thumbnail keyframe packet rejected");
                        break false;
                    }
                }
            };
            if !sent {
                continue 'packets;
            }
            let frame = match self.receive_frame(cancel)? {
                Some(frame) => frame,
                None => {
                    let drain_sent = self.decoder.send_packet(None).is_ok();
                    let drained = if drain_sent {
                        self.receive_frame(cancel)?
                    } else {
                        None
                    };
                    // Never leave the decoder in EOF/drain state before scanning more packets.
                    self.decoder.flush_buffers();
                    match drained {
                        Some(frame) => frame,
                        None => continue 'packets,
                    }
                }
            };
            if let Some(tile) =
                self.frame_candidate(&frame, expected_pts_us, tolerance, color, rotation_deg)?
            {
                return Ok(tile);
            }
        }
        Err(MediaError::Decode(format!(
            "no I-frame decoded near {expected_pts_us}us"
        )))
    }

    fn frame_candidate(
        &mut self,
        frame: &AVFrame,
        expected_pts_us: TimeUs,
        tolerance: TimeUs,
        color: ColorMetadata,
        rotation_deg: i32,
    ) -> Result<Option<Vec<u8>>, MediaError> {
        if frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || frame.decode_error_flags != 0 {
            tracing::warn!(
                pts_us = expected_pts_us,
                "thumbnail frame reported corrupt flags; skipping"
            );
            return Err(MediaError::Decode(
                "thumbnail keyframe marked corrupt".to_owned(),
            ));
        }
        let frame_pts = frame_timestamp_us(frame, &self.stream, expected_pts_us);
        if self.strict_iframe && frame_pts.saturating_add(tolerance) < expected_pts_us {
            return Ok(None);
        }
        if self.strict_iframe && frame_pts > expected_pts_us.saturating_add(tolerance) {
            return Err(MediaError::Decode(format!(
                "thumbnail seek landed on later keyframe at {frame_pts}us instead of {expected_pts_us}us"
            )));
        }
        render_tile_from_av_frame(&mut self.scaler, frame, color, rotation_deg).map(Some)
    }

    fn decode_still(
        &mut self,
        color: ColorMetadata,
        rotation_deg: i32,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, MediaError> {
        let mut packets = 0usize;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled_error());
            }
            let packet = match self.format.read_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(error) => {
                    return Err(MediaError::Decode(format!(
                        "thumbnail image packet read failed: {error}"
                    )));
                }
            };
            if packet.stream_index != self.stream.index {
                continue;
            }
            packets = packets.saturating_add(1);
            if packets > 64 {
                break;
            }
            if self.decoder.send_packet(Some(&packet)).is_err() {
                continue;
            }
            if let Some(frame) = self.receive_frame(cancel)? {
                return self.render_still_frame(&frame, color, rotation_deg);
            }
        }
        let _ = self.decoder.send_packet(None);
        if let Some(frame) = self.receive_frame(cancel)? {
            return self.render_still_frame(&frame, color, rotation_deg);
        }
        Err(MediaError::Decode(
            "no thumbnail image frame decoded".to_owned(),
        ))
    }

    fn render_still_frame(
        &mut self,
        frame: &AVFrame,
        color: ColorMetadata,
        rotation_deg: i32,
    ) -> Result<Vec<u8>, MediaError> {
        if frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || frame.decode_error_flags != 0 {
            tracing::warn!("thumbnail image frame reported corrupt flags; skipping");
            return Err(MediaError::Decode(
                "thumbnail image frame marked corrupt".to_owned(),
            ));
        }
        render_tile_from_av_frame(&mut self.scaler, frame, color, rotation_deg)
    }

    fn receive_frame(&mut self, cancel: &AtomicBool) -> Result<Option<AVFrame>, MediaError> {
        let mut errors = 0u8;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled_error());
            }
            match self.decoder.receive_frame() {
                Ok(frame) => return Ok(Some(frame)),
                Err(RsmpegError::DecoderDrainError) | Err(RsmpegError::DecoderFlushedError) => {
                    return Ok(None);
                }
                Err(error) => {
                    errors = errors.saturating_add(1);
                    if errors >= 16 {
                        return Err(MediaError::Decode(format!(
                            "thumbnail receive_frame failed: {error}"
                        )));
                    }
                }
            }
        }
    }
}

fn sane_time_base(time_base: AVRational) -> AVRational {
    if time_base.num <= 0 || time_base.den <= 0 {
        AVRational {
            num: 1,
            den: 1_000_000,
        }
    } else {
        time_base
    }
}

fn packet_timestamp_us(packet: &AVPacket, stream: &DecoderStreamInfo) -> Option<TimeUs> {
    let timestamp = if packet.pts != ffi::AV_NOPTS_VALUE {
        packet.pts
    } else if packet.dts != ffi::AV_NOPTS_VALUE && stream.video_delay == 0 {
        packet.dts
    } else {
        return None;
    };
    let raw = stream_ts_to_us(timestamp, stream.time_base);
    Some(normalized_pts_us(raw, stream.base_us))
}

fn frame_timestamp_us(frame: &AVFrame, stream: &DecoderStreamInfo, fallback: TimeUs) -> TimeUs {
    let raw = if frame.best_effort_timestamp != ffi::AV_NOPTS_VALUE {
        frame.best_effort_timestamp
    } else {
        frame.pts
    };
    if raw == ffi::AV_NOPTS_VALUE {
        fallback
    } else {
        normalized_pts_us(stream_ts_to_us(raw, stream.time_base), stream.base_us)
    }
}

fn rotation_quarters(rotation_deg: i32) -> u32 {
    let degrees = rotation_deg.rem_euclid(360);
    match degrees {
        45..=134 => 1,
        135..=224 => 2,
        225..=315 => 3,
        _ => 0,
    }
}

fn composite_rgba_over_black(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        if pixel[3] == 255 {
            continue;
        }
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
        pixel[3] = 255;
    }
}

fn rotate_rgba_quarter_turns(
    src: Vec<u8>,
    width: u32,
    height: u32,
    quarters: u32,
) -> Result<Vec<u8>, MediaError> {
    let quarters = quarters & 3;
    let width_usize = usize::try_from(width)
        .map_err(|_| MediaError::Decode("thumbnail width overflow".to_owned()))?;
    let height_usize = usize::try_from(height)
        .map_err(|_| MediaError::Decode("thumbnail height overflow".to_owned()))?;
    let expected = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| MediaError::Decode("thumbnail dimensions overflow".to_owned()))?;
    if src.len() != expected {
        return Err(MediaError::Decode(format!(
            "thumbnail buffer has {} bytes, expected {expected}",
            src.len()
        )));
    }
    if quarters == 0 {
        return Ok(src);
    }
    let (dst_w, dst_h) = if quarters % 2 == 1 {
        (height_usize, width_usize)
    } else {
        (width_usize, height_usize)
    };
    let mut dst = vec![0u8; expected];
    for y in 0..height_usize {
        for x in 0..width_usize {
            let (dx, dy) = match quarters {
                1 => (y, width_usize - 1 - x),
                2 => (width_usize - 1 - x, height_usize - 1 - y),
                3 => (height_usize - 1 - y, x),
                _ => (x, y),
            };
            let src_offset = (y * width_usize + x) * 4;
            let dst_offset = (dy * dst_w + dx) * 4;
            dst[dst_offset..dst_offset + 4].copy_from_slice(&src[src_offset..src_offset + 4]);
        }
    }
    debug_assert_eq!(dst.len(), dst_w.saturating_mul(dst_h).saturating_mul(4));
    Ok(dst)
}

fn render_tile_from_av_frame(
    scaler: &mut RgbaScaler,
    frame: &AVFrame,
    color: ColorMetadata,
    rotation_deg: i32,
) -> Result<Vec<u8>, MediaError> {
    let width = u32::try_from(frame.width)
        .ok()
        .filter(|width| *width > 0)
        .ok_or_else(|| MediaError::Decode("thumbnail frame has invalid width".to_owned()))?;
    let height = u32::try_from(frame.height)
        .ok()
        .filter(|height| *height > 0)
        .ok_or_else(|| MediaError::Decode("thumbnail frame has invalid height".to_owned()))?;
    let quarters = rotation_quarters(rotation_deg);
    let aspect = if quarters % 2 == 1 {
        f64::from(height) / f64::from(width)
    } else {
        f64::from(width) / f64::from(height)
    };
    let tile_aspect = f64::from(THUMBNAIL_WIDTH) / f64::from(THUMBNAIL_HEIGHT);
    let (fit_w, fit_h) = if aspect >= tile_aspect {
        (
            THUMBNAIL_WIDTH,
            ((f64::from(THUMBNAIL_WIDTH) / aspect).round() as u32).clamp(1, THUMBNAIL_HEIGHT),
        )
    } else {
        (
            ((f64::from(THUMBNAIL_HEIGHT) * aspect).round() as u32).clamp(1, THUMBNAIL_WIDTH),
            THUMBNAIL_HEIGHT,
        )
    };
    let (scale_w, scale_h) = if quarters % 2 == 1 {
        (fit_h, fit_w)
    } else {
        (fit_w, fit_h)
    };
    let mut scaled = scaler.scale(frame, scale_w, scale_h, color)?;
    composite_rgba_over_black(&mut scaled);
    let upright = rotate_rgba_quarter_turns(scaled, scale_w, scale_h, quarters)?;
    if fit_w == THUMBNAIL_WIDTH && fit_h == THUMBNAIL_HEIGHT {
        return Ok(upright);
    }
    let mut tile = vec![0u8; THUMBNAIL_BYTES];
    for pixel in tile.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&[0, 0, 0, 255]);
    }
    let offset_x = (THUMBNAIL_WIDTH - fit_w) / 2;
    let offset_y = (THUMBNAIL_HEIGHT - fit_h) / 2;
    let row_len = fit_w as usize * 4;
    let tile_stride = THUMBNAIL_WIDTH as usize * 4;
    for (row_index, row) in upright.chunks_exact(row_len).enumerate() {
        let dst_start = (offset_y as usize + row_index) * tile_stride + offset_x as usize * 4;
        let dst_end = dst_start + row_len;
        let Some(dst) = tile.get_mut(dst_start..dst_end) else {
            return Err(MediaError::Decode(
                "thumbnail letterbox bounds overflow".to_owned(),
            ));
        };
        dst.copy_from_slice(row);
    }
    Ok(tile)
}

/// Decodes a dedicated preview frame as upright RGBA.
///
/// `fast` selects the first decodable I-frame near `target`. Otherwise the exact frame covering
/// `target` is decoded. Output is capped to `max_width x max_height` without upscaling and never
/// comes from the filmstrip atlas.
pub fn preview_rgba(
    path: &Path,
    metadata: &kerframe_core::AssetMetadata,
    target: TimeUs,
    fast: bool,
    max_width: u32,
    max_height: u32,
    cancel: &AtomicBool,
) -> Result<(u32, u32, Vec<u8>), MediaError> {
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_error());
    }
    let mut decoder = KeyframeDecoder::open(path, None, fast)?;
    decoder.scaler.set_fast_filter();
    if target > 0 {
        let seek_ts = seek_target_ts(decoder.stream.base_us, decoder.stream.time_base, target);
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        decoder
            .format
            .seek(decoder.stream.index, seek_ts, flags)
            .map_err(|error| MediaError::Decode(format!("preview seek failed: {error}")))?;
        decoder.decoder.flush_buffers();
    }
    let mut best: Option<AVFrame> = None;
    let mut consecutive_packet_errors = 0u8;
    'decode: loop {
        if cancel.load(Ordering::Acquire) {
            return Err(cancelled_error());
        }
        let packet = match decoder.format.read_packet() {
            Ok(Some(packet)) => Some(packet),
            Ok(None) => None,
            Err(error) => {
                return Err(MediaError::Decode(format!(
                    "preview packet read failed: {error}"
                )));
            }
        };
        let Some(packet) = packet else {
            let _ = decoder.decoder.send_packet(None);
            let (_, done) = drain_preview_frames(&mut decoder, target, fast, cancel, &mut best)?;
            if done {
                break 'decode;
            }
            break;
        };
        if packet.stream_index != decoder.stream.index {
            continue;
        }
        if fast && i64::from(packet.flags) & i64::from(ffi::AV_PKT_FLAG_KEY) == 0 {
            continue;
        }
        let mut retries = 0u8;
        loop {
            match decoder.decoder.send_packet(Some(&packet)) {
                Ok(()) => {
                    consecutive_packet_errors = 0;
                    break;
                }
                Err(RsmpegError::DecoderFullError) => {
                    let (_, done) =
                        drain_preview_frames(&mut decoder, target, fast, cancel, &mut best)?;
                    if done {
                        break 'decode;
                    }
                    retries = retries.saturating_add(1);
                    if retries > 64 {
                        return Err(MediaError::Decode(
                            "preview decoder stayed full while resending packet".to_owned(),
                        ));
                    }
                }
                Err(error) => {
                    consecutive_packet_errors = consecutive_packet_errors.saturating_add(1);
                    if consecutive_packet_errors >= 16 {
                        return Err(MediaError::Decode(format!(
                            "preview packet rejected 16 times in a row: {error}"
                        )));
                    }
                    continue 'decode;
                }
            }
        }
        let (valid, done) = drain_preview_frames(&mut decoder, target, fast, cancel, &mut best)?;
        if done {
            break 'decode;
        }
        if fast && !valid {
            let _ = decoder.decoder.send_packet(None);
            let (valid_after_drain, done) =
                drain_preview_frames(&mut decoder, target, fast, cancel, &mut best)?;
            if done {
                break 'decode;
            }
            if !valid_after_drain {
                // Corrupt or empty keyframe: reset decoder state and continue scanning for the
                // next keyframe packet without walking through the rest of this GOP.
                decoder.decoder.flush_buffers();
            }
        }
    }
    let frame = best.ok_or_else(|| MediaError::Decode("no preview frame decoded".to_owned()))?;
    if frame.width <= 0 || frame.height <= 0 || cancel.load(Ordering::Acquire) {
        return if cancel.load(Ordering::Acquire) {
            Err(cancelled_error())
        } else {
            Err(MediaError::Decode(
                "preview frame has invalid dimensions".to_owned(),
            ))
        };
    }
    let quarters = rotation_quarters(metadata.rotation_deg);
    let (mut width, mut height) = (frame.width as u32, frame.height as u32);
    if quarters % 2 == 1 {
        std::mem::swap(&mut width, &mut height);
    }
    let max_width = f64::from(max_width.max(1));
    let max_height = f64::from(max_height.max(1));
    let scale = (max_width / f64::from(width))
        .min(max_height / f64::from(height))
        .min(1.0);
    let (width, height) = (
        ((f64::from(width) * scale).round() as u32).max(1),
        ((f64::from(height) * scale).round() as u32).max(1),
    );
    let (scaled_width, scaled_height) = if quarters % 2 == 1 {
        (height, width)
    } else {
        (width, height)
    };
    let mut bytes = decoder
        .scaler
        .scale(&frame, scaled_width, scaled_height, metadata.color)?;
    composite_rgba_over_black(&mut bytes);
    let rotated = rotate_rgba_quarter_turns(bytes, scaled_width, scaled_height, quarters)?;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| MediaError::Decode("preview dimensions overflow".to_owned()))?;
    if width == 0 || height == 0 || rotated.len() != expected {
        return Err(MediaError::Decode(format!(
            "preview frame buffer has {} bytes, expected {expected}",
            rotated.len()
        )));
    }
    Ok((width, height, rotated))
}

fn drain_preview_frames(
    decoder: &mut KeyframeDecoder,
    target: TimeUs,
    fast: bool,
    cancel: &AtomicBool,
    best: &mut Option<AVFrame>,
) -> Result<(bool, bool), MediaError> {
    let mut valid = false;
    while let Some(frame) = decoder.receive_frame(cancel)? {
        if corrupt_frame(&frame) {
            continue;
        }
        valid = true;
        let pts = frame_timestamp_us(&frame, &decoder.stream, target);
        if pts > target && best.is_some() {
            return Ok((valid, true));
        }
        *best = Some(frame);
        if fast || pts >= target {
            return Ok((valid, true));
        }
    }
    Ok((valid, false))
}

fn corrupt_frame(frame: &AVFrame) -> bool {
    frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || frame.decode_error_flags != 0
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
    use super::{
        AssetFingerprint, THUMBNAIL_BYTES, THUMBNAIL_HEIGHT, THUMBNAIL_WIDTH, TPACK_HEADER_SIZE,
        TpackHeader, composite_rgba_over_black, crc32, rotate_rgba_quarter_turns,
        rotation_quarters,
    };

    #[test]
    fn thumbnail_rotation_quarters_and_composite_over_black() {
        assert_eq!(rotation_quarters(0), 0);
        assert_eq!(rotation_quarters(90), 1);
        assert_eq!(rotation_quarters(180), 2);
        assert_eq!(rotation_quarters(270), 3);
        assert_eq!(rotation_quarters(-90), 3);
        let src = vec![
            255, 0, 0, 255, 0, 255, 0, 255, // [red, green] 2×1
        ];
        let rotated = rotate_rgba_quarter_turns(src, 2, 1, 1).expect("rotate");
        assert_eq!(rotated, vec![0, 255, 0, 255, 255, 0, 0, 255]);
        let mut pixel = vec![100, 200, 50, 128];
        composite_rgba_over_black(&mut pixel);
        assert_eq!(pixel, vec![50, 100, 25, 255]);
    }

    #[test]
    fn tpack_header_roundtrip_and_crc_detect_corruption() {
        let source = crate::paths::SourceFingerprint {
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
