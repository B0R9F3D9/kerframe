//! Dedicated browser-card thumbnail service.
//!
//! Decodes visible thumbnails and latest-wins hover I-frames on bounded LIFO/priority workers,
//! keeps per-card keyframe/tile caches outside widget state, and owns a separate GPU atlas so
//! Explorer scrolling never evicts the timeline filmstrip atlas.

use super::*;
use crate::gpu_primitives::{
    ATLAS_SIZE, ATLAS_TILE_HEIGHT, ATLAS_TILE_WIDTH, BrowserFilmstripPrimitive, FilmstripAtlas,
    FilmstripInstance, FilmstripTileUpdate, ThumbnailAtlas, TileKey,
};
use kerframe_core::{Asset, AssetId, AssetStatus, TimeUs};
use kerframe_media::{ThumbnailBatchRequest, ThumbnailCache, ThumbnailTile};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

const BROWSER_ATLAS_CAPACITY: usize = 128;
const MAX_VISIBLE_QUEUE: usize = 64;
const MAX_CACHED_CARDS: usize = 128;
const MAX_TILES_PER_CARD: usize = 24;
const VISIBLE_DEBOUNCE: Duration = Duration::from_millis(60);

#[derive(Clone, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub(crate) enum CardSource {
    File(PathBuf),
    Media(AssetId),
}

#[derive(Clone, Debug)]
pub(crate) enum CardRef {
    File {
        path: PathBuf,
        visual: bool,
    },
    Media {
        asset_id: AssetId,
        visual: bool,
        duration_us: TimeUs,
    },
}

impl CardRef {
    pub(crate) fn source(&self) -> CardSource {
        match self {
            Self::File { path, .. } => CardSource::File(path.clone()),
            Self::Media { asset_id, .. } => CardSource::Media(asset_id.clone()),
        }
    }

    fn visual(&self) -> bool {
        match self {
            Self::File { visual, .. } | Self::Media { visual, .. } => *visual,
        }
    }

