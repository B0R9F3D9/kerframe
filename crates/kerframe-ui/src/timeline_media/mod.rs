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

use iced::Rectangle;
use kerframe_core::{
    Asset, AssetId, AssetStatus, Clip, Project, ProjectSnapshot, TimeUs, TrackKind, WaveformStyle,
};
use kerframe_media::{
    AssetFingerprint, MediaError, PeaksLevel, PeaksLevelRequest, ThumbnailBatchRequest,
    ThumbnailCache, ThumbnailJobHandle, select_peaks_level_for_span, spawn_peaks_level_generation,
    spawn_thumbnail_batch,
};

use crate::gpu_primitives::{
    ATLAS_TILE_BYTES, FilmstripAtlas, FilmstripPrimitive, FilmstripTileUpdate, PeaksPrimitive,
    ThumbnailAtlas, TileKey, encode_filmstrip_slots, encode_peak_bars_i16_with_style,
};
use crate::theme::ThemeTokens;
use crate::timeline_geometry::{TimelineGeometry, TimelineViewport, visible_clips};

/// Base `.peaks` resolution requested by the timeline.
pub const TIMELINE_PEAK_STEP_MS: u32 = 10;
const MAX_PENDING_PEAKS: usize = 8;
const MAX_PENDING_THUMBNAILS: usize = 4;
const MAX_THUMBNAIL_TARGETS_PER_BATCH: usize = 32;
const MAX_PENDING_EVENTS: usize = 128;
const MAX_RESOLVED_TARGETS_PER_ASSET: usize = 2048;
const MAX_FILMSTRIP_SLOTS_PER_CLIP: usize = 64;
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

