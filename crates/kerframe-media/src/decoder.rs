//! `rsmpeg`-based frame decoder and [`MediaEngine`]: the real [`FrameProvider`] / decoder
//! implementation for video, single images and image sequences.
//!
//! - Video sessions own one decoder per asset/stream/lane, try platform hardware acceleration via
//!   [`crate::hwaccel`] using shared per-engine device contexts (skipping codecs without a
//!   matching `AVCodecHWConfig`), and retry the next hardware candidate before CPU fallback when
//!   a hardware session fails mid-decode. Sequential forward requests continue decoding from the
//!   current decoder position with one-frame lookahead; indexed backward jumps or costlier
//!   forward jumps seek to the previous keyframe. The returned PTS never exceeds the target. All streams share one container time base
//!   from [`crate::timeline`]. Alpha-marked streams (WebM VP9/VP8) decode with the
//!   alpha-preserving `libvpx` decoders on CPU so `yuva420p` planes survive.
//! - Images decode once and ignore the requested time; image sequences pick the frame index from
//!   `source_time_us` and `asset.metadata.fps`, cache the directory listing by parent-directory
//!   mtime/size, fingerprint only the requested frame, and key cached frames by the quantized
//!   frame timestamp (so requests inside one frame hit the cache).
//! - Every cached frame stores `VideoFrame` (`FramePayload::Cpu(Arc<CpuPlanes>)`) without nested
//!   `Arc` indirection and is invalidated when the resolved source path, file fingerprint or sequence
//!   directory listing changes.
//! - Native layouts capture a zero-copy FFmpeg `AVFrame` handle (`OwnedAvFrame`); planar 10-bit
//!   repacking and `libswscale` conversions reuse a bounded [`crate::buffer_pool::ByteBufferPool`].
//!
//! Decode errors never panic: they are logged with `tracing::warn!` and returned as
//! [`MediaError::Decode`] so the renderer can draw its placeholder.
//!
//! ```no_run
//! use std::path::Path;
//! use kerframe_core::AssetId;
//! use kerframe_media::{FrameProvider, FrameRequest, MediaEngine, asset_from_probe, probe_file};
//!
//! let probe = probe_file(Path::new("clip.mp4"))?;
//! let asset = asset_from_probe(AssetId::from("a1"), Path::new("clip.mp4"), Path::new("."), &probe);
//! let mut engine = MediaEngine::new();
//! let set = engine.frames(&FrameRequest::new(&asset, 500_000))?;
//! assert!(set.frames[0].validate_layout().is_ok());
//! # Ok::<(), kerframe_media::MediaError>(())
//! ```
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use directories::ProjectDirs;
use kerframe_core::{
    APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER, Asset, AssetId, AssetKind, AssetMetadata,
    ColorMetadata, EncoderInfo, Rational, TimeUs, TrackId,
};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters};
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::avutil::{AVFrame, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rustc_hash::FxHashMap;

use crate::buffer_pool::{BufferPoolStats, ByteBufferPool};
use crate::cache::{CacheStats, FrameCache, FrameCacheConfig, FrameCacheKey};
use crate::contract::{
    FrameProvider, FrameRequest, FrameSet, MAX_FRAME_OFFSETS, MediaError, VideoFrame,
};
use crate::frame_convert::video_frame_from_av_frame;
use crate::hwaccel::{HwDeviceCache, open_video_decoder};
use crate::paths::{
    SourceFingerprint, ensure_online, fingerprint_file, is_image_path, open_media_input,
    parse_printf_pattern, resolve_asset_file_in, sequence_frame_paths, split_trailing_number,
};
use crate::probe::{DEFAULT_IMAGE_SEQUENCE_FPS, ProbeResult, probe_file};
use crate::pts_index::{
    FramePtsIndex, IndexStream, PtsIndexJob, resolve_stream, select_video_stream,
};
use crate::timeline::{
    DecodeStats, base_stream_ts, container_base_us, normalized_pts_us, seek_target_ts,
    stream_start_us, stream_ts_to_us,
};

/// Maximum number of simultaneously open per-asset video decoder sessions.
const MAX_OPEN_SESSIONS: usize = 8;
const MAX_MEMORY_PTS_INDEXES: usize = 16;
/// Forward sequential decode window before falling back to a keyframe seek.
const FORWARD_DECODE_WINDOW_US: TimeUs = 2_000_000;
/// Bound on per-asset source-stamp records.
const MAX_SOURCE_STAMPS: usize = 256;
/// Bound on cached sequence directory listings.
const MAX_SEQUENCE_LISTINGS: usize = 64;
/// Bound on per-frame sequence fingerprints.
const MAX_SEQUENCE_FRAME_STAMPS: usize = 4096;

#[derive(Clone, PartialEq, Eq, Hash)]
struct VideoSessionKey {
    asset: AssetId,
    stream_index: u32,
    lane: Option<TrackId>,
    lane_slot: u8,
}

struct CachedVideoIndex {
    index: Option<Arc<FramePtsIndex>>,
    last_used: u64,
}

struct SessionEntry {
    session: VideoSession,
    last_used: u64,
}

struct StreamResolution {
    is_primary: bool,
    index: Option<Arc<FramePtsIndex>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirStamp {
    mtime_ns: i64,
    len: u64,
    dev: u64,
    ino: u64,
}

fn dir_stamp(path: &Path) -> Option<DirStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let (mtime_ns, dev, ino) = {
        use std::os::unix::fs::MetadataExt as _;
        (
            metadata
                .mtime()
                .saturating_mul(1_000_000_000)
                .saturating_add(metadata.mtime_nsec()),
            metadata.dev(),
            metadata.ino(),
        )
    };
    #[cfg(not(unix))]
    let (mtime_ns, dev, ino) = {
        let nanos = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        (nanos, 0u64, 0u64)
    };
    Some(DirStamp {
        mtime_ns,
        len: metadata.len(),
        dev,
        ino,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SequenceKey {
    Directory(PathBuf),
    Pattern {
        directory: PathBuf,
        prefix: String,
        width: usize,
        suffix: String,
    },
    Concrete {
        directory: PathBuf,
        prefix: String,
        suffix: String,
    },
    Single(PathBuf),
}

#[derive(Clone)]
struct SequenceEntry {
    frames: Vec<PathBuf>,
    dir_stamp: Option<DirStamp>,
    last_used: u64,
}

#[derive(Clone, PartialEq, Eq)]
enum SourceStamp {
    File(SourceFingerprint),
    Sequence {
        key: SequenceKey,
        dir_stamp: Option<DirStamp>,
        frame_count: usize,
    },
}

struct SequenceResolution {
    key: SequenceKey,
    dir_stamp: Option<DirStamp>,
    frame_count: usize,
    frame_index: usize,
    frame_path: PathBuf,
}

/// Media engine: decoding front-end that implements [`FrameProvider`] on top of `rsmpeg`.
///
/// Holds an LRU frame cache, a bounded LRU set of reusable decoder sessions, shared hardware
/// device contexts, bounded sequence source caches and an optional project directory used to
/// resolve relative asset paths. Create one engine per render/worker thread; the engine is `Send`
/// but not shared across threads.
pub struct MediaEngine {
    cache: FrameCache,
    buffer_pool: ByteBufferPool,
    sessions: FxHashMap<VideoSessionKey, SessionEntry>,
    primary_streams: FxHashMap<AssetId, u32>,
    pts_indexes: FxHashMap<(AssetId, i32), CachedVideoIndex>,
    pts_index_jobs: FxHashMap<(AssetId, i32), PtsIndexJob>,
    pts_cache_dir: Option<PathBuf>,
    allow_hw: bool,
    project_dir: Option<PathBuf>,
    peaks_cache_dir: Option<PathBuf>,
    source_stamps: FxHashMap<AssetId, (SourceStamp, u64)>,
    sequence_cache: FxHashMap<SequenceKey, SequenceEntry>,
    sequence_frame_stamps: FxHashMap<(AssetId, usize), (SourceFingerprint, u64)>,
    hw_devices: HwDeviceCache,
    stats: Cell<DecodeStats>,
    clock: u64,
}

fn default_pts_cache_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("KERFRAME_DIAGNOSTICS_DIR")
        && !custom.is_empty()
    {
        return Some(Path::new(&custom).join("cache").join("ptsidx"));
    }
    ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_APPLICATION)
        .map(|dirs| dirs.cache_dir().join("ptsidx"))
}

impl Default for MediaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaEngine {
    /// Creates an engine with the default frame-cache limits and hardware decode enabled.
    pub fn new() -> Self {
        Self::with_cache_config(FrameCacheConfig::default())
    }

    /// Creates an engine with explicit cache limits.
    pub fn with_cache_config(config: FrameCacheConfig) -> Self {
        Self {
            cache: FrameCache::new(config),
            buffer_pool: ByteBufferPool::default(),
            sessions: FxHashMap::default(),
            primary_streams: FxHashMap::default(),
            pts_indexes: FxHashMap::default(),
            pts_index_jobs: FxHashMap::default(),
            pts_cache_dir: default_pts_cache_dir(),
            allow_hw: true,
            project_dir: None,
            peaks_cache_dir: None,
            source_stamps: FxHashMap::default(),
            sequence_cache: FxHashMap::default(),
            sequence_frame_stamps: FxHashMap::default(),
            hw_devices: HwDeviceCache::new(),
            stats: Cell::new(DecodeStats::default()),
            clock: 0,
        }
    }

    /// Enables or disables hardware-accelerated video decode attempts (builder style).
    pub fn with_hardware_decode(mut self, enabled: bool) -> Self {
        self.allow_hw = enabled;
        self.sessions.clear();
        self.hw_devices = HwDeviceCache::new();
        self
    }

    /// Configures the project root used to resolve relative asset paths (builder style).
    pub fn with_project_dir(mut self, project_dir: impl Into<PathBuf>) -> Self {
        self.project_dir = Some(project_dir.into());
        self
    }

    /// Overrides the `.peaks` cache directory (builder style; useful for isolated tests).
    pub fn with_peaks_cache_dir(mut self, cache_dir: impl Into<PathBuf>) -> Self {
        self.peaks_cache_dir = Some(cache_dir.into());
        self
    }

    /// Sets or clears the project root used to resolve relative asset paths.
    pub fn set_project_dir(&mut self, project_dir: Option<PathBuf>) {
        self.project_dir = project_dir;
    }

    /// Returns the configured project directory, if any.
    pub fn project_dir(&self) -> Option<&Path> {
        self.project_dir.as_deref()
    }

    /// Convenience wrapper around [`probe_file`].
    pub fn probe(&self, path: &Path) -> Result<ProbeResult, MediaError> {
        probe_file(path)
    }

    /// Convenience wrapper around [`crate::detect_encoders`].
    pub fn detect_encoders(&self) -> Vec<EncoderInfo> {
        crate::encoders::detect_encoders()
    }

    /// Returns accumulated decode diagnostics (seeks and decoded video frames).
    pub fn decode_stats(&self) -> DecodeStats {
        self.stats.get()
    }

    /// Resets accumulated decode diagnostics.
    pub fn reset_decode_stats(&mut self) {
        self.stats.set(DecodeStats::default());
    }

    /// Decodes an audio chunk using this engine's project directory for path resolution.
    pub fn decode_audio_chunk(
        &self,
        asset: &Asset,
        stream_index: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<crate::audio::AudioChunk, MediaError> {
        let mut stats = self.stats.get();
        let result = crate::audio::decode_audio_chunk_in_with_stats(
            asset,
            self.project_dir.as_deref(),
            stream_index,
            start_us,
            duration_us,
            &mut stats,
        );
        self.stats.set(stats);
        result
    }

    /// Computes waveform peaks using this engine's project directory for path resolution.
    pub fn compute_peaks(
        &self,
        asset: &Asset,
        stream_index: u32,
        step_ms: u32,
    ) -> Result<kerframe_core::AudioPeaks, MediaError> {
        crate::peaks::compute_peaks_in(asset, self.project_dir.as_deref(), stream_index, step_ms)
    }

    /// Loads or computes waveform peaks using this engine's project and optional cache directory.
    pub fn load_or_compute_peaks(
        &self,
        asset: &Asset,
        stream_index: u32,
        step_ms: u32,
    ) -> Result<kerframe_core::AudioPeaks, MediaError> {
        match self.peaks_cache_dir.as_deref() {
            Some(cache_dir) => crate::peaks::load_or_compute_peaks_in_cache_dir(
                asset,
                self.project_dir.as_deref(),
                cache_dir,
                stream_index,
                step_ms,
            ),
            None => crate::peaks::load_or_compute_peaks_in(
                asset,
                self.project_dir.as_deref(),
                stream_index,
                step_ms,
            ),
        }
    }

    /// Resolves the `.peaks` cache path for an asset using this engine's project directory.
    pub fn peaks_cache_path(&self, asset: &Asset, stream_index: u32) -> Option<PathBuf> {
        crate::peaks::peaks_cache_path_in(asset, self.project_dir.as_deref(), stream_index)
    }

    /// Spawns background peaks generation using this engine's project directory.
    pub fn spawn_peaks_generation(
        &self,
        asset: Asset,
        stream_index: u32,
        step_ms: u32,
    ) -> crossbeam_channel::Receiver<Result<kerframe_core::AudioPeaks, MediaError>> {
        crate::peaks::spawn_peaks_generation_in(
            asset,
            self.project_dir.clone(),
            stream_index,
            step_ms,
        )
    }

    /// Persists expensive packet-header PTS indexes in the caller's cache dir.
    #[must_use]
    pub fn with_pts_index_cache_dir(mut self, path: PathBuf) -> Self {
        self.pts_cache_dir = Some(path);
        self
    }

    /// Current host repacking/swscale buffer-pool counters (`0` allocations on native zero-copy).
    pub fn buffer_pool_stats(&self) -> BufferPoolStats {
        self.buffer_pool.stats()
    }

    /// Current frame-cache counters.
    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }

    /// Drops cached frames while keeping open video decoder sessions.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Closes all open video decoder sessions.
    pub fn close_decoder_sessions(&mut self) {
        self.sessions.clear();
    }

    /// Decodes the frame of `asset` at `source_time_us` (negative values are treated as `0`).
    ///
    /// Repeated requests for the same canonical frame key are served from the LRU cache via single-`Arc`
    /// plane sharing as long as the resolved source path and fingerprint are unchanged. Returns
    /// [`MediaError::AssetOffline`] when the asset is marked missing or its file cannot be resolved,
    /// and [`MediaError::Decode`] / [`MediaError::Unsupported`] for corrupt or non-visual media.
    pub fn decode_frame_at(
        &mut self,
        asset: &Asset,
        source_time_us: TimeUs,
    ) -> Result<VideoFrame, MediaError> {
        self.decode_frame_for(asset, source_time_us, None, None, 0)
    }

    fn decode_frame_for(
        &mut self,
        asset: &Asset,
        source_time_us: TimeUs,
        stream_index: Option<u32>,
        lane: Option<&TrackId>,
        lane_slot: u8,
    ) -> Result<VideoFrame, MediaError> {
        ensure_online(asset)?;
        if matches!(asset.kind, AssetKind::Audio | AssetKind::Lut) {
            return Err(MediaError::Unsupported(format!(
                "asset {} ({:?}) has no video frames",
                asset.id, asset.kind
            )));
        }
        let clamped = source_time_us.max(0);
        match asset.kind {
            AssetKind::Image => {
                let path = resolve_asset_file_in(asset, self.project_dir.as_deref())
                    .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
                let fingerprint = fingerprint_file(&path)
                    .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
                if self.update_source_stamp(&asset.id, SourceStamp::File(fingerprint)) {
                    self.invalidate_asset_media(&asset.id);
                }
                let key: FrameCacheKey = (asset.id.clone(), 0);
                if let Some(frame) = self.cache.get(&key) {
                    return Ok(frame);
                }
                let frame = decode_first_frame(&path, asset.metadata.color, &self.buffer_pool)?;
                self.cache.insert(key, frame.clone());
                Ok(frame)
            }
            AssetKind::Video => {
                self.poll_pts_index_jobs();
                let (path, fingerprint) = self.prepare_video_source(asset)?;
                let resolution = self
                    .resolve_request_resolution(
                        asset,
                        &path,
                        &fingerprint,
                        stream_index,
                        lane,
                        lane_slot,
                    )
                    .unwrap_or_else(|error| {
                        tracing::debug!(
                            asset = %asset.id,
                            error = %error,
                            "video stream metadata unavailable before decode"
                        );
                        StreamResolution {
                            is_primary: stream_index.is_none(),
                            index: None,
                        }
                    });
                self.decode_video_resolved(
                    asset,
                    &path,
                    &fingerprint,
                    clamped,
                    stream_index,
                    &resolution,
                    lane,
                    lane_slot,
                )
            }
            AssetKind::ImageSequence => self.decode_sequence_frame(asset, clamped),
            AssetKind::Audio | AssetKind::Lut => Err(MediaError::Unsupported(format!(
                "asset {} ({:?}) has no video frames",
                asset.id, asset.kind
            ))),
        }
    }

    fn prepare_video_source(
        &mut self,
        asset: &Asset,
    ) -> Result<(PathBuf, SourceFingerprint), MediaError> {
        let path = resolve_asset_file_in(asset, self.project_dir.as_deref())
            .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
        let fingerprint =
            fingerprint_file(&path).ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
        if self.update_source_stamp(&asset.id, SourceStamp::File(fingerprint.clone())) {
            self.invalidate_asset_media(&asset.id);
        }
        Ok((path, fingerprint))
    }

    fn invalidate_asset_media(&mut self, asset_id: &AssetId) {
        self.cache.remove_asset(asset_id);
        self.sessions.retain(|key, _| key.asset != *asset_id);
        self.primary_streams.remove(asset_id);
        self.pts_indexes.retain(|(id, _), _| id != asset_id);
        self.pts_index_jobs.retain(|(id, _), _| id != asset_id);
    }

    fn poll_pts_index_jobs(&mut self) {
        let keys: Vec<_> = self.pts_index_jobs.keys().cloned().collect();
        for key in keys {
            let outcome = match self.pts_index_jobs.get(&key) {
                Some(job) => match job.try_recv() {
                    Ok(result) => Some(result),
                    Err(crossbeam_channel::TryRecvError::Disconnected) => Some(Err(
                        MediaError::Other("PTS index worker disconnected".to_owned()),
                    )),
                    Err(crossbeam_channel::TryRecvError::Empty) => None,
                },
                None => None,
            };
            if let Some(result) = outcome {
                self.pts_index_jobs.remove(&key);
                let clock = self.next_clock();
                let index = match result {
                    Ok(index) => Some(Arc::new(index)),
                    Err(error) => {
                        tracing::debug!(
                            asset = %key.0,
                            stream = key.1,
                            error = %error,
                            "packet PTS index unavailable; using decoder timestamps"
                        );
                        None
                    }
                };
                self.store_pts_index(key, index, clock);
            }
        }
    }

    fn store_pts_index(
        &mut self,
        key: (AssetId, i32),
        index: Option<Arc<FramePtsIndex>>,
        clock: u64,
    ) {
        if let Some(cached) = self.pts_indexes.get_mut(&key) {
            cached.index = index;
            cached.last_used = clock;
            return;
        }
        if self.pts_indexes.len() >= MAX_MEMORY_PTS_INDEXES
            && let Some(oldest) = self
                .pts_indexes
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(oldest_key, _)| oldest_key.clone())
        {
            self.pts_indexes.remove(&oldest);
        }
        self.pts_indexes.insert(
            key,
            CachedVideoIndex {
                index,
                last_used: clock,
            },
        );
    }

    fn attach_pts_index(
        &mut self,
        asset_id: &AssetId,
        path: &Path,
        fingerprint: &SourceFingerprint,
        stream: IndexStream,
    ) -> Option<Arc<FramePtsIndex>> {
        let map_key = (asset_id.clone(), stream.index);
        let clock = self.next_clock();
        if let Some(cached) = self.pts_indexes.get_mut(&map_key) {
            cached.last_used = clock;
            return cached.index.clone();
        }
        if self.pts_index_jobs.contains_key(&map_key) {
            return None;
        }
        match FramePtsIndex::load_indexed(path, fingerprint, stream, self.pts_cache_dir.as_deref())
        {
            Ok(Some(index)) => {
                let index = Arc::new(index);
                self.store_pts_index(map_key, Some(Arc::clone(&index)), clock);
                Some(index)
            }
            Ok(None) => {
                let job = FramePtsIndex::spawn_packet_index(
                    path.to_path_buf(),
                    fingerprint.clone(),
                    stream,
                    self.pts_cache_dir.clone(),
                );
                self.pts_index_jobs.insert(map_key, job);
                None
            }
            Err(error) => {
                tracing::debug!(
                    asset = %asset_id,
                    stream = stream.index,
                    error = %error,
                    "exact PTS index unavailable; using decoder timestamps"
                );
                self.store_pts_index(map_key, None, clock);
                None
            }
        }
    }

    fn resolve_stream_and_index(
        &mut self,
        asset: &Asset,
        path: &Path,
        fingerprint: &SourceFingerprint,
        requested_stream: Option<u32>,
    ) -> Result<StreamResolution, MediaError> {
        let mut resolved_primary: Option<(u32, IndexStream)> = None;
        let primary = match self.primary_streams.get(&asset.id).copied() {
            Some(primary) => primary,
            None => {
                let (primary, stream) = resolve_stream(path, None)?;
                self.primary_streams.insert(asset.id.clone(), primary);
                resolved_primary = Some((primary, stream));
                primary
            }
        };
        let stream_index = requested_stream.unwrap_or(primary);
        let is_primary = stream_index == primary;
        let key_i32 = i32::try_from(stream_index).map_err(|_| {
            MediaError::Unsupported("video stream index is outside the supported range".to_owned())
        })?;
        let map_key = (asset.id.clone(), key_i32);
        let clock = self.next_clock();
        if let Some(cached) = self.pts_indexes.get_mut(&map_key) {
            cached.last_used = clock;
            return Ok(StreamResolution {
                is_primary,
                index: cached.index.clone(),
            });
        }
        if self.pts_index_jobs.contains_key(&map_key) {
            return Ok(StreamResolution {
                is_primary,
                index: None,
            });
        }
        let stream = match resolved_primary {
            Some((primary_index, stream)) if primary_index == stream_index => stream,
            _ => resolve_stream(path, Some(stream_index))?.1,
        };
        let index = self.attach_pts_index(&asset.id, path, fingerprint, stream);
        Ok(StreamResolution { is_primary, index })
    }

    fn resolve_request_resolution(
        &mut self,
        asset: &Asset,
        path: &Path,
        fingerprint: &SourceFingerprint,
        requested_stream: Option<u32>,
        lane: Option<&TrackId>,
        lane_slot: u8,
    ) -> Result<StreamResolution, MediaError> {
        if self.primary_streams.contains_key(&asset.id) {
            return self.resolve_stream_and_index(asset, path, fingerprint, requested_stream);
        }
        // Cold asset: no frame cache entry can exist yet. Open the decoder session once and
        // build IndexStream from its already-open AVFormatContextInput.
        self.ensure_video_session(
            asset,
            path,
            fingerprint,
            requested_stream,
            lane,
            lane_slot,
            &[],
        )?;
        let primary = self
            .primary_streams
            .get(&asset.id)
            .copied()
            .ok_or_else(|| MediaError::Decode("primary video stream is unavailable".to_owned()))?;
        let stream_index = requested_stream.unwrap_or(primary);
        let is_primary = stream_index == primary;
        let key_i32 = i32::try_from(stream_index).map_err(|_| {
            MediaError::Unsupported("video stream index is outside the supported range".to_owned())
        })?;
        let index = self
            .pts_indexes
            .get(&(asset.id.clone(), key_i32))
            .and_then(|entry| entry.index.clone());
        Ok(StreamResolution { is_primary, index })
    }

    fn decode_video_resolved(
        &mut self,
        asset: &Asset,
        path: &Path,
        fingerprint: &SourceFingerprint,
        source_time_us: TimeUs,
        requested_stream: Option<u32>,
        resolution: &StreamResolution,
        lane: Option<&TrackId>,
        lane_slot: u8,
    ) -> Result<VideoFrame, MediaError> {
        let clamped = source_time_us.max(0);
        let target = match resolution.index.as_ref() {
            Some(index) => index
                .at(clamped)
                .or_else(|| index.pts_us().first().copied())
                .unwrap_or(clamped),
            None => clamped,
        };
        if resolution.is_primary
            && let Some(frame) = self.cache.get(&(asset.id.clone(), target))
        {
            return Ok(frame);
        }
        let (frame, is_primary) = self.decode_video_frame(
            asset,
            path,
            fingerprint,
            target,
            requested_stream,
            lane,
            lane_slot,
        )?;
        // Cache only under the actual decoded PTS so an index/timestamp mismatch cannot poison
        // entries for neighboring targets.
        if is_primary {
            self.cache
                .insert((asset.id.clone(), frame.meta.pts_us), frame.clone());
        }
        Ok(frame)
    }

    fn decode_sequence_frame(
        &mut self,
        asset: &Asset,
        source_time_us: TimeUs,
    ) -> Result<VideoFrame, MediaError> {
        let fps = sequence_fps(asset);
        let frame_number = fps.us_to_frame_floor(source_time_us.max(0)).max(0);
        let resolution = self.resolve_sequence_request(asset, frame_number)?;
        let stamp = SourceStamp::Sequence {
            key: resolution.key.clone(),
            dir_stamp: resolution.dir_stamp,
            frame_count: resolution.frame_count,
        };
        if self.update_source_stamp(&asset.id, stamp) {
            self.invalidate_asset_media(&asset.id);
            self.sequence_frame_stamps
                .retain(|(asset_id, _), _| asset_id != &asset.id);
        }
        let fingerprint = fingerprint_file(&resolution.frame_path)
            .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
        let frame_pts_us =
            sequence_frame_pts(fps, i64::try_from(resolution.frame_index).unwrap_or(0));
        let key: FrameCacheKey = (asset.id.clone(), frame_pts_us);
        if self.update_sequence_frame_stamp(&asset.id, resolution.frame_index, fingerprint) {
            self.cache.remove(&key);
        }
        if let Some(frame) = self.cache.get(&key) {
            return Ok(frame);
        }
        let mut decoded = decode_first_frame(
            &resolution.frame_path,
            asset.metadata.color,
            &self.buffer_pool,
        )?;
        decoded.meta.pts_us = frame_pts_us;
        self.cache.insert(key, decoded.clone());
        Ok(decoded)
    }

    fn resolve_sequence_request(
        &mut self,
        asset: &Asset,
        frame_number: i64,
    ) -> Result<SequenceResolution, MediaError> {
        for candidate in crate::paths::asset_path_candidates(asset, self.project_dir.as_deref()) {
            let parent = parent_dir(&candidate).to_path_buf();
            if candidate.is_dir() {
                let key = SequenceKey::Directory(candidate.clone());
                if let Some(resolution) =
                    self.resolve_cached_sequence(&key, &candidate, &candidate, frame_number, None)
                {
                    return Ok(resolution);
                }
                continue;
            }
            if candidate.is_file() && is_image_path(&candidate) {
                if let Some((prefix, _, suffix)) = split_trailing_number(&candidate) {
                    let key = SequenceKey::Concrete {
                        directory: parent.clone(),
                        prefix: prefix.to_owned(),
                        suffix: suffix.to_owned(),
                    };
                    if let Some(resolution) = self.resolve_cached_sequence(
                        &key,
                        &parent,
                        &candidate,
                        frame_number,
                        Some(&candidate),
                    ) {
                        return Ok(resolution);
                    }
                }
                let key = SequenceKey::Single(candidate.clone());
                return self.resolve_single_sequence(&key, &parent, &candidate);
            }
            if let Some(file_name) = candidate.file_name().and_then(|name| name.to_str())
                && let Some(pattern) = parse_printf_pattern(file_name)
            {
                let key = SequenceKey::Pattern {
                    directory: parent.clone(),
                    prefix: pattern.prefix,
                    width: pattern.width,
                    suffix: pattern.suffix,
                };
                if let Some(resolution) =
                    self.resolve_cached_sequence(&key, &parent, &candidate, frame_number, None)
                {
                    return Ok(resolution);
                }
                continue;
            }
            if candidate.is_file() {
                let key = SequenceKey::Single(candidate.clone());
                return self.resolve_single_sequence(&key, &parent, &candidate);
            }
        }
        Err(MediaError::AssetOffline(asset.id.clone()))
    }

    fn resolve_single_sequence(
        &mut self,
        key: &SequenceKey,
        parent: &Path,
        candidate: &Path,
    ) -> Result<SequenceResolution, MediaError> {
        let clock = self.next_clock();
        let stamp = dir_stamp(parent);
        self.sequence_cache.insert(
            key.clone(),
            SequenceEntry {
                frames: vec![candidate.to_path_buf()],
                dir_stamp: stamp,
                last_used: clock,
            },
        );
        Ok(SequenceResolution {
            key: key.clone(),
            dir_stamp: stamp,
            frame_count: 1,
            frame_index: 0,
            frame_path: candidate.to_path_buf(),
        })
    }

    fn resolve_cached_sequence(
        &mut self,
        key: &SequenceKey,
        parent: &Path,
        sample: &Path,
        frame_number: i64,
        fallback_single: Option<&Path>,
    ) -> Option<SequenceResolution> {
        let clock = self.next_clock();
        let current_stamp = dir_stamp(parent);
        let valid = self
            .sequence_cache
            .get(key)
            .is_some_and(|entry| current_stamp.is_some() && entry.dir_stamp == current_stamp);
        if !valid {
            let frames = sequence_frame_paths(sample);
            let frames = if frames.is_empty() {
                vec![fallback_single?.to_path_buf()]
            } else {
                frames
            };
            if self.sequence_cache.len() >= MAX_SEQUENCE_LISTINGS
                && !self.sequence_cache.contains_key(key)
                && let Some(oldest) = self
                    .sequence_cache
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(old_key, _)| old_key.clone())
            {
                self.sequence_cache.remove(&oldest);
            }
            self.sequence_cache.insert(
                key.clone(),
                SequenceEntry {
                    frames,
                    dir_stamp: current_stamp,
                    last_used: clock,
                },
            );
        } else if let Some(entry) = self.sequence_cache.get_mut(key) {
            entry.last_used = clock;
        }
        let entry = self.sequence_cache.get(key)?;
        let frame_count = entry.frames.len();
        if frame_count == 0 {
            return None;
        }
        let last_index = frame_count.saturating_sub(1);
        let frame_index = usize::try_from(frame_number.max(0))
            .unwrap_or(usize::MAX)
            .min(last_index);
        let frame_path = entry.frames.get(frame_index)?.clone();
        Some(SequenceResolution {
            key: key.clone(),
            dir_stamp: entry.dir_stamp,
            frame_count,
            frame_index,
            frame_path,
        })
    }

    fn update_source_stamp(&mut self, asset_id: &AssetId, stamp: SourceStamp) -> bool {
        let clock = self.next_clock();
        if let Some((stored, last_used)) = self.source_stamps.get_mut(asset_id) {
            *last_used = clock;
            if *stored != stamp {
                *stored = stamp;
                return true;
            }
            return false;
        }
        if self.source_stamps.len() >= MAX_SOURCE_STAMPS
            && let Some(oldest) = self
                .source_stamps
                .iter()
                .min_by_key(|(_, (_, last_used))| *last_used)
                .map(|(id, _)| id.clone())
        {
            self.source_stamps.remove(&oldest);
        }
        self.source_stamps.insert(asset_id.clone(), (stamp, clock));
        true
    }

    fn update_sequence_frame_stamp(
        &mut self,
        asset_id: &AssetId,
        frame_index: usize,
        fingerprint: SourceFingerprint,
    ) -> bool {
        let clock = self.next_clock();
        let key = (asset_id.clone(), frame_index);
        if let Some((stored, last_used)) = self.sequence_frame_stamps.get_mut(&key) {
            *last_used = clock;
            if *stored != fingerprint {
                *stored = fingerprint;
                return true;
            }
            return false;
        }
        if self.sequence_frame_stamps.len() >= MAX_SEQUENCE_FRAME_STAMPS
            && let Some(oldest) = self
                .sequence_frame_stamps
                .iter()
                .min_by_key(|(_, (_, last_used))| *last_used)
                .map(|(old_key, _)| old_key.clone())
        {
            self.sequence_frame_stamps.remove(&oldest);
        }
        self.sequence_frame_stamps.insert(key, (fingerprint, clock));
        true
    }

    fn decode_video_frame(
        &mut self,
        asset: &Asset,
        path: &Path,
        fingerprint: &SourceFingerprint,
        source_time_us: TimeUs,
        requested_stream: Option<u32>,
        lane: Option<&TrackId>,
        lane_slot: u8,
    ) -> Result<(VideoFrame, bool), MediaError> {
        let fps_fallback_us = frame_period_us(asset.metadata.fps);
        let mut excluded: Vec<&'static str> = Vec::new();
        let mut runtime_failure_reason: Option<&'static str> = None;
        loop {
            let key = self.ensure_video_session(
                asset,
                path,
                fingerprint,
                requested_stream,
                lane,
                lane_slot,
                &excluded,
            )?;
            let is_primary = self.sessions.get(&key).is_some_and(|entry| {
                entry.session.stream_index == entry.session.primary_stream_index
            });
            let indexed = self
                .sessions
                .get(&key)
                .map(|entry| (asset.id.clone(), entry.session.stream_index));
            if let Some(indexed) = indexed
                && let Some(index) = self
                    .pts_indexes
                    .get(&indexed)
                    .and_then(|entry| entry.index.clone())
                && let Some(entry) = self.sessions.get_mut(&key)
            {
                entry.session.pts_index = Some(index);
            }
            let clock = self.next_clock();
            let mut stats = self.stats.get();
            let buffer_pool = &self.buffer_pool;
            let (hw_name, fallback_reason, attempt) = match self.sessions.get_mut(&key) {
                Some(entry) => {
                    entry.last_used = clock;
                    let hw_name = entry.session.hw_name();
                    let fallback_reason = entry.session.fallback_reason();
                    let result = entry.session.decode_at(
                        source_time_us,
                        &asset.metadata,
                        fps_fallback_us,
                        buffer_pool,
                        &mut stats,
                    );
                    (hw_name, fallback_reason, result)
                }
                None => (
                    None,
                    Some("video session unavailable"),
                    Err(MediaError::Decode(
                        "video session is unavailable".to_owned(),
                    )),
                ),
            };
            match attempt {
                Ok(frame) => {
                    let decoder = hw_name.unwrap_or("cpu");
                    let current_decoder = stats.video_decoder;
                    stats.video_decoder = match current_decoder {
                        "" | "none" => decoder,
                        existing if existing == decoder || existing == "mixed" => existing,
                        _ => "mixed",
                    };
                    if hw_name.is_none()
                        && let Some(candidate) = runtime_failure_reason.or(fallback_reason)
                    {
                        stats.decoder_fallback_reason =
                            Some(crate::hwaccel::merge_fallback_reason(
                                stats.decoder_fallback_reason,
                                candidate,
                            ));
                    }
                    self.stats.set(stats);
                    return Ok((frame, is_primary));
                }
                Err(err) => {
                    let Some(hw_name) = hw_name else {
                        self.stats.set(stats);
                        return Err(err);
                    };
                    tracing::warn!(
                        asset = %asset.id,
                        hw = hw_name,
                        error = %err,
                        "hardware video decode failed; trying next hardware candidate before CPU fallback"
                    );
                    runtime_failure_reason = Some("hardware decode failed; software fallback");
                    self.stats.set(stats);
                    self.sessions.remove(&key);
                    if !excluded.contains(&hw_name) {
                        excluded.push(hw_name);
                    } else {
                        return Err(err);
                    }
                }
            }
        }
    }

    fn ensure_video_session(
        &mut self,
        asset: &Asset,
        path: &Path,
        fingerprint: &SourceFingerprint,
        requested_stream: Option<u32>,
        lane: Option<&TrackId>,
        lane_slot: u8,
        excluded: &[&'static str],
    ) -> Result<VideoSessionKey, MediaError> {
        let existing = self.sessions.iter().find_map(|(key, entry)| {
            if key.asset != asset.id
                || key.lane.as_ref() != lane
                || key.lane_slot != lane_slot
                || entry.session.path != path
                || entry.session.fingerprint != *fingerprint
            {
                return None;
            }
            let matches = match requested_stream {
                Some(index) => u32::try_from(entry.session.stream_index).ok() == Some(index),
                None => entry.session.stream_index == entry.session.primary_stream_index,
            };
            matches.then(|| key.clone())
        });
        if let Some(key) = existing {
            let clock = self.next_clock();
            if let Some(entry) = self.sessions.get_mut(&key) {
                entry.last_used = clock;
            }
            let has_index = self
                .sessions
                .get(&key)
                .is_some_and(|entry| entry.session.pts_index.is_some());
            let stream = if has_index {
                None
            } else {
                self.sessions.get(&key).map(|entry| IndexStream {
                    index: entry.session.stream_index,
                    track_id: entry.session.track_id,
                    base: entry.session.base_us,
                    time_base: entry.session.time_base,
                    video_delay: entry.session.video_delay,
                })
            };
            if let Some(stream) = stream
                && let Some(index) = self.attach_pts_index(&asset.id, path, fingerprint, stream)
                && let Some(entry) = self.sessions.get_mut(&key)
            {
                entry.session.pts_index = Some(index);
            }
            if let Some(primary) = self
                .sessions
                .get(&key)
                .and_then(|entry| u32::try_from(entry.session.primary_stream_index).ok())
            {
                self.primary_streams.insert(asset.id.clone(), primary);
            }
            return Ok(key);
        }

        let mut session = VideoSession::open(
            path,
            fingerprint.clone(),
            requested_stream,
            self.allow_hw,
            asset.metadata.has_alpha,
            &mut self.hw_devices,
            excluded,
        )?;
        let stream_index = u32::try_from(session.stream_index)
            .map_err(|_| MediaError::Decode("video stream index is negative".to_owned()))?;
        let key = VideoSessionKey {
            asset: asset.id.clone(),
            stream_index,
            lane: lane.cloned(),
            lane_slot,
        };
        let clock = self.next_clock();
        let stream = IndexStream {
            index: session.stream_index,
            track_id: session.track_id,
            base: session.base_us,
            time_base: session.time_base,
            video_delay: session.video_delay,
        };
        let index = self.attach_pts_index(&asset.id, path, fingerprint, stream);
        session.pts_index = index;
        if let Ok(primary) = u32::try_from(session.primary_stream_index) {
            self.primary_streams.insert(asset.id.clone(), primary);
        }
        self.insert_session(key.clone(), session, clock);
        Ok(key)
    }

    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1);
        self.clock
    }

    fn insert_session(&mut self, key: VideoSessionKey, session: VideoSession, clock: u64) {
        if !self.sessions.contains_key(&key)
            && self.sessions.len() >= MAX_OPEN_SESSIONS
            && let Some(oldest) = self
                .sessions
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(id, _)| id.clone())
        {
            self.sessions.remove(&oldest);
        }
        self.sessions.insert(
            key,
            SessionEntry {
                session,
                last_used: clock,
            },
        );
    }
}