    fn duration_hint(&self) -> Option<TimeUs> {
        match self {
            Self::Media { duration_us, .. } => Some(*duration_us),
            Self::File { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Priority {
    Hover,
    Visible,
}

#[derive(Clone)]
struct Request {
    card: CardRef,
    project: Arc<ProjectSnapshot>,
    project_dir: Option<PathBuf>,
    zone: u8,
    cancel: Arc<AtomicBool>,
}

struct Decoded {
    fingerprint: u64,
    duration_us: TimeUs,
    keyframes: Arc<[TimeUs]>,
    tile: Option<Arc<ThumbnailTile>>,
}

struct CardEvent {
    source: CardSource,
    token: u64,
    cancelled: bool,
    result: Result<Decoded, String>,
}

#[derive(Default)]
struct CardEntry {
    fingerprint: Option<u64>,
    duration_us: Option<TimeUs>,
    keyframes: Option<Arc<[TimeUs]>>,
    cover: Option<Arc<ThumbnailTile>>,
    tiles: VecDeque<(TimeUs, Arc<ThumbnailTile>)>,
    pending_token: Option<u64>,
    pending_zone: Option<u8>,
    pending_target: Option<TimeUs>,
    pending_cancel: Option<Arc<AtomicBool>>,
    failed: bool,
    last_used: u64,
}

impl CardEntry {
    fn clear_tiles(&mut self) {
        self.fingerprint = None;
        self.cover = None;
        self.tiles.clear();
        self.keyframes = None;
    }

    fn cached_tile(&self, resolved: TimeUs) -> Option<Arc<ThumbnailTile>> {
        if let Some(tile) = self
            .tiles
            .iter()
            .find(|(pts, _)| *pts == resolved)
            .map(|(_, tile)| Arc::clone(tile))
        {
            return Some(tile);
        }
        self.cover
            .as_ref()
            .filter(|cover| cover.pts_us == resolved)
            .map(Arc::clone)
    }

    fn fallback_tile(&self) -> Option<Arc<ThumbnailTile>> {
        self.cover
            .clone()
            .or_else(|| self.tiles.front().map(|(_, tile)| Arc::clone(tile)))
    }

    fn insert_tile(&mut self, tile: Arc<ThumbnailTile>, cover: bool) {
        let pts = tile.pts_us;
        if cover {
            self.cover = Some(Arc::clone(&tile));
        }
        if let Some(existing) = self.tiles.iter_mut().find(|(key, _)| *key == pts) {
            existing.1 = tile;
            let entry = self
                .tiles
                .iter()
                .position(|(key, _)| *key == pts)
                .and_then(|index| self.tiles.remove(index));
            if let Some(entry) = entry {
                self.tiles.push_front(entry);
            }
        } else {
            self.tiles.push_front((pts, tile));
        }
        while self.tiles.len() > MAX_TILES_PER_CARD {
            self.tiles.pop_back();
        }
    }

    fn cancel_pending(&mut self) {
        if let Some(cancel) = self.pending_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.pending_token = None;
        self.pending_zone = None;
        self.pending_target = None;
    }
}

struct CardsState {
    entries: BTreeMap<CardSource, CardEntry>,
    clock: u64,
    atlas: ThumbnailAtlas,
    atlas_snapshot: FilmstripAtlas,
    tile_updates_by_slot: BTreeMap<usize, FilmstripTileUpdate>,
    tile_generation_high: u64,
    tile_upload_ack: Arc<AtomicU64>,
    hover: Option<(CardSource, u64, Arc<AtomicBool>)>,
}

impl CardsState {
    fn new() -> Self {
        let tile_upload_ack = Arc::new(AtomicU64::new(0));
        let atlas_snapshot =
            FilmstripAtlas::new(0, Vec::new()).with_ack(Arc::clone(&tile_upload_ack));
        Self {
            entries: BTreeMap::new(),
            clock: 0,
            atlas: ThumbnailAtlas::with_capacity(BROWSER_ATLAS_CAPACITY),
            atlas_snapshot,
            tile_updates_by_slot: BTreeMap::new(),
            tile_generation_high: 0,
            tile_upload_ack,
            hover: None,
        }
    }

    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1);
        self.clock
    }

    fn prune_acked(&mut self) {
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
        }
    }

    fn publish_atlas(&mut self) {
        self.prune_acked();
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
}

struct BrowserCardsInner {
    state: Mutex<CardsState>,
    events: Mutex<VecDeque<CardEvent>>,
    notify: Arc<tokio::sync::Notify>,
    wake_pending: AtomicBool,
    next_token: AtomicU64,
    cards_version: AtomicU64,
    busy_probe: std::sync::OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
    worker_wait: (Mutex<()>, Condvar),
}

impl BrowserCardsInner {
    fn wake(&self) {
        self.wake_pending.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    fn notify_workers(&self) {
        self.worker_wait.1.notify_all();
    }

    fn is_foreground_busy(&self) -> bool {
        self.busy_probe.get().is_some_and(|probe| probe())
    }
}

fn resolve_keyframe(keyframes: Option<&[TimeUs]>, target: TimeUs) -> TimeUs {
    let Some(keyframes) = keyframes else {
        return target;
    };
    if keyframes.is_empty() {
        return target;
    }
    let index = keyframes.partition_point(|&pts| pts <= target);
    if index == 0 {
        keyframes[0]
    } else {
        keyframes[index - 1]
    }
}

fn zone_target(duration: TimeUs, zone: u8) -> TimeUs {
    if zone == 0 || duration <= 0 {
        0
    } else {
        duration.saturating_mul(i64::from(zone.clamp(1, 32) - 1)) / 31
    }
}

struct Job {
    cancel: Arc<AtomicBool>,
    source: CardSource,
    token: u64,
    owner: std::sync::Weak<BrowserCardsInner>,
    run: Box<dyn FnOnce() + Send>,
}

fn cancel_job(job: Job) {
    job.cancel.store(true, Ordering::Release);
    if let Some(inner) = job.owner.upgrade() {
        inner.notify_workers();
        if let Ok(mut events) = inner.events.lock() {
            events.push_back(CardEvent {
                source: job.source,
                token: job.token,
                cancelled: true,
                result: Err("cancelled".to_owned()),
            });
            drop(events);
            inner.wake();
        }
    }
}

struct WorkerPool {
    visible: Arc<(Mutex<Vec<Job>>, Condvar)>,
    hover: Arc<(Mutex<Option<Job>>, Condvar)>,
}

impl WorkerPool {
    fn get() -> &'static Self {
        static POOL: std::sync::OnceLock<WorkerPool> = std::sync::OnceLock::new();
        POOL.get_or_init(|| {
            let visible = Arc::new((Mutex::new(Vec::<Job>::new()), Condvar::new()));
            let hover = Arc::new((Mutex::new(None::<Job>), Condvar::new()));
            {
                let queue = Arc::clone(&visible);
                let _ = std::thread::Builder::new()
                    .name("browser-visible".to_owned())
                    .spawn(move || {
                        loop {
                            let job = {
                                let (lock, cv) = &*queue;
                                let mut jobs = lock.lock().unwrap_or_else(PoisonError::into_inner);
                                loop {
                                    if let Some(job) = jobs.pop() {
                                        break job;
                                    }
                                    jobs = cv.wait(jobs).unwrap_or_else(PoisonError::into_inner);
                                }
                            };
                            run_off_thread(job);
                        }
                    });
            }
            {
                let queue = Arc::clone(&hover);
                let _ = std::thread::Builder::new()
                    .name("browser-hover".to_owned())
                    .spawn(move || {
                        loop {
                            let job = {
                                let (lock, cv) = &*queue;
                                let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
                                loop {
                                    if let Some(job) = slot.take() {
                                        break job;
                                    }
                                    slot = cv.wait(slot).unwrap_or_else(PoisonError::into_inner);
                                }
                            };
                            run_off_thread(job);
                        }
                    });
            }
            Self { visible, hover }
        })
    }

    fn push_visible(&self, job: Job) {
        let (lock, cv) = &*self.visible;
        let mut jobs = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if jobs.len() >= MAX_VISIBLE_QUEUE {
            let dropped = jobs.remove(0);
            cancel_job(dropped);
        }
        jobs.push(job);
        cv.notify_one();
    }

    fn replace_hover(&self, job: Job) {
        let (lock, cv) = &*self.hover;
        let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(old) = slot.take() {
            cancel_job(old);
        }
        *slot = Some(job);
        cv.notify_one();
    }
}

fn run_off_thread(job: Job) {
    // A panic in one card decode must not kill the shared worker thread.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.run)()));
}

/// Shared browser-card thumbnail service.
#[derive(Clone)]
pub(crate) struct BrowserCardsService {
    inner: Arc<BrowserCardsInner>,
}

impl std::fmt::Debug for BrowserCardsService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrowserCardsService")
            .finish_non_exhaustive()
    }
}

