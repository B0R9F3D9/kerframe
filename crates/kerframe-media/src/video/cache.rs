//! Bounded LRU cache for decoded frames inside `kerframe-media`.
//!
//! Frames are keyed by `(AssetId, TimeUs)` where the timestamp is the exact clamped request time
//! used by `MediaEngine` (images use `0`). Eviction is deterministic true LRU (least
//! recently used first) with O(1) touch/insert/evict operations and both frame-count and byte
//! limits; replaced entries account for old bytes before eviction and oversized frames remove
//! the existing key instead of violating the byte budget.
//!
//! ```
//! use kerframe_core::{AssetId, ColorMetadata, PixelFormat};
//! use kerframe_media::{FrameCache, FrameCacheConfig, Plane, VideoFrame};
//!
//! let mut cache = FrameCache::new(FrameCacheConfig {
//!     max_frames: 2,
//!     max_bytes: 0,
//! });
//! let frame = VideoFrame::new(
//!     1,
//!     1,
//!     PixelFormat::Gray,
//!     vec![Plane::new(vec![7], 1)],
//!     ColorMetadata::default(),
//!     0,
//! );
//! cache.insert((AssetId::from("a"), 0), frame.clone());
//! cache.insert((AssetId::from("a"), 33_333), frame.clone());
//! assert!(cache.get(&(AssetId::from("a"), 0)).is_some());
//! cache.insert((AssetId::from("a"), 66_666), frame);
//! assert!(cache.get(&(AssetId::from("a"), 33_333)).is_none());
//! assert_eq!(cache.stats().evictions, 1);
//! ```
use crate::{index::FramePtsIndex, paths::SourceFingerprint};
use kerframe_core::{AssetId, TimeUs};
use std::sync::{Arc, Mutex};

pub(crate) type SharedFrameCache = Arc<Mutex<FrameCache>>;

use crate::contract::{CacheStats, VideoFrame};

/// Cache key: asset id plus canonical frame timestamp in microseconds.
pub type FrameCacheKey = (AssetId, TimeUs);

/// Configuration of the frame cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameCacheConfig {
    /// Maximum number of cached frames. `0` disables caching.
    pub max_frames: usize,
    /// Maximum total plane payload in bytes. `0` disables the byte limit.
    pub max_bytes: usize,
}

impl Default for FrameCacheConfig {
    fn default() -> Self {
        Self {
            max_frames: 64,
            max_bytes: crate::contract::DEFAULT_L2_BYTES,
        }
    }
}

impl FrameCacheConfig {
    /// Creates a configuration with explicit limits.
    pub fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            max_frames,
            max_bytes,
        }
    }
}

