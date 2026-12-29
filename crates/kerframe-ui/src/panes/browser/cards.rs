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
mod preview;
mod service;
pub(crate) use service::{BrowserCardsService, Job, WorkerPool};

use crate::gpu_primitives::{
    ATLAS_SIZE, ATLAS_TILE_HEIGHT, ATLAS_TILE_WIDTH, BrowserFilmstripPrimitive, FilmstripAtlas,
    FilmstripInstance, FilmstripTileUpdate, ThumbnailAtlas, TileKey,
};
use kerframe_core::{Asset, AssetId, AssetStatus, TimeUs};
use kerframe_session::media::{ThumbnailBatchRequest, ThumbnailCache, ThumbnailTile};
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
            asset_fingerprint: kerframe_session::media::AssetFingerprint(1),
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
pub(crate) struct BrowserCardsInner {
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

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_session::media::{AssetFingerprint, THUMBNAIL_BYTES};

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