impl BrowserCardsService {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(BrowserCardsInner {
                state: Mutex::new(CardsState::new()),
                events: Mutex::new(VecDeque::new()),
                notify: Arc::new(tokio::sync::Notify::new()),
                wake_pending: AtomicBool::new(false),
                next_token: AtomicU64::new(1),
                cards_version: AtomicU64::new(0),
                busy_probe: std::sync::OnceLock::new(),
                worker_wait: (Mutex::new(()), Condvar::new()),
            }),
        }
    }

    pub(crate) fn subscribe_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.inner.notify)
    }

    pub(crate) fn take_wake(&self) -> bool {
        self.inner.wake_pending.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn set_busy_probe(&self, probe: impl Fn() -> bool + Send + Sync + 'static) {
        let _ = self.inner.busy_probe.set(Box::new(probe));
    }

    pub(crate) fn version(&self) -> u64 {
        self.inner.cards_version.load(Ordering::Acquire)
    }

    pub(crate) fn visible_debounce() -> Duration {
        VISIBLE_DEBOUNCE
    }

    pub(crate) fn request(
        &self,
        card: CardRef,
        project: Arc<ProjectSnapshot>,
        project_dir: Option<PathBuf>,
        zone: u8,
        priority: Priority,
    ) {
        if !card.visual() {
            return;
        }
        let source = card.source();
        let token = self.inner.next_token.fetch_add(1, Ordering::Relaxed).max(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if priority == Priority::Hover
            && let Some((old_source, old_token, old_cancel)) = state.hover.take()
        {
            old_cancel.store(true, Ordering::Release);
            if let Some(old_entry) = state.entries.get_mut(&old_source)
                && old_entry.pending_token == Some(old_token)
            {
                old_entry.cancel_pending();
            }
            self.inner.notify_workers();
        }
        let now = state.next_clock();
        if !state.entries.contains_key(&source) && state.entries.len() >= MAX_CACHED_CARDS {
            let evict = state
                .entries
                .iter()
                .filter(|(_, entry)| entry.pending_token.is_none())
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            if let Some(key) = evict {
                state.entries.remove(&key);
            }
        }
        let entry = state.entries.entry(source.clone()).or_default();
        entry.last_used = now;
        let duration = entry.duration_us.or_else(|| card.duration_hint());
        let target = duration.map(|duration| zone_target(duration, zone));
        let resolved = target.map(|target| resolve_keyframe(entry.keyframes.as_deref(), target));
        if let Some(tile_time) = resolved
            && entry.cached_tile(tile_time).is_some()
        {
            entry.cancel_pending();
            entry.failed = false;
            return;
        }
        if entry.failed {
            if priority == Priority::Visible {
                return;
            }
            entry.failed = false;
        }
        if entry.pending_token.is_some()
            && entry.pending_zone == Some(zone)
            && entry.pending_target == resolved
        {
            return;
        }
        if entry.pending_token.is_some() && priority == Priority::Visible && zone == 0 {
            // Keep an in-flight hover decode; the cover request is retried on the next redraw.
            return;
        }
        entry.cancel_pending();
        self.inner.notify_workers();
        entry.pending_token = Some(token);
        entry.pending_zone = Some(zone);
        entry.pending_target = resolved;
        entry.pending_cancel = Some(Arc::clone(&cancel));
        if priority == Priority::Hover {
            state.hover = Some((source.clone(), token, Arc::clone(&cancel)));
        }
        drop(state);
        let inner = Arc::downgrade(&self.inner);
        let token_for_job = token;
        let source_for_job = source.clone();
        let cancel_for_job = Arc::clone(&cancel);
        let job = Job {
            cancel: Arc::clone(&cancel),
            source,
            token,
            owner: Arc::downgrade(&self.inner),
            run: Box::new(move || {
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                let request = Request {
                    card: card.clone(),
                    project,
                    project_dir,
                    zone,
                    cancel: Arc::clone(&cancel_for_job),
                };
                let result = decode_request(&inner, &request);
                let cancelled = cancel_for_job.load(Ordering::Acquire);
                if let Ok(mut events) = inner.events.lock() {
                    events.push_back(CardEvent {
                        source: source_for_job,
                        token: token_for_job,
                        cancelled,
                        result,
                    });
                    drop(events);
                    inner.wake();
                }
            }),
        };
        match priority {
            Priority::Hover => WorkerPool::get().replace_hover(job),
            Priority::Visible => WorkerPool::get().push_visible(job),
        }
    }

    pub(crate) fn invalidate_paths(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let stale: Vec<CardSource> = state
            .entries
            .keys()
            .filter(|source| match source {
                CardSource::File(path) => paths.iter().any(|changed| changed == path),
                CardSource::Media(_) => false,
            })
            .cloned()
            .collect();
        for source in stale {
            if let Some(entry) = state.entries.get_mut(&source) {
                entry.cancel_pending();
            }
            state.entries.remove(&source);
            self.inner.notify_workers();
        }
    }

    pub(crate) fn clear_hover(&self) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((source, token, cancel)) = state.hover.take() {
            cancel.store(true, Ordering::Release);
            if let Some(entry) = state.entries.get_mut(&source)
                && entry.pending_token == Some(token)
            {
                entry.cancel_pending();
            }
            drop(state);
            self.inner.notify_workers();
        }
    }

    pub(crate) fn process_ready_events(&self) -> bool {
        let events: Vec<CardEvent> = {
            let mut queue = self
                .inner
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            queue.drain(..).collect()
        };
        if events.is_empty() {
            return false;
        }
        let had_events = true;
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;
        for event in events {
            if state
                .hover
                .as_ref()
                .is_some_and(|(_, token, _)| *token == event.token)
            {
                state.hover = None;
            }
            let Some(entry) = state.entries.get_mut(&event.source) else {
                continue;
            };
            if entry.pending_token != Some(event.token) {
                continue;
            }
            let cover = entry.pending_zone == Some(0);
            entry.pending_token = None;
            entry.pending_zone = None;
            entry.pending_target = None;
            entry.pending_cancel = None;
            if event.cancelled {
                changed = true;
                continue;
            }
            match event.result {
                Ok(decoded) => {
                    if entry
                        .fingerprint
                        .is_some_and(|old| old != decoded.fingerprint)
                    {
                        entry.clear_tiles();
                    }
                    entry.fingerprint = Some(decoded.fingerprint);
                    entry.duration_us = Some(decoded.duration_us);
                    if !decoded.keyframes.is_empty() {
                        entry.keyframes = Some(decoded.keyframes);
                    }
                    if let Some(tile) = decoded.tile {
                        entry.insert_tile(tile, cover);
                    }
                    entry.failed = false;
                    changed = true;
                }
                Err(error) => {
                    tracing::debug!(source = ?event.source, %error, "browser thumbnail decode failed");
                    entry.failed = true;
                    changed = true;
                }
            }
        }
        if changed {
            self.inner.cards_version.fetch_add(1, Ordering::AcqRel);
        }
        had_events
    }

    fn cached_tile_for(
        state: &mut CardsState,
        card: &CardRef,
        zone: u8,
    ) -> Option<(TileKey, Arc<[u8]>)> {
        let source = card.source();
        let now = state.next_clock();
        let entry = state.entries.get_mut(&source)?;
        entry.last_used = now;
        let duration = entry.duration_us.or_else(|| card.duration_hint())?;
        let target = zone_target(duration, zone);
        let resolved = resolve_keyframe(entry.keyframes.as_deref(), target);
        let tile = entry
            .cached_tile(resolved)
            .or_else(|| entry.fallback_tile())?;
        let key = TileKey {
            asset_fingerprint: tile.asset_fingerprint.0,
            stream_index: tile.stream_index,
            pts_us: tile.pts_us,
        };
        Some((key, Arc::clone(&tile.rgba)))
    }

    #[cfg(test)]
    pub(crate) fn tile_for(&self, card: &CardRef, zone: u8) -> Option<(TileKey, Arc<[u8]>)> {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Self::cached_tile_for(&mut state, card, zone)
    }

    /// Resolves all visible card thumbnails and builds one filmstrip primitive under a single
    /// state lock.
    pub(crate) fn build_primitive_for_visible(
        &self,
        items: &[(CardRef, u8, [f32; 4])],
    ) -> BrowserFilmstripPrimitive {
        if items.is_empty() {
            return BrowserFilmstripPrimitive::new(Vec::new(), None);
        }
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut instances = Vec::with_capacity(items.len());
        let mut atlas_changed = false;
        for (card, zone, rect) in items {
            let Some((key, rgba)) = Self::cached_tile_for(&mut state, card, *zone) else {
                continue;
            };
            let tile = if let Some(tile) = state.atlas.get(&key) {
                tile
            } else {
                let allocated = state.atlas.allocate(key);
                state.tile_updates_by_slot.insert(
                    allocated.slot,
                    FilmstripTileUpdate::new(
                        allocated.x,
                        allocated.y,
                        allocated.generation,
                        Arc::clone(&rgba),
                    ),
                );
                state.tile_generation_high = state.tile_generation_high.max(allocated.generation);
                atlas_changed = true;
                allocated
            };
            let uv = [
                tile.x as f32 + 0.5,
                tile.y as f32 + 0.5,
                (tile.x + ATLAS_TILE_WIDTH) as f32 - 0.5,
                (tile.y + ATLAS_TILE_HEIGHT) as f32 - 0.5,
            ]
            .map(|value| value / ATLAS_SIZE as f32);
            instances.push(FilmstripInstance::new(
                rect[0], rect[1], rect[2], rect[3], uv,
            ));
        }
        if atlas_changed {
            state.publish_atlas();
        }
        let atlas = state.atlas_snapshot.clone();
        BrowserFilmstripPrimitive::new(instances, Some(atlas))
    }
}

