//! Background timeline media scheduling, in-memory peak/thumbnail caches and GPU layer snapshots.
//!
//! The UI thread only reads in-memory state and enqueues bounded media-pool jobs; all file I/O,
//! `.peaks` generation and strict I-frame `.tpack` decoding happens in `kerframe-media` workers.
//! Results are pushed into an event queue and wake the app through a `Notify` subscription rather
//! than `Tick` or polling.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use kerframe_core::settings::WaveformStyle;
use kerframe_core::{Asset, AssetId, Clip, Project, ProjectSnapshot, TimeUs};
use kerframe_session::media::{
    AssetFingerprint, MediaError, PeaksLevel, PeaksLevelRequest, ThumbnailBatchRequest,
    ThumbnailCache, ThumbnailJobHandle, spawn_peaks_level_generation_cancellable,
    spawn_thumbnail_batch_cancellable,
};

use crate::gpu_primitives::{
    ATLAS_TILE_BYTES, FilmstripAtlas, FilmstripPrimitive, FilmstripTileUpdate, PeaksPrimitive,
    ThumbnailAtlas, TileKey,
};
use crate::panes::timeline::geometry::{TimelineGeometry, TimelineViewport};
use kerframe_design::theme::ThemeTokens;
#[cfg(test)]
use visibility::filmstrip_slot_plans;
use visibility::visible_timeline_clips;

/// Base `.peaks` resolution requested by the timeline.
pub use kerframe_session::control::audio::PEAK_STEP_MS as TIMELINE_PEAK_STEP_MS;
const MAX_PENDING_PEAKS: usize = 8;
const MAX_PENDING_THUMBNAILS: usize = 4;
const MAX_THUMBNAIL_TARGETS_PER_BATCH: usize = 32;
const MAX_PENDING_EVENTS: usize = 128;
const MAX_RESOLVED_TARGETS_PER_ASSET: usize = 2048;
const MAX_FILMSTRIP_SLOTS_TOTAL: usize = 256;
const MAX_TOTAL_PEAK_BARS: usize = 32_768;
const MAX_PEAKS_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// In-memory cache state for one asset (never touches the filesystem).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AssetCacheStatus {
    pub peaks_cached: bool,
    pub peaks_pending: bool,
    pub thumbnails_cached: bool,
    pub thumbnails_pending: bool,
}

/// GPU primitives for one timeline frame: waveform bars and filmstrip tiles.
pub(crate) struct TimelineGpuFrame {
    pub(crate) peaks: Option<PeaksPrimitive>,
    pub(crate) filmstrip: Option<FilmstripPrimitive>,
}