#[derive(Debug, Clone)]
struct Slot {
    key: FrameCacheKey,
    source: Option<SourceFingerprint>,
    frame: VideoFrame,
    size: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

#[derive(Debug)]
struct FileMeta {
    source: SourceFingerprint,
    index: Option<Arc<FramePtsIndex>>,
    entries: usize,
}

/// Deterministic LRU frame cache.
#[derive(Debug)]
pub struct FrameCache {
    telemetry: Option<Arc<kerframe_core::telemetry::TelemetryStore>>,
    config: FrameCacheConfig,
    files: rustc_hash::FxHashMap<AssetId, FileMeta>,
    slots: Vec<Option<Slot>>,
    free: Vec<usize>,
    map: rustc_hash::FxHashMap<FrameCacheKey, usize>,
    head: Option<usize>,
    tail: Option<usize>,
    bytes: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl FrameCache {
    pub fn attach_telemetry(&mut self, t: Arc<kerframe_core::telemetry::TelemetryStore>) {
        self.telemetry = Some(t);
        self.publish()
    }

    fn publish(&self) {
        if let Some(t) = &self.telemetry {
            t.publish_l2(kerframe_core::telemetry::CacheUsage {
                used_bytes: self.bytes as u64,
                limit_bytes: self.config.max_bytes as u64,
                hits: self.hits,
                misses: self.misses,
            })
        }
    }

    /// Creates an empty cache with the given limits.
    pub fn new(config: FrameCacheConfig) -> Self {
        Self {
            config,
            files: rustc_hash::FxHashMap::default(),
            slots: Vec::new(),
            free: Vec::new(),
            map: rustc_hash::FxHashMap::default(),
            head: None,
            tail: None,
            bytes: 0,
            telemetry: None,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub fn config(&self) -> FrameCacheConfig {
        self.config
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn contains(&self, key: &FrameCacheKey) -> bool {
        self.map.contains_key(key)
    }

    /// Returns cache telemetry counters.
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            frames: self.map.len(),
            bytes: self.bytes,
        }
    }

    /// Looks up a frame without deep-copying plane buffers, marking it most recently used on a hit.
    pub fn get(&mut self, key: &FrameCacheKey) -> Option<VideoFrame> {
        let Some(index) = self.map.get(key).copied() else {
            self.misses = self.misses.saturating_add(1);
            self.publish();
            return None;
        };
        self.move_to_front(index);
        self.hits = self.hits.saturating_add(1);
        self.publish();
        let frame = self.slot(index).map(|slot| slot.frame.clone());
        if frame.is_none() {
            self.misses = self.misses.saturating_add(1);
            self.publish();
        }
        frame
    }

    pub(crate) fn get_file(
        &mut self,
        key: &FrameCacheKey,
        source: &SourceFingerprint,
    ) -> Option<VideoFrame> {
        if let Some(slot) = self.map.get(key).and_then(|i| self.slot(*i))
            && slot.source.as_ref() != Some(source)
        {
            self.remove(key);
        }
        self.get(key)
    }

    pub(crate) fn candidate(
        &self,
        asset: &AssetId,
        target: TimeUs,
    ) -> Option<(FrameCacheKey, SourceFingerprint)> {
        let meta = self.files.get(asset)?;
        let pts = meta
            .index
            .as_ref()
            .and_then(|index| index.resolve_pts(target))
            .unwrap_or(target);
        let key = (asset.clone(), pts);
        self.contains(&key).then(|| (key, meta.source.clone()))
    }

    pub(crate) fn get_video(
        &mut self,
        key: &FrameCacheKey,
        source: &SourceFingerprint,
        index: Option<&Arc<FramePtsIndex>>,
    ) -> Option<VideoFrame> {
        if let Some(meta) = self.files.get_mut(&key.0)
            && meta.source == *source
            && let Some(index) = index
        {
            meta.index = Some(Arc::clone(index));
        }
        self.get_file(key, source)
    }

    pub(crate) fn insert_file(
        &mut self,
        key: &FrameCacheKey,
        frame: VideoFrame,
        source: &SourceFingerprint,
        index: Option<Arc<FramePtsIndex>>,
    ) {
        if self
            .files
            .get(&key.0)
            .is_some_and(|meta| meta.source != *source)
        {
            self.remove_asset(&key.0);
        }
        let index = index.or_else(|| self.files.get(&key.0)?.index.clone());
        self.insert_stamped(key, frame, source);
        if self.contains(key) {
            let meta = self.files.entry(key.0.clone()).or_insert_with(|| FileMeta {
                source: source.clone(),
                index: None,
                entries: 0,
            });
            meta.entries += 1;
            meta.index = index;
        }
    }

    pub(crate) fn insert_stamped(
        &mut self,
        key: &FrameCacheKey,
        frame: VideoFrame,
        source: &SourceFingerprint,
    ) {
        self.insert(key.clone(), frame);
        if let Some(i) = self.map.get(key)
            && let Some(slot) = self.slots[*i].as_mut()
        {
            slot.source = Some(source.clone());
        }
    }

    /// Inserts or replaces a frame without deep-copying plane data on insert.
    pub fn insert(&mut self, key: FrameCacheKey, frame: VideoFrame) {
        if self.config.max_frames == 0 {
            return;
        }
        let size = frame_payload_bytes(&frame);
        if let Some(index) = self.map.get(&key).copied() {
            self.remove_entry(index, false);
        }
        if self.config.max_bytes > 0 && size > self.config.max_bytes {
            return;
        }
        while self.needs_room(size) {
            if !self.evict_lru() {
                return;
            }
        }
        let index = self.alloc_slot(Slot {
            key: key.clone(),
            source: None,
            frame,
            size,
            prev: None,
            next: None,
        });
        self.map.insert(key, index);
        self.push_front(index);
        self.bytes = self.bytes.saturating_add(size);
        self.publish();
    }

    /// Removes one cached frame if present (without affecting hit/miss counters).
    pub fn remove(&mut self, key: &FrameCacheKey) {
        if let Some(index) = self.map.get(key).copied() {
            self.remove_entry(index, false);
        }
    }

    /// Removes all cached frames belonging to one asset (used when its source changed).
    pub fn remove_asset(&mut self, asset_id: &AssetId) {
        let keys: Vec<FrameCacheKey> = self
            .map
            .keys()
            .filter(|(id, _)| id == asset_id)
            .cloned()
            .collect();
        for key in keys {
            if let Some(index) = self.map.get(&key).copied() {
                self.remove_entry(index, false);
            }
        }
    }

    /// Drops all cached frames while keeping hit/miss/eviction counters.
    pub fn clear(&mut self) {
        self.files.clear();
        self.slots.clear();
        self.free.clear();
        self.map.clear();
        self.head = None;
        self.tail = None;
        self.bytes = 0;
        self.publish();
    }

    fn remove_entry(&mut self, index: usize, count_eviction: bool) -> bool {
        self.unlink(index);
        let removed = self.slots.get_mut(index).and_then(Option::take);
        let Some(slot) = removed else {
            return false;
        };
        self.map.remove(&slot.key);
        if let Some(meta) = self.files.get_mut(&slot.key.0)
            && slot.source.as_ref() == Some(&meta.source)
        {
            meta.entries = meta.entries.saturating_sub(1);
            if meta.entries == 0 {
                self.files.remove(&slot.key.0);
            }
        }
        self.bytes = self.bytes.saturating_sub(slot.size);
        self.publish();
        if count_eviction {
            self.evictions = self.evictions.saturating_add(1);
        }
        self.free.push(index);
        true
    }

    fn needs_room(&self, incoming: usize) -> bool {
        let over_frames = self.map.len() >= self.config.max_frames;
        let over_bytes = self.config.max_bytes > 0
            && self.bytes.saturating_add(incoming) > self.config.max_bytes;
        over_frames || over_bytes
    }

    fn alloc_slot(&mut self, slot: Slot) -> usize {
        if let Some(index) = self.free.pop() {
            if let Some(existing) = self.slots.get_mut(index) {
                *existing = Some(slot);
            }
            return index;
        }
        let index = self.slots.len();
        self.slots.push(Some(slot));
        index
    }

    fn slot(&self, index: usize) -> Option<&Slot> {
        self.slots.get(index).and_then(Option::as_ref)
    }

    fn slot_mut(&mut self, index: usize) -> Option<&mut Slot> {
        self.slots.get_mut(index).and_then(Option::as_mut)
    }

    fn unlink(&mut self, index: usize) {
        let (prev, next) = match self.slot(index) {
            Some(slot) => (slot.prev, slot.next),
            None => return,
        };
        if let Some(prev_index) = prev {
            if let Some(prev_slot) = self.slot_mut(prev_index) {
                prev_slot.next = next;
            }
        } else {
            self.head = next;
        }
        if let Some(next_index) = next {
            if let Some(next_slot) = self.slot_mut(next_index) {
                next_slot.prev = prev;
            }
        } else {
            self.tail = prev;
        }
        if let Some(slot) = self.slot_mut(index) {
            slot.prev = None;
            slot.next = None;
        }
    }

    fn push_front(&mut self, index: usize) {
        let old_head = self.head;
        if let Some(slot) = self.slot_mut(index) {
            slot.prev = None;
            slot.next = old_head;
        }
        if let Some(old_index) = old_head {
            if let Some(old_slot) = self.slot_mut(old_index) {
                old_slot.prev = Some(index);
            }
        } else {
            self.tail = Some(index);
        }
        self.head = Some(index);
    }

    fn move_to_front(&mut self, index: usize) {
        if self.head == Some(index) {
            return;
        }
        self.unlink(index);
        self.push_front(index);
    }

    fn evict_lru(&mut self) -> bool {
        let Some(index) = self.tail else {
            return false;
        };
        self.remove_entry(index, true)
    }
}

fn frame_payload_bytes(frame: &VideoFrame) -> usize {
    frame.payload_bytes()
}

#[cfg(test)]
mod tests {
    use super::FramePtsIndex;
    use super::SourceFingerprint;
    use super::{FrameCache, FrameCacheConfig};
    use crate::contract::{Plane, VideoFrame};
    use kerframe_core::{AssetId, ColorMetadata, PixelFormat};

    fn frame(value: u8) -> VideoFrame {
        VideoFrame::new(
            2,
            2,
            PixelFormat::Gray,
            vec![Plane::new(vec![value; 4], 2)],
            ColorMetadata::default(),
            0,
        )
    }

    #[test]
    fn telemetry_tracks_eviction_and_purge() {
        let t = std::sync::Arc::new(kerframe_core::telemetry::TelemetryStore::default());
        let mut cache = FrameCache::new(FrameCacheConfig::new(1, 4));
        cache.attach_telemetry(std::sync::Arc::clone(&t));
        cache.insert(key("a", 0), frame(1));
        assert!(cache.get(&key("a", 0)).is_some());
        cache.insert(key("a", 1), frame(2));
        assert!(cache.get(&key("a", 0)).is_none());
        let l = t.snapshot().caches.l2;
        assert_eq!(
            (l.used_bytes, l.limit_bytes, l.hits, l.misses),
            (4, 4, 1, 1)
        );
        cache.clear();
        assert_eq!(t.snapshot().caches.l2.used_bytes, 0);
    }

    fn key(id: &str, time_us: i64) -> (AssetId, i64) {
        (AssetId::from(id), time_us)
    }

    #[test]
    fn lazy_index_applies_to_existing_frames_and_survives_unindexed_writes()
    -> Result<(), crate::MediaError> {
        let mut cache = FrameCache::new(FrameCacheConfig::new(3, 0));
        let source = SourceFingerprint {
            path: "clip.mkv".into(),
            size: 12,
            mtime_ns: 1,
            dev: 1,
            ino: 1,
        };
        let index =
            std::sync::Arc::new(FramePtsIndex::test_index(vec![(0, true), (33_367, false)])?);
        cache.insert_file(&key("a", 0), frame(1), &source, None);
        cache.insert_file(&key("a", 33_367), frame(2), &source, None);
        assert!(cache.candidate(&AssetId::from("a"), 33_365).is_none());
        assert!(
            cache
                .get_video(&key("a", 0), &source, Some(&index))
                .is_some()
        );
        cache.insert_file(&key("a", 0), frame(1), &source, None);
        assert_eq!(
            cache.candidate(&AssetId::from("a"), 33_365),
            Some((key("a", 33_367), source))
        );
        cache.remove_asset(&AssetId::from("a"));
        assert!(cache.files.is_empty());
        Ok(())
    }

    #[test]
    fn evicts_least_recently_used_frame() {
        let mut cache = FrameCache::new(FrameCacheConfig::new(2, 0));
        cache.insert(key("a", 0), frame(1));
        cache.insert(key("a", 1), frame(2));
        assert!(cache.get(&key("a", 0)).is_some());
        cache.insert(key("a", 2), frame(3));
        assert!(cache.get(&key("a", 1)).is_none());
        assert!(cache.get(&key("a", 0)).is_some());
        assert!(cache.get(&key("a", 2)).is_some());
        assert_eq!(cache.len(), 2);
        let stats = cache.stats();
        assert_eq!(stats.evictions, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.hits, 3);
        assert_eq!(stats.frames, 2);
        assert_eq!(stats.bytes, 8);
    }

    #[test]
    fn respects_byte_limit() {
        let mut cache = FrameCache::new(FrameCacheConfig::new(10, 8));
        cache.insert(key("a", 0), frame(1));
        cache.insert(key("a", 1), frame(2));
        cache.insert(key("a", 2), frame(3));
        assert!(cache.get(&key("a", 0)).is_none());
        assert!(cache.get(&key("a", 1)).is_some());
        assert!(cache.get(&key("a", 2)).is_some());
        assert!(cache.bytes() <= 8);
        assert_eq!(cache.stats().evictions, 1);
    }

    #[test]
    fn skips_frames_that_exceed_byte_budget_and_zero_capacity() {
        let mut cache = FrameCache::new(FrameCacheConfig::new(4, 3));
        cache.insert(key("a", 0), frame(9));
        assert!(cache.is_empty());

        let mut disabled = FrameCache::new(FrameCacheConfig::new(0, 0));
        disabled.insert(key("a", 0), frame(9));
        assert!(disabled.is_empty());
        assert!(disabled.get(&key("a", 0)).is_none());
        assert_eq!(disabled.stats().misses, 1);
    }

    #[test]
    fn replaces_existing_key_without_growing() {
        let mut cache = FrameCache::new(FrameCacheConfig::new(2, 0));
        cache.insert(key("a", 0), frame(1));
        cache.insert(key("a", 0), frame(2));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bytes(), 4);
        let loaded = cache.get(&key("a", 0));
        assert_eq!(loaded, Some(frame(2)));
    }

    #[test]
    fn clear_resets_entries_and_bytes() {
        let mut cache = FrameCache::new(FrameCacheConfig::default());
        cache.insert(key("a", 0), frame(1));
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.bytes(), 0);
    }