fn decode_request(inner: &BrowserCardsInner, request: &Request) -> Result<Decoded, String> {
    while inner.is_foreground_busy() && !request.cancel.load(Ordering::Acquire) {
        let guard = inner
            .worker_wait
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _ = inner
            .worker_wait
            .1
            .wait_timeout(guard, Duration::from_millis(25))
            .unwrap_or_else(PoisonError::into_inner);
    }
    if request.cancel.load(Ordering::Acquire) {
        return Err("cancelled".to_owned());
    }
    let asset = match &request.card {
        CardRef::Media { asset_id, .. } => request
            .project
            .project()
            .find_asset(asset_id)
            .cloned()
            .ok_or_else(|| "asset not found".to_owned())?,
        CardRef::File { path, .. } => {
            let summary = kerframe_media::probe_summary_by_path_cancellable(path, &request.cancel)
                .map_err(|error| error.to_string())?;
            if !summary.kind.is_visual() {
                return Err("not a visual media file".to_owned());
            }
            Asset {
                id: AssetId::new("browser"),
                kind: summary.kind,
                relative_path: String::new(),
                fallback_absolute_path: path.to_string_lossy().into_owned(),
                status: AssetStatus::Online,
                metadata: summary.metadata,
            }
        }
    };
    if !asset.kind.is_visual() {
        return Err("not a visual asset".to_owned());
    }
    let duration = asset.metadata.duration_us.max(0);
    let target = if asset.kind == AssetKind::Image {
        0
    } else {
        zone_target(duration, request.zone)
    };
    let batch = kerframe_media::thumbnails::load_or_decode_batch(
        &ThumbnailBatchRequest {
            asset,
            project_dir: request.project_dir.clone(),
            stream_index: None,
            target_pts_us: vec![target],
            cache: ThumbnailCache::user(),
        },
        &request.cancel,
    )
    .map_err(|error| error.to_string())?;
    if request.cancel.load(Ordering::Acquire) {
        return Err("cancelled".to_owned());
    }
    let tile = batch.entries.first().map(|entry| Arc::clone(&entry.tile));
    let keyframes: Arc<[TimeUs]> = batch.keyframe_pts.into();
    if tile.is_none() && batch.failures.is_empty() {
        return Err("thumbnail unavailable".to_owned());
    }
    let keyframes = if keyframes.is_empty() {
        tile.as_ref()
            .map(|tile| vec![tile.pts_us].into())
            .unwrap_or_default()
    } else {
        keyframes
    };
    Ok(Decoded {
        fingerprint: batch.asset_fingerprint.0,
        duration_us: duration,
        keyframes,
        tile,
    })
}

