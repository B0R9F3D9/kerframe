//! Thumbnail atlas metadata and filmstrip tile updates.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use kerframe_core::TimeUs;

/// Fixed 2048×2048 tile atlas metadata for I-frame filmstrip thumbnails.
pub const ATLAS_SIZE: u32 = 2048;
pub const ATLAS_TILE_WIDTH: u32 = 160;
pub const ATLAS_TILE_HEIGHT: u32 = 90;
pub const ATLAS_TILE_BYTES: usize = ATLAS_TILE_WIDTH as usize * ATLAS_TILE_HEIGHT as usize * 4;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TileKey {
    pub asset_fingerprint: u64,
    pub stream_index: u32,
    pub pts_us: TimeUs,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AtlasTile {
    pub slot: usize,
    pub x: u32,
    pub y: u32,
    pub generation: u64,
}

#[derive(Debug)]
struct Slot {
    key: Option<TileKey>,
    last_used: u64,
    generation: u64,
}

/// LRU metadata over a `2048×2048` Rgba8UnormSrgb UI-device texture with `160×90` tiles.
#[derive(Debug)]
pub struct ThumbnailAtlas {
    slots: Vec<Slot>,
    lookup: BTreeMap<TileKey, usize>,
    clock: u64,
    next_generation: u64,
}

impl Default for ThumbnailAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbnailAtlas {
    #[must_use]
    pub fn new() -> Self {
        let columns = ATLAS_SIZE / ATLAS_TILE_WIDTH;
        let rows = ATLAS_SIZE / ATLAS_TILE_HEIGHT;
        Self::with_capacity((columns * rows) as usize)
    }

    /// Creates an atlas that uses only the first `capacity` slots of the shared 2048×2048 texture.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let max_capacity =
            ((ATLAS_SIZE / ATLAS_TILE_WIDTH) * (ATLAS_SIZE / ATLAS_TILE_HEIGHT)) as usize;
        let capacity = capacity.clamp(1, max_capacity.max(1));
        Self {
            slots: (0..capacity)
                .map(|_| Slot {
                    key: None,
                    last_used: 0,
                    generation: 0,
                })
                .collect(),
            lookup: BTreeMap::new(),
            clock: 0,
            next_generation: 0,
        }
    }

    #[must_use]
    pub const fn columns() -> u32 {
        ATLAS_SIZE / ATLAS_TILE_WIDTH
    }

    #[must_use]
    pub const fn rows() -> u32 {
        ATLAS_SIZE / ATLAS_TILE_HEIGHT
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.lookup.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lookup.is_empty()
    }

    /// Returns an existing tile or evicts the least recently used slot for `key`.
    /// `generation` changes only when a slot receives new tile content.
    pub fn allocate(&mut self, key: TileKey) -> AtlasTile {
        self.clock = self.clock.saturating_add(1);
        if let Some(&slot) = self.lookup.get(&key) {
            self.slots[slot].last_used = self.clock;
            return Self::tile(slot, self.slots[slot].generation);
        }
        let slot = self
            .slots
            .iter()
            .enumerate()
            .find(|(_, slot)| slot.key.is_none())
            .map(|(index, _)| index)
            .unwrap_or_else(|| {
                self.slots
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, slot)| slot.last_used)
                    .map(|(index, _)| index)
                    .unwrap_or(0)
            });
        if let Some(old) = self.slots[slot].key.take() {
            self.lookup.remove(&old);
        }
        self.next_generation = self.next_generation.saturating_add(1);
        self.slots[slot].key = Some(key.clone());
        self.slots[slot].last_used = self.clock;
        self.slots[slot].generation = self.next_generation;
        self.lookup.insert(key, slot);
        Self::tile(slot, self.slots[slot].generation)
    }

    /// Returns whether `key` is currently resident without changing LRU order.
    #[must_use]
    pub fn contains(&self, key: &TileKey) -> bool {
        self.lookup.contains_key(key)
    }

    /// Looks up an existing tile and marks it recently used without allocating a new slot.
    pub fn get(&mut self, key: &TileKey) -> Option<AtlasTile> {
        let slot = *self.lookup.get(key)?;
        self.clock = self.clock.saturating_add(1);
        self.slots[slot].last_used = self.clock;
        Some(Self::tile(slot, self.slots[slot].generation))
    }

    /// Evicts all tiles while keeping slot generations monotonic across project switches.
    /// Returns the new generation floor that exceeds every previously handed out generation.
    pub fn clear(&mut self) -> u64 {
        for slot in &mut self.slots {
            slot.key = None;
            slot.last_used = 0;
            slot.generation = 0;
        }
        self.lookup.clear();
        self.clock = 0;
        self.next_generation = self.next_generation.saturating_add(1);
        self.next_generation
    }

    fn tile(slot: usize, generation: u64) -> AtlasTile {
        let columns = Self::columns();
        let column = slot as u32 % columns;
        let row = slot as u32 / columns;
        AtlasTile {
            slot,
            x: column * ATLAS_TILE_WIDTH,
            y: row * ATLAS_TILE_HEIGHT,
            generation,
        }
    }

    /// Pixels of the atlas texture as `(width, height, rgba8_len)`.
    #[must_use]
    pub const fn texture_descriptor() -> (u32, u32, usize) {
        (
            ATLAS_SIZE,
            ATLAS_SIZE,
            (ATLAS_SIZE as usize) * (ATLAS_SIZE as usize) * 4,
        )
    }
}

/// One `160×90` RGBA8 tile with the monotonic content generation of its atlas slot.
#[derive(Clone, Debug)]
pub struct FilmstripTileUpdate {
    pub x: u32,
    pub y: u32,
    pub generation: u64,
    pub rgba: Arc<[u8]>,
}

impl FilmstripTileUpdate {
    #[must_use]
    pub fn new(x: u32, y: u32, generation: u64, rgba: Arc<[u8]>) -> Self {
        Self {
            x,
            y,
            generation,
            rgba,
        }
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.rgba.len() == ATLAS_TILE_BYTES
            && self.x.is_multiple_of(ATLAS_TILE_WIDTH)
            && self.y.is_multiple_of(ATLAS_TILE_HEIGHT)
    }
}

/// Snapshot of live filmstrip atlas tiles for one UI frame.
///
/// `tiles` carries all currently cached tiles with per-tile slot generations. The pipeline
/// uploads every tile newer than its applied generation, so a skipped UI frame cannot strand
/// a dirty tile, and a stale primitive cannot overwrite newer GPU tiles.
#[derive(Clone, Debug)]
pub struct FilmstripAtlas {
    pub generation: u64,
    pub tiles: Arc<[FilmstripTileUpdate]>,
    pub(crate) upload_ack: Option<Arc<AtomicU64>>,
}

impl FilmstripAtlas {
    #[must_use]
    pub fn new(generation: u64, tiles: impl Into<Arc<[FilmstripTileUpdate]>>) -> Self {
        Self {
            generation,
            tiles: tiles.into(),
            upload_ack: None,
        }
    }

    #[must_use]
    pub fn with_ack(mut self, ack: Arc<AtomicU64>) -> Self {
        self.upload_ack = Some(ack);
        self
    }

    #[must_use]
    pub fn should_publish_to(&self, uploaded_generation: u64) -> bool {
        self.generation > uploaded_generation
    }

    pub fn tiles_after(
        &self,
        uploaded_generation: u64,
    ) -> impl Iterator<Item = &FilmstripTileUpdate> + '_ {
        self.tiles
            .iter()
            .filter(move |tile| tile.generation > uploaded_generation)
    }
}