impl TimelineGpuFrame {
    fn empty() -> Self {
        Self {
            peaks: None,
            filmstrip: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct PeaksLevelKey {
    stream_index: u32,
    step_ms: u32,
    desired_level: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ThumbResolution {
    Ready {
        stream_index: u32,
        keyframe_pts: TimeUs,
    },
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct AssetSourceIdentity {
    kind: kerframe_core::AssetKind,
    relative_path: String,
    fallback_absolute_path: String,
}

impl AssetSourceIdentity {
    fn from_asset(asset: &Asset) -> Self {
        Self {
            kind: asset.kind,
            relative_path: asset.relative_path.clone(),
            fallback_absolute_path: asset.fallback_absolute_path.clone(),
        }
    }
}

#[derive(Clone, Debug)]
struct AssetKeyframes {
    stream_index: u32,
    pts: Arc<[TimeUs]>,
}

struct AssetMediaState {
    generation: u64,
    source_identity: Option<AssetSourceIdentity>,
    fingerprint: Option<AssetFingerprint>,
    peaks: BTreeMap<PeaksLevelKey, Arc<PeaksLevel>>,
    peaks_failed: BTreeSet<PeaksLevelKey>,
    keyframes: Option<AssetKeyframes>,
    thumb_resolved: BTreeMap<TimeUs, ThumbResolution>,
    last_used: u64,
}

impl AssetMediaState {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            source_identity: None,
            fingerprint: None,
            peaks: BTreeMap::new(),
            peaks_failed: BTreeSet::new(),
            keyframes: None,
            thumb_resolved: BTreeMap::new(),
            last_used: 0,
        }
    }
}

struct PendingPeak {
    session: u64,
    asset_id: AssetId,
    generation: u64,
    expected_fingerprint: Option<AssetFingerprint>,
    key: PeaksLevelKey,
}

struct PendingThumbnail {
    session: u64,
    asset_id: AssetId,
    generation: u64,
    expected_fingerprint: Option<AssetFingerprint>,
    targets: Vec<TimeUs>,
    cancel: Option<ThumbnailJobHandle>,
}

#[derive(Default)]
struct SyncPlan {
    wanted_thumbs: BTreeSet<(AssetId, TimeUs)>,
    wanted_peaks: BTreeSet<(AssetId, PeaksLevelKey)>,
    planned_thumb_slots: usize,
    needed_peaks: BTreeMap<(AssetId, PeaksLevelKey), (Asset, u64, Option<AssetFingerprint>)>,
    needed_thumbs: BTreeMap<AssetId, (Asset, u64, Option<AssetFingerprint>, BTreeSet<TimeUs>)>,
}

struct VisibleAsset<'a> {
    id: &'a AssetId,
    asset: &'a Asset,
    generation: u64,
    expected_fingerprint: Option<AssetFingerprint>,
}

enum MediaEvent {
    Peaks {
        batch_id: u64,
        result: Result<PeaksLevel, MediaError>,
    },
    Thumbnails {
        batch_id: u64,
        result: Result<kerframe_session::media::ThumbnailBatchResult, MediaError>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct GpuFrameKey {
    session: u64,
    snapshot_identity: u64,
    revision: u64,
    viewport_start_us: TimeUs,
    viewport_end_us: TimeUs,
    width_bits: u32,
    height_bits: u32,
    track_layout_hash: u64,
    base_track_height_bits: u32,
    ruler_height_bits: u32,
    ui_scale_bits: u32,
    border_width_bits: u32,
    waveform_rgba: [u8; 4],
    warning_rgba: [u8; 4],
    waveform_style: WaveformStyle,
    media_generation: u64,
}

struct TimelineMediaState {
    session: u64,
    next_batch_id: u64,
    media_generation: u64,
    states: BTreeMap<AssetId, AssetMediaState>,
    peaks_lru: BTreeMap<u64, (AssetId, PeaksLevelKey)>,
    peaks_bytes: usize,
    peaks_clock: u64,
    pending_peaks: BTreeMap<u64, PendingPeak>,
    pending_peak_keys: BTreeSet<(AssetId, u64, u32, u32, u16)>,
    pending_thumbnails: BTreeMap<u64, PendingThumbnail>,
    pending_thumbnail_targets: BTreeSet<(AssetId, u64, TimeUs)>,
    wanted_thumbnails: BTreeSet<(AssetId, TimeUs)>,
    wanted_peaks: BTreeSet<(AssetId, PeaksLevelKey)>,
    asset_clock: u64,
    atlas: ThumbnailAtlas,
    atlas_snapshot: FilmstripAtlas,
    tile_generation_high: u64,
    tile_upload_ack: Arc<AtomicU64>,
    tile_updates_by_slot: BTreeMap<usize, FilmstripTileUpdate>,
    gpu_frame: Option<(GpuFrameKey, Arc<TimelineGpuFrame>)>,
    waveform_style: WaveformStyle,
}

impl TimelineMediaState {
    fn new(session: u64) -> Self {
        let tile_upload_ack = Arc::new(AtomicU64::new(0));
        let atlas_snapshot =
            FilmstripAtlas::new(0, Vec::new()).with_ack(Arc::clone(&tile_upload_ack));
        Self {
            session,
            next_batch_id: 1,
            media_generation: 1,
            states: BTreeMap::new(),
            peaks_lru: BTreeMap::new(),
            peaks_bytes: 0,
            peaks_clock: 0,
            pending_peaks: BTreeMap::new(),
            pending_peak_keys: BTreeSet::new(),
            pending_thumbnails: BTreeMap::new(),
            pending_thumbnail_targets: BTreeSet::new(),
            wanted_thumbnails: BTreeSet::new(),
            wanted_peaks: BTreeSet::new(),
            asset_clock: 0,
            atlas: ThumbnailAtlas::new(),
            atlas_snapshot,
            tile_generation_high: 0,
            tile_upload_ack,
            tile_updates_by_slot: BTreeMap::new(),
            gpu_frame: None,
            waveform_style: WaveformStyle::default(),
        }
    }

    fn next_batch(&mut self) -> u64 {
        let id = self.next_batch_id;
        self.next_batch_id = self.next_batch_id.wrapping_add(1).max(1);
        id
    }

    fn bump_media(&mut self) {
        self.media_generation = self.media_generation.wrapping_add(1);
    }

    fn reset_locked(&mut self, session: u64) {
        for (_, pending) in std::mem::take(&mut self.pending_thumbnails) {
            if let Some(cancel) = pending.cancel {
                cancel.cancel();
            }
        }
        self.pending_peaks.clear();
        self.pending_peak_keys.clear();
        self.pending_thumbnail_targets.clear();
        self.wanted_thumbnails.clear();
        self.wanted_peaks.clear();
        self.states.clear();
        self.peaks_lru.clear();
        self.peaks_bytes = 0;
        self.peaks_clock = 0;
        self.asset_clock = 0;
        self.session = session;
        let floor = self.atlas.clear();
        self.tile_generation_high = self.tile_generation_high.max(floor);
        self.tile_updates_by_slot.clear();
        self.tile_upload_ack.store(0, Ordering::Release);
        self.atlas_snapshot = FilmstripAtlas::new(self.tile_generation_high, Vec::new())
            .with_ack(Arc::clone(&self.tile_upload_ack));
        self.media_generation = self.media_generation.wrapping_add(1);
        self.gpu_frame = None;
    }

    fn session(&self) -> u64 {
        self.session
    }

    fn pending_counts(&self) -> (usize, usize) {
        (self.pending_peaks.len(), self.pending_thumbnails.len())
    }

    fn asset_cache_status(&self, asset_id: &AssetId) -> AssetCacheStatus {
        let entry = self.states.get(asset_id);
        AssetCacheStatus {
            peaks_cached: entry.is_some_and(|asset| !asset.peaks.is_empty()),
            peaks_pending: self
                .pending_peaks
                .values()
                .any(|pending| &pending.asset_id == asset_id),
            thumbnails_cached: entry.is_some_and(|asset| {
                asset
                    .thumb_resolved
                    .values()
                    .any(|resolution| matches!(resolution, ThumbResolution::Ready { .. }))
            }),
            thumbnails_pending: self
                .pending_thumbnails
                .values()
                .any(|pending| &pending.asset_id == asset_id),
        }
    }

    fn cached_waveform(&self, id: &AssetId, target_blocks: usize) -> Option<Arc<PeaksLevel>> {
        let target = target_blocks.max(1);
        self.states
            .get(id)?
            .peaks
            .values()
            .min_by_key(|level| level.blocks.len().abs_diff(target))
            .cloned()
    }

    fn forget_event(&mut self, event: &MediaEvent) {
        match event {
            MediaEvent::Peaks { batch_id, .. } => {
                if let Some(pending) = self.pending_peaks.remove(batch_id) {
                    self.pending_peak_keys.remove(&(
                        pending.asset_id,
                        pending.generation,
                        pending.key.stream_index,
                        pending.key.step_ms,
                        pending.key.desired_level,
                    ));
                }
            }
            MediaEvent::Thumbnails { batch_id, .. } => {
                if let Some(pending) = self.pending_thumbnails.remove(batch_id) {
                    if let Some(cancel) = pending.cancel {
                        cancel.cancel();
                    }
                    for target in pending.targets {
                        self.pending_thumbnail_targets.remove(&(
                            pending.asset_id.clone(),
                            pending.generation,
                            target,
                        ));
                    }
                }
            }
        }
    }

    fn reset_show_thumbnails(&mut self, show: bool) {
        if !show {
            self.wanted_thumbnails.clear();
            self.cancel_unwanted_thumbnails();
        }
        self.bump_media();
        self.gpu_frame = None;
    }

    fn apply_waveform_style(&mut self, style: WaveformStyle) {
        if self.waveform_style == style {
            return;
        }
        self.waveform_style = style;
        self.gpu_frame = None;
    }

    fn peak_job_not_started(&mut self, batch_id: u64, pending_key: &(AssetId, u64, u32, u32, u16)) {
        self.pending_peaks.remove(&batch_id);
        self.pending_peak_keys.remove(pending_key);
    }

    fn attach_thumbnail_handle(
        &mut self,
        batch_id: u64,
        handle: ThumbnailJobHandle,
    ) -> Result<(), ThumbnailJobHandle> {
        if let Some(pending) = self.pending_thumbnails.get_mut(&batch_id) {
            pending.cancel = Some(handle);
            Ok(())
        } else {
            Err(handle)
        }
    }

    fn discard_thumbnail_batch(&mut self, batch_id: u64) {
        if let Some(pending) = self.pending_thumbnails.remove(&batch_id) {
            for target in pending.targets {
                self.pending_thumbnail_targets.remove(&(
                    pending.asset_id.clone(),
                    pending.generation,
                    target,
                ));
            }
        }
    }
}

struct TimelineMediaInner {
    state: Mutex<TimelineMediaState>,
    events: Mutex<VecDeque<MediaEvent>>,
    notify: Arc<tokio::sync::Notify>,
    wake_pending: AtomicBool,
    show_thumbnails: AtomicBool,
    thumbnail_cache: Option<ThumbnailCache>,
    peaks_cache_dir: Option<PathBuf>,
}

impl TimelineMediaInner {
    fn push_event(&self, event: MediaEvent) {
        let dropped = {
            let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
            let dropped = if events.len() >= MAX_PENDING_EVENTS {
                tracing::warn!("timeline media event queue is full; dropping oldest event");
                events.pop_front()
            } else {
                None
            };
            events.push_back(event);
            dropped
        };
        if let Some(dropped) = dropped {
            self.forget_dropped_event(&dropped);
        }
        self.wake_pending.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    fn forget_dropped_event(&self, event: &MediaEvent) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.forget_event(event);
    }
}

impl Drop for TimelineMediaInner {
    fn drop(&mut self) {
        self.notify.notify_waiters();
    }
}

/// Shared UI-side timeline media service. Cheap to clone as an `Arc`.
#[derive(Clone)]
pub struct TimelineMediaService {
    pub jobs: crate::protocol::jobs::BackgroundJobsState,
    inner: Arc<TimelineMediaInner>,
}

impl std::fmt::Debug for TimelineMediaService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TimelineMediaService")
            .finish_non_exhaustive()
    }
}

impl TimelineMediaService {
    #[must_use]
    pub fn new() -> Self {
        Self::with_session(0)
    }

    #[must_use]
    pub fn with_session(session: u64) -> Self {
        Self {
            jobs: Default::default(),
            inner: Arc::new(TimelineMediaInner {
                state: Mutex::new(TimelineMediaState::new(session)),
                events: Mutex::new(VecDeque::new()),
                notify: Arc::new(tokio::sync::Notify::new()),
                wake_pending: AtomicBool::new(false),
                show_thumbnails: AtomicBool::new(true),
                thumbnail_cache: ThumbnailCache::user(),
                peaks_cache_dir: None,
            }),
        }
    }

    /// Isolated cache-root constructor for tests and deterministic harnesses.
    #[must_use]
    pub fn with_cache_root(cache_root: impl Into<PathBuf>, session: u64) -> Self {
        let root = cache_root.into();
        Self {
            jobs: Default::default(),
            inner: Arc::new(TimelineMediaInner {
                state: Mutex::new(TimelineMediaState::new(session)),
                events: Mutex::new(VecDeque::new()),
                notify: Arc::new(tokio::sync::Notify::new()),
                wake_pending: AtomicBool::new(false),
                show_thumbnails: AtomicBool::new(true),
                thumbnail_cache: Some(ThumbnailCache::new(root.clone())),
                peaks_cache_dir: Some(root.join("peaks")),
            }),
        }
    }

    #[must_use]
    pub fn session(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .session()
    }

    /// Wakes the async event subscription after a worker result is queued.
    #[must_use]
    pub fn subscribe_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.inner.notify)
    }