#[cfg(test)]
impl BrowserCardsService {
    pub(crate) fn seed_test_cover(&self, card: &CardRef) {
        let source = card.source();
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = state.entries.entry(source).or_default();
        entry.fingerprint = Some(1);
        entry.duration_us = Some(1_000_000);
        entry.keyframes = Some(vec![0].into());
        entry.cover = Some(Arc::new(ThumbnailTile {
            asset_fingerprint: kerframe_media::AssetFingerprint(1),
            stream_index: 0,
            pts_us: 0,
            rgba: vec![96u8; ATLAS_TILE_WIDTH as usize * ATLAS_TILE_HEIGHT as usize * 4]
                .into_boxed_slice()
                .into(),
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_media::{AssetFingerprint, THUMBNAIL_BYTES};

    fn fake_tile(pts_us: TimeUs) -> Arc<ThumbnailTile> {
        let rgba: Arc<[u8]> = vec![7u8; THUMBNAIL_BYTES].into_boxed_slice().into();
        Arc::new(ThumbnailTile {
            asset_fingerprint: AssetFingerprint(11),
            stream_index: 0,
            pts_us,
            rgba,
        })
    }

    fn media_card() -> CardRef {
        CardRef::Media {
            asset_id: AssetId::from("asset"),
            visual: true,
            duration_us: 1_000_000,
        }
    }

    fn push_event(service: &BrowserCardsService, event: CardEvent) {
        service
            .inner
            .events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(event);
    }

    #[test]
    fn keyframe_resolution_maps_to_preceding_iframe() {
        let keyframes = [0, 500_000, 1_500_000];
        assert_eq!(resolve_keyframe(Some(&keyframes), 100_000), 0);
        assert_eq!(resolve_keyframe(Some(&keyframes), 1_000_000), 500_000);
        assert_eq!(resolve_keyframe(Some(&keyframes), 9_000_000), 1_500_000);
        assert_eq!(resolve_keyframe(None, 123), 123);
    }

    #[test]
    fn stale_and_cancelled_results_never_replace_current_tile()
    -> Result<(), Box<dyn std::error::Error>> {
        let service = BrowserCardsService::new();
        let card = media_card();
        let source = card.source();
        {
            let mut state = service
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = state.entries.entry(source.clone()).or_default();
            entry.pending_token = Some(2);
        }
        let tile = fake_tile(0);
        push_event(
            &service,
            CardEvent {
                source: source.clone(),
                token: 1,
                cancelled: false,
                result: Ok(Decoded {
                    fingerprint: 11,
                    duration_us: 1_000_000,
                    keyframes: vec![0].into(),
                    tile: Some(Arc::clone(&tile)),
                }),
            },
        );
        assert!(service.process_ready_events());
        assert!(
            service.tile_for(&card, 0).is_none(),
            "stale token must be ignored"
        );
        push_event(
            &service,
            CardEvent {
                source: source.clone(),
                token: 2,
                cancelled: true,
                result: Err("cancelled".to_owned()),
            },
        );
        assert!(service.process_ready_events());
        {
            let state = service
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = state.entries.get(&source).ok_or("missing entry")?;
            assert!(entry.pending_token.is_none());
            assert!(!entry.failed);
        }
        {
            let mut state = service
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = state.entries.entry(source.clone()).or_default();
            entry.pending_token = Some(3);
        }
        push_event(
            &service,
            CardEvent {
                source,
                token: 3,
                cancelled: false,
                result: Ok(Decoded {
                    fingerprint: 11,
                    duration_us: 1_000_000,
                    keyframes: vec![0].into(),
                    tile: Some(Arc::clone(&tile)),
                }),
            },
        );
        assert!(service.process_ready_events());
        let (key, rgba) = service.tile_for(&card, 0).ok_or("missing tile")?;
        assert_eq!(key.pts_us, 0);
        assert_eq!(key.asset_fingerprint, 11);
        assert_eq!(rgba.len(), THUMBNAIL_BYTES);
        Ok(())
    }

    #[test]
    fn fingerprint_change_clears_old_keyframes_and_tiles() -> Result<(), Box<dyn std::error::Error>>
    {
        let service = BrowserCardsService::new();
        let card = media_card();
        let source = card.source();
        {
            let mut state = service
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = state.entries.entry(source.clone()).or_default();
            entry.fingerprint = Some(11);
            entry.insert_tile(fake_tile(400_000), false);
            entry.keyframes = Some(vec![0, 400_000].into());
            entry.pending_token = Some(4);
        }
        push_event(
            &service,
            CardEvent {
                source: source.clone(),
                token: 4,
                cancelled: false,
                result: Ok(Decoded {
                    fingerprint: 22,
                    duration_us: 1_000_000,
                    keyframes: vec![0].into(),
                    tile: Some(fake_tile(0)),
                }),
            },
        );
        assert!(service.process_ready_events());
        let state = service
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = state.entries.get(&source).ok_or("missing entry")?;
        assert_eq!(entry.fingerprint, Some(22));
        assert_eq!(entry.tiles.len(), 1);
        assert!(entry.tiles.iter().all(|(pts, _)| *pts == 0));
        Ok(())
    }

    #[test]
    fn zone_edges_cover_and_fallback_tile_work_with_nonzero_start_pts()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(zone_target(1_000_000, 0), 0);
        assert_eq!(zone_target(1_000_000, 1), 0);
        assert_eq!(zone_target(1_000_000, 32), 1_000_000);
        let service = BrowserCardsService::new();
        let card = media_card();
        let source = card.source();
        {
            let mut state = service
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = state.entries.entry(source.clone()).or_default();
            entry.pending_token = Some(9);
            entry.pending_zone = Some(0);
            entry.keyframes = Some(vec![33_333, 500_000].into());
        }
        push_event(
            &service,
            CardEvent {
                source: source.clone(),
                token: 9,
                cancelled: false,
                result: Ok(Decoded {
                    fingerprint: 11,
                    duration_us: 1_000_000,
                    keyframes: vec![33_333, 500_000].into(),
                    tile: Some(fake_tile(33_333)),
                }),
            },
        );
        assert!(service.process_ready_events());
        let (key, _) = service.tile_for(&card, 0).ok_or("missing cover")?;
        assert_eq!(key.pts_us, 33_333);
        let (fallback, _) = service.tile_for(&card, 32).ok_or("missing fallback")?;
        assert_eq!(fallback.pts_us, 33_333);
        {
            let mut state = service
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = state.entries.entry(source.clone()).or_default();
            entry.pending_token = Some(10);
            entry.pending_zone = Some(16);
        }
        push_event(
            &service,
            CardEvent {
                source,
                token: 10,
                cancelled: false,
                result: Ok(Decoded {
                    fingerprint: 11,
                    duration_us: 1_000_000,
                    keyframes: vec![33_333, 500_000].into(),
                    tile: Some(fake_tile(500_000)),
                }),
            },
        );
        assert!(service.process_ready_events());
        let (cover, _) = service.tile_for(&card, 0).ok_or("cover evicted")?;
        assert_eq!(cover.pts_us, 33_333);
        let (hover, _) = service.tile_for(&card, 24).ok_or("missing hover tile")?;
        assert_eq!(hover.pts_us, 500_000);
        Ok(())
    }
}