enum MediaEvent {
    Peaks {
        batch_id: u64,
        result: Result<PeaksLevel, MediaError>,
    },
    Thumbnails {
        batch_id: u64,
        result: Result<kerframe_media::ThumbnailBatchResult, MediaError>,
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

        for job in peak_jobs {
            let inner = Arc::clone(&self.inner);
            let batch_id = job.batch_id;
            let started = spawn_peaks_level_generation(job.request, move |result| {
                inner.push_event(MediaEvent::Peaks { batch_id, result });
            });
            if !started {
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                state.peak_job_not_started(job.batch_id, &job.pending_key);
            }
        }
        for job in thumb_jobs {
            let inner = Arc::clone(&self.inner);
            let batch_id = job.batch_id;
            match spawn_thumbnail_batch(job.req, move |result| {
                inner.push_event(MediaEvent::Thumbnails { batch_id, result });
            }) {
                Ok(handle) => {
                    let mut state = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Err(handle) = state.attach_thumbnail_handle(batch_id, handle) {
                        handle.cancel();
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "could not enqueue thumbnail batch");
                    let mut state = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    state.discard_thumbnail_batch(batch_id);
                }
            }
        }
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

struct PeakJobStart {
    batch_id: u64,
    request: PeaksLevelRequest,
    pending_key: (AssetId, u64, u32, u32, u16),
}

struct ThumbJobStart {
    batch_id: u64,
    req: ThumbnailBatchRequest,
}

fn select_cached_peak_level(
    asset_state: &AssetMediaState,
    key: PeaksLevelKey,
    source_start_us: TimeUs,
    source_end_us: TimeUs,
) -> Option<Arc<PeaksLevel>> {
    if let Some(level) = asset_state.peaks.get(&key) {
        return Some(Arc::clone(level));
    }
    let step_us = i64::from(key.step_ms).saturating_mul(1_000);
    if step_us <= 0 {
        return None;
    }
    let mut best: Option<(u32, u32, u16, Arc<PeaksLevel>)> = None;
    for (candidate_key, level) in &asset_state.peaks {
        if candidate_key.stream_index != key.stream_index || candidate_key.step_ms != key.step_ms {
            continue;
        }
        let shift = u32::from(level.level.min(30));
        let block_span = step_us.saturating_mul(1i64 << shift);
        if block_span <= 0 {
            continue;
        }
        let first = source_start_us.max(0) / block_span;
        let last = source_end_us.max(0).saturating_add(block_span - 1) / block_span;
        if last.saturating_sub(first) > 8192 {
            continue;
        }
        let distance = u32::from(level.level.abs_diff(key.desired_level));
        let coarse_penalty = u32::from(level.level < key.desired_level);
        let replace = best
            .as_ref()
            .is_none_or(|(best_distance, best_penalty, best_level, _)| {
                (distance, coarse_penalty, level.level)
                    < (*best_distance, *best_penalty, *best_level)
            });
        if replace {
            best = Some((distance, coarse_penalty, level.level, Arc::clone(level)));
        }
    }
    best.map(|(_, _, _, level)| level)
}

fn resolve_keyframe_pts(keyframes: &[TimeUs], target: TimeUs) -> Option<TimeUs> {
    if keyframes.is_empty() {
        return None;
    }
    let index = keyframes.partition_point(|&pts| pts <= target);
    Some(if index == 0 {
        keyframes[0]
    } else {
        keyframes[index - 1]
    })
}

impl TimelineMediaState {
    fn cancel_unwanted_thumbnails(&mut self) {
        let mut remove = Vec::new();
        for (batch_id, pending) in &self.pending_thumbnails {
            let wanted = pending.targets.iter().any(|target| {
                self.wanted_thumbnails
                    .contains(&(pending.asset_id.clone(), *target))
            });
            let generation_ok = self
                .states
                .get(&pending.asset_id)
                .is_some_and(|asset| asset.generation == pending.generation);
            if !wanted || !generation_ok || pending.session != self.session {
                remove.push(*batch_id);
            }
        }
        for batch_id in remove {
            if let Some(pending) = self.pending_thumbnails.remove(&batch_id) {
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

    fn clear_asset_peaks(&mut self, asset_id: &AssetId) {
        if let Some(asset_state) = self.states.get_mut(asset_id) {
            let mut removed_bytes = 0usize;
            for level in asset_state.peaks.values() {
                removed_bytes = removed_bytes.saturating_add(level.blocks.len() * 4);
            }
            asset_state.peaks.clear();
            asset_state.peaks_failed.clear();
            self.peaks_bytes = self.peaks_bytes.saturating_sub(removed_bytes);
        }
        self.peaks_lru.retain(|_, (id, _)| id != asset_id);
    }

    fn reset_asset_state(
        &mut self,
        asset_id: &AssetId,
        source_identity: Option<AssetSourceIdentity>,
        fingerprint: Option<AssetFingerprint>,
    ) {
        let pending_thumb_ids: Vec<u64> = self
            .pending_thumbnails
            .iter()
            .filter(|(_, pending)| &pending.asset_id == asset_id)
            .map(|(batch_id, _)| *batch_id)
            .collect();
        for batch_id in pending_thumb_ids {
            if let Some(pending) = self.pending_thumbnails.remove(&batch_id) {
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
        let pending_peak_ids: Vec<u64> = self
            .pending_peaks
            .iter()
            .filter(|(_, pending)| &pending.asset_id == asset_id)
            .map(|(batch_id, _)| *batch_id)
            .collect();
        for batch_id in pending_peak_ids {
            if let Some(pending) = self.pending_peaks.remove(&batch_id) {
                self.pending_peak_keys.remove(&(
                    pending.asset_id,
                    pending.generation,
                    pending.key.stream_index,
                    pending.key.step_ms,
                    pending.key.desired_level,
                ));
            }
        }
        self.clear_asset_peaks(asset_id);
        self.wanted_thumbnails.retain(|(id, _)| id != asset_id);
        self.wanted_peaks.retain(|(id, _)| id != asset_id);
        let next_generation = self
            .states
            .get(asset_id)
            .map_or(1, |asset| asset.generation.saturating_add(1));
        let mut replacement = AssetMediaState::new(next_generation);
        replacement.source_identity = source_identity;
        replacement.fingerprint = fingerprint;
        self.states.insert(asset_id.clone(), replacement);
        self.gpu_frame = None;
        self.bump_media();
    }

    fn invalidate_asset_fingerprint(
        &mut self,
        asset_id: &AssetId,
        new_fingerprint: AssetFingerprint,
    ) {
        let source_identity = self
            .states
            .get(asset_id)
            .and_then(|asset| asset.source_identity.clone());
        self.reset_asset_state(asset_id, source_identity, Some(new_fingerprint));
    }

    fn apply_peak_event(&mut self, batch_id: u64, result: Result<PeaksLevel, MediaError>) {
        let Some(pending) = self.pending_peaks.remove(&batch_id) else {
            return;
        };
        let pending_key = (
            pending.asset_id.clone(),
            pending.generation,
            pending.key.stream_index,
            pending.key.step_ms,
            pending.key.desired_level,
        );
        self.pending_peak_keys.remove(&pending_key);
        if pending.session != self.session {
            return;
        }
        let state_generation = self
            .states
            .get(&pending.asset_id)
            .map_or(0, |asset| asset.generation);
        if state_generation != pending.generation {
            return;
        }
        match result {
            Ok(level) => {
                let current_fingerprint = self
                    .states
                    .get(&pending.asset_id)
                    .and_then(|asset| asset.fingerprint);
                if pending
                    .expected_fingerprint
                    .zip(current_fingerprint)
                    .is_some_and(|(expected, current)| expected != current)
                {
                    return;
                }
                let fingerprint_changed = pending
                    .expected_fingerprint
                    .is_some_and(|expected| expected != level.asset_fingerprint)
                    || current_fingerprint
                        .is_some_and(|current| current != level.asset_fingerprint);
                if fingerprint_changed {
                    self.invalidate_asset_fingerprint(&pending.asset_id, level.asset_fingerprint);
                    return;
                }
                let level_fingerprint = level.asset_fingerprint;
                let bytes = level.blocks.len() * 4;
                let previous_bytes = {
                    let Some(asset_state) = self.states.get_mut(&pending.asset_id) else {
                        return;
                    };
                    if asset_state.fingerprint.is_none() {
                        asset_state.fingerprint = Some(level_fingerprint);
                    }
                    asset_state.peaks_failed.remove(&pending.key);
                    asset_state
                        .peaks
                        .insert(pending.key, Arc::new(level))
                        .map(|old| old.blocks.len() * 4)
                };
                self.peaks_bytes = self
                    .peaks_bytes
                    .saturating_sub(previous_bytes.unwrap_or(0))
                    .saturating_add(bytes);
                self.peaks_lru
                    .retain(|_, (asset, key)| !(asset == &pending.asset_id && *key == pending.key));
                self.peaks_clock = self.peaks_clock.saturating_add(1);
                self.peaks_lru
                    .insert(self.peaks_clock, (pending.asset_id.clone(), pending.key));
                while self.peaks_bytes > MAX_PEAKS_CACHE_BYTES {
                    let candidate = self.peaks_lru.iter().find_map(|(clock, (asset, key))| {
                        if self.wanted_peaks.contains(&(asset.clone(), *key)) {
                            None
                        } else {
                            Some(*clock)
                        }
                    });
                    let Some(clock) = candidate else {
                        break;
                    };
                    let Some((old_asset, old_key)) = self.peaks_lru.remove(&clock) else {
                        break;
                    };
                    let mut removed = 0usize;
                    if let Some(old_state) = self.states.get_mut(&old_asset)
                        && let Some(level) = old_state.peaks.remove(&old_key)
                    {
                        removed = level.blocks.len() * 4;
                    }
                    self.peaks_bytes = self.peaks_bytes.saturating_sub(removed);
                }
                self.bump_media();
            }
            Err(error) => {
                tracing::debug!(%error, "peaks level background load failed");
                if let Some(asset_state) = self.states.get_mut(&pending.asset_id)
                    && asset_state.generation == pending.generation
                {
                    asset_state.peaks_failed.insert(pending.key);
                }
            }
        }
    }

    fn apply_thumbnail_event(
        &mut self,
        batch_id: u64,
        result: Result<kerframe_media::ThumbnailBatchResult, MediaError>,
    ) {
        let Some(pending) = self.pending_thumbnails.remove(&batch_id) else {
            return;
        };
        for target in &pending.targets {
            self.pending_thumbnail_targets.remove(&(
                pending.asset_id.clone(),
                pending.generation,
                *target,
            ));
        }
        if pending.session != self.session {
            return;
        }
        let state_generation = self
            .states
            .get(&pending.asset_id)
            .map_or(0, |asset| asset.generation);
        if state_generation != pending.generation {
            return;
        }
        match result {
            Ok(batch) => {
                if batch.asset_id != pending.asset_id {
                    return;
                }
                let current_fingerprint = self
                    .states
                    .get(&pending.asset_id)
                    .and_then(|asset| asset.fingerprint);
                if pending
                    .expected_fingerprint
                    .zip(current_fingerprint)
                    .is_some_and(|(expected, current)| expected != current)
                {
                    return;
                }
                let fingerprint_changed = pending
                    .expected_fingerprint
                    .is_some_and(|expected| expected != batch.asset_fingerprint)
                    || current_fingerprint
                        .is_some_and(|current| current != batch.asset_fingerprint);
                if fingerprint_changed {
                    self.invalidate_asset_fingerprint(&pending.asset_id, batch.asset_fingerprint);
                    return;
                }
                let new_keyframes = (!batch.keyframe_pts.is_empty()).then(|| AssetKeyframes {
                    stream_index: batch.stream_index,
                    pts: Arc::from(batch.keyframe_pts.clone().into_boxed_slice()),
                });
                let keyframes_changed = if let Some(asset_state) =
                    self.states.get_mut(&pending.asset_id)
                {
                    if asset_state.fingerprint.is_none() {
                        asset_state.fingerprint = Some(batch.asset_fingerprint);
                    }
                    match new_keyframes {
                        Some(keyframes) => {
                            let changed = asset_state.keyframes.as_ref().is_none_or(|previous| {
                                previous.stream_index != keyframes.stream_index
                                    || previous.pts.as_ref() != keyframes.pts.as_ref()
                            });
                            asset_state.keyframes = Some(keyframes);
                            changed
                        }
                        None => false,
                    }
                } else {
                    false
                };
                let keyframes_for_resolve = self
                    .states
                    .get(&pending.asset_id)
                    .and_then(|asset_state| asset_state.keyframes.clone());
                let mut atlas_changed = false;
                let mut resolved_changed = keyframes_changed;
                for entry in batch.entries {
                    let target = entry.requested_pts_us;
                    if !self
                        .wanted_thumbnails
                        .contains(&(pending.asset_id.clone(), target))
                        || entry.tile.rgba.len() != ATLAS_TILE_BYTES
                    {
                        continue;
                    }
                    let resolution = ThumbResolution::Ready {
                        stream_index: batch.stream_index,
                        keyframe_pts: entry.keyframe_pts_us,
                    };
                    if self.record_thumb_resolution(
                        &pending.asset_id,
                        entry.keyframe_pts_us,
                        resolution,
                    ) {
                        resolved_changed = true;
                    }
                    let tile_key = TileKey {
                        asset_fingerprint: batch.asset_fingerprint.0,
                        stream_index: batch.stream_index,
                        pts_us: entry.keyframe_pts_us,
                    };
                    if self.atlas.contains(&tile_key) {
                        let _ = self.atlas.get(&tile_key);
                        continue;
                    }
                    let tile = self.atlas.allocate(tile_key);
                    let update = FilmstripTileUpdate::new(
                        tile.x,
                        tile.y,
                        tile.generation,
                        Arc::clone(&entry.tile.rgba),
                    );
                    self.tile_updates_by_slot.insert(tile.slot, update);
                    self.tile_generation_high = self.tile_generation_high.max(tile.generation);
                    atlas_changed = true;
                }
                for failure in batch.failures {
                    let requested = failure.requested_pts_us;
                    if self
                        .wanted_thumbnails
                        .contains(&(pending.asset_id.clone(), requested))
                    {
                        let canonical = keyframes_for_resolve
                            .as_ref()
                            .and_then(|keyframes| {
                                resolve_keyframe_pts(keyframes.pts.as_ref(), requested)
                            })
                            .unwrap_or(requested);
                        let _ = self.record_thumb_resolution(
                            &pending.asset_id,
                            canonical,
                            ThumbResolution::Failed,
                        );
                    }
                }
                if atlas_changed {
                    self.publish_atlas();
                }
                if atlas_changed || resolved_changed {
                    self.bump_media();
                }
            }
            Err(error) => {
                tracing::debug!(%error, "thumbnail background batch failed");
                let keyframes_for_resolve = self
                    .states
                    .get(&pending.asset_id)
                    .and_then(|asset_state| asset_state.keyframes.clone());
                for target in pending.targets {
                    if self
                        .wanted_thumbnails
                        .contains(&(pending.asset_id.clone(), target))
                    {
                        let canonical = keyframes_for_resolve
                            .as_ref()
                            .and_then(|keyframes| {
                                resolve_keyframe_pts(keyframes.pts.as_ref(), target)
                            })
                            .unwrap_or(target);
                        let _ = self.record_thumb_resolution(
                            &pending.asset_id,
                            canonical,
                            ThumbResolution::Failed,
                        );
                    }
                }
            }
        }
    }

    fn publish_atlas(&mut self) {
        self.prune_acked_tile_updates();
        let ack = self.tile_upload_ack.load(Ordering::Acquire);
        let tiles: Vec<FilmstripTileUpdate> = self
            .tile_updates_by_slot
            .values()
            .filter(|update| update.generation > ack)
            .cloned()
            .collect();
        self.atlas_snapshot = FilmstripAtlas::new(self.tile_generation_high, tiles)
            .with_ack(Arc::clone(&self.tile_upload_ack));
    }

    fn prune_acked_tile_updates(&mut self) {
        let ack = self.tile_upload_ack.load(Ordering::Acquire);
        if ack == 0 {
            return;
        }
        self.tile_updates_by_slot
            .retain(|_, update| update.generation > ack);
        if !self.atlas_snapshot.tiles.is_empty() && self.atlas_snapshot.generation <= ack {
            let generation = self.atlas_snapshot.generation;
            self.atlas_snapshot = FilmstripAtlas::new(generation, Vec::new())
                .with_ack(Arc::clone(&self.tile_upload_ack));
            // The cached frame also holds a clone of the uploaded snapshot; rebuild it without
            // retaining the CPU tile copies.
            self.gpu_frame = None;
        }
    }

    fn record_thumb_resolution(
        &mut self,
        asset_id: &AssetId,
        target: TimeUs,
        resolution: ThumbResolution,
    ) -> bool {
        let Some(asset_state) = self.states.get_mut(asset_id) else {
            return false;
        };
        let changed = asset_state.thumb_resolved.insert(target, resolution) != Some(resolution);
        if asset_state.thumb_resolved.len() > MAX_RESOLVED_TARGETS_PER_ASSET {
            let excess = asset_state.thumb_resolved.len() - MAX_RESOLVED_TARGETS_PER_ASSET;
            let mut remove = Vec::new();
            for key in asset_state.thumb_resolved.keys() {
                if remove.len() >= excess {
                    break;
                }
                if !self.wanted_thumbnails.contains(&(asset_id.clone(), *key)) {
                    remove.push(*key);
                }
            }
            for key in remove {
                asset_state.thumb_resolved.remove(&key);
            }
        }
        changed
    }

    fn sync_visible(
        &mut self,
        session: u64,
        project: &Project,
        project_dir: Option<&Path>,
        viewport: &TimelineViewport,
        visible: &[VisibleClip<'_>],
        show_thumbnails: bool,
        cache_dir: Option<&Path>,
        thumbnail_cache: Option<&ThumbnailCache>,
        ui_scale: f32,
    ) -> (Vec<PeakJobStart>, Vec<ThumbJobStart>) {
        let mut peak_jobs = Vec::new();
        let mut thumb_jobs = Vec::new();
        if self.session != session {
            self.reset_locked(session);
        }
        let offline_assets: Vec<AssetId> = project
            .assets
            .iter()
            .filter(|(_, asset)| asset.status != AssetStatus::Online)
            .map(|(id, _)| id.clone())
            .collect();
        for asset_id in offline_assets {
            let has_pending = self
                .pending_peaks
                .values()
                .any(|pending| pending.asset_id == asset_id)
                || self
                    .pending_thumbnails
                    .values()
                    .any(|pending| pending.asset_id == asset_id);
            if has_pending
                || self.states.get(&asset_id).is_some_and(|asset| {
                    asset.fingerprint.is_some()
                        || !asset.peaks.is_empty()
                        || !asset.thumb_resolved.is_empty()
                })
            {
                let source_identity = self
                    .states
                    .get(&asset_id)
                    .and_then(|asset| asset.source_identity.clone());
                self.reset_asset_state(&asset_id, source_identity, None);
            }
        }
        if visible.is_empty() {
            self.wanted_peaks.clear();
            if !self.wanted_thumbnails.is_empty() {
                self.wanted_thumbnails.clear();
                self.cancel_unwanted_thumbnails();
            }
            return (peak_jobs, thumb_jobs);
        }
        let mut wanted_thumbs = BTreeSet::new();
        let mut wanted_peaks = BTreeSet::new();
        let mut planned_thumb_slots = 0usize;
        let mut needed_peaks: BTreeMap<
            (AssetId, PeaksLevelKey),
            (Asset, u64, Option<AssetFingerprint>),
        > = BTreeMap::new();
        let mut needed_thumbs: BTreeMap<
            AssetId,
            (Asset, u64, Option<AssetFingerprint>, BTreeSet<TimeUs>),
        > = BTreeMap::new();
        for item in visible {
            let Some(asset_id) = item.clip.asset_id() else {
                continue;
            };
            let Some(asset) = project.assets.get(asset_id) else {
                continue;
            };
            if asset.status != AssetStatus::Online || item.clip.is_text() {
                continue;
            }
            let source_identity = AssetSourceIdentity::from_asset(asset);
            let identity_changed = self
                .states
                .get(asset_id)
                .and_then(|asset_state| asset_state.source_identity.as_ref())
                .is_some_and(|current| current != &source_identity);
            if identity_changed {
                self.reset_asset_state(asset_id, Some(source_identity.clone()), None);
            }
            let asset_clock = {
                let next = self.asset_clock.saturating_add(1);
                self.asset_clock = next;
                next
            };
            let (generation, expected_fingerprint) = {
                let asset_state = self
                    .states
                    .entry(asset_id.clone())
                    .or_insert_with(|| AssetMediaState::new(1));
                if asset_state.source_identity.is_none() {
                    asset_state.source_identity = Some(source_identity);
                }
                asset_state.last_used = asset_clock;
                (asset_state.generation, asset_state.fingerprint)
            };
            if item.track_kind == TrackKind::Audio {
                if !asset
                    .metadata
                    .has_audio_stream(item.clip.audio.stream_index)
                {
                    continue;
                }
                let Some((source_start, source_end)) = clip_source_range(
                    item.clip,
                    item.clip_visible_start_us,
                    item.clip_visible_end_us,
                ) else {
                    continue;
                };
                let columns = (item.content_rect.width.ceil() as i64).clamp(1, 4096) as u32;
                let desired = select_peaks_level_for_span(
                    TIMELINE_PEAK_STEP_MS,
                    source_start,
                    source_end,
                    columns,
                );
                let key = PeaksLevelKey {
                    stream_index: item.clip.audio.stream_index,
                    step_ms: TIMELINE_PEAK_STEP_MS,
                    desired_level: desired,
                };
                wanted_peaks.insert((asset_id.clone(), key));
                let satisfied = self.states.get(asset_id).is_some_and(|asset_state| {
                    asset_state.peaks.contains_key(&key) || asset_state.peaks_failed.contains(&key)
                });
                if satisfied {
                    continue;
                }
                let pending_key = (
                    asset_id.clone(),
                    generation,
                    key.stream_index,
                    key.step_ms,
                    key.desired_level,
                );
                if self.pending_peak_keys.contains(&pending_key) {
                    continue;
                }
                needed_peaks
                    .entry((asset_id.clone(), key))
                    .or_insert_with(|| ((**asset).clone(), generation, expected_fingerprint));
                continue;
            }
            if !show_thumbnails {
                continue;
            }
            if !matches!(
                asset.kind,
                kerframe_core::AssetKind::Video | kerframe_core::AssetKind::Image
            ) {
                continue;
            }
            let remaining_slots = MAX_FILMSTRIP_SLOTS_TOTAL.saturating_sub(planned_thumb_slots);
            if remaining_slots == 0 {
                continue;
            }
            let plans = filmstrip_slot_plans(
                item.clip,
                item.clip_visible_start_us,
                item.clip_visible_end_us,
                viewport,
                item.content_rect,
                ui_scale,
                asset.kind == kerframe_core::AssetKind::Image,
            );
            let keyframes = self
                .states
                .get(asset_id)
                .and_then(|asset_state| asset_state.keyframes.clone());
            for plan in plans.into_iter().take(remaining_slots) {
                planned_thumb_slots = planned_thumb_slots.saturating_add(1);
                let (request_target, expected_tile_key) =
                    match (keyframes.as_ref(), expected_fingerprint) {
                        (Some(keyframes), Some(fingerprint)) => {
                            let Some(keyframe_pts) =
                                resolve_keyframe_pts(&keyframes.pts, plan.target_source_pts_us)
                            else {
                                continue;
                            };
                            (
                                keyframe_pts,
                                Some(TileKey {
                                    asset_fingerprint: fingerprint.0,
                                    stream_index: keyframes.stream_index,
                                    pts_us: keyframe_pts,
                                }),
                            )
                        }
                        _ => (plan.target_source_pts_us, None),
                    };
                wanted_thumbs.insert((asset_id.clone(), request_target));
                let resolved = self
                    .states
                    .get(asset_id)
                    .and_then(|asset_state| asset_state.thumb_resolved.get(&request_target))
                    .copied();
                let satisfied = match &expected_tile_key {
                    Some(tile_key) => {
                        matches!(resolved, Some(ThumbResolution::Failed))
                            || self.atlas.contains(tile_key)
                    }
                    None => match (expected_fingerprint, resolved) {
                        (_, Some(ThumbResolution::Failed)) => true,
                        (
                            Some(fingerprint),
                            Some(ThumbResolution::Ready {
                                stream_index,
                                keyframe_pts,
                            }),
                        ) => self.atlas.contains(&TileKey {
                            asset_fingerprint: fingerprint.0,
                            stream_index,
                            pts_us: keyframe_pts,
                        }),
                        _ => false,
                    },
                };
                if satisfied {
                    continue;
                }
                let pending_key = (asset_id.clone(), generation, request_target);
                if self.pending_thumbnail_targets.contains(&pending_key) {
                    continue;
                }
                needed_thumbs
                    .entry(asset_id.clone())
                    .or_insert_with(|| {
                        (
                            (**asset).clone(),
                            generation,
                            expected_fingerprint,
                            BTreeSet::new(),
                        )
                    })
                    .3
                    .insert(request_target);
            }
        }
        self.wanted_thumbnails = wanted_thumbs;
        self.wanted_peaks = wanted_peaks;
        self.cancel_unwanted_thumbnails();

        for ((asset_id, key), (asset, generation, expected_fingerprint)) in needed_peaks {
            if self.pending_peaks.len() >= MAX_PENDING_PEAKS {
                break;
            }
            if expected_fingerprint.is_none()
                && self
                    .pending_peaks
                    .values()
                    .any(|pending| pending.asset_id == asset_id)
            {
                continue;
            }
            let pending_key = (
                asset_id.clone(),
                generation,
                key.stream_index,
                key.step_ms,
                key.desired_level,
            );
            if !self.pending_peak_keys.insert(pending_key.clone()) {
                continue;
            }
            let batch_id = self.next_batch();
            self.pending_peaks.insert(
                batch_id,
                PendingPeak {
                    session,
                    asset_id,
                    generation,
                    expected_fingerprint,
                    key,
                },
            );
            peak_jobs.push(PeakJobStart {
                batch_id,
                request: PeaksLevelRequest {
                    asset,
                    project_dir: project_dir.map(Path::to_path_buf),
                    cache_dir: cache_dir.map(Path::to_path_buf),
                    stream_index: key.stream_index,
                    step_ms: key.step_ms,
                    level: key.desired_level,
                },
                pending_key,
            });
        }
        for (asset_id, (asset, generation, expected_fingerprint, targets)) in needed_thumbs {
            let mut remaining: Vec<TimeUs> = targets.into_iter().collect();
            while !remaining.is_empty() && self.pending_thumbnails.len() < MAX_PENDING_THUMBNAILS {
                if expected_fingerprint.is_none()
                    && self
                        .pending_thumbnails
                        .values()
                        .any(|pending| pending.asset_id == asset_id)
                {
                    break;
                }
                let chunk_len = remaining.len().min(MAX_THUMBNAIL_TARGETS_PER_BATCH);
                let chunk: Vec<TimeUs> = remaining.drain(..chunk_len).collect();
                let batch_id = self.next_batch();
                for target in &chunk {
                    self.pending_thumbnail_targets
                        .insert((asset_id.clone(), generation, *target));
                }
                self.pending_thumbnails.insert(
                    batch_id,
                    PendingThumbnail {
                        session,
                        asset_id: asset_id.clone(),
                        generation,
                        expected_fingerprint,
                        targets: chunk.clone(),
                        cancel: None,
                    },
                );
                thumb_jobs.push(ThumbJobStart {
                    batch_id,
                    req: ThumbnailBatchRequest {
                        asset: asset.clone(),
                        project_dir: project_dir.map(Path::to_path_buf),
                        stream_index: None,
                        target_pts_us: chunk,
                        cache: thumbnail_cache.cloned(),
                    },
                });
            }
            if self.pending_thumbnails.len() >= MAX_PENDING_THUMBNAILS {
                break;
            }
        }
        (peak_jobs, thumb_jobs)
    }

    fn apply_ready_batch(&mut self, events: Vec<MediaEvent>) -> bool {
        let empty = self.peaks_lru.is_empty();
        for event in events {
            self.process_event(event);
        }
        empty && !self.peaks_lru.is_empty()
    }

    fn process_event(&mut self, event: MediaEvent) {
        match event {
            MediaEvent::Peaks { batch_id, result } => self.apply_peak_event(batch_id, result),
            MediaEvent::Thumbnails { batch_id, result } => {
                self.apply_thumbnail_event(batch_id, result)
            }
        }
    }

    fn build_gpu_frame(
        &mut self,
        snapshot: &ProjectSnapshot,
        tokens: &ThemeTokens,
        viewport: &TimelineViewport,
        canvas_width: f32,
        canvas_height: f32,
        show_thumbnails: bool,
    ) -> Arc<TimelineGpuFrame> {
        self.prune_acked_tile_updates();
        let key = GpuFrameKey {
            session: self.session,
            snapshot_identity: snapshot.identity(),
            revision: snapshot.revision(),
            viewport_start_us: viewport.start_us,
            viewport_end_us: viewport.end_us,
            width_bits: canvas_width.to_bits(),
            height_bits: canvas_height.to_bits(),
            track_layout_hash: viewport.track_heights.cache_key(),
            base_track_height_bits: viewport.track_height.to_bits(),
            ruler_height_bits: viewport.ruler_height.to_bits(),
            ui_scale_bits: tokens.ui_scale.to_bits(),
            border_width_bits: tokens.metrics.border_width.to_bits(),
            waveform_rgba: [
                tokens.nle.waveform_fill.r,
                tokens.nle.waveform_fill.g,
                tokens.nle.waveform_fill.b,
                tokens.nle.waveform_fill.a,
            ],
            waveform_style: self.waveform_style,
            media_generation: self.media_generation,
        };
        if let Some((cached_key, frame)) = &self.gpu_frame
            && *cached_key == key
        {
            return Arc::clone(frame);
        }
        let geometry = TimelineGeometry::new(viewport, tokens.ui_scale);
        let visible = visible_timeline_clips(
            snapshot.project(),
            viewport,
            &geometry,
            canvas_height,
            tokens.ui_scale,
            tokens.metrics.border_width,
        );
        let mut bars = Vec::new();
        let mut filmstrip_instances = Vec::new();
        let waveform_color = tokens.nle.waveform_fill.to_iced();
        {
            let TimelineMediaState {
                states,
                atlas,
                atlas_snapshot,
                ..
            } = self;
            for item in visible {
                let Some(asset_id) = item.clip.asset_id() else {
                    continue;
                };
                if item.clip.is_text() {
                    continue;
                }
                let Some(asset_state) = states.get(asset_id) else {
                    continue;
                };
                let Some(fingerprint) = asset_state.fingerprint else {
                    continue;
                };
                if item.track_kind == TrackKind::Audio {
                    if bars.len() >= MAX_TOTAL_PEAK_BARS {
                        continue;
                    }
                    let Some((source_start, source_end)) = clip_source_range(
                        item.clip,
                        item.clip_visible_start_us,
                        item.clip_visible_end_us,
                    ) else {
                        continue;
                    };
                    let columns = (item.content_rect.width.ceil() as i64).clamp(1, 4096) as u32;
                    let desired = select_peaks_level_for_span(
                        TIMELINE_PEAK_STEP_MS,
                        source_start,
                        source_end,
                        columns,
                    );
                    let key = PeaksLevelKey {
                        stream_index: item.clip.audio.stream_index,
                        step_ms: TIMELINE_PEAK_STEP_MS,
                        desired_level: desired,
                    };
                    let Some(level) =
                        select_cached_peak_level(asset_state, key, source_start, source_end)
                    else {
                        continue;
                    };
                    let shift = u32::from(level.level.min(30));
                    let block_span_us = i64::from(TIMELINE_PEAK_STEP_MS)
                        .saturating_mul(1_000)
                        .saturating_mul(1i64 << shift);
                    let color = if item.clip.enabled {
                        waveform_color
                    } else {
                        waveform_color.scale_alpha(0.4)
                    };
                    let clip_bars = encode_peak_bars_i16_with_style(
                        &level.blocks,
                        block_span_us,
                        item.clip,
                        viewport.start_us,
                        viewport.end_us,
                        canvas_width,
                        canvas_height,
                        item.content_rect,
                        color,
                        self.waveform_style,
                    );
                    let remaining = MAX_TOTAL_PEAK_BARS.saturating_sub(bars.len());
                    bars.extend(clip_bars.into_iter().take(remaining));
                    continue;
                }
                if !show_thumbnails {
                    continue;
                }
                if filmstrip_instances.len() >= MAX_FILMSTRIP_SLOTS_TOTAL {
                    continue;
                }
                if !matches!(
                    item.asset_kind,
                    kerframe_core::AssetKind::Video | kerframe_core::AssetKind::Image
                ) {
                    continue;
                }
                let plans = filmstrip_slot_plans(
                    item.clip,
                    item.clip_visible_start_us,
                    item.clip_visible_end_us,
                    viewport,
                    item.content_rect,
                    tokens.ui_scale,
                    item.asset_kind == kerframe_core::AssetKind::Image,
                );
                let mut slots = Vec::new();
                let keyframes = asset_state.keyframes.as_ref();
                for plan in plans {
                    let tile = if let Some(keyframes) = keyframes {
                        resolve_keyframe_pts(&keyframes.pts, plan.target_source_pts_us).and_then(
                            |keyframe_pts| {
                                atlas.get(&TileKey {
                                    asset_fingerprint: fingerprint.0,
                                    stream_index: keyframes.stream_index,
                                    pts_us: keyframe_pts,
                                })
                            },
                        )
                    } else {
                        match asset_state.thumb_resolved.get(&plan.target_source_pts_us) {
                            Some(ThumbResolution::Ready {
                                stream_index,
                                keyframe_pts,
                            }) => atlas.get(&TileKey {
                                asset_fingerprint: fingerprint.0,
                                stream_index: *stream_index,
                                pts_us: *keyframe_pts,
                            }),
                            _ => None,
                        }
                    };
                    if let Some(tile) = tile {
                        slots.push((plan.timeline_start_us, plan.timeline_end_us, tile));
                    }
                }
                if !slots.is_empty() {
                    let remaining =
                        MAX_FILMSTRIP_SLOTS_TOTAL.saturating_sub(filmstrip_instances.len());
                    let instances = encode_filmstrip_slots(
                        &slots,
                        item.clip_visible_start_us,
                        item.clip_visible_end_us,
                        canvas_width,
                        canvas_height,
                        item.content_rect,
                    );
                    filmstrip_instances.extend(instances.into_iter().take(remaining));
                }
            }
            let peaks = if bars.is_empty() {
                None
            } else {
                Some(PeaksPrimitive::new_with_style(bars, self.waveform_style))
            };
            let filmstrip = if filmstrip_instances.is_empty() {
                None
            } else {
                Some(FilmstripPrimitive::new(
                    filmstrip_instances,
                    Some(atlas_snapshot.clone()),
                ))
            };
            let frame = Arc::new(TimelineGpuFrame { peaks, filmstrip });
            self.gpu_frame = Some((key, Arc::clone(&frame)));
            frame
        }
    }
}

struct VisibleClip<'a> {
    track_kind: TrackKind,
    clip: &'a Clip,
    asset_kind: kerframe_core::AssetKind,
    content_rect: Rectangle,
    clip_visible_start_us: TimeUs,
    clip_visible_end_us: TimeUs,
}

fn visible_timeline_clips<'a>(
    project: &'a Project,
    viewport: &TimelineViewport,
    geometry: &TimelineGeometry,
    canvas_height: f32,
    ui_scale: f32,
    border_width: f32,
) -> Vec<VisibleClip<'a>> {
    let width = viewport.width;
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    let border_width = if border_width.is_finite() && border_width > 0.0 {
        border_width
    } else {
        1.0
    };
    let border_pad = (border_width * scale).max(0.0);
    let mut out = Vec::new();
    for (track_index, track) in project.timeline.tracks.iter().enumerate() {
        let track_top = geometry.track_top(track_index);
        if track_top >= canvas_height {
            continue;
        }
        let (clip_top, clip_bottom) = geometry.clip_vertical_range(track_index);
        let (content_top, content_bottom) = geometry.clip_content_range(track_index);
        if clip_bottom <= 0.0 || clip_top >= canvas_height {
            continue;
        }
        let visible = visible_clips(track, viewport.start_us, viewport.end_us);
        for clip in visible {
            let Some(asset_id) = clip.asset_id() else {
                continue;
            };
            let Some(asset) = project.assets.get(asset_id) else {
                continue;
            };
            if asset.status != AssetStatus::Online {
                continue;
            }
            let x0 = viewport.time_to_x(clip.timeline_start);
            let x1 = viewport.time_to_x(clip.timeline_end());
            let visible_x0 = x0.max(0.0);
            let visible_x1 = x1.min(width);
            if visible_x1 <= visible_x0 {
                continue;
            }
            let clip_visible_start = clip.timeline_start.max(viewport.start_us);
            let clip_visible_end = clip.timeline_end().min(viewport.end_us);
            if clip_visible_end <= clip_visible_start {
                continue;
            }
            let content_rect = Rectangle {
                x: visible_x0 + border_pad,
                y: content_top + border_pad,
                width: (visible_x1 - visible_x0 - border_pad * 2.0).max(0.0),
                height: (content_bottom - content_top - border_pad * 2.0).max(0.0),
            };
            if content_rect.width <= 0.0 || content_rect.height <= 0.0 {
                continue;
            }
            out.push(VisibleClip {
                track_kind: track.kind,
                clip: clip.as_ref(),
                asset_kind: asset.kind,
                content_rect,
                clip_visible_start_us: clip_visible_start,
                clip_visible_end_us: clip_visible_end,
            });
        }
    }
    out
}

fn clip_source_range(
    clip: &Clip,
    visible_start_us: TimeUs,
    visible_end_us: TimeUs,
) -> Option<(TimeUs, TimeUs)> {
    if visible_end_us <= visible_start_us || clip.duration <= 0 {
        return None;
    }
    let local_start = visible_start_us.saturating_sub(clip.timeline_start).max(0);
    let local_end = visible_end_us.saturating_sub(clip.timeline_start).max(0);
    let first = clip.source_time_at(local_start)?.max(0);
    let second = clip.source_time_at(local_end)?.max(0);
    let (start, end) = (first.min(second), first.max(second));
    (end > start).then_some((start, end))
}

#[derive(Clone, Copy, Debug)]
struct FilmstripSlotPlan {
    timeline_start_us: TimeUs,
    timeline_end_us: TimeUs,
    target_source_pts_us: TimeUs,
}

fn filmstrip_slot_plans(
    clip: &Clip,
    visible_start_us: TimeUs,
    visible_end_us: TimeUs,
    viewport: &TimelineViewport,
    content_rect: Rectangle,
    ui_scale: f32,
    is_still_image: bool,
) -> Vec<FilmstripSlotPlan> {
    if visible_end_us <= visible_start_us
        || viewport.end_us <= viewport.start_us
        || viewport.width <= 0.0
        || content_rect.height <= 0.0
    {
        return Vec::new();
    }
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    let tile_px = (content_rect.height * (160.0 / 90.0)).clamp(24.0 * scale, 240.0 * scale);
    let slot_duration_us = ((viewport.span_us() as f64) * f64::from(tile_px)
        / f64::from(viewport.width))
    .round()
    .max(1.0) as TimeUs;
    if slot_duration_us <= 0 {
        return Vec::new();
    }
    let clip_start = clip.timeline_start;
    let offset = visible_start_us.saturating_sub(clip_start).max(0);
    let slot_index = offset / slot_duration_us;
    let mut slot_start = clip_start.saturating_add(slot_index.saturating_mul(slot_duration_us));
    let mut plans = Vec::new();
    while slot_start < visible_end_us && plans.len() < MAX_FILMSTRIP_SLOTS_PER_CLIP {
        let slot_end = slot_start.saturating_add(slot_duration_us);
        if slot_end <= slot_start {
            break;
        }
        let local = slot_start.saturating_sub(clip_start).max(0);
        let target_source_pts_us = if is_still_image {
            0
        } else {
            clip.source_time_at(local).unwrap_or(clip.source_in).max(0)
        };
        plans.push(FilmstripSlotPlan {
            timeline_start_us: slot_start,
            timeline_end_us: slot_end,
            target_source_pts_us,
        });
        let next = slot_start.saturating_add(slot_duration_us);
        if next <= slot_start {
            break;
        }
        slot_start = next;
    }
    plans
}

#[cfg(test)]
mod tests;
