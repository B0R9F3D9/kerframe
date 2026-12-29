//! Dedicated browser-card thumbnail service.
//!
//! Decodes visible thumbnails and latest-wins hover I-frames on bounded LIFO/priority workers,
//! keeps per-card keyframe/tile caches outside widget state, and owns a separate GPU atlas so
//! Explorer scrolling never evicts the timeline filmstrip atlas.

use crate::panes::browser::directory;
use kerframe_core::{AssetKind, ProjectSnapshot};
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;
#[path = "cards_preview.rs"]
mod preview;
use crate::gpu_primitives::{
    ATLAS_SIZE, ATLAS_TILE_HEIGHT, ATLAS_TILE_WIDTH, BrowserFilmstripPrimitive, FilmstripAtlas,
    FilmstripInstance, FilmstripTileUpdate, ThumbnailAtlas, TileKey,
};
use kerframe_core::{Asset, AssetId, AssetStatus, TimeUs};
use kerframe_media::{ThumbnailBatchRequest, ThumbnailCache, ThumbnailTile};
#[cfg(test)]
pub(crate) use preview::test_picture;
pub(crate) use preview::{
    PREVIEW_FAST_MAX_HEIGHT, PREVIEW_FAST_MAX_WIDTH, Picture, PreviewKey, PreviewRequest,
    TOOLTIP_PREVIEW_MAX_HEIGHT, TOOLTIP_PREVIEW_MAX_WIDTH,
};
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

    pub(crate) fn visual(&self) -> bool {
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
    #[cfg(any(test, feature = "bench"))]
    fn seed_cover(&mut self) {
        self.fingerprint = Some(1);
        self.duration_us = Some(1_000_000);
        self.keyframes = Some(vec![0].into());
        self.cover = Some(Arc::new(ThumbnailTile {
            asset_fingerprint: kerframe_media::AssetFingerprint(1),
            stream_index: 0,
            pts_us: 0,
            rgba: vec![96u8; ATLAS_TILE_WIDTH as usize * ATLAS_TILE_HEIGHT as usize * 4]
                .into_boxed_slice()
                .into(),
        }));
    }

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

    fn matches_pending(&self, token: u64) -> bool {
        self.pending_token == Some(token)
    }

    fn begin_request(
        &mut self,
        clock: u64,
        duration_hint: Option<TimeUs>,
        zone: u8,
        token: u64,
        cancel: Arc<AtomicBool>,
        priority: Priority,
    ) -> bool {
        self.last_used = clock;
        let duration = self.duration_us.or(duration_hint);
        let target = duration.map(|duration| zone_target(duration, zone));
        let resolved = target.map(|target| resolve_keyframe(self.keyframes.as_deref(), target));
        if let Some(tile_time) = resolved
            && self.cached_tile(tile_time).is_some()
        {
            self.cancel_pending();
            self.failed = false;
            return false;
        }
        if self.failed {
            if priority == Priority::Visible {
                return false;
            }
            self.failed = false;
        }
        if self.pending_token.is_some()
            && self.pending_zone == Some(zone)
            && self.pending_target == resolved
        {
            return false;
        }
        if self.pending_token.is_some() && priority == Priority::Visible && zone == 0 {
            // Keep an in-flight hover decode; the cover request is retried on the next redraw.
            return false;
        }
        self.cancel_pending();
        self.pending_token = Some(token);
        self.pending_zone = Some(zone);
        self.pending_target = resolved;
        self.pending_cancel = Some(cancel);
        true
    }

    fn older_than(&self, other: &Self) -> bool {
        self.last_used < other.last_used
    }

    fn is_idle(&self) -> bool {
        self.pending_token.is_none()
    }

    fn tile_for_zone(
        &mut self,
        zone: u8,
        duration_hint: Option<TimeUs>,
        clock: u64,
    ) -> Option<Arc<ThumbnailTile>> {
        self.last_used = clock;
        let duration = self.duration_us.or(duration_hint)?;
        let target = zone_target(duration, zone);
        let resolved = resolve_keyframe(self.keyframes.as_deref(), target);
        self.cached_tile(resolved).or_else(|| self.fallback_tile())
    }

    fn accept_event(
        &mut self,
        token: u64,
        cancelled: bool,
        result: Result<Decoded, String>,
    ) -> bool {
        if self.pending_token != Some(token) {
            return false;
        }
        let cover = self.pending_zone == Some(0);
        self.pending_token = None;
        self.pending_zone = None;
        self.pending_target = None;
        self.pending_cancel = None;
        if cancelled {
            return true;
        }
        match result {
            Ok(decoded) => {
                if self
                    .fingerprint
                    .is_some_and(|old| old != decoded.fingerprint)
                {
                    self.clear_tiles();
                }
                self.fingerprint = Some(decoded.fingerprint);
                self.duration_us = Some(decoded.duration_us);
                if !decoded.keyframes.is_empty() {
                    self.keyframes = Some(decoded.keyframes);
                }
                if let Some(tile) = decoded.tile {
                    self.insert_tile(tile, cover);
                }
                self.failed = false;
                true
            }
            Err(error) => {
                tracing::debug!(%error, "browser thumbnail decode failed");
                self.failed = true;
                true
            }
        }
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
    #[cfg(any(test, feature = "bench"))]
    fn seed_cover(&mut self, card: &CardRef) {
        let source = card.source();
        self.entries.entry(source).or_default().seed_cover();
    }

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

    fn cancel_hover(&mut self) -> bool {
        let Some((source, token, cancel)) = self.hover.take() else {
            return false;
        };
        cancel.store(true, Ordering::Release);
        if let Some(entry) = self.entries.get_mut(&source)
            && entry.matches_pending(token)
        {
            entry.cancel_pending();
        }
        true
    }

    fn begin_request(
        &mut self,
        source: CardSource,
        card: &CardRef,
        zone: u8,
        token: u64,
        cancel: Arc<AtomicBool>,
        priority: Priority,
    ) -> bool {
        let now = self.next_clock();
        if !self.entries.contains_key(&source) && self.entries.len() >= MAX_CACHED_CARDS {
            let evict = self
                .entries
                .iter()
                .filter(|(_, entry)| entry.is_idle())
                .fold(
                    None::<(&CardSource, &CardEntry)>,
                    |best, current| match best {
                        Some(previous) if !current.1.older_than(previous.1) => Some(previous),
                        _ => Some(current),
                    },
                )
                .map(|(key, _)| key.clone());
            if let Some(key) = evict {
                self.entries.remove(&key);
            }
        }
        let duration_hint = card.duration_hint();
        let entry = self.entries.entry(source.clone()).or_default();
        let scheduled = entry.begin_request(
            now,
            duration_hint,
            zone,
            token,
            Arc::clone(&cancel),
            priority,
        );
        if scheduled && priority == Priority::Hover {
            self.hover = Some((source, token, cancel));
        }
        scheduled
    }

    fn invalidate_paths(&mut self, paths: &[PathBuf]) -> bool {
        let stale: Vec<CardSource> = self
            .entries
            .keys()
            .filter(|source| match source {
                CardSource::File(path) => paths.iter().any(|changed| changed == path),
                CardSource::Media(_) => false,
            })
            .cloned()
            .collect();
        let mut removed = false;
        for source in stale {
            if let Some(entry) = self.entries.get_mut(&source) {
                entry.cancel_pending();
            }
            self.entries.remove(&source);
            removed = true;
        }
        removed
    }

    fn clear_hover_token(&mut self, token: u64) {
        if self
            .hover
            .as_ref()
            .is_some_and(|(_, hovered, _)| *hovered == token)
        {
            self.hover = None;
        }
    }

    fn apply_event(
        &mut self,
        source: &CardSource,
        token: u64,
        cancelled: bool,
        result: Result<Decoded, String>,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(source) else {
            return false;
        };
        entry.accept_event(token, cancelled, result)
    }

    fn cached_tile(&mut self, card: &CardRef, zone: u8) -> Option<(TileKey, Arc<[u8]>)> {
        let source = card.source();
        let now = self.next_clock();
        let duration_hint = card.duration_hint();
        let entry = self.entries.get_mut(&source)?;
        let tile = entry.tile_for_zone(zone, duration_hint, now)?;
        let key = TileKey {
            asset_fingerprint: tile.asset_fingerprint.0,
            stream_index: tile.stream_index,
            pts_us: tile.pts_us,
        };
        Some((key, Arc::clone(&tile.rgba)))
    }

    fn build_primitive(&mut self, items: &[(CardRef, u8, [f32; 4])]) -> BrowserFilmstripPrimitive {
        let mut instances = Vec::with_capacity(items.len());
        let mut atlas_changed = false;
        for (card, zone, rect) in items {
            let Some((key, rgba)) = self.cached_tile(card, *zone) else {
                continue;
            };
            let tile = if let Some(tile) = self.atlas.get(&key) {
                tile
            } else {
                let allocated = self.atlas.allocate(key);
                self.tile_updates_by_slot.insert(
                    allocated.slot,
                    FilmstripTileUpdate::new(
                        allocated.x,
                        allocated.y,
                        allocated.generation,
                        Arc::clone(&rgba),
                    ),
                );
                self.tile_generation_high = self.tile_generation_high.max(allocated.generation);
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
            self.publish_atlas();
        }
        BrowserFilmstripPrimitive::new(instances, Some(self.atlas_snapshot.clone()))
    }
}

#[derive(Default, Clone)]
pub(crate) struct Details {
    requested_probe: bool,
    used: u64,
    kind: Option<AssetKind>,
    pub stats: Option<(u64, i64)>,
    pub metadata: Option<Arc<kerframe_core::AssetMetadata>>,
}
struct BrowserCardsInner {
    pictures: Mutex<preview::Pictures>,
    details: Mutex<BTreeMap<PathBuf, Details>>,
    cancel_details: arc_swap::ArcSwap<AtomicBool>,

    decode_gate: Mutex<()>,
    clock: AtomicU64,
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

pub(crate) fn zone_target(duration: TimeUs, zone: u8) -> TimeUs {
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

impl BrowserCardsInner {
    fn save_details(&self, path: &Path, change: impl FnOnce(&mut Details)) {
        let mut cache = self.details.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= 4096
            && !cache.contains_key(path)
            && let Some(key) = cache
                .iter()
                .min_by_key(|(_, d)| d.used)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&key);
        }
        let d = cache.entry(path.into()).or_default();
        d.used = self.clock.fetch_add(1, Ordering::Relaxed);
        change(d);
    }
    fn summary(
        &self,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<(AssetKind, Arc<kerframe_core::AssetMetadata>), String> {
        if let Some(d) = self
            .details
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            && let (Some(kind), Some(m)) = (d.kind, &d.metadata)
        {
            return Ok((kind, Arc::clone(m)));
        }
        let result = kerframe_media::probe_summary_by_path_cancellable(path, cancel)
            .map_err(|e| e.to_string())?;
        let meta = Arc::new(result.metadata);
        self.save_details(path, |d| {
            d.kind = Some(result.kind);
            d.metadata = Some(Arc::clone(&meta));
            d.requested_probe = true;
        });
        Ok((result.kind, meta))
    }
}
struct DetailJob {
    cancel: Arc<AtomicBool>,
    owner: std::sync::Weak<BrowserCardsInner>,
    path: PathBuf,
    probe: bool,
}
#[derive(Default)]
struct DetailQueue {
    jobs: Mutex<Vec<DetailJob>>,
    ready: Condvar,
}
impl DetailQueue {
    fn get() -> &'static Self {
        static QUEUE: std::sync::OnceLock<Arc<DetailQueue>> = std::sync::OnceLock::new();
        QUEUE.get_or_init(|| {
            let queue = Arc::new(Self::default());
            let worker = Arc::clone(&queue);
            let _ = std::thread::Builder::new()
                .name("browser-details".into())
                .spawn(move || worker.run());
            queue
        })
    }
    fn push(&self, job: DetailJob) {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.retain(|v| !v.owner.ptr_eq(&job.owner) || v.path != job.path);
        if jobs.len() >= 128 {
            jobs.remove(0);
        }
        jobs.push(job);
        self.ready.notify_one();
    }
    fn run(&self) {
        let mut dirty = Vec::<Arc<BrowserCardsInner>>::new();
        let mut last = Instant::now();
        loop {
            let job = {
                let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                if jobs.is_empty() || last.elapsed() >= Duration::from_millis(20) {
                    for inner in dirty.drain(..) {
                        inner.cards_version.fetch_add(1, Ordering::AcqRel);
                        inner.wake();
                    }
                    last = Instant::now();
                }
                while jobs.is_empty() {
                    jobs = self
                        .ready
                        .wait(jobs)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                jobs.pop()
            };
            let Some(job) = job else { continue };
            let Some(inner) = job.owner.upgrade() else {
                continue;
            };
            if job.cancel.load(Ordering::Acquire) {
                continue;
            }
            let stats = std::fs::metadata(&job.path)
                .ok()
                .map(|m| directory::file_stats(&m));
            if job.probe {
                let _ = inner.summary(&job.path, &job.cancel);
            }
            if job.cancel.load(Ordering::Acquire) {
                continue;
            }
            inner.save_details(&job.path, |d| {
                d.stats = stats;
                d.requested_probe |= job.probe;
            });
            if !dirty.iter().any(|v| Arc::ptr_eq(v, &inner)) {
                dirty.push(inner);
            }
        }
    }
}

struct WorkerPool {
    preview: Arc<(Mutex<Option<Job>>, Condvar)>,
    visible: Arc<(Mutex<Vec<Job>>, Condvar)>,
    hover: Arc<(Mutex<Option<Job>>, Condvar)>,
}

impl WorkerPool {
    fn get() -> &'static Self {
        static POOL: std::sync::OnceLock<WorkerPool> = std::sync::OnceLock::new();
        POOL.get_or_init(|| {
            let visible = Arc::new((Mutex::new(Vec::<Job>::new()), Condvar::new()));
            let preview = Arc::new((Mutex::new(None::<Job>), Condvar::new()));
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
            for (name, queue) in [
                ("browser-hover", Arc::clone(&hover)),
                ("browser-preview", Arc::clone(&preview)),
            ] {
                let _ = std::thread::Builder::new()
                    .name(name.to_owned())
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
            Self {
                visible,
                hover,
                preview,
            }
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

    fn replace_preview(&self, job: Job) {
        let (lock, cv) = &*self.preview;
        let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(old) = slot.replace(job) {
            cancel_job(old);
        }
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
                cancel_details: arc_swap::ArcSwap::from_pointee(AtomicBool::new(false)),

                pictures: Mutex::default(),
                decode_gate: Mutex::new(()),
                clock: AtomicU64::new(0),
                details: Mutex::default(),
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
    pub(crate) fn details(&self, path: &Path) -> Option<Details> {
        let mut cache = self
            .inner
            .details
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let d = cache.get_mut(path)?;
        d.used = self.inner.clock.fetch_add(1, Ordering::Relaxed);
        Some(d.clone())
    }
    pub(crate) fn begin_visible(&self) {
        self.inner
            .cancel_details
            .swap(Arc::new(AtomicBool::new(false)))
            .store(true, Ordering::Release);
    }
    pub(crate) fn inspect(&self, path: PathBuf, probe: bool) {
        if self
            .details(&path)
            .is_some_and(|v| v.stats.is_some() && (!probe || v.requested_probe))
        {
            return;
        }
        DetailQueue::get().push(DetailJob {
            cancel: self.inner.cancel_details.load_full(),
            owner: Arc::downgrade(&self.inner),
            path,
            probe,
        });
    }
    pub(crate) fn wake_view(&self) {
        self.inner.wake();
    }
    pub(crate) fn wake_workers(&self) {
        self.inner.notify_workers();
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
        if priority == Priority::Hover && state.cancel_hover() {
            self.inner.notify_workers();
        }
        if !state.begin_request(
            source.clone(),
            &card,
            zone,
            token,
            Arc::clone(&cancel),
            priority,
        ) {
            return;
        }
        self.inner.notify_workers();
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
        self.inner
            .pictures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .invalidate(paths);
        if let Ok(mut cache) = self.inner.details.lock() {
            for path in paths {
                cache.remove(path);
            }
        }
        if paths.is_empty() {
            return;
        }
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.invalidate_paths(paths) {
            self.inner.notify_workers();
        }
    }

    pub(crate) fn clear_hover(&self) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.cancel_hover() {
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
            state.clear_hover_token(event.token);
            if state.apply_event(&event.source, event.token, event.cancelled, event.result) {
                changed = true;
            }
        }
        if changed {
            self.inner.cards_version.fetch_add(1, Ordering::AcqRel);
        }
        had_events
    }

    pub(crate) fn has_tile(&self, card: &CardRef, zone: u8) -> bool {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.cached_tile(card, zone).is_some()
    }

    #[cfg(test)]
    pub(crate) fn tile_for(&self, card: &CardRef, zone: u8) -> Option<(TileKey, Arc<[u8]>)> {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.cached_tile(card, zone)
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
        state.build_primitive(items)
    }
}

fn decode_request(inner: &BrowserCardsInner, request: &Request) -> Result<Decoded, String> {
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
            let (kind, metadata) = inner.summary(path, &request.cancel)?;
            if !kind.is_visual() {
                return Err("not a visual media file".to_owned());
            }
            Asset {
                id: AssetId::new("browser"),
                kind,
                relative_path: String::new(),
                fallback_absolute_path: path.to_string_lossy().into_owned(),
                status: AssetStatus::Online,
                metadata: (*metadata).clone(),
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
    let batch = kerframe_media::thumbnails::load_or_decode_batch_paced(
        &ThumbnailBatchRequest {
            asset,
            project_dir: request.project_dir.clone(),
            stream_index: None,
            target_pts_us: vec![target],
            cache: ThumbnailCache::user(),
        },
        &request.cancel,
        || {
            if !inner.is_foreground_busy() {
                return None;
            }
            let permit = inner
                .decode_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let lock = inner
                .worker_wait
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let _wait = inner
                .worker_wait
                .1
                .wait_timeout(lock, Duration::from_millis(4));
            Some(permit)
        },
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
    pub(crate) fn seed_test_details(
        &self,
        path: &Path,
        metadata: kerframe_core::AssetMetadata,
        stats: Option<(u64, i64)>,
    ) {
        self.inner.save_details(path, |details| {
            details.kind = Some(AssetKind::Video);
            details.metadata = Some(Arc::new(metadata));
            details.stats = stats;
            details.requested_probe = true;
        });
    }
}

#[cfg(any(test, feature = "bench"))]
impl BrowserCardsService {
    pub(crate) fn seed_test_cover(&self, card: &CardRef) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.seed_cover(card);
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