impl FrameProvider for MediaEngine {
    fn export_stats(&self) -> Option<(CacheStats, DecodeStats)> {
        Some((self.cache_stats(), self.decode_stats()))
    }

    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
        let offsets = request.offsets.as_slice();
        if offsets.is_empty() {
            return Ok(FrameSet { frames: Vec::new() });
        }
        let target_us = request.target_pts_us.max(0);
        if offsets == [0] {
            return Ok(FrameSet::single(self.decode_frame_for(
                request.asset,
                target_us,
                request.stream_index,
                request.virtual_lane,
                request.virtual_lane_slot,
            )?));
        }
        let len = offsets.len();
        if len > MAX_FRAME_OFFSETS {
            return Err(MediaError::InvalidData(format!(
                "frame offsets count must be within 1..={MAX_FRAME_OFFSETS}, got {len}"
            )));
        }
        let step_us = frame_period_us(request.asset.metadata.fps);
        let video_context = if request.asset.kind == AssetKind::Video {
            ensure_online(request.asset)?;
            self.poll_pts_index_jobs();
            let (path, fingerprint) = self.prepare_video_source(request.asset)?;
            let resolution = self
                .resolve_request_resolution(
                    request.asset,
                    &path,
                    &fingerprint,
                    request.stream_index,
                    request.virtual_lane,
                    request.virtual_lane_slot,
                )
                .unwrap_or_else(|error| {
                    tracing::debug!(
                        asset = %request.asset.id,
                        error = %error,
                        "video stream metadata unavailable before offset decode"
                    );
                    StreamResolution {
                        is_primary: request.stream_index.is_none(),
                        index: None,
                    }
                });
            Some((path, fingerprint, resolution))
        } else {
            None
        };
        let index = video_context
            .as_ref()
            .and_then(|(_, _, resolution)| resolution.index.as_ref());
        let mut order: [(TimeUs, usize); MAX_FRAME_OFFSETS] = [(0, 0); MAX_FRAME_OFFSETS];
        for (slot, &offset) in offsets.iter().enumerate() {
            let exact = index.and_then(|index| index.nearest_with_offset(target_us, offset));
            let target = if let Some(time) = exact {
                time
            } else if offset == 0 || matches!(request.asset.kind, AssetKind::Image) {
                target_us
            } else {
                target_us
                    .saturating_add(i64::from(offset).saturating_mul(step_us))
                    .max(0)
            };
            order[slot] = (target, slot);
        }
        let active = &mut order[..len];
        active.sort_unstable_by_key(|&(target, slot)| (target, slot));