    fn sized_frame(bytes: usize, fill: u8) -> VideoFrame {
        VideoFrame::new(
            2,
            u32::try_from(bytes / 2).unwrap_or(1),
            PixelFormat::Gray,
            vec![Plane::new(vec![fill; bytes], 2)],
            ColorMetadata::default(),
            0,
        )
    }

    #[test]
    fn replacing_with_larger_frame_evicts_others_to_respect_byte_budget()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut cache = FrameCache::new(FrameCacheConfig::new(10, 100));
        cache.insert(key("a", 0), sized_frame(10, 1));
        cache.insert(key("a", 1), sized_frame(90, 2));
        assert_eq!(cache.bytes(), 100);
        assert!(cache.get(&key("a", 0)).is_some());
        cache.insert(key("a", 0), sized_frame(80, 3));
        assert!(cache.bytes() <= 100);
        assert!(cache.get(&key("a", 1)).is_none());
        let held = cache
            .get(&key("a", 0))
            .ok_or_else(|| std::io::Error::other("updated key should remain present"))?;
        let plane0 = held
            .plane(0)
            .ok_or_else(|| std::io::Error::other("missing plane 0"))?;
        assert_eq!(plane0.data.len(), 80);
        assert!(plane0.data.iter().all(|byte| *byte == 3));
        Ok(())
    }

