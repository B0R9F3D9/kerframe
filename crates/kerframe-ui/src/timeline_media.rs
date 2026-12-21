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
    Asset, AssetId, AssetStatus, Clip, Project, ProjectSnapshot, TimeUs, TrackKind,
};
use kerframe_media::{
    AssetFingerprint, MediaError, PeaksLevel, PeaksLevelRequest, ThumbnailBatchRequest,
    ThumbnailCache, ThumbnailJobHandle, select_peaks_level_for_span, spawn_peaks_level_generation,
    spawn_thumbnail_batch,
};

use crate::gpu_primitives::{
    ATLAS_TILE_BYTES, FilmstripAtlas, FilmstripPrimitive, FilmstripTileUpdate, PeaksPrimitive,
    ThumbnailAtlas, TileKey, encode_filmstrip_slots, encode_peak_bars_i16,
};
use crate::theme::ThemeTokens;
use crate::timeline::{TimelineGeometry, TimelineViewport, ViewportArg, visible_clips};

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
    ui_scale_bits: u32,
    border_width_bits: u32,
    waveform_rgba: [u8; 4],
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
            self.forget_dropped_event(dropped);
        }
        self.wake_pending.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    fn forget_dropped_event(&self, event: MediaEvent) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            MediaEvent::Peaks { batch_id, .. } => {
                if let Some(pending) = state.pending_peaks.remove(&batch_id) {
                    state.pending_peak_keys.remove(&(
                        pending.asset_id,
                        pending.generation,
                        pending.key.stream_index,
                        pending.key.step_ms,
                        pending.key.desired_level,
                    ));
                }
            }
            MediaEvent::Thumbnails { batch_id, .. } => {
                if let Some(pending) = state.pending_thumbnails.remove(&batch_id) {
                    if let Some(cancel) = pending.cancel {
                        cancel.cancel();
                    }
                    for target in pending.targets {
                        state.pending_thumbnail_targets.remove(&(
                            pending.asset_id.clone(),
                            pending.generation,
                            target,
                        ));
                    }
                }
            }
        }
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
            .session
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
        if !show {
            state.wanted_thumbnails.clear();
            cancel_unwanted_thumbnails(&mut state);
        }
        state.bump_media();
        state.gpu_frame = None;
    }

    #[must_use]
    pub(crate) fn cached_waveform(
        &self,
        id: &AssetId,
        target_blocks: usize,
    ) -> Option<Arc<PeaksLevel>> {
        let state = self.inner.state.try_lock().ok()?;
        let target = target_blocks.max(1);
        state
            .states
            .get(id)?
            .peaks
            .values()
            .min_by_key(|level| level.blocks.len().abs_diff(target))
            .cloned()
    }
    pub fn pending_counts(&self) -> (usize, usize) {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (state.pending_peaks.len(), state.pending_thumbnails.len())
    }

    /// Schedules missing visible `.peaks` levels and filmstrip keyframe tiles. Only light
    /// in-memory checks and non-blocking pool enqueues happen here.
    pub fn sync_visible(
        &self,
        session: u64,
        project: &Project,
        project_dir: Option<&Path>,
        viewport: impl ViewportArg,
        canvas_width: f32,
        canvas_height: f32,
        ui_scale: f32,
        border_width: f32,
    ) {
        let viewport = viewport.viewport().clone();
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
        let mut peak_jobs = Vec::new();
        let mut thumb_jobs = Vec::new();
        {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if state.session != session {
                state.reset_locked(session);
            }
            let offline_assets: Vec<AssetId> = project
                .assets
                .iter()
                .filter(|(_, asset)| asset.status != AssetStatus::Online)
                .map(|(id, _)| id.clone())
                .collect();
            for asset_id in offline_assets {
                let has_pending = state
                    .pending_peaks
                    .values()
                    .any(|pending| pending.asset_id == asset_id)
                    || state
                        .pending_thumbnails
                        .values()
                        .any(|pending| pending.asset_id == asset_id);
                if has_pending
                    || state.states.get(&asset_id).is_some_and(|asset| {
                        asset.fingerprint.is_some()
                            || !asset.peaks.is_empty()
                            || !asset.thumb_resolved.is_empty()
                    })
                {
                    let source_identity = state
                        .states
                        .get(&asset_id)
                        .and_then(|asset| asset.source_identity.clone());
                    reset_asset_state(&mut state, &asset_id, source_identity, None);
                }
            }
            if visible.is_empty() {
                state.wanted_peaks.clear();
                if !state.wanted_thumbnails.is_empty() {
                    state.wanted_thumbnails.clear();
                    cancel_unwanted_thumbnails(&mut state);
                }
                return;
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
            for item in &visible {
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
                let identity_changed = state
                    .states
                    .get(asset_id)
                    .and_then(|asset_state| asset_state.source_identity.as_ref())
                    .is_some_and(|current| current != &source_identity);
                if identity_changed {
                    reset_asset_state(&mut state, asset_id, Some(source_identity.clone()), None);
                }
                let asset_clock = {
                    let next = state.asset_clock.saturating_add(1);
                    state.asset_clock = next;
                    next
                };
                let (generation, expected_fingerprint) = {
                    let asset_state = state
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
                    let satisfied = state.states.get(asset_id).is_some_and(|asset_state| {
                        asset_state.peaks.contains_key(&key)
                            || asset_state.peaks_failed.contains(&key)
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
                    if state.pending_peak_keys.contains(&pending_key) {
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
                    &viewport,
                    item.content_rect,
                    ui_scale,
                    asset.kind == kerframe_core::AssetKind::Image,
                );
                let keyframes = state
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
                    let resolved = state
                        .states
                        .get(asset_id)
                        .and_then(|asset_state| asset_state.thumb_resolved.get(&request_target))
                        .copied();
                    let satisfied = match &expected_tile_key {
                        Some(tile_key) => {
                            matches!(resolved, Some(ThumbResolution::Failed))
                                || state.atlas.contains(tile_key)
                        }
                        None => match (expected_fingerprint, resolved) {
                            (_, Some(ThumbResolution::Failed)) => true,
                            (
                                Some(fingerprint),
                                Some(ThumbResolution::Ready {
                                    stream_index,
                                    keyframe_pts,
                                }),
                            ) => state.atlas.contains(&TileKey {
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
                    if state.pending_thumbnail_targets.contains(&pending_key) {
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
            state.wanted_thumbnails = wanted_thumbs;
            state.wanted_peaks = wanted_peaks;
            cancel_unwanted_thumbnails(&mut state);

            for ((asset_id, key), (asset, generation, expected_fingerprint)) in needed_peaks {
                if state.pending_peaks.len() >= MAX_PENDING_PEAKS {
                    break;
                }
                if expected_fingerprint.is_none()
                    && state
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
                if !state.pending_peak_keys.insert(pending_key.clone()) {
                    continue;
                }
                let batch_id = state.next_batch();
                state.pending_peaks.insert(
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
                        cache_dir: self.inner.peaks_cache_dir.clone(),
                        stream_index: key.stream_index,
                        step_ms: key.step_ms,
                        level: key.desired_level,
                    },
                    pending_key,
                });
            }
            for (asset_id, (asset, generation, expected_fingerprint, targets)) in needed_thumbs {
                let mut remaining: Vec<TimeUs> = targets.into_iter().collect();
                while !remaining.is_empty()
                    && state.pending_thumbnails.len() < MAX_PENDING_THUMBNAILS
                {
                    if expected_fingerprint.is_none()
                        && state
                            .pending_thumbnails
                            .values()
                            .any(|pending| pending.asset_id == asset_id)
                    {
                        break;
                    }
                    let chunk_len = remaining.len().min(MAX_THUMBNAIL_TARGETS_PER_BATCH);
                    let chunk: Vec<TimeUs> = remaining.drain(..chunk_len).collect();
                    let batch_id = state.next_batch();
                    for target in &chunk {
                        state.pending_thumbnail_targets.insert((
                            asset_id.clone(),
                            generation,
                            *target,
                        ));
                    }
                    state.pending_thumbnails.insert(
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
                            cache: self.inner.thumbnail_cache.clone(),
                        },
                    });
                }
                if state.pending_thumbnails.len() >= MAX_PENDING_THUMBNAILS {
                    break;
                }
            }
        }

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
                state.pending_peaks.remove(&job.batch_id);
                state.pending_peak_keys.remove(&job.pending_key);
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
                    if let Some(pending) = state.pending_thumbnails.get_mut(&batch_id) {
                        pending.cancel = Some(handle);
                    } else {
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
                    if let Some(pending) = state.pending_thumbnails.remove(&batch_id) {
                        for target in pending.targets {
                            state.pending_thumbnail_targets.remove(&(
                                pending.asset_id.clone(),
                                pending.generation,
                                target,
                            ));
                        }
                    }
                }
            }
        }
    }

    /// Drains completed worker events and applies them to UI-side caches/atlas state.
    pub fn process_ready_events(&self) -> bool {
        let drained: Vec<MediaEvent> = {
            let mut events = self
                .inner
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            events.drain(..).collect()
        };
        if drained.is_empty() {
            return false;
        }
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for event in drained {
            match event {
                MediaEvent::Peaks { batch_id, result } => {
                    apply_peak_event(&mut state, batch_id, result);
                }
                MediaEvent::Thumbnails { batch_id, result } => {
                    apply_thumbnail_event(&mut state, batch_id, result);
                }
            }
        }
        true
    }

    /// Returns the cached GPU primitives for the current timeline geometry and media state.
    pub(crate) fn build_gpu_frame(
        &self,
        snapshot: &ProjectSnapshot,
        tokens: &ThemeTokens,
        viewport: impl ViewportArg,
        canvas_width: f32,
        canvas_height: f32,
    ) -> Arc<TimelineGpuFrame> {
        let viewport = viewport.viewport().clone();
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
        prune_acked_tile_updates(&mut state);
        let key = GpuFrameKey {
            session: state.session,
            snapshot_identity: snapshot.identity(),
            revision: snapshot.revision(),
            viewport_start_us: viewport.start_us,
            viewport_end_us: viewport.end_us,
            width_bits: canvas_width.to_bits(),
            height_bits: canvas_height.to_bits(),
            ui_scale_bits: tokens.ui_scale.to_bits(),
            border_width_bits: tokens.metrics.border_width.to_bits(),
            waveform_rgba: [
                tokens.nle.waveform_fill.r,
                tokens.nle.waveform_fill.g,
                tokens.nle.waveform_fill.b,
                tokens.nle.waveform_fill.a,
            ],
            media_generation: state.media_generation,
        };
        if let Some((cached_key, frame)) = &state.gpu_frame
            && *cached_key == key
        {
            return Arc::clone(frame);
        }
        let geometry = TimelineGeometry::new(&viewport, tokens.ui_scale);
        let visible = visible_timeline_clips(
            snapshot.project(),
            &viewport,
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
            } = &mut *state;
            for item in &visible {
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
                    let clip_bars = encode_peak_bars_i16(
                        &level.blocks,
                        block_span_us,
                        item.clip,
                        viewport.start_us,
                        viewport.end_us,
                        canvas_width,
                        canvas_height,
                        item.content_rect,
                        color,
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
                    &viewport,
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
                Some(PeaksPrimitive::new(bars))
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
            state.gpu_frame = Some((key, Arc::clone(&frame)));
            frame
        }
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

fn cancel_unwanted_thumbnails(state: &mut TimelineMediaState) {
    let mut remove = Vec::new();
    for (batch_id, pending) in &state.pending_thumbnails {
        let wanted = pending.targets.iter().any(|target| {
            state
                .wanted_thumbnails
                .contains(&(pending.asset_id.clone(), *target))
        });
        let generation_ok = state
            .states
            .get(&pending.asset_id)
            .is_some_and(|asset| asset.generation == pending.generation);
        if !wanted || !generation_ok || pending.session != state.session {
            remove.push(*batch_id);
        }
    }
    for batch_id in remove {
        if let Some(pending) = state.pending_thumbnails.remove(&batch_id) {
            if let Some(cancel) = pending.cancel {
                cancel.cancel();
            }
            for target in pending.targets {
                state.pending_thumbnail_targets.remove(&(
                    pending.asset_id.clone(),
                    pending.generation,
                    target,
                ));
            }
        }
    }
}

fn clear_asset_peaks(state: &mut TimelineMediaState, asset_id: &AssetId) {
    if let Some(asset_state) = state.states.get_mut(asset_id) {
        let mut removed_bytes = 0usize;
        for level in asset_state.peaks.values() {
            removed_bytes = removed_bytes.saturating_add(level.blocks.len() * 4);
        }
        asset_state.peaks.clear();
        asset_state.peaks_failed.clear();
        state.peaks_bytes = state.peaks_bytes.saturating_sub(removed_bytes);
    }
    state.peaks_lru.retain(|_, (id, _)| id != asset_id);
}

fn reset_asset_state(
    state: &mut TimelineMediaState,
    asset_id: &AssetId,
    source_identity: Option<AssetSourceIdentity>,
    fingerprint: Option<AssetFingerprint>,
) {
    let pending_thumb_ids: Vec<u64> = state
        .pending_thumbnails
        .iter()
        .filter(|(_, pending)| &pending.asset_id == asset_id)
        .map(|(batch_id, _)| *batch_id)
        .collect();
    for batch_id in pending_thumb_ids {
        if let Some(pending) = state.pending_thumbnails.remove(&batch_id) {
            if let Some(cancel) = pending.cancel {
                cancel.cancel();
            }
            for target in pending.targets {
                state.pending_thumbnail_targets.remove(&(
                    pending.asset_id.clone(),
                    pending.generation,
                    target,
                ));
            }
        }
    }
    let pending_peak_ids: Vec<u64> = state
        .pending_peaks
        .iter()
        .filter(|(_, pending)| &pending.asset_id == asset_id)
        .map(|(batch_id, _)| *batch_id)
        .collect();
    for batch_id in pending_peak_ids {
        if let Some(pending) = state.pending_peaks.remove(&batch_id) {
            state.pending_peak_keys.remove(&(
                pending.asset_id,
                pending.generation,
                pending.key.stream_index,
                pending.key.step_ms,
                pending.key.desired_level,
            ));
        }
    }
    clear_asset_peaks(state, asset_id);
    state.wanted_thumbnails.retain(|(id, _)| id != asset_id);
    state.wanted_peaks.retain(|(id, _)| id != asset_id);
    let next_generation = state
        .states
        .get(asset_id)
        .map_or(1, |asset| asset.generation.saturating_add(1));
    let mut replacement = AssetMediaState::new(next_generation);
    replacement.source_identity = source_identity;
    replacement.fingerprint = fingerprint;
    state.states.insert(asset_id.clone(), replacement);
    state.gpu_frame = None;
    state.bump_media();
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

fn invalidate_asset_fingerprint(
    state: &mut TimelineMediaState,
    asset_id: &AssetId,
    new_fingerprint: AssetFingerprint,
) {
    let source_identity = state
        .states
        .get(asset_id)
        .and_then(|asset| asset.source_identity.clone());
    reset_asset_state(state, asset_id, source_identity, Some(new_fingerprint));
}

fn apply_peak_event(
    state: &mut TimelineMediaState,
    batch_id: u64,
    result: Result<PeaksLevel, MediaError>,
) {
    let Some(pending) = state.pending_peaks.remove(&batch_id) else {
        return;
    };
    let pending_key = (
        pending.asset_id.clone(),
        pending.generation,
        pending.key.stream_index,
        pending.key.step_ms,
        pending.key.desired_level,
    );
    state.pending_peak_keys.remove(&pending_key);
    if pending.session != state.session {
        return;
    }
    let state_generation = state
        .states
        .get(&pending.asset_id)
        .map_or(0, |asset| asset.generation);
    if state_generation != pending.generation {
        return;
    }
    match result {
        Ok(level) => {
            let current_fingerprint = state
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
                || current_fingerprint.is_some_and(|current| current != level.asset_fingerprint);
            if fingerprint_changed {
                invalidate_asset_fingerprint(state, &pending.asset_id, level.asset_fingerprint);
                return;
            }
            let level_fingerprint = level.asset_fingerprint;
            let bytes = level.blocks.len() * 4;
            let previous_bytes = {
                let Some(asset_state) = state.states.get_mut(&pending.asset_id) else {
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
            state.peaks_bytes = state
                .peaks_bytes
                .saturating_sub(previous_bytes.unwrap_or(0))
                .saturating_add(bytes);
            state
                .peaks_lru
                .retain(|_, (asset, key)| !(asset == &pending.asset_id && *key == pending.key));
            state.peaks_clock = state.peaks_clock.saturating_add(1);
            state
                .peaks_lru
                .insert(state.peaks_clock, (pending.asset_id.clone(), pending.key));
            while state.peaks_bytes > MAX_PEAKS_CACHE_BYTES {
                let candidate = state.peaks_lru.iter().find_map(|(clock, (asset, key))| {
                    if state.wanted_peaks.contains(&(asset.clone(), *key)) {
                        None
                    } else {
                        Some(*clock)
                    }
                });
                let Some(clock) = candidate else {
                    break;
                };
                let Some((old_asset, old_key)) = state.peaks_lru.remove(&clock) else {
                    break;
                };
                let mut removed = 0usize;
                if let Some(old_state) = state.states.get_mut(&old_asset)
                    && let Some(level) = old_state.peaks.remove(&old_key)
                {
                    removed = level.blocks.len() * 4;
                }
                state.peaks_bytes = state.peaks_bytes.saturating_sub(removed);
            }
            state.bump_media();
        }
        Err(error) => {
            tracing::debug!(%error, "peaks level background load failed");
            if let Some(asset_state) = state.states.get_mut(&pending.asset_id)
                && asset_state.generation == pending.generation
            {
                asset_state.peaks_failed.insert(pending.key);
            }
        }
    }
}

fn apply_thumbnail_event(
    state: &mut TimelineMediaState,
    batch_id: u64,
    result: Result<kerframe_media::ThumbnailBatchResult, MediaError>,
) {
    let Some(pending) = state.pending_thumbnails.remove(&batch_id) else {
        return;
    };
    for target in &pending.targets {
        state.pending_thumbnail_targets.remove(&(
            pending.asset_id.clone(),
            pending.generation,
            *target,
        ));
    }
    if pending.session != state.session {
        return;
    }
    let state_generation = state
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
            let current_fingerprint = state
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
                || current_fingerprint.is_some_and(|current| current != batch.asset_fingerprint);
            if fingerprint_changed {
                invalidate_asset_fingerprint(state, &pending.asset_id, batch.asset_fingerprint);
                return;
            }
            let new_keyframes = (!batch.keyframe_pts.is_empty()).then(|| AssetKeyframes {
                stream_index: batch.stream_index,
                pts: Arc::from(batch.keyframe_pts.clone().into_boxed_slice()),
            });
            let keyframes_changed =
                if let Some(asset_state) = state.states.get_mut(&pending.asset_id) {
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
            let keyframes_for_resolve = state
                .states
                .get(&pending.asset_id)
                .and_then(|asset_state| asset_state.keyframes.clone());
            let mut atlas_changed = false;
            let mut resolved_changed = keyframes_changed;
            for entry in batch.entries {
                let target = entry.requested_pts_us;
                if !state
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
                if record_thumb_resolution(
                    state,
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
                if state.atlas.contains(&tile_key) {
                    let _ = state.atlas.get(&tile_key);
                    continue;
                }
                let tile = state.atlas.allocate(tile_key);
                let update = FilmstripTileUpdate::new(
                    tile.x,
                    tile.y,
                    tile.generation,
                    Arc::clone(&entry.tile.rgba),
                );
                state.tile_updates_by_slot.insert(tile.slot, update);
                state.tile_generation_high = state.tile_generation_high.max(tile.generation);
                atlas_changed = true;
            }
            for failure in batch.failures {
                let requested = failure.requested_pts_us;
                if state
                    .wanted_thumbnails
                    .contains(&(pending.asset_id.clone(), requested))
                {
                    let canonical = keyframes_for_resolve
                        .as_ref()
                        .and_then(|keyframes| {
                            resolve_keyframe_pts(keyframes.pts.as_ref(), requested)
                        })
                        .unwrap_or(requested);
                    let _ = record_thumb_resolution(
                        state,
                        &pending.asset_id,
                        canonical,
                        ThumbResolution::Failed,
                    );
                }
            }
            if atlas_changed {
                publish_atlas(state);
            }
            if atlas_changed || resolved_changed {
                state.bump_media();
            }
        }
        Err(error) => {
            tracing::debug!(%error, "thumbnail background batch failed");
            let keyframes_for_resolve = state
                .states
                .get(&pending.asset_id)
                .and_then(|asset_state| asset_state.keyframes.clone());
            for target in pending.targets {
                if state
                    .wanted_thumbnails
                    .contains(&(pending.asset_id.clone(), target))
                {
                    let canonical = keyframes_for_resolve
                        .as_ref()
                        .and_then(|keyframes| resolve_keyframe_pts(keyframes.pts.as_ref(), target))
                        .unwrap_or(target);
                    let _ = record_thumb_resolution(
                        state,
                        &pending.asset_id,
                        canonical,
                        ThumbResolution::Failed,
                    );
                }
            }
        }
    }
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

fn publish_atlas(state: &mut TimelineMediaState) {
    prune_acked_tile_updates(state);
    let ack = state.tile_upload_ack.load(Ordering::Acquire);
    let tiles: Vec<FilmstripTileUpdate> = state
        .tile_updates_by_slot
        .values()
        .filter(|update| update.generation > ack)
        .cloned()
        .collect();
    state.atlas_snapshot = FilmstripAtlas::new(state.tile_generation_high, tiles)
        .with_ack(Arc::clone(&state.tile_upload_ack));
}

fn prune_acked_tile_updates(state: &mut TimelineMediaState) {
    let ack = state.tile_upload_ack.load(Ordering::Acquire);
    if ack == 0 {
        return;
    }
    state
        .tile_updates_by_slot
        .retain(|_, update| update.generation > ack);
    if !state.atlas_snapshot.tiles.is_empty() && state.atlas_snapshot.generation <= ack {
        let generation = state.atlas_snapshot.generation;
        state.atlas_snapshot = FilmstripAtlas::new(generation, Vec::new())
            .with_ack(Arc::clone(&state.tile_upload_ack));
        // The cached frame also holds a clone of the uploaded snapshot; rebuild it without
        // retaining the CPU tile copies.
        state.gpu_frame = None;
    }
}

fn record_thumb_resolution(
    state: &mut TimelineMediaState,
    asset_id: &AssetId,
    target: TimeUs,
    resolution: ThumbResolution,
) -> bool {
    let Some(asset_state) = state.states.get_mut(asset_id) else {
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
            if !state.wanted_thumbnails.contains(&(asset_id.clone(), *key)) {
                remove.push(*key);
            }
        }
        for key in remove {
            asset_state.thumb_resolved.remove(&key);
        }
    }
    changed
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
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use kerframe_core::{
        Asset, AssetId, AssetStatus, CanvasSettings, Clip, ClipId, Project, TimeRemap, Track,
        TrackId, TrackKind,
    };
    use kerframe_media::{
        AssetFingerprint, PeakBlock, PeaksHeader, PeaksLevel, ThumbnailBatchResult, ThumbnailEntry,
        ThumbnailTile, asset_from_probe, probe_file,
    };

    use super::TimelineMediaService;
    use crate::timeline::TimelineViewport;

    fn fixture_audio_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../kerframe-cli/tests/fixtures/offline-tones.mp4")
    }

    fn ffmpeg_bin() -> PathBuf {
        if let Some(configured) = std::env::var_os("KERFRAME_FFMPEG") {
            let path = PathBuf::from(configured);
            if path.is_file() {
                return path;
            }
        }
        let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
        let mut prefixes = Vec::new();
        if let Some(prefix) = std::env::var_os("FFMPEG8_PREFIX")
            && !prefix.is_empty()
        {
            prefixes.push(PathBuf::from(prefix));
        }
        #[cfg(windows)]
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            prefixes.push(
                PathBuf::from(local_app_data)
                    .join("kerframe")
                    .join("ffmpeg8"),
            );
        }
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            prefixes.push(home.join(".local/share/kerframe/ffmpeg8"));
            prefixes.push(home.join("ffmpeg8"));
        }
        prefixes.push(PathBuf::from("/opt/ffmpeg8"));
        prefixes.push(PathBuf::from("/opt/homebrew/opt/ffmpeg@8"));
        prefixes.push(PathBuf::from("/usr/local/opt/ffmpeg@8"));
        for prefix in prefixes {
            let candidate = prefix.join("bin").join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&path_var) {
                let candidate = directory.join(&name);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        PathBuf::from(name)
    }

    #[cfg(target_os = "linux")]
    fn apply_linux_library_path(command: &mut Command, program: &Path) {
        let Some(bin_dir) = program.parent() else {
            return;
        };
        if bin_dir.file_name() != Some(std::ffi::OsStr::new("bin")) {
            return;
        }
        let Some(prefix) = bin_dir.parent() else {
            return;
        };
        if prefix.as_os_str().is_empty() {
            return;
        }
        let lib_dir = prefix.join("lib");
        if !lib_dir.is_dir()
            || lib_dir.as_path() == Path::new("/usr/lib")
            || lib_dir.as_path() == Path::new("/usr/lib64")
            || lib_dir.as_path() == Path::new("/usr/local/lib")
        {
            return;
        }
        let mut entries = vec![lib_dir];
        if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH")
            && !existing.is_empty()
        {
            entries.extend(std::env::split_paths(&existing));
        }
        if let Ok(joined) = std::env::join_paths(entries) {
            command.env("LD_LIBRARY_PATH", joined);
        }
    }

    fn ffmpeg_command() -> Command {
        let program = ffmpeg_bin();
        #[cfg(target_os = "linux")]
        {
            let mut command = Command::new(&program);
            apply_linux_library_path(&mut command, &program);
            command
        }
        #[cfg(not(target_os = "linux"))]
        {
            Command::new(&program)
        }
    }

    fn make_video_fixture(dir: &Path) -> Option<PathBuf> {
        let output = dir.join("timeline-video.mp4");
        let candidates: &[&[&str]] = &[
            &["-c:v", "libx264", "-preset", "ultrafast"],
            &["-c:v", "libopenh264", "-b:v", "2M"],
            &["-c:v", "h264_videotoolbox", "-b:v", "2M"],
        ];
        for candidate in candidates {
            let mut command = ffmpeg_command();
            command
                .args(["-hide_banner", "-loglevel", "error", "-y"])
                .args([
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:rate=30:duration=2",
                    "-g",
                    "30",
                    "-keyint_min",
                    "30",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .args(*candidate)
                .arg(&output);
            if command.status().is_ok_and(|status| status.success()) {
                return Some(output);
            }
        }
        None
    }

    fn online_asset(id: &str, path: &Path) -> Option<Asset> {
        let probe = probe_file(path).ok()?;
        let mut asset = asset_from_probe(AssetId::from(id), path, path.parent()?, &probe);
        asset.status = AssetStatus::Online;
        Some(asset)
    }

    fn pump_until(
        service: &TimelineMediaService,
        project: &Project,
        viewport: &TimelineViewport,
        deadline: Instant,
        mut ready: impl FnMut() -> bool,
    ) -> bool {
        while Instant::now() < deadline {
            if service.has_events() {
                let _ = service.process_ready_events();
            }
            service.sync_visible(1, project, None, viewport, 800.0, 300.0, 1.0, 1.0);
            if ready() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn service_starts_empty_and_resets_session() {
        let service = TimelineMediaService::new();
        service.reset_project(7);
        assert_eq!(service.session(), 7);
        assert!(!service.has_events());
        assert_eq!(service.pending_counts(), (0, 0));
    }

    #[test]
    fn real_media_peaks_and_filmstrip_populate_frame_cache_and_invalidate() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let Some(video_path) = make_video_fixture(dir.path()) else {
            return;
        };
        let audio_path = fixture_audio_path();
        if !audio_path.is_file() {
            return;
        }
        let Some(video_asset) = online_asset("video", &video_path) else {
            return;
        };
        let Some(audio_asset) = online_asset("audio", &audio_path) else {
            return;
        };
        let audio_stream = audio_asset
            .metadata
            .audio_streams
            .last()
            .map(|stream| stream.stream_index)
            .unwrap_or(0);
        let mut project = Project::new(CanvasSettings::default());
        project
            .assets
            .insert(video_asset.id.clone(), Arc::new(video_asset.clone()));
        project
            .assets
            .insert(audio_asset.id.clone(), Arc::new(audio_asset.clone()));
        let mut video_track = Track::new(TrackId::from("v1"), TrackKind::Video, "Video");
        video_track.push_clip(Clip::new_media(
            ClipId::from("vclip"),
            video_asset.id,
            0,
            0,
            2_000_000,
        ));
        let mut audio_track = Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio");
        let mut audio_clip =
            Clip::new_media(ClipId::from("aclip"), audio_asset.id, 0, 0, 3_000_000);
        audio_clip.audio.stream_index = audio_stream;
        audio_track.push_clip(audio_clip);
        project.push_track(video_track);
        project.push_track(audio_track);
        let viewport = TimelineViewport::new(0, 3_000_000, 800.0).expect("viewport");
        let cache_root = dir.path().join("cache");
        let service = TimelineMediaService::with_cache_root(&cache_root, 1);
        let deadline = Instant::now() + Duration::from_secs(30);
        let snapshot = kerframe_core::ProjectSnapshot::new(0, project.clone());
        let registry = crate::theme::ThemeRegistry::builtin();
        let tokens = registry
            .resolve(crate::theme::DEFAULT_THEME_ID, &Default::default())
            .expect("tokens");
        let ready = pump_until(&service, &project, &viewport, deadline, || {
            let frame = service.build_gpu_frame(&snapshot, &tokens, &viewport, 800.0, 300.0);
            frame.peaks.as_ref().is_some_and(|peaks| peaks.count() > 0)
                && frame
                    .filmstrip
                    .as_ref()
                    .is_some_and(|filmstrip| !filmstrip.tiles().is_empty())
        });
        assert!(ready, "visible peaks and filmstrip tiles must arrive");
        // A 1px resize changes slot durations/targets; cached keyframes already in the atlas must
        // be drawn immediately without cancelling/restarting thumbnail workers or rereading .tpack.
        let resized_viewport =
            TimelineViewport::new(0, 3_000_000, 801.0).expect("resized viewport");
        service.sync_visible(1, &project, None, &resized_viewport, 801.0, 300.0, 1.0, 1.0);
        assert_eq!(
            service.pending_counts().1,
            0,
            "resize within cached keyframes must not schedule new thumbnail batches"
        );
        let resized = service.build_gpu_frame(&snapshot, &tokens, &resized_viewport, 801.0, 300.0);
        assert!(
            resized
                .filmstrip
                .as_ref()
                .is_some_and(|filmstrip| !filmstrip.tiles().is_empty()),
            "filmstrip stays visible after resize"
        );
        let tiles: Vec<PathBuf> = std::fs::read_dir(cache_root.join("thumbnails"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.extension().and_then(|value| value.to_str()) == Some("tpack")
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert!(!tiles.is_empty(), ".tpack cache files must be written");

        // Project switch with the same clip/asset IDs resets the in-memory state and forces a
        // fresh fingerprint discovery/load; stale results cannot populate the new session.
        let service_b = TimelineMediaService::with_cache_root(&cache_root, 2);
        service_b.reset_project(2);
        let deadline = Instant::now() + Duration::from_secs(30);
        let ready_b = pump_until(&service_b, &project, &viewport, deadline, || {
            let frame = service_b.build_gpu_frame(&snapshot, &tokens, &viewport, 800.0, 300.0);
            frame
                .filmstrip
                .as_ref()
                .is_some_and(|filmstrip| !filmstrip.tiles().is_empty())
        });
        assert!(
            ready_b,
            "reopen project should reuse .tpack without failing"
        );
        let tpack_count_after_reopen = std::fs::read_dir(cache_root.join("thumbnails"))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| {
                        entry.path().extension().and_then(|value| value.to_str()) == Some("tpack")
                    })
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(
            tpack_count_after_reopen,
            tiles.len(),
            "reopening the same project must not require new tile files"
        );

        // Replacing the source file under the same AssetId invalidates the cached fingerprint
        // and requests new `.tpack` tiles instead of reusing the old source's tiles.
        let replacement_path = dir.path().join("timeline-video-replacement.mp4");
        std::fs::copy(&video_path, &replacement_path).expect("copy video fixture");
        let Some(replacement_asset) = online_asset("video", &replacement_path) else {
            return;
        };
        let mut replaced = project.clone();
        replaced
            .assets
            .insert(replacement_asset.id.clone(), Arc::new(replacement_asset));
        let replaced_snapshot = kerframe_core::ProjectSnapshot::new(1, replaced.clone());
        let deadline = Instant::now() + Duration::from_secs(30);
        let ready_replaced = pump_until(&service_b, &replaced, &viewport, deadline, || {
            let frame =
                service_b.build_gpu_frame(&replaced_snapshot, &tokens, &viewport, 800.0, 300.0);
            frame
                .filmstrip
                .as_ref()
                .is_some_and(|filmstrip| !filmstrip.tiles().is_empty())
        });
        assert!(
            ready_replaced,
            "replacement source must invalidate old tiles"
        );
        let tpack_count_after_replace = std::fs::read_dir(cache_root.join("thumbnails"))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| {
                        entry.path().extension().and_then(|value| value.to_str()) == Some("tpack")
                    })
                    .count()
            })
            .unwrap_or(0);
        assert!(
            tpack_count_after_replace > tiles.len(),
            "new fingerprint must produce a fresh .tpack key"
        );

        // MissingMedia asset is skipped without scheduling work or showing stale GPU content.
        let mut missing = project.clone();
        let mut missing_assets = BTreeMap::new();
        for (id, asset) in &missing.assets {
            let mut asset = (**asset).clone();
            asset.status = AssetStatus::MissingMedia;
            missing_assets.insert(id.clone(), Arc::new(asset));
        }
        missing.assets = missing_assets;
        service_b.sync_visible(2, &missing, None, &viewport, 800.0, 300.0, 1.0, 1.0);
        assert_eq!(service_b.pending_counts(), (0, 0));
    }

    #[tokio::test]
    async fn paused_worker_result_wakes_notify_without_polling() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let audio_path = fixture_audio_path();
        if !audio_path.is_file() {
            return;
        }
        let Some(audio_asset) = online_asset("audio", &audio_path) else {
            return;
        };
        let stream = audio_asset
            .metadata
            .audio_streams
            .first()
            .map(|stream| stream.stream_index)
            .unwrap_or(0);
        let mut project = Project::new(CanvasSettings::default());
        project
            .assets
            .insert(audio_asset.id.clone(), Arc::new(audio_asset.clone()));
        let mut track = Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio");
        let mut clip = Clip::new_media(ClipId::from("aclip"), audio_asset.id, 0, 0, 3_000_000);
        clip.audio.stream_index = stream;
        track.push_clip(clip);
        project.push_track(track);
        let viewport = TimelineViewport::new(0, 3_000_000, 800.0).expect("viewport");
        let service = TimelineMediaService::with_cache_root(dir.path(), 9);
        service.sync_visible(9, &project, None, &viewport, 800.0, 300.0, 1.0, 1.0);
        assert!(service.pending_counts().0 > 0);
        let wake = async {
            loop {
                let notify = service.subscribe_notify();
                let notified = notify.notified();
                if service.has_events() {
                    break true;
                }
                notified.await;
            }
        };
        let woken = tokio::time::timeout(Duration::from_secs(20), wake)
            .await
            .unwrap_or(false);
        assert!(woken, "worker completion must wake paused UI via Notify");
        assert!(
            service.take_wake(),
            "one event push must leave one wake token for the subscription"
        );
        assert!(
            !service.take_wake(),
            "wake token is consumed once even while events await draining, preventing busy-spin"
        );
        assert!(service.has_events());
        assert!(service.process_ready_events());
    }

    #[test]
    fn filmstrip_plans_respect_source_in_speed_pan_zoom_and_ui_scale() {
        use super::filmstrip_slot_plans;
        use iced::Rectangle;
        let mut clip = Clip::new_media(
            ClipId::from("clip"),
            AssetId::from("asset"),
            1_000_000,
            500_000,
            1_000_000,
        );
        clip.time_remap = TimeRemap::Constant {
            speed: 2.0,
            reverse: false,
        };
        let viewport = TimelineViewport::new(0, 3_000_000, 600.0).expect("viewport");
        let plans = filmstrip_slot_plans(
            &clip,
            1_250_000,
            1_750_000,
            &viewport,
            Rectangle {
                x: 0.0,
                y: 0.0,
                width: 300.0,
                height: 90.0,
            },
            1.0,
            false,
        );
        assert!(!plans.is_empty());
        assert_eq!(plans[0].target_source_pts_us, 500_000);
        assert_eq!(
            plans[0].timeline_end_us, 1_800_000,
            "slot end stays unclipped for UV cropping at clip/viewport edges"
        );
        assert!(plans.iter().all(|plan| plan.timeline_start_us >= 1_000_000));
        assert!(
            plans
                .iter()
                .all(|plan| plan.target_source_pts_us >= 500_000)
        );
    }

    #[test]
    fn thumb_resolution_limit_evicts_unwanted_keys_even_when_zero_is_wanted() {
        use super::{
            AssetMediaState, MAX_RESOLVED_TARGETS_PER_ASSET, ThumbResolution, TimelineMediaState,
            record_thumb_resolution,
        };
        let mut state = TimelineMediaState::new(1);
        let asset_id = AssetId::from("asset");
        state
            .states
            .insert(asset_id.clone(), AssetMediaState::new(1));
        state.wanted_thumbnails.insert((asset_id.clone(), 0));
        for index in 0..(MAX_RESOLVED_TARGETS_PER_ASSET + 16) {
            let target = if index == MAX_RESOLVED_TARGETS_PER_ASSET + 8 {
                0
            } else {
                (index as i64 + 1) * 1_000
            };
            let _ = record_thumb_resolution(&mut state, &asset_id, target, ThumbResolution::Failed);
        }
        let asset = state.states.get(&asset_id).expect("asset state");
        assert!(asset.thumb_resolved.contains_key(&0));
        assert!(asset.thumb_resolved.len() <= MAX_RESOLVED_TARGETS_PER_ASSET);
    }

    #[test]
    fn prune_acked_tile_updates_drops_snapshot_tile_copies_after_upload() {
        use super::{TimelineMediaState, prune_acked_tile_updates};
        use crate::gpu_primitives::{ATLAS_TILE_BYTES, FilmstripAtlas, FilmstripTileUpdate};
        use std::sync::Arc;
        let mut state = TimelineMediaState::new(1);
        let update = FilmstripTileUpdate::new(
            0,
            0,
            5,
            Arc::from(vec![0u8; ATLAS_TILE_BYTES].into_boxed_slice()),
        );
        state.tile_updates_by_slot.insert(0, update.clone());
        state.tile_generation_high = 5;
        state.atlas_snapshot =
            FilmstripAtlas::new(5, vec![update]).with_ack(Arc::clone(&state.tile_upload_ack));
        state
            .tile_upload_ack
            .store(5, std::sync::atomic::Ordering::Release);
        prune_acked_tile_updates(&mut state);
        assert!(state.tile_updates_by_slot.is_empty());
        assert!(state.atlas_snapshot.tiles.is_empty());
    }

    #[test]
    fn ten_zoomed_audio_tracks_emit_one_bounded_instanced_peak_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{AssetMediaState, PeaksLevelKey};
        use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata};
        use kerframe_media::{AssetFingerprint, PeakBlock, PeaksHeader, PeaksLevel};

        let asset_id = AssetId::from("tone");
        let mut project = Project::new(CanvasSettings::default());
        let mut asset = Asset::new(
            asset_id.clone(),
            AssetKind::Audio,
            "tone.wav",
            "",
            AssetMetadata {
                duration_us: 12_000_000,
                ..AssetMetadata::default()
            },
        );
        asset.status = AssetStatus::Online;
        project.assets.insert(asset_id.clone(), Arc::new(asset));
        for index in 0..10usize {
            let mut track = Track::new(
                TrackId::from(format!("a{index}")),
                TrackKind::Audio,
                format!("Audio {index}"),
            );
            track.push_clip(Clip::new_media(
                ClipId::from(format!("clip-{index}")),
                asset_id.clone(),
                0,
                0,
                12_000_000,
            ));
            project.push_track(track);
        }
        let snapshot = kerframe_core::ProjectSnapshot::new(1, project);
        let registry = crate::theme::ThemeRegistry::builtin();
        let tokens = registry.resolve(crate::theme::DEFAULT_THEME_ID, &Default::default())?;
        let service = TimelineMediaService::new();
        {
            let mut state = service.inner.state.lock().map_err(|_| "state poisoned")?;
            state.session = 1;
            let mut asset_state = AssetMediaState::new(1);
            asset_state.fingerprint = Some(AssetFingerprint(42));
            let blocks: Vec<PeakBlock> = (0..1200)
                .map(|index| PeakBlock::new(-(index % 7) as i16 * 3000, (index % 5) as i16 * 4000))
                .collect();
            asset_state.peaks.insert(
                PeaksLevelKey {
                    stream_index: 0,
                    step_ms: super::TIMELINE_PEAK_STEP_MS,
                    desired_level: 0,
                },
                Arc::new(PeaksLevel {
                    asset_fingerprint: AssetFingerprint(42),
                    header: PeaksHeader {
                        version: 1,
                        header_size: 72,
                        step_ms: super::TIMELINE_PEAK_STEP_MS,
                        count: 1200,
                        level_count: 1,
                        channels: 2,
                        sample_rate: 48_000,
                        path_hash: [0; 8],
                        file_size: 1,
                        mtime_ns: 0,
                        dev: 0,
                        ino: 0,
                        total_samples: 576_000,
                    },
                    level: 0,
                    blocks,
                }),
            );
            state.states.insert(asset_id, asset_state);
        }
        // Zoom to the full 12s clip over 1200px: 1200 10ms bars per track, 10 tracks.
        let viewport = TimelineViewport::new(0, 12_000_000, 1200.0)?;
        let frame = service.build_gpu_frame(&snapshot, &tokens, &viewport, 1200.0, 600.0);
        let peaks = frame.peaks.as_ref().ok_or("peaks primitive")?;
        assert_eq!(peaks.count(), 12_000);
        assert_eq!(peaks.bars().len(), 12_000);
        assert!(
            peaks.bars().iter().all(|bar| bar.rect[2] > bar.rect[0]
                && bar.rect[1] > bar.rect[3]
                && bar.rect[0] >= -1.001
                && bar.rect[2] <= 1.001),
            "instanced bars stay inside clip/viewport bounds"
        );
        let cached = service.build_gpu_frame(&snapshot, &tokens, &viewport, 1200.0, 600.0);
        assert!(
            Arc::ptr_eq(&frame, &cached),
            "unchanged zoom/viewport reuses the cached GPU frame without re-encoding"
        );
        let mut recolored = tokens.clone();
        recolored.nle.waveform_fill.a ^= 1;
        let changed = service.build_gpu_frame(&snapshot, &recolored, &viewport, 1200.0, 600.0);
        assert!(!Arc::ptr_eq(&frame, &changed));
        // Zoomed in to 1s over 1200px: only 100 source bars per track are encoded (1000 total).
        let zoomed = TimelineViewport::new(0, 1_000_000, 1200.0)?;
        let frame = service.build_gpu_frame(&snapshot, &tokens, &zoomed, 1200.0, 600.0);
        assert_eq!(
            frame
                .peaks
                .as_ref()
                .map(crate::gpu_primitives::PeaksPrimitive::count),
            Some(1000)
        );
        Ok(())
    }

    #[test]
    fn stale_session_generation_and_fingerprint_results_are_discarded()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{
            AssetMediaState, PeaksLevelKey, PendingPeak, PendingThumbnail, TimelineMediaState,
            apply_peak_event, apply_thumbnail_event,
        };
        let asset_id = AssetId::from("asset");
        let fingerprint = AssetFingerprint(10);
        let tile = Arc::new(ThumbnailTile {
            asset_fingerprint: fingerprint,
            stream_index: 0,
            pts_us: 0,
            rgba: Arc::from(vec![7u8; crate::gpu_primitives::ATLAS_TILE_BYTES].into_boxed_slice()),
        });
        let batch = ThumbnailBatchResult {
            asset_id: asset_id.clone(),
            asset_fingerprint: fingerprint,
            stream_index: 0,
            entries: vec![ThumbnailEntry {
                requested_pts_us: 0,
                keyframe_pts_us: 0,
                tile,
                from_cache: false,
            }],
            failures: Vec::new(),
            keyframe_pts: vec![0],
            decoded_keyframes: 1,
            cached_keyframes: 0,
        };
        let mut state = TimelineMediaState::new(2);
        let mut asset_state = AssetMediaState::new(3);
        asset_state.fingerprint = Some(fingerprint);
        state.states.insert(asset_id.clone(), asset_state);
        state.wanted_thumbnails.insert((asset_id.clone(), 0));

        // Old project session result arriving after reset/switch.
        state.pending_thumbnails.insert(
            1,
            PendingThumbnail {
                session: 1,
                asset_id: asset_id.clone(),
                generation: 3,
                expected_fingerprint: Some(fingerprint),
                targets: vec![0],
                cancel: None,
            },
        );
        apply_thumbnail_event(&mut state, 1, Ok(batch.clone()));
        assert!(state.atlas.is_empty());

        // Old asset generation (source replacement) result for the current session.
        state.pending_thumbnails.insert(
            2,
            PendingThumbnail {
                session: 2,
                asset_id: asset_id.clone(),
                generation: 2,
                expected_fingerprint: Some(fingerprint),
                targets: vec![0],
                cancel: None,
            },
        );
        apply_thumbnail_event(&mut state, 2, Ok(batch.clone()));
        assert!(state.atlas.is_empty());

        let old = AssetFingerprint(9);
        let pending = || PendingThumbnail {
            session: 2,
            asset_id: asset_id.clone(),
            generation: 3,
            expected_fingerprint: Some(old),
            targets: vec![0],
            cancel: None,
        };
        let mut stale = batch.clone();
        stale.asset_fingerprint = old;
        state.pending_thumbnails.insert(3, pending());
        apply_thumbnail_event(&mut state, 3, Ok(stale));
        assert_eq!(state.states[&asset_id].fingerprint, Some(fingerprint));
        assert_eq!(state.states[&asset_id].generation, 3);
        assert!(state.atlas.is_empty());
        state
            .states
            .get_mut(&asset_id)
            .ok_or("asset state")?
            .fingerprint = Some(old);
        state.pending_thumbnails.insert(4, pending());
        apply_thumbnail_event(&mut state, 4, Ok(batch));
        assert!(state.atlas.is_empty());
        let replaced = state.states.get(&asset_id).ok_or("asset state")?;
        assert_eq!(replaced.fingerprint, Some(fingerprint));
        assert_ne!(
            replaced.generation, 3,
            "fingerprint mismatch bumps generation"
        );
        assert!(!state.wanted_thumbnails.contains(&(asset_id.clone(), 0)));

        // Peaks follow the same session/generation guards.
        let key = PeaksLevelKey {
            stream_index: 0,
            step_ms: 10,
            desired_level: 0,
        };
        let level = PeaksLevel {
            asset_fingerprint: fingerprint,
            header: PeaksHeader {
                version: 1,
                header_size: 72,
                step_ms: 10,
                count: 1,
                level_count: 1,
                channels: 2,
                sample_rate: 48_000,
                path_hash: [0; 8],
                file_size: 1,
                mtime_ns: 0,
                dev: 0,
                ino: 0,
                total_samples: 480,
            },
            level: 0,
            blocks: vec![PeakBlock::new(-100, 100)],
        };
        let mut peaks_state = TimelineMediaState::new(5);
        peaks_state
            .states
            .insert(asset_id.clone(), AssetMediaState::new(4));
        peaks_state.pending_peaks.insert(
            11,
            PendingPeak {
                session: 4,
                asset_id: asset_id.clone(),
                generation: 4,
                expected_fingerprint: Some(fingerprint),
                key,
            },
        );
        apply_peak_event(&mut peaks_state, 11, Ok(level.clone()));
        assert!(peaks_state.states[&asset_id].peaks.is_empty());
        peaks_state.pending_peaks.insert(
            12,
            PendingPeak {
                session: 5,
                asset_id: asset_id.clone(),
                generation: 3,
                expected_fingerprint: Some(fingerprint),
                key,
            },
        );
        apply_peak_event(&mut peaks_state, 12, Ok(level.clone()));
        assert!(peaks_state.states[&asset_id].peaks.is_empty());
        peaks_state.pending_peaks.insert(
            13,
            PendingPeak {
                session: 5,
                asset_id: asset_id.clone(),
                generation: 4,
                expected_fingerprint: Some(old),
                key,
            },
        );
        apply_peak_event(&mut peaks_state, 13, Ok(level.clone()));
        let generation = peaks_state.states[&asset_id].generation;
        let mut stale_level = level;
        stale_level.asset_fingerprint = old;
        peaks_state.pending_peaks.insert(
            14,
            PendingPeak {
                session: 5,
                asset_id: asset_id.clone(),
                generation,
                expected_fingerprint: Some(old),
                key,
            },
        );
        apply_peak_event(&mut peaks_state, 14, Ok(stale_level));
        assert_eq!(peaks_state.states[&asset_id].generation, generation);
        assert_eq!(peaks_state.states[&asset_id].fingerprint, Some(fingerprint));
        assert_ne!(peaks_state.states[&asset_id].generation, 4);
        assert!(peaks_state.states[&asset_id].peaks.is_empty());
        assert!(peaks_state.pending_peaks.is_empty());
        Ok(())
    }

    #[test]
    fn reset_project_discards_late_results_from_old_session() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let audio_path = fixture_audio_path();
        if !audio_path.is_file() {
            return;
        }
        let Some(audio_asset) = online_asset("audio", &audio_path) else {
            return;
        };
        let stream = audio_asset
            .metadata
            .audio_streams
            .first()
            .map(|stream| stream.stream_index)
            .unwrap_or(0);
        let mut project = Project::new(CanvasSettings::default());
        project
            .assets
            .insert(audio_asset.id.clone(), Arc::new(audio_asset.clone()));
        let mut track = Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio");
        let mut clip = Clip::new_media(ClipId::from("aclip"), audio_asset.id, 0, 0, 3_000_000);
        clip.audio.stream_index = stream;
        track.push_clip(clip);
        project.push_track(track);
        let viewport = TimelineViewport::new(0, 3_000_000, 800.0).expect("viewport");
        let service = TimelineMediaService::with_cache_root(dir.path(), 1);
        service.sync_visible(1, &project, None, &viewport, 800.0, 300.0, 1.0, 1.0);
        assert!(service.pending_counts().0 > 0);
        service.reset_project(2);
        assert_eq!(service.session(), 2);
        assert_eq!(service.pending_counts(), (0, 0));
        // Wait for the old worker to finish and try to publish; the event must be ignored.
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline && !service.has_events() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = service.process_ready_events();
        let snapshot = kerframe_core::ProjectSnapshot::new(0, project.clone());
        let registry = crate::theme::ThemeRegistry::builtin();
        let tokens = registry
            .resolve(crate::theme::DEFAULT_THEME_ID, &Default::default())
            .expect("tokens");
        let frame = service.build_gpu_frame(&snapshot, &tokens, &viewport, 800.0, 300.0);
        assert!(frame.peaks.is_none());
        assert_eq!(service.session(), 2);
    }

    #[test]
    fn hiding_timeline_thumbnails_skips_and_cancels_thumbnail_jobs() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let Some(video_path) = make_video_fixture(dir.path()) else {
            return;
        };
        let Some(video_asset) = online_asset("video", &video_path) else {
            return;
        };
        let mut project = Project::new(CanvasSettings::default());
        project
            .assets
            .insert(video_asset.id.clone(), Arc::new(video_asset.clone()));
        let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "Video");
        track.push_clip(Clip::new_media(
            ClipId::from("vclip"),
            video_asset.id,
            0,
            0,
            2_000_000,
        ));
        project.push_track(track);
        let viewport = TimelineViewport::new(0, 2_000_000, 800.0).expect("viewport");
        let service = TimelineMediaService::with_cache_root(dir.path(), 1);
        service.sync_visible(1, &project, None, &viewport, 800.0, 300.0, 1.0, 1.0);
        assert!(
            service.pending_counts().1 > 0,
            "thumbnails are requested by default"
        );
        service.set_show_thumbnails(false);
        assert_eq!(
            service.pending_counts().1,
            0,
            "hiding thumbnails cancels queued thumbnail batches"
        );
        service.sync_visible(1, &project, None, &viewport, 800.0, 300.0, 1.0, 1.0);
        assert_eq!(service.pending_counts().1, 0);
        let snapshot = kerframe_core::ProjectSnapshot::new(0, project);
        let registry = crate::theme::ThemeRegistry::builtin();
        let tokens = registry
            .resolve(crate::theme::DEFAULT_THEME_ID, &Default::default())
            .expect("tokens");
        let frame = service.build_gpu_frame(&snapshot, &tokens, &viewport, 800.0, 300.0);
        assert!(frame.filmstrip.is_none());
        service.set_show_thumbnails(true);
        service.sync_visible(
            1,
            &snapshot.project().clone(),
            None,
            &viewport,
            800.0,
            300.0,
            1.0,
            1.0,
        );
        assert!(service.pending_counts().1 > 0);
    }
}