        let mut slots: [Option<VideoFrame>; MAX_FRAME_OFFSETS] =
            [const { None }; MAX_FRAME_OFFSETS];
        let mut prev: Option<(TimeUs, VideoFrame)> = None;
        for &(target_pts_us, slot) in active.iter() {
            let decoded = match &prev {
                Some((prev_pts, prev_frame)) if *prev_pts == target_pts_us => prev_frame.clone(),
                _ => {
                    let frame = if let Some((path, fingerprint, resolution)) = &video_context {
                        self.decode_video_resolved(
                            request.asset,
                            path,
                            fingerprint,
                            target_pts_us,
                            request.stream_index,
                            resolution,
                            request.virtual_lane,
                            request.virtual_lane_slot,
                        )?
                    } else {
                        self.decode_frame_for(
                            request.asset,
                            target_pts_us,
                            request.stream_index,
                            request.virtual_lane,
                            request.virtual_lane_slot,
                        )?
                    };
                    prev = Some((target_pts_us, frame.clone()));
                    frame
                }
            };
            slots[slot] = Some(decoded);
        }
        let mut frames = Vec::with_capacity(len);
        for slot in &mut slots[..len] {
            frames.push(
                slot.take()
                    .ok_or_else(|| MediaError::Decode("missing decoded frame slot".to_owned()))?,
            );
        }
        Ok(FrameSet { frames })
    }
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn sequence_fps(asset: &Asset) -> Rational {
    asset
        .metadata
        .fps
        .filter(Rational::is_valid)
        .unwrap_or(DEFAULT_IMAGE_SEQUENCE_FPS)
}