    #[test]
    fn replacing_with_oversized_frame_removes_existing_key_and_respects_budget() {
        let mut cache = FrameCache::new(FrameCacheConfig::new(10, 100));
        cache.insert(key("a", 0), sized_frame(10, 1));
        cache.insert(key("a", 1), sized_frame(20, 2));
        assert_eq!(cache.bytes(), 30);
        cache.insert(key("a", 0), sized_frame(120, 3));
        assert!(cache.bytes() <= 100);
        assert!(!cache.contains(&key("a", 0)));
        assert!(cache.get(&key("a", 1)).is_some());
        for time in 0..20 {
            cache.insert(key("a", time), sized_frame(10, 4));
            assert!(cache.bytes() <= 100, "bytes exceeded after insert {time}");
        }
    }

    #[test]
    fn removes_all_frames_for_an_asset_only() {
        let mut cache = FrameCache::new(FrameCacheConfig::new(10, 0));
        cache.insert(key("a", 0), frame(1));
        cache.insert(key("a", 1), frame(2));
        cache.insert(key("b", 0), frame(3));
        cache.remove_asset(&AssetId::from("a"));
        assert!(!cache.contains(&key("a", 0)));
        assert!(!cache.contains(&key("a", 1)));
        assert!(cache.contains(&key("b", 0)));
        assert_eq!(cache.bytes(), 4);
    }
}