    #[must_use]
    pub fn has_events(&self) -> bool {
        !self
            .inner
            .events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    /// Consumes one pending wake notification for the UI event subscription.
    #[must_use]
    pub(crate) fn take_wake(&self) -> bool {
        self.inner.wake_pending.swap(false, Ordering::AcqRel)
    }

    /// Clears in-memory peaks/tiles/atlas state and invalidates in-flight results for a project.
    pub fn reset_project(&self, session: u64) {
        {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.reset_locked(session);
        }
        {
            let mut events = self
                .inner
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            events.clear();
            self.inner.wake_pending.store(false, Ordering::Release);
        }
    }

    pub fn set_show_thumbnails(&self, show: bool) {
        if self.inner.show_thumbnails.swap(show, Ordering::AcqRel) == show {
            return;
        }
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.reset_show_thumbnails(show);
    }

    /// Switches timeline waveform rendering between centered and bottom-anchored bars.
    pub fn set_waveform_style(&self, style: WaveformStyle) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .apply_waveform_style(style);
    }

    #[must_use]
    pub(crate) fn cached_waveform(
        &self,
        id: &AssetId,
        target_blocks: usize,
    ) -> Option<Arc<PeaksLevel>> {
        self.inner
            .state
            .try_lock()
            .ok()?
            .cached_waveform(id, target_blocks)
    }
    pub fn pending_counts(&self) -> (usize, usize) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_counts()
    }

    #[must_use]
    pub fn asset_cache_status(&self, asset_id: &AssetId) -> AssetCacheStatus {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .asset_cache_status(asset_id)
    }

    /// Schedules missing visible `.peaks` levels and filmstrip keyframe tiles. Only light
    /// in-memory checks and non-blocking pool enqueues happen here.
    pub fn sync_visible(
        &self,
        session: u64,
        project: &Project,
        project_dir: Option<&Path>,
        viewport: &TimelineViewport,
        canvas_width: f32,
        canvas_height: f32,
        ui_scale: f32,
        border_width: f32,
    ) {
        let viewport = viewport.clone();
        if !canvas_width.is_finite()
            || !canvas_height.is_finite()
            || canvas_width < 1.0
            || canvas_height < 1.0
        {
            return;
        }
        let show_thumbnails = self.inner.show_thumbnails.load(Ordering::Acquire);
        let viewport = viewport.with_width(canvas_width);
        let geometry = TimelineGeometry::new(&viewport, ui_scale);
        let visible = visible_timeline_clips(
            project,
            &viewport,
            &geometry,
            canvas_height,
            ui_scale,
            border_width,
        );
        let (peak_jobs, thumb_jobs) = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sync_visible(
                session,
                project,
                project_dir,
                &viewport,
                &visible,
                show_thumbnails,
                self.inner.peaks_cache_dir.as_deref(),
                self.inner.thumbnail_cache.as_ref(),
                ui_scale,
            );

        self.enqueue_visible(peak_jobs, thumb_jobs);
    }
    /// Drains completed worker events and applies them to UI-side caches/atlas state.
    pub fn process_ready_events(&self) -> bool {
        self.drain_ready_events().is_some()
    }

    /// Returns whether the first waveform became available in this cache.
    pub(crate) fn drain_ready_events(&self) -> Option<bool> {
        let drained: Vec<MediaEvent> = {
            let mut events = self
                .inner
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            events.drain(..).collect()
        };
        if drained.is_empty() {
            return None;
        }
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Some(state.apply_ready_batch(drained))
    }

    /// Returns the cached GPU primitives for the current timeline geometry and media state.
    /// Returns the cached GPU primitives for the current timeline geometry and media state.
    pub(crate) fn audible_cut(&self, clip: &Clip, at: TimeUs) -> bool {
        if !clip.enabled || !clip.audio.enabled {
            return false;
        }
        let Some(id) = clip.asset_id() else {
            return false;
        };
        let Some(time) = clip.source_time_at(at - clip.timeline_start) else {
            return false;
        };
        let Ok(state) = self.inner.state.try_lock() else {
            return false;
        };
        let Some(asset) = state.states.get(id) else {
            return false;
        };

        asset.fingerprint.is_some()
            && asset.peaks.iter().any(|(key, level)| {
                key.stream_index == clip.audio.stream_index && level.rms.crosses_cut(time)
            })
    }

    pub(crate) fn build_gpu_frame(
        &self,
        snapshot: &ProjectSnapshot,
        tokens: &ThemeTokens,
        viewport: &TimelineViewport,
        canvas_width: f32,
        canvas_height: f32,
    ) -> Arc<TimelineGpuFrame> {
        let viewport = viewport.clone();
        if !canvas_width.is_finite()
            || !canvas_height.is_finite()
            || canvas_width < 1.0
            || canvas_height < 1.0
        {
            return Arc::new(TimelineGpuFrame::empty());
        }
        let show_thumbnails = self.inner.show_thumbnails.load(Ordering::Acquire);
        let viewport = viewport.with_width(canvas_width);
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.build_gpu_frame(
            snapshot,
            tokens,
            &viewport,
            canvas_width,
            canvas_height,
            show_thumbnails,
        )
    }
}

impl Default for TimelineMediaService {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) struct PeakJobStart {
    batch_id: u64,
    request: PeaksLevelRequest,
    pending_key: (AssetId, u64, u32, u32, u16),
}

pub(crate) struct ThumbJobStart {
    batch_id: u64,
    req: ThumbnailBatchRequest,
}

mod cache;
mod enqueue;
mod render;
mod sync;
mod visibility;

#[cfg(test)]
mod tests;