fn sequence_frame_pts(fps: Rational, frame_index: i64) -> TimeUs {
    fps.frame_to_us_round(frame_index)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainOutcome {
    NeedInput,
    Stopped,
    Flushed,
}

struct VideoSession {
    path: PathBuf,
    fingerprint: SourceFingerprint,
    format: AVFormatContextInput,
    decoder: AVCodecContext,
    stream_index: i32,
    primary_stream_index: i32,
    track_id: i32,
    video_delay: i32,
    pts_index: Option<Arc<FramePtsIndex>>,
    time_base: AVRational,
    base_us: TimeUs,
    base_stream_ts: i64,
    seek_start_ts: i64,
    hw_name: Option<&'static str>,
    fallback_reason: Option<&'static str>,
    lookahead: Option<(AVFrame, TimeUs)>,
    last_frame: Option<(AVFrame, TimeUs)>,
    cursor_pts_us: Option<TimeUs>,
    next_fallback_pts_us: i64,
    held_first_pts: Option<TimeUs>,
    flush_sent: bool,
    eof: bool,
}

impl VideoSession {
    fn hw_name(&self) -> Option<&'static str> {
        self.hw_name
    }

    fn fallback_reason(&self) -> Option<&'static str> {
        self.fallback_reason
    }

    fn open(
        path: &Path,
        fingerprint: SourceFingerprint,
        requested_stream: Option<u32>,
        allow_hw: bool,
        has_alpha: bool,
        hw_devices: &mut HwDeviceCache,
        excluded_hw: &[&'static str],
    ) -> Result<Self, MediaError> {
        let format = open_media_input(path)?;
        let format_start_time = format.start_time;
        let (
            stream_index,
            primary_stream_index,
            track_id,
            video_delay,
            time_base,
            codec_id,
            codecpar,
            base_us,
            base_ts,
            seek_start_ts,
        ) = {
            let streams = format.streams();
            let primary_stream_index = select_video_stream(streams)
                .map(|stream| stream.index)
                .unwrap_or(-1);
            let picked = match requested_stream {
                Some(index) => streams.iter().find(|stream| {
                    u32::try_from(stream.index).ok() == Some(index)
                        && stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO
                }),
                None => select_video_stream(streams),
            };
            let Some(stream) = picked else {
                return Err(MediaError::Decode(format!(
                    "{} has no video stream",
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
            (
                stream.index,
                primary_stream_index,
                stream.id,
                codecpar.video_delay,
                time_base,
                codecpar.codec_id,
                codecpar,
                base_us,
                base_ts,
                seek_start_ts,
            )
        };
        let codec = select_decoder(codec_id, has_alpha, path)?;
        let effective_hw = allow_hw && !has_alpha;
        let opened = open_video_decoder(
            &codec,
            &codecpar,
            time_base,
            effective_hw,
            hw_devices,
            excluded_hw,
        )?;
        Ok(Self {
            path: path.to_path_buf(),
            fingerprint,
            format,
            decoder: opened.context,
            stream_index,
            primary_stream_index,
            track_id,
            video_delay,
            pts_index: None,
            time_base,
            base_us,
            base_stream_ts: base_ts,
            seek_start_ts,
            hw_name: opened.hw_name,
            fallback_reason: opened.fallback_reason,
            lookahead: None,
            last_frame: None,
            cursor_pts_us: None,
            next_fallback_pts_us: 0,
            held_first_pts: None,
            flush_sent: false,
            eof: false,
        })
    }

    fn clear_cursor(&mut self) {
        self.lookahead = None;
        self.last_frame = None;
        self.cursor_pts_us = None;
        self.next_fallback_pts_us = 0;
        self.held_first_pts = None;
        self.flush_sent = false;
        self.eof = false;
    }

    fn decode_at(
        &mut self,
        target_us: TimeUs,
        metadata: &AssetMetadata,
        fps_fallback_us: i64,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
    ) -> Result<VideoFrame, MediaError> {
        let target = target_us.max(0);
        if let Some(first_pts) = self.held_first_pts
            && target < first_pts
            && let Some((last_frame, last_pts)) = self.last_frame.as_ref()
            && *last_pts == first_pts
        {
            return video_frame_from_av_frame(last_frame, metadata.color, *last_pts, pool);
        }
        let can_continue = self.cursor_pts_us.is_some_and(|cursor| {
            self.pts_index.as_ref().map_or_else(
                || target >= cursor && target.saturating_sub(cursor) <= FORWARD_DECODE_WINDOW_US,
                |index| index.should_continue(cursor, target),
            )
        });
        let frame = if !can_continue {
            self.seek_and_decode(target, metadata, fps_fallback_us, pool, stats)?
        } else {
            self.decode_forward(target, metadata, fps_fallback_us, pool, stats)?
        };
        if frame.meta.pts_us > target {
            self.held_first_pts = Some(frame.meta.pts_us);
        } else {
            self.held_first_pts = None;
        }
        if self.eof && metadata.duration_us > 0 && target <= metadata.duration_us {
            let tolerance = fps_fallback_us.max(1).saturating_mul(2).max(100_000);
            if frame.meta.pts_us.saturating_add(tolerance) < target {
                return Err(MediaError::Decode(format!(
                    "video stream ended at {}us before requested target {target}us (truncated or corrupt stream)",
                    frame.meta.pts_us
                )));
            }
        }
        Ok(frame)
    }

    fn seek_and_decode(
        &mut self,
        target: TimeUs,
        metadata: &AssetMetadata,
        fps_fallback_us: i64,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
    ) -> Result<VideoFrame, MediaError> {
        let mut from_start = false;
        loop {
            self.clear_cursor();
            let sought_start = if from_start {
                self.seek_to_start(stats);
                true
            } else {
                let keyframe = self.pts_index.as_ref().map(|index| {
                    index
                        .index_at(target)
                        .and_then(|ordinal| index.previous_keyframe(ordinal))
                        .map(|key| index.pts_us()[key])
                });
                match keyframe {
                    Some(Some(keyframe_us)) if keyframe_us <= target => {
                        self.seek_to_timestamp(keyframe_us, stats)
                    }
                    Some(_) => {
                        // No displayed sync sample before the target (for example an elst cut
                        // before the first indexed I-frame): let AVSEEK_FLAG_BACKWARD find the
                        // preceding container keyframe at the exact request timestamp.
                        self.seek_to_timestamp(target, stats)
                    }
                    None => self.seek_to(target, stats),
                }
            };
            self.decoder.flush_buffers();
            let mut candidate: Option<(AVFrame, TimeUs)> = None;
            let mut stopped_early = false;
            let mut stream_error: Option<MediaError> = None;
            if !self.flush_sent {
                while !stopped_early {
                    let packet = match self.format.read_packet() {
                        Ok(Some(packet)) => packet,
                        Ok(None) => break,
                        Err(err) => {
                            tracing::warn!(error = %err, "failed to read video packet");
                            stream_error = Some(MediaError::Decode(format!(
                                "failed to read video packet: {err}"
                            )));
                            break;
                        }
                    };
                    if packet.stream_index != self.stream_index {
                        continue;
                    }
                    if let Err(err) = self.decoder.send_packet(Some(&packet)) {
                        tracing::warn!(error = %err, "corrupt video packet skipped");
                        continue;
                    }
                    match self.drain_frames(target, fps_fallback_us, &mut candidate, stats) {
                        Ok(DrainOutcome::Stopped) => stopped_early = true,
                        Ok(DrainOutcome::Flushed) => {
                            self.eof = true;
                            stopped_early = true;
                        }
                        Ok(DrainOutcome::NeedInput) => {}
                        Err(err) => {
                            stream_error = Some(err);
                            break;
                        }
                    }
                }
            }
            if !stopped_early && stream_error.is_none() && !self.eof {
                if !self.flush_sent {
                    match self.decoder.send_packet(None) {
                        Ok(()) => self.flush_sent = true,
                        Err(err) => {
                            stream_error = Some(MediaError::Decode(format!(
                                "failed to flush video decoder: {err}"
                            )));
                        }
                    }
                }
                if self.flush_sent && stream_error.is_none() {
                    match self.drain_frames(target, fps_fallback_us, &mut candidate, stats) {
                        Ok(DrainOutcome::Stopped) | Ok(DrainOutcome::NeedInput) => {}
                        Ok(DrainOutcome::Flushed) => self.eof = true,
                        Err(err) => stream_error = Some(err),
                    }
                }
            }
            let seek_missed_target = !from_start
                && !sought_start
                && stream_error.is_none()
                && candidate
                    .as_ref()
                    .is_none_or(|(_, pts_us)| *pts_us > target);
            if seek_missed_target {
                from_start = true;
                continue;
            }
            if let Some(err) = stream_error {
                let candidate_is_valid = candidate.as_ref().is_some_and(|(_, pts_us)| {
                    let tolerance = fps_fallback_us.max(1).saturating_add(1_000);
                    *pts_us >= target.saturating_sub(tolerance)
                });
                if !candidate_is_valid {
                    return Err(err);
                }
            }
            let Some((frame, pts_us)) = candidate else {
                return Err(MediaError::Decode(format!(
                    "no video frame decoded near {target}us"
                )));
            };
            return self.finish_candidate(frame, pts_us, metadata, pool);
        }
    }

    fn decode_forward(
        &mut self,
        target: TimeUs,
        metadata: &AssetMetadata,
        fps_fallback_us: i64,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
    ) -> Result<VideoFrame, MediaError> {
        let mut candidate: Option<(AVFrame, TimeUs)> = None;
        if let Some((frame, pts)) = self.lookahead.take() {
            if pts <= target {
                candidate = Some((frame, pts));
            } else {
                self.lookahead = Some((frame, pts));
                return self.reuse_last_frame(target, metadata, pool);
            }
        }
        if candidate.is_none() && self.eof {
            return self.reuse_last_frame(target, metadata, pool);
        }
        let mut stopped_early = false;
        let mut stream_error: Option<MediaError> = None;
        if !self.flush_sent {
            while !stopped_early {
                let packet = match self.format.read_packet() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to read video packet");
                        stream_error = Some(MediaError::Decode(format!(
                            "failed to read video packet: {err}"
                        )));
                        break;
                    }
                };
                if packet.stream_index != self.stream_index {
                    continue;
                }
                if let Err(err) = self.decoder.send_packet(Some(&packet)) {
                    tracing::warn!(error = %err, "corrupt video packet skipped");
                    continue;
                }
                match self.drain_frames(target, fps_fallback_us, &mut candidate, stats) {
                    Ok(DrainOutcome::Stopped) => stopped_early = true,
                    Ok(DrainOutcome::Flushed) => {
                        self.eof = true;
                        stopped_early = true;
                    }
                    Ok(DrainOutcome::NeedInput) => {}
                    Err(err) => {
                        stream_error = Some(err);
                        break;
                    }
                }
            }
        }
        if !stopped_early && stream_error.is_none() && !self.eof {
            if !self.flush_sent {
                match self.decoder.send_packet(None) {
                    Ok(()) => self.flush_sent = true,
                    Err(err) => {
                        stream_error = Some(MediaError::Decode(format!(
                            "failed to flush video decoder: {err}"
                        )));
                    }
                }
            }
            if self.flush_sent && stream_error.is_none() {
                match self.drain_frames(target, fps_fallback_us, &mut candidate, stats) {
                    Ok(DrainOutcome::Stopped) | Ok(DrainOutcome::NeedInput) => {}
                    Ok(DrainOutcome::Flushed) => self.eof = true,
                    Err(err) => stream_error = Some(err),
                }
            }
        }
        if let Some(err) = stream_error {
            let candidate_is_valid = candidate.as_ref().is_some_and(|(_, pts_us)| {
                let tolerance = fps_fallback_us.max(1).saturating_add(1_000);
                *pts_us >= target.saturating_sub(tolerance)
            });
            if !candidate_is_valid {
                return Err(err);
            }
        }
        let Some((frame, pts_us)) = candidate else {
            return self.reuse_last_frame(target, metadata, pool);
        };
        self.finish_candidate(frame, pts_us, metadata, pool)
    }

    fn reuse_last_frame(
        &mut self,
        target: TimeUs,
        metadata: &AssetMetadata,
        pool: &ByteBufferPool,
    ) -> Result<VideoFrame, MediaError> {
        if let Some((last, last_pts)) = self.last_frame.take() {
            if last_pts <= target {
                let decoded = video_frame_from_av_frame(&last, metadata.color, last_pts, pool);
                self.last_frame = Some((last, last_pts));
                return decoded;
            }
            self.last_frame = Some((last, last_pts));
        }
        Err(MediaError::Decode(format!(
            "no video frame decoded near {target}us"
        )))
    }

    fn finish_candidate(
        &mut self,
        frame: AVFrame,
        pts_us: TimeUs,
        metadata: &AssetMetadata,
        pool: &ByteBufferPool,
    ) -> Result<VideoFrame, MediaError> {
        let decoded = video_frame_from_av_frame(&frame, metadata.color, pts_us, pool)?;
        self.cursor_pts_us = Some(pts_us);
        self.last_frame = Some((frame, pts_us));
        Ok(decoded)
    }

    fn seek_to(&mut self, target_us: TimeUs, stats: &mut DecodeStats) -> bool {
        const SEEK_MARGIN_US: TimeUs = 1_000_000;
        if target_us <= SEEK_MARGIN_US {
            self.seek_to_start(stats);
            return true;
        }
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        let seek_ts = seek_target_ts(
            self.base_us,
            self.time_base,
            target_us.saturating_sub(SEEK_MARGIN_US),
        );
        stats.seeks = stats.seeks.saturating_add(1);
        if let Err(err) = self.format.seek(self.stream_index, seek_ts, flags) {
            tracing::debug!(
                error = %err,
                "seek to keyframe failed; rewinding to stream start"
            );
            self.seek_to_start(stats);
            return true;
        }
        false
    }

    fn seek_to_timestamp(&mut self, target_us: TimeUs, stats: &mut DecodeStats) -> bool {
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        // Microsecond timestamps are rounded from stream ticks; +1 us avoids landing one tick
        // before the intended keyframe when AVSEEK_FLAG_BACKWARD snaps to the previous GOP.
        let seek_ts = seek_target_ts(
            self.base_us,
            self.time_base,
            target_us.max(0).saturating_add(1),
        );
        stats.seeks = stats.seeks.saturating_add(1);
        if let Err(err) = self.format.seek(self.stream_index, seek_ts, flags) {
            tracing::debug!(
                error = %err,
                "seek to exact timestamp failed; rewinding to stream start"
            );
            self.seek_to_start(stats);
            return true;
        }
        false
    }

    fn seek_to_start(&mut self, stats: &mut DecodeStats) {
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        stats.seeks = stats.seeks.saturating_add(1);
        if self
            .format
            .seek(self.stream_index, self.seek_start_ts, flags)
            .is_err()
        {
            let fallback = if self.seek_start_ts != self.base_stream_ts {
                self.base_stream_ts
            } else {
                0
            };
            stats.seeks = stats.seeks.saturating_add(1);
            let _ = self.format.seek(self.stream_index, fallback, flags);
        }
    }

    /// Drains decoded frames from the decoder. Returns `true` once the frame after the target
    /// timestamp has been seen (stored as lookahead) or the decoder is flushed.
    fn drain_frames(
        &mut self,
        target_us: TimeUs,
        fps_fallback_us: i64,
        candidate: &mut Option<(AVFrame, TimeUs)>,
        stats: &mut DecodeStats,
    ) -> Result<DrainOutcome, MediaError> {
        let mut consecutive_errors = 0u8;
        loop {
            match self.decoder.receive_frame() {
                Ok(frame) => {
                    consecutive_errors = 0;
                    stats.frames_decoded = stats.frames_decoded.saturating_add(1);
                    let mut fallback = self.next_fallback_pts_us;
                    let pts_us = frame_pts_us(
                        &frame,
                        self.time_base,
                        self.base_us,
                        &mut fallback,
                        fps_fallback_us,
                    );
                    self.next_fallback_pts_us = fallback;
                    if pts_us < 0 {
                        continue;
                    }

                    if pts_us > target_us {
                        if candidate.is_none() {
                            let has_previous = self
                                .last_frame
                                .as_ref()
                                .is_some_and(|(_, last_pts)| *last_pts <= target_us);
                            if has_previous {
                                self.lookahead = Some((frame, pts_us));
                            } else {
                                // Hold the first frame when the target precedes the first video
                                // PTS (for example AAC priming lead in OBS/MPEG-TS sources).
                                *candidate = Some((frame, pts_us));
                            }
                        } else {
                            self.lookahead = Some((frame, pts_us));
                        }
                        return Ok(DrainOutcome::Stopped);
                    }
                    if candidate.as_ref().is_none_or(|(_, prior)| pts_us >= *prior) {
                        *candidate = Some((frame, pts_us));
                    }
                }
                Err(RsmpegError::DecoderDrainError) => return Ok(DrainOutcome::NeedInput),
                Err(RsmpegError::DecoderFlushedError) => return Ok(DrainOutcome::Flushed),
                Err(err) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    tracing::warn!(error = %err, "error while receiving decoded video frame");
                    if consecutive_errors >= 16 {
                        return Err(MediaError::Decode(format!(
                            "error while receiving decoded video frame: {err}"
                        )));
                    }
                }
            }
        }
    }
}

fn select_decoder(
    codec_id: ffi::AVCodecID,
    has_alpha: bool,
    path: &Path,
) -> Result<rsmpeg::avcodec::AVCodecRef<'static>, MediaError> {
    if has_alpha {
        let preferred = if codec_id == ffi::AV_CODEC_ID_VP9 {
            Some(c"libvpx-vp9")
        } else if codec_id == ffi::AV_CODEC_ID_VP8 {
            Some(c"libvpx")
        } else {
            None
        };
        if let Some(codec) = preferred.and_then(AVCodec::find_decoder_by_name) {
            return Ok(codec);
        }
    }
    AVCodec::find_decoder(codec_id).ok_or_else(|| {
        MediaError::Unsupported(format!(
            "no FFmpeg video decoder for codec id {codec_id} in {}",
            path.display()
        ))
    })
}

fn decode_first_frame(
    path: &Path,
    fallback_color: ColorMetadata,
    pool: &ByteBufferPool,
) -> Result<VideoFrame, MediaError> {
    let mut format = open_media_input(path)?;
    let (stream_index, time_base, codec_id, codecpar) = {
        let streams = format.streams();
        let Some(stream) = select_video_stream(streams) else {
            return Err(MediaError::Decode(format!(
                "{} has no image/video stream",
                path.display()
            )));
        };
        let time_base = sane_time_base(stream.time_base);
        let codecpar: AVCodecParameters = (*stream.codecpar()).clone();
        (stream.index, time_base, codecpar.codec_id, codecpar)
    };
    let codec = AVCodec::find_decoder(codec_id).ok_or_else(|| {
        MediaError::Unsupported(format!(
            "no FFmpeg decoder for codec id {codec_id} in {}",
            path.display()
        ))
    })?;
    let mut hw_devices = HwDeviceCache::new();
    let mut decoder =
        open_video_decoder(&codec, &codecpar, time_base, false, &mut hw_devices, &[])?.context;
    loop {
        let packet = match format.read_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to read image packet");
                break;
            }
        };
        if packet.stream_index != stream_index {
            continue;
        }
        if let Err(err) = decoder.send_packet(Some(&packet)) {
            tracing::warn!(path = %path.display(), error = %err, "corrupt image packet skipped");
            continue;
        }
        match decoder.receive_frame() {
            Ok(frame) => return video_frame_from_av_frame(&frame, fallback_color, 0, pool),
            Err(RsmpegError::DecoderDrainError) => continue,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to decode image frame");
                return Err(MediaError::Decode(format!(
                    "failed to decode {}: {err}",
                    path.display()
                )));
            }
        }
    }
    if decoder.send_packet(None).is_ok()
        && let Ok(frame) = decoder.receive_frame()
    {
        return video_frame_from_av_frame(&frame, fallback_color, 0, pool);
    }
    Err(MediaError::Decode(format!(
        "no decodable frame in {}",
        path.display()
    )))
}

fn frame_period_us(fps: Option<Rational>) -> i64 {
    let Some(fps) = fps.filter(Rational::is_valid) else {
        return 33_333;
    };
    let numerator = 1_000_000i128 * i128::from(fps.den);
    let denominator = i128::from(fps.num);
    i64::try_from((numerator / denominator).max(1)).unwrap_or(33_333)
}

fn frame_pts_us(
    frame: &AVFrame,
    time_base: AVRational,
    base_us: TimeUs,
    fallback_pts_us: &mut i64,
    fps_fallback_us: i64,
) -> TimeUs {
    let raw = if frame.best_effort_timestamp != ffi::AV_NOPTS_VALUE {
        frame.best_effort_timestamp
    } else {
        frame.pts
    };
    let duration_us = if frame.duration > 0 {
        stream_ts_to_us(frame.duration, time_base).max(1)
    } else {
        fps_fallback_us.max(1)
    };
    if raw != ffi::AV_NOPTS_VALUE {
        let raw_us = stream_ts_to_us(raw, time_base);
        let us = normalized_pts_us(raw_us, base_us);
        *fallback_pts_us = us.saturating_add(duration_us);
        us
    } else {
        let us = *fallback_pts_us;
        *fallback_pts_us = us.saturating_add(duration_us);
        us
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

#[cfg(test)]
mod tests {
    use super::{frame_period_us, sequence_frame_pts};
    use crate::timeline::{base_stream_ts, seek_target_ts, stream_ts_to_us, us_to_stream_ts};
    use kerframe_core::Rational;
    use rsmpeg::avutil::AVRational;
    use rsmpeg::ffi;

    #[test]
    fn converts_between_microseconds_and_stream_timebase() {
        let thirty_fps = AVRational { num: 1, den: 30 };
        assert_eq!(us_to_stream_ts(1_000_000, thirty_fps), 30);
        assert_eq!(stream_ts_to_us(30, thirty_fps), 1_000_000);
        assert_eq!(stream_ts_to_us(1, thirty_fps), 33_333);
        assert_eq!(frame_period_us(Some(Rational::new(30, 1))), 33_333);
        assert_eq!(frame_period_us(None), 33_333);
        assert_eq!(sequence_frame_pts(Rational::new(30, 1), 3), 100_000);
    }

    #[test]
    fn normalizes_negative_timestamps_and_shared_base_seeks() {
        let tb = AVRational {
            num: 1,
            den: 90_000,
        };
        assert_eq!(us_to_stream_ts(-500_000, tb), 0);
        assert_eq!(base_stream_ts(1_400_000, tb), 126_000);
        assert_eq!(seek_target_ts(1_400_000, tb, 500_000), 126_000 + 45_000);
        assert_eq!(stream_ts_to_us(127_920 - 127_920, tb), 0);
        assert_eq!(ffi::AV_NOPTS_VALUE, i64::MIN);
    }

    #[test]
    fn microsecond_keyframe_seek_rounding_does_not_undershoot_stream_tick() {
        let tb = AVRational {
            num: 1,
            den: 90_000,
        };
        let tick = 52_554;
        let keyframe_us = stream_ts_to_us(tick, tb);
        assert_eq!(keyframe_us, 583_933);
        assert_eq!(us_to_stream_ts(keyframe_us, tb), tick - 1);
        assert_eq!(us_to_stream_ts(keyframe_us + 1, tb), tick);
        assert_eq!(seek_target_ts(0, tb, keyframe_us + 1), tick);
    }
}
