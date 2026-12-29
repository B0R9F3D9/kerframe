//! Shared `(Demuxer, PacketRing)` readers keyed by `(AssetId, time_cluster)`.
//!
//! A bounded compressed-packet window is filled once per active reader and cloned for every
//! stream/session that reads the same cluster. Backward scrubbing inside the cached window never
//! calls `av_seek_frame`/`av_read_frame`; forward reads continue from the current demuxer
//! position without forcing an extra seek while the reader is active.
#![expect(
    unsafe_code,
    reason = "cloning FFmpeg AVPacket headers and packet cache access require verified FFI in kerframe-media"
)]

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use kerframe_core::{Asset, AssetId, TimeUs, frame_target_ceiling};
use rsmpeg::avcodec::AVPacket;
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::avutil::AVRational;
use rsmpeg::ffi;
use rustc_hash::FxHashMap;

use crate::contract::MediaError;
use crate::paths::{
    SourceFingerprint, fingerprint_file, open_media_input_with_scrub, resolve_asset_file_in,
};
use crate::util::{
    base_stream_ts, container_base_us, normalized_pts_us, seek_target_ts, stream_start_us,
    stream_ts_to_us,
};

/// Duration of one shared reader time cluster (also the nominal 2–4 s ring horizon).
pub const PACKET_TIME_CLUSTER_US: TimeUs = 4_000_000;
/// Cached compressed-packet window ahead of each target.
pub const PACKET_RING_WINDOW_US: TimeUs = 4_000_000;
/// Maximum age retained by a ring cache beyond byte/packet limits.
const PACKET_RING_RETENTION_US: TimeUs = PACKET_RING_WINDOW_US * 3;
/// Soft byte budget for one shared ring (4K 50 Mbps x 4 s ≈ 25 MiB).
pub const PACKET_RING_BYTE_LIMIT: usize = 64 * 1024 * 1024;
/// Soft packet-count budget for one shared ring.
pub const PACKET_RING_PACKET_LIMIT: usize = 16_384;
/// Maximum number of simultaneously retained `(AssetId, time_cluster)` readers.
pub const MAX_SHARED_PACKET_READERS: usize = 16;

/// Stable cluster index for a timeline/container timestamp.
#[must_use]
pub const fn packet_time_cluster(target_us: TimeUs) -> i64 {
    if target_us <= 0 {
        0
    } else {
        target_us / PACKET_TIME_CLUSTER_US
    }
}

/// Key of one shared demuxer/ring pair.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PacketRingKey {
    pub asset_id: AssetId,
    pub time_cluster: i64,
}

/// Per-ring counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PacketRingStats {
    pub hits: u64,
    pub misses: u64,
    pub seeks: u64,
    pub reads: u64,
    pub packets_cached: usize,
    pub cached_bytes: usize,
    pub cache_min_us: Option<TimeUs>,
    pub cache_max_us: Option<TimeUs>,
}

/// Result of one shared-ring read request.
pub struct RingWindow {
    pub packets: Vec<AVPacket>,
    /// Whether the underlying demuxer was actually seeked.
    pub seeked: bool,
    /// Whether any packet was read from the demuxer.
    pub read: bool,
    /// Whether the request was served from cached packets without demuxer I/O.
    pub cache_hit: bool,
}

/// Monotonic cursor into one ring generation, used by sequential session continuations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PacketRingCursor {
    pub generation: u64,
    pub seq: u64,
}

/// Result of a session window request including its continuation cursor.
pub(crate) struct SessionRingWindow {
    pub window: RingWindow,
    pub cursor: Option<PacketRingCursor>,
    /// True only when the underlying demuxer reached EOF and no more cached packets remain
    /// after `cursor` for the requested stream.
    pub eof: bool,
}

#[derive(Clone, Copy)]
struct StreamTiming {
    time_base: AVRational,
    base_us: TimeUs,
    is_video: bool,
}

impl StreamTiming {
    fn pts_us(&self, packet: &AVPacket) -> Option<TimeUs> {
        let raw = if packet.pts != ffi::AV_NOPTS_VALUE {
            packet.pts
        } else if packet.dts != ffi::AV_NOPTS_VALUE {
            packet.dts
        } else {
            return None;
        };
        Some(normalized_pts_us(
            stream_ts_to_us(raw, self.time_base),
            self.base_us,
        ))
    }
}

struct CachedPacket {
    seq: u64,
    packet: AVPacket,
    stream_index: i32,
    pts_us: Option<TimeUs>,
    size: usize,
    key: bool,
}

pub(crate) fn l2_bytes(hardware: &kerframe_core::settings::HardwareSettings) -> usize {
    match hardware.l2_ram_limit {
        kerframe_core::settings::MemoryLimit::Auto => crate::contract::DEFAULT_L2_BYTES,
        kerframe_core::settings::MemoryLimit::MiB(mib) => usize::try_from(mib)
            .unwrap_or(usize::MAX)
            .saturating_mul(1024 * 1024),
    }
}

const TOTAL_PACKET_BYTES: usize = 128 * 1024 * 1024;

struct PacketBudget {
    used: AtomicUsize,
    limit: AtomicUsize,
    readers: Weak<Mutex<CacheState>>,
}

impl PacketBudget {
    fn evict_idle(&self) -> bool {
        let Some(readers) = self.readers.upgrade() else {
            return false;
        };
        let mut cache = readers.lock().unwrap_or_else(PoisonError::into_inner);
        let oldest = cache
            .rings
            .iter()
            .filter(|(_, ring)| Arc::strong_count(ring) == 1)
            .min_by_key(|(_, ring)| ring.inner.last_touch.load(Ordering::Relaxed))
            .map(|(&id, _)| id);
        let victim = oldest.and_then(|id| cache.rings.remove(&id));
        drop(cache);
        victim.is_some()
    }

    fn reserve(&self, bytes: usize) -> bool {
        let mut used = self.used.load(Ordering::Relaxed);
        while bytes <= self.limit.load(Ordering::Relaxed).saturating_sub(used) {
            match self.used.compare_exchange_weak(
                used,
                used + bytes,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => used = actual,
            }
        }
        false
    }
}

// Packets needed by the current read must survive eviction until the decoder owns them.
// They are removed from `PacketBudget.used`, so a single window read can briefly exceed the
// nominal ring budget by the size of this prefix while the active decoder consumes them.
struct WindowPrefix {
    stream: i32,
    after: u64,
    packets: Vec<CachedPacket>,
    trimmed: bool,
}

impl WindowPrefix {
    fn new(stream: i32, after: u64) -> Self {
        Self {
            stream,
            after,
            packets: Vec::new(),
            trimmed: false,
        }
    }
}

struct RingState {
    budget: Arc<PacketBudget>,
    scrub: Arc<AtomicBool>,
    format: AVFormatContextInput,
    base_us: TimeUs,
    streams: FxHashMap<i32, StreamTiming>,
    cache: VecDeque<CachedPacket>,
    cache_bytes: usize,
    stream_spans: FxHashMap<i32, (TimeUs, TimeUs)>,
    at_start: bool,
    from_start: bool,
    next_seq: u64,
    evicted_through_seq: u64,
    generation: u64,
    eof: bool,
}

impl Drop for RingState {
    fn drop(&mut self) {
        self.budget
            .used
            .fetch_sub(self.cache_bytes, Ordering::Relaxed);
    }
}

impl RingState {
    fn clear_cache(&mut self) {
        self.cache.clear();
        self.budget
            .used
            .fetch_sub(self.cache_bytes, Ordering::Relaxed);
        self.cache_bytes = 0;
        self.stream_spans.clear();
        self.from_start = false;
        self.generation = self.generation.wrapping_add(1).max(1);
    }

    fn compute_spans(&mut self) {
        self.stream_spans.clear();
        for cached in &self.cache {
            if let Some(pts) = cached.pts_us {
                let span = self
                    .stream_spans
                    .entry(cached.stream_index)
                    .or_insert((pts, pts));
                span.0 = span.0.min(pts);
                span.1 = span.1.max(pts);
            }
        }
    }

    fn pop_front_cached(&mut self) -> Option<CachedPacket> {
        let old = self.cache.pop_front()?;
        self.budget.used.fetch_sub(old.size, Ordering::Relaxed);
        self.cache_bytes = self.cache_bytes.saturating_sub(old.size);
        self.evicted_through_seq = self.evicted_through_seq.max(old.seq);
        Some(old)
    }

    fn trim_to_budget(&mut self) {
        let mut trimmed = false;
        while (self.cache_bytes > PACKET_RING_BYTE_LIMIT
            || self.cache.len() > PACKET_RING_PACKET_LIMIT)
            && self.cache.len() > 1
        {
            if self.pop_front_cached().is_none() {
                break;
            }
            trimmed = true;
        }
        if let Some(max_pts) = self.cache.iter().filter_map(|cached| cached.pts_us).max() {
            let cutoff = max_pts.saturating_sub(PACKET_RING_RETENTION_US);
            if cutoff > 0 {
                let keep_seq = self
                    .cache
                    .iter()
                    .filter(|cached| {
                        cached.key
                            && cached.pts_us.is_some_and(|pts| pts <= cutoff)
                            && self
                                .streams
                                .get(&cached.stream_index)
                                .is_some_and(|timing| timing.is_video)
                    })
                    .max_by_key(|cached| cached.pts_us)
                    .map(|cached| cached.seq)
                    .or_else(|| {
                        self.cache
                            .iter()
                            .filter(|cached| {
                                cached.key
                                    && cached.pts_us.is_some_and(|pts| pts >= cutoff)
                                    && self
                                        .streams
                                        .get(&cached.stream_index)
                                        .is_some_and(|timing| timing.is_video)
                            })
                            .min_by_key(|cached| cached.pts_us)
                            .map(|cached| cached.seq)
                    })
                    .or_else(|| {
                        self.cache
                            .iter()
                            .find(|cached| cached.pts_us.is_some_and(|pts| pts >= cutoff))
                            .map(|cached| cached.seq)
                    });
                if let Some(keep_seq) = keep_seq {
                    while self.cache.len() > 1
                        && self
                            .cache
                            .front()
                            .is_some_and(|cached| cached.seq < keep_seq)
                    {
                        if self.pop_front_cached().is_none() {
                            break;
                        }
                        trimmed = true;
                    }
                }
            }
        }
        if trimmed {
            self.from_start = false;
            self.compute_spans();
        }
    }

    fn push_packet(
        &mut self,
        prefix: &mut WindowPrefix,
        packet: AVPacket,
        stream_index: i32,
        pts_us: Option<TimeUs>,
        key: bool,
    ) -> Result<(), MediaError> {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        let size = usize::try_from(packet.size.max(0)).unwrap_or(0);
        while !self.budget.reserve(size) {
            let consumed = self
                .cache
                .front()
                .is_some_and(|packet| packet.seq <= prefix.after);
            if !consumed && self.budget.evict_idle() {
                continue;
            }
            if let Some(old) = self.pop_front_cached() {
                if old.stream_index == prefix.stream && old.seq > prefix.after {
                    prefix.packets.push(old);
                }
                prefix.trimmed = true;
                self.from_start = false;
                continue;
            }
            // The demuxer consumed a packet that cannot be replayed via existing cursors.
            self.clear_cache();
            return Err(MediaError::PacketRingStale(
                "shared packet budget exhausted".to_owned(),
            ));
        }
        if let Some(pts) = pts_us {
            let span = self.stream_spans.entry(stream_index).or_insert((pts, pts));
            span.0 = span.0.min(pts);
            span.1 = span.1.max(pts);
        }
        self.cache_bytes = self.cache_bytes.saturating_add(size);
        self.cache.push_back(CachedPacket {
            seq,
            packet,
            stream_index,
            pts_us,
            size,
            key,
        });
        Ok(())
    }

    fn cached_keyframe_before(&self, stream_index: i32, target_us: TimeUs) -> Option<TimeUs> {
        let ceiling = frame_target_ceiling(target_us);
        self.cache
            .iter()
            .filter(|cached| {
                cached.stream_index == stream_index
                    && cached.key
                    && cached.pts_us.is_some_and(|pts| pts <= ceiling)
            })
            .filter_map(|cached| cached.pts_us)
            .max()
    }

    fn stream_has_packets_after(&self, stream_index: i32, seq: u64) -> bool {
        self.cache
            .iter()
            .any(|cached| cached.stream_index == stream_index && cached.seq > seq)
    }

    fn cursor_stale_reason(&self, cursor: PacketRingCursor) -> Option<&'static str> {
        if cursor.generation != self.generation {
            Some("generation changed")
        } else if cursor.seq < self.evicted_through_seq {
            Some("packets evicted")
        } else {
            None
        }
    }

    fn initial_cache_hit(
        &self,
        stream_index: i32,
        is_video: bool,
        target_us: TimeUs,
        span_us: TimeUs,
        keyframe_only: bool,
        require_full_span: bool,
    ) -> bool {
        let Some(&(min, max)) = self.stream_spans.get(&stream_index) else {
            return false;
        };
        let ceiling = frame_target_ceiling(target_us);
        if is_video {
            if self
                .cached_keyframe_before(stream_index, target_us)
                .is_none()
            {
                return false;
            }
        } else if min > ceiling && !self.from_start {
            return false;
        }
        if keyframe_only {
            return self.eof || max >= target_us;
        }
        if self.eof {
            return true;
        }
        if require_full_span {
            max >= target_us.saturating_add(span_us)
        } else {
            // Video exact decode needs at least one packet past the target ceiling to absorb
            // B-frame reorder / fractional-FPS tolerance; never accept a single keyframe as a
            // complete window for an exact stop request.
            let _ = ceiling;
            max > ceiling
        }
    }
}

struct RingInner {
    state: Mutex<RingState>,
    fingerprint: SourceFingerprint,
    path: PathBuf,
    asset_id: AssetId,
    key: PacketRingKey,
    cache_min_us: AtomicI64,
    cache_max_us: AtomicI64,
    hits: AtomicU64,
    misses: AtomicU64,
    seeks: AtomicU64,
    reads: AtomicU64,
    last_touch: AtomicU64,
}

/// One shared demuxer with a bounded compressed-packet ring.
#[derive(Clone, Copy)]
struct SessionWindowQuery {
    stream_index: u32,
    stream_i32: i32,
    is_video: bool,
    target: TimeUs,
    span_us: TimeUs,
    keyframe_only: bool,
    require_full_span: bool,
}

pub struct SharedPacketRing {
    inner: Arc<RingInner>,
}

impl SharedPacketRing {
    fn open(
        asset_id: AssetId,
        key: PacketRingKey,
        path: &Path,
        fingerprint: SourceFingerprint,
        budget: Arc<PacketBudget>,
    ) -> Result<Self, MediaError> {
        let scrub = Arc::new(AtomicBool::new(true));
        let format = open_media_input_with_scrub(path, Some(Arc::clone(&scrub)))?;
        let format_start = format.start_time;
        let streams = format.streams();
        let starts_us: Vec<Option<TimeUs>> = streams
            .iter()
            .map(|stream| {
                let tb = sane_time_base(stream.time_base);
                stream_start_us(stream.start_time, tb)
            })
            .collect();
        let base_us = container_base_us(format_start, starts_us);
        let mut timings = FxHashMap::default();
        for stream in streams {
            timings.insert(
                stream.index,
                StreamTiming {
                    time_base: sane_time_base(stream.time_base),
                    base_us,
                    is_video: stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO,
                },
            );
        }
        let state = RingState {
            budget,
            scrub,
            format,
            base_us,
            streams: timings,
            cache: VecDeque::new(),
            cache_bytes: 0,
            stream_spans: FxHashMap::default(),
            at_start: true,
            from_start: false,
            next_seq: 1,
            evicted_through_seq: 0,
            generation: 1,
            eof: false,
        };
        Ok(Self {
            inner: Arc::new(RingInner {
                state: Mutex::new(state),
                fingerprint,
                path: path.to_path_buf(),
                asset_id,
                key,
                cache_min_us: AtomicI64::new(TimeUs::MAX),
                cache_max_us: AtomicI64::new(TimeUs::MIN),
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
                seeks: AtomicU64::new(0),
                reads: AtomicU64::new(0),
                last_touch: AtomicU64::new(0),
            }),
        })
    }

    fn publish_cache_span(&self, state: &RingState) {
        let min = state.stream_spans.values().map(|span| span.0).min();
        let max = state.stream_spans.values().map(|span| span.1).max();
        match (min, max) {
            (Some(min), Some(max)) => {
                self.inner.cache_min_us.store(min, Ordering::Relaxed);
                self.inner.cache_max_us.store(max, Ordering::Relaxed);
            }
            _ => {
                self.inner
                    .cache_min_us
                    .store(TimeUs::MAX, Ordering::Relaxed);
                self.inner
                    .cache_max_us
                    .store(TimeUs::MIN, Ordering::Relaxed);
            }
        }
    }

    #[must_use]
    pub fn key(&self) -> &PacketRingKey {
        &self.inner.key
    }

    #[must_use]
    pub fn asset_id(&self) -> &AssetId {
        &self.inner.asset_id
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    #[must_use]
    pub(crate) fn fingerprint(&self) -> &SourceFingerprint {
        &self.inner.fingerprint
    }

    #[must_use]
    pub fn stats(&self) -> PacketRingStats {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let min = state.stream_spans.values().map(|span| span.0).min();
        let max = state.stream_spans.values().map(|span| span.1).max();
        PacketRingStats {
            hits: self.inner.hits.load(Ordering::Relaxed),
            misses: self.inner.misses.load(Ordering::Relaxed),
            seeks: self.inner.seeks.load(Ordering::Relaxed),
            reads: self.inner.reads.load(Ordering::Relaxed),
            packets_cached: state.cache.len(),
            cached_bytes: state.cache_bytes,
            cache_min_us: min,
            cache_max_us: max,
        }
    }

    /// Returns packets for `stream_index` around `target_us` from the shared ring.
    ///
    /// `keyframe_only` serves latest-wins scrubbing with just the keyframe packet at or before
    /// the target; otherwise the keyframe-anchored window is returned in demux order.
    pub fn window(
        &self,
        stream_index: u32,
        target_us: TimeUs,
        keyframe_only: bool,
    ) -> Result<RingWindow, MediaError> {
        self.window_with_span(
            stream_index,
            target_us,
            PACKET_RING_WINDOW_US,
            keyframe_only,
        )
    }

    /// Same as [`Self::window`] with an explicit lookahead span (audio windows need the full
    /// requested span covered before a cache hit is accepted).
    pub fn window_with_span(
        &self,
        stream_index: u32,
        target_us: TimeUs,
        span_us: TimeUs,
        keyframe_only: bool,
    ) -> Result<RingWindow, MediaError> {
        self.read_session_window(stream_index, target_us, span_us, keyframe_only, None, true)
            .map(|result| result.window)
    }

    /// Session-facing window request with continuation cursor. `after = Some(cursor)` appends
    /// the next sequential chunk without clearing the decoder or seeking the demuxer.
    pub(crate) fn read_session_window(
        &self,
        stream_index: u32,
        target_us: TimeUs,
        span_us: TimeUs,
        keyframe_only: bool,
        after: Option<PacketRingCursor>,
        require_full_span: bool,
    ) -> Result<SessionRingWindow, MediaError> {
        let span_us = span_us.max(1);
        let stream_i32 = i32::try_from(stream_index)
            .map_err(|_| MediaError::Unsupported("stream index out of range".to_owned()))?;
        let target = target_us.max(0);
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.scrub.store(keyframe_only, Ordering::Relaxed);
        let timing = *state.streams.get(&stream_i32).ok_or_else(|| {
            MediaError::Decode(format!(
                "shared packet reader {} has no stream {stream_index}",
                self.inner.path.display()
            ))
        })?;
        let query = SessionWindowQuery {
            stream_index,
            stream_i32,
            is_video: timing.is_video,
            target,
            span_us,
            keyframe_only,
            require_full_span,
        };

        if let Some(cursor) = after {
            if let Some(reason) = state.cursor_stale_reason(cursor) {
                return Err(MediaError::PacketRingStale(reason.to_owned()));
            }
            return self.continue_session_window(
                &mut state,
                query.stream_i32,
                query.is_video,
                query.target,
                query.span_us,
                query.keyframe_only,
                cursor,
                timing,
                query.require_full_span,
            );
        }

        if let Some(window) = self.cached_session_window(&state, &query)? {
            return Ok(window);
        }

        self.inner.misses.fetch_add(1, Ordering::Relaxed);
        let seeked = self.prepare_fresh_window(&mut state, &query, timing)?;
        let (prefix, read_any) = self.read_fresh_window(&mut state, &query, timing)?;
        if prefix.trimmed {
            state.compute_spans();
        }
        self.publish_cache_span(&state);
        let (packets, last_seq) = collect_cached_with_last_seq(
            &state,
            &prefix.packets,
            query.stream_i32,
            query.target,
            query.span_us,
            query.keyframe_only,
        )?;
        if packets.is_empty() {
            return Err(MediaError::Decode(format!(
                "shared packet reader found no packets for stream {} near {}us",
                query.stream_index, query.target
            )));
        }
        let cursor = last_seq.map(|seq| PacketRingCursor {
            generation: state.generation,
            seq,
        });
        let eof = state.eof
            && !last_seq.is_some_and(|seq| state.stream_has_packets_after(query.stream_i32, seq));
        state.trim_to_budget();
        self.publish_cache_span(&state);
        Ok(SessionRingWindow {
            window: RingWindow {
                packets,
                seeked,
                read: read_any,
                cache_hit: false,
            },
            cursor,
            eof,
        })
    }

    fn cached_session_window(
        &self,
        state: &RingState,
        query: &SessionWindowQuery,
    ) -> Result<Option<SessionRingWindow>, MediaError> {
        if !state.initial_cache_hit(
            query.stream_i32,
            query.is_video,
            query.target,
            query.span_us,
            query.keyframe_only,
            query.require_full_span,
        ) {
            return Ok(None);
        }
        let (packets, last_seq) = collect_cached_with_last_seq(
            state,
            &[],
            query.stream_i32,
            query.target,
            query.span_us,
            query.keyframe_only,
        )?;
        if packets.is_empty() {
            return Ok(None);
        }
        self.inner.hits.fetch_add(1, Ordering::Relaxed);
        let cursor = last_seq.map(|seq| PacketRingCursor {
            generation: state.generation,
            seq,
        });
        let eof = state.eof
            && !last_seq.is_some_and(|seq| state.stream_has_packets_after(query.stream_i32, seq));
        Ok(Some(SessionRingWindow {
            window: RingWindow {
                packets,
                seeked: false,
                read: false,
                cache_hit: true,
            },
            cursor,
            eof,
        }))
    }

    fn prepare_fresh_window(
        &self,
        state: &mut RingState,
        query: &SessionWindowQuery,
        timing: StreamTiming,
    ) -> Result<bool, MediaError> {
        let stream_span = state.stream_spans.get(&query.stream_i32).copied();
        let has_start = if query.is_video {
            state
                .cached_keyframe_before(query.stream_i32, query.target)
                .is_some()
        } else {
            state.from_start
                || stream_span.is_some_and(|(min, _)| min <= frame_target_ceiling(query.target))
        };
        let can_continue_forward = !query.keyframe_only
            && !state.cache.is_empty()
            && !state.eof
            && has_start
            && stream_span
                .is_some_and(|(_, max)| query.target <= max.saturating_add(PACKET_TIME_CLUSTER_US));
        if can_continue_forward {
            return Ok(false);
        }
        // A fresh demuxer is already positioned at the container start; reading forward
        // reaches any target inside the first ring window without an av_seek_frame call.
        let already_at_start =
            state.at_start && query.target <= query.span_us && !query.keyframe_only;
        state.clear_cache();
        self.publish_cache_span(state);
        state.eof = false;
        let mut seeked = false;
        if !already_at_start {
            state.at_start = false;
            let seek_ts = seek_target_ts(
                state.base_us,
                timing.time_base,
                query.target.saturating_add(1),
            );
            let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
            if state.format.seek(query.stream_i32, seek_ts, flags).is_err() {
                let fallback_ts = base_stream_ts(state.base_us, timing.time_base).min(0);
                if state
                    .format
                    .seek(query.stream_i32, fallback_ts, flags)
                    .is_err()
                {
                    return Err(MediaError::Decode(format!(
                        "shared packet reader could not seek {} stream {} near {}us",
                        self.inner.path.display(),
                        query.stream_index,
                        query.target
                    )));
                }
            }
            seeked = true;
            self.inner.seeks.fetch_add(1, Ordering::Relaxed);
        }
        state.from_start = already_at_start || (query.target == 0 && !query.keyframe_only);
        Ok(seeked)
    }

    fn read_fresh_window(
        &self,
        state: &mut RingState,
        query: &SessionWindowQuery,
        timing: StreamTiming,
    ) -> Result<(WindowPrefix, bool), MediaError> {
        let ceiling = frame_target_ceiling(query.target);
        let window_end = query.target.saturating_add(query.span_us);
        let mut prefix = WindowPrefix::new(query.stream_i32, 0);
        let mut found_keyframe_only = false;
        let mut read_any = false;
        let mut max_packets = PACKET_RING_PACKET_LIMIT.saturating_mul(2);
        while max_packets > 0 && !state.eof {
            max_packets -= 1;
            state.at_start = false;
            let packet = match state.format.read_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    state.eof = true;
                    break;
                }
                Err(error) => {
                    if state
                        .cache
                        .iter()
                        .any(|c| c.stream_index == query.stream_i32)
                    {
                        tracing::debug!(%error, "shared packet reader read error after cached packets");
                        state.eof = true;
                        break;
                    }
                    return Err(MediaError::Decode(format!(
                        "shared packet reader failed to read {}: {error}",
                        self.inner.path.display()
                    )));
                }
            };
            read_any = true;
            self.inner.reads.fetch_add(1, Ordering::Relaxed);
            let index = packet.stream_index;
            let packet_timing = state.streams.get(&index).copied().unwrap_or(timing);
            let pts_us = packet_timing.pts_us(&packet);
            let key = i64::from(packet.flags) & i64::from(ffi::AV_PKT_FLAG_KEY) != 0;
            let packet_pts = pts_us;
            state
                .push_packet(&mut prefix, packet, index, pts_us, key)
                .inspect_err(|_| self.publish_cache_span(state))?;
            if index == query.stream_i32 {
                if query.keyframe_only {
                    if key && packet_pts.is_some_and(|pts| pts <= ceiling) {
                        found_keyframe_only = true;
                        break;
                    }
                    if key && packet_pts.is_some_and(|pts| pts > ceiling) {
                        // The target precedes the first keyframe (e.g. edit-list lead).
                        found_keyframe_only = true;
                        break;
                    }
                } else if packet_pts.is_some_and(|pts| pts > window_end) {
                    break;
                }
            }
        }
        if query.keyframe_only && !found_keyframe_only {
            // Fall back to whatever keyframe/packet the cache collected.
        }
        Ok((prefix, read_any))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "continuation loop carries stream timing, cursor and window parameters"
    )]
    fn continue_session_window(
        &self,
        state: &mut RingState,
        stream_i32: i32,
        is_video: bool,
        target: TimeUs,
        span_us: TimeUs,
        keyframe_only: bool,
        cursor: PacketRingCursor,
        timing: StreamTiming,
        require_full_span: bool,
    ) -> Result<SessionRingWindow, MediaError> {
        let _ = is_video;
        let _ = require_full_span;
        let ceiling = frame_target_ceiling(target);
        let window_end = target.saturating_add(span_us);
        let need_read = if keyframe_only {
            false
        } else {
            let max_after = state
                .cache
                .iter()
                .filter(|cached| cached.stream_index == stream_i32 && cached.seq > cursor.seq)
                .filter_map(|cached| cached.pts_us)
                .max();
            !state.eof
                && max_after
                    .is_none_or(|max| max < target.saturating_add(span_us) || max <= ceiling)
        };
        let mut read_any = false;
        let mut prefix = WindowPrefix::new(stream_i32, cursor.seq);
        if need_read {
            let mut max_packets = PACKET_RING_PACKET_LIMIT.saturating_mul(2);
            while max_packets > 0 && !state.eof {
                max_packets -= 1;
                state.at_start = false;
                let packet = match state.format.read_packet() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => {
                        state.eof = true;
                        break;
                    }
                    Err(error) => {
                        tracing::debug!(%error, "shared packet reader continuation read stopped");
                        state.eof = true;
                        break;
                    }
                };
                read_any = true;
                self.inner.reads.fetch_add(1, Ordering::Relaxed);
                let index = packet.stream_index;
                let packet_timing = state.streams.get(&index).copied().unwrap_or(timing);
                let pts_us = packet_timing.pts_us(&packet);
                let key = i64::from(packet.flags) & i64::from(ffi::AV_PKT_FLAG_KEY) != 0;
                state
                    .push_packet(&mut prefix, packet, index, pts_us, key)
                    .inspect_err(|_| self.publish_cache_span(state))?;
                if index == stream_i32
                    && !keyframe_only
                    && pts_us.is_some_and(|pts| pts > window_end)
                {
                    break;
                }
            }
        }
        if prefix.trimmed {
            state.compute_spans();
        }
        self.publish_cache_span(state);
        let mut packets = Vec::new();
        let mut last_seq = Some(cursor.seq);
        for cached in prefix.packets.iter().chain(&state.cache) {
            if cached.stream_index != stream_i32 || cached.seq <= cursor.seq {
                continue;
            }
            if !keyframe_only && cached.pts_us.is_some_and(|pts| pts > window_end) {
                // Include one packet past the window for decoder lookahead, then stop.
                packets.push(clone_packet(&cached.packet)?);
                last_seq = Some(cached.seq);
                break;
            }
            packets.push(clone_packet(&cached.packet)?);
            last_seq = Some(cached.seq);
        }
        if read_any {
            self.inner.misses.fetch_add(1, Ordering::Relaxed);
        } else {
            self.inner.hits.fetch_add(1, Ordering::Relaxed);
        }
        let eof = state.eof
            && !last_seq.is_some_and(|seq| state.stream_has_packets_after(stream_i32, seq));
        state.trim_to_budget();
        self.publish_cache_span(state);
        Ok(SessionRingWindow {
            window: RingWindow {
                packets,
                seeked: false,
                read: read_any,
                cache_hit: !read_any,
            },
            cursor: last_seq.map(|seq| PacketRingCursor {
                generation: state.generation,
                seq,
            }),
            eof,
        })
    }
}

impl SharedPacketRing {
    /// Alias for [`Self::window`] for callers that name the operation by its result.
    pub fn read_window(
        &self,
        stream_index: u32,
        target_us: TimeUs,
        keyframe_only: bool,
    ) -> Result<RingWindow, MediaError> {
        self.window(stream_index, target_us, keyframe_only)
    }
}

fn cached_range(
    stream_packets: &[&CachedPacket],
    target_us: TimeUs,
    span_us: TimeUs,
    keyframe_only: bool,
    is_video: bool,
) -> (usize, usize) {
    let ceiling = frame_target_ceiling(target_us);
    let start = if is_video {
        stream_packets
            .iter()
            .enumerate()
            .filter(|(_, cached)| cached.key && cached.pts_us.is_some_and(|pts| pts <= ceiling))
            .max_by_key(|(_, cached)| cached.pts_us)
            .map(|(index, _)| index)
            .or_else(|| stream_packets.iter().position(|cached| cached.key))
            .unwrap_or(0)
    } else {
        // Audio keeps codec priming: start at the last packet at/before the target minus two
        // packets instead of decoding the whole cached leading history.
        stream_packets
            .iter()
            .enumerate()
            .filter(|(_, cached)| cached.pts_us.is_some_and(|pts| pts <= ceiling))
            .max_by_key(|(_, cached)| cached.pts_us)
            .map(|(index, _)| index.saturating_sub(2))
            .unwrap_or(0)
    };
    let end = if keyframe_only {
        (start + 1).min(stream_packets.len())
    } else {
        let window_end = target_us.saturating_add(span_us);
        stream_packets
            .iter()
            .enumerate()
            .skip(start)
            .find(|(_, cached)| cached.pts_us.is_some_and(|pts| pts > window_end))
            .map(|(index, _)| index.saturating_add(1))
            .unwrap_or(stream_packets.len())
            .min(stream_packets.len())
    };
    (start, end)
}

fn collect_cached_with_last_seq(
    state: &RingState,
    prefix: &[CachedPacket],
    stream_index: i32,
    target_us: TimeUs,
    span_us: TimeUs,
    keyframe_only: bool,
) -> Result<(Vec<AVPacket>, Option<u64>), MediaError> {
    let stream_packets: Vec<&CachedPacket> = prefix
        .iter()
        .chain(&state.cache)
        .filter(|cached| cached.stream_index == stream_index)
        .collect();
    if stream_packets.is_empty() {
        return Ok((Vec::new(), None));
    }
    let is_video = state
        .streams
        .get(&stream_index)
        .is_some_and(|timing| timing.is_video);
    let (start, end) = cached_range(&stream_packets, target_us, span_us, keyframe_only, is_video);
    let slice = &stream_packets[start..end];
    let mut packets = Vec::with_capacity(slice.len());
    for cached in slice {
        packets.push(clone_packet(&cached.packet)?);
    }
    Ok((packets, slice.last().map(|cached| cached.seq)))
}

fn clone_packet(packet: &AVPacket) -> Result<AVPacket, MediaError> {
    // SAFETY: `packet` is a live AVPacket owned by the ring cache. `av_packet_clone` allocates a
    // new AVPacket and increments/refcounts its buffers; it does not mutate `packet`.
    let raw = unsafe { ffi::av_packet_clone(packet.as_ptr()) };
    let ptr = NonNull::new(raw)
        .ok_or_else(|| MediaError::Other("failed to clone cached AVPacket".to_owned()))?;
    // SAFETY: non-null pointer just returned by FFmpeg's av_packet_clone as a new owned packet.
    Ok(unsafe { AVPacket::from_raw(ptr) })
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

/// LRU cache of shared `(AssetId, time_cluster)` readers.
pub struct SharedPacketRingCache {
    byte_cap: usize,
    budget: Arc<PacketBudget>,
    inner: Arc<Mutex<CacheState>>,
    clock: AtomicU64,
}

struct CacheState {
    rings: FxHashMap<u64, Arc<SharedPacketRing>>,
    next_ring_id: u64,
}

impl Default for SharedPacketRingCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedPacketRingCache {
    #[must_use]
    pub fn new() -> Self {
        Self::with_byte_limit(TOTAL_PACKET_BYTES)
    }

    #[must_use]
    pub fn for_hardware(hardware: &kerframe_core::settings::HardwareSettings) -> Self {
        let cache = Self::new();
        cache.apply_hardware_limit(hardware);
        cache
    }

    pub(crate) fn apply_hardware_limit(
        &self,
        hardware: &kerframe_core::settings::HardwareSettings,
    ) -> usize {
        let total = l2_bytes(hardware);
        let limit = self.byte_cap.min(total / 4);
        self.budget.limit.store(limit, Ordering::Relaxed);
        while self.cached_bytes() > limit && self.budget.evict_idle() {}
        total.saturating_sub(limit)
    }

    #[must_use]
    pub fn with_byte_limit(bytes: usize) -> Self {
        let inner = Arc::new(Mutex::new(CacheState {
            rings: FxHashMap::default(),
            next_ring_id: 1,
        }));
        Self {
            byte_cap: bytes.min(TOTAL_PACKET_BYTES),
            budget: Arc::new(PacketBudget {
                used: AtomicUsize::new(0),
                limit: AtomicUsize::new(bytes.min(TOTAL_PACKET_BYTES)),
                readers: Arc::downgrade(&inner),
            }),
            inner,
            clock: AtomicU64::new(0),
        }
    }

    /// Returns the existing active reader near `target_us` or opens one for `path`.
    ///
    /// Opening the demuxer happens outside the global map lock. A changed source fingerprint
    /// invalidates every cluster of that asset first.
    pub fn ring_for(
        &self,
        asset_id: &AssetId,
        path: &Path,
        target_us: TimeUs,
    ) -> Result<Arc<SharedPacketRing>, MediaError> {
        let fingerprint =
            fingerprint_file(path).ok_or_else(|| MediaError::AssetOffline(asset_id.clone()))?;
        let target_us = target_us.max(0);
        let cluster = packet_time_cluster(target_us);
        let key = PacketRingKey {
            asset_id: asset_id.clone(),
            time_cluster: cluster,
        };
        let stamp = self.clock.fetch_add(1, Ordering::Relaxed);
        {
            let mut cache = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            cache.rings.retain(|_, ring| {
                !(ring.asset_id() == asset_id && ring.fingerprint() != &fingerprint)
            });
            if let Some(ring) = find_active_ring(&cache, asset_id, &fingerprint, target_us) {
                ring.inner.last_touch.store(stamp, Ordering::Relaxed);
                return Ok(ring);
            }
        }

        // File I/O and header parsing happen unlocked so other streams are not blocked.
        let opened = Arc::new(SharedPacketRing::open(
            asset_id.clone(),
            key,
            path,
            fingerprint.clone(),
            Arc::clone(&self.budget),
        )?);

        let mut cache = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        cache
            .rings
            .retain(|_, ring| !(ring.asset_id() == asset_id && ring.fingerprint() != &fingerprint));
        if let Some(ring) = find_active_ring(&cache, asset_id, &fingerprint, target_us) {
            ring.inner.last_touch.store(stamp, Ordering::Relaxed);
            return Ok(ring);
        }
        if cache.rings.len() >= MAX_SHARED_PACKET_READERS
            && let Some(oldest) = cache
                .rings
                .iter()
                .min_by_key(|(_, ring)| ring.inner.last_touch.load(Ordering::Relaxed))
                .map(|(ring_id, _)| *ring_id)
        {
            cache.rings.remove(&oldest);
        }
        let ring_id = cache.next_ring_id.max(1);
        cache.next_ring_id = ring_id.wrapping_add(1).max(1);
        opened.inner.last_touch.store(stamp, Ordering::Relaxed);
        cache.rings.insert(ring_id, Arc::clone(&opened));
        Ok(opened)
    }

    /// Resolves an [`Asset`] and returns its shared reader for the target cluster.
    pub fn ring_for_asset(
        &self,
        asset: &Asset,
        project_dir: Option<&Path>,
        target_us: TimeUs,
    ) -> Result<Arc<SharedPacketRing>, MediaError> {
        let path = resolve_asset_file_in(asset, project_dir)
            .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
        self.ring_for(&asset.id, &path, target_us)
    }

    /// Drops all readers for one asset (source replacement/relink).
    pub fn invalidate_asset(&self, asset_id: &AssetId) {
        let mut cache = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        cache.rings.retain(|_, ring| ring.asset_id() != asset_id);
    }

    /// Drops every shared reader and cached packet window.
    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .rings
            .clear();
    }

    #[must_use]
    pub fn reader_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .rings
            .len()
    }

    #[must_use]
    pub fn reader_count_for_asset(&self, asset_id: &AssetId) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .rings
            .values()
            .filter(|ring| ring.asset_id() == asset_id)
            .count()
    }

    #[must_use]
    pub fn key_for(&self, asset_id: &AssetId, target_us: TimeUs) -> PacketRingKey {
        PacketRingKey {
            asset_id: asset_id.clone(),
            time_cluster: packet_time_cluster(target_us),
        }
    }

    #[must_use]
    pub fn aggregate_stats(&self) -> PacketRingStats {
        let cache = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        // Reservation may lock the reader map while holding an individual ring.
        let rings: Vec<_> = cache.rings.values().cloned().collect();
        drop(cache);
        let mut total = PacketRingStats::default();
        for ring in rings {
            let stats = ring.stats();
            total.hits = total.hits.saturating_add(stats.hits);
            total.misses = total.misses.saturating_add(stats.misses);
            total.seeks = total.seeks.saturating_add(stats.seeks);
            total.reads = total.reads.saturating_add(stats.reads);
            total.packets_cached = total.packets_cached.saturating_add(stats.packets_cached);
            total.cached_bytes = total.cached_bytes.saturating_add(stats.cached_bytes);
            total.cache_min_us = match (total.cache_min_us, stats.cache_min_us) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            total.cache_max_us = match (total.cache_max_us, stats.cache_max_us) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
        }
        total
    }

    /// For diagnostics/tests: aggregate cached bytes and packet counts.
    #[must_use]
    pub fn cached_bytes(&self) -> usize {
        self.budget.used.load(Ordering::Relaxed)
    }
}

fn ring_cache_distance_us(ring: &SharedPacketRing, target_us: TimeUs) -> u64 {
    let min = ring.inner.cache_min_us.load(Ordering::Relaxed);
    let max = ring.inner.cache_max_us.load(Ordering::Relaxed);
    if min == TimeUs::MAX || max == TimeUs::MIN {
        let anchor = ring
            .inner
            .key
            .time_cluster
            .saturating_mul(PACKET_TIME_CLUSTER_US);
        return target_us.abs_diff(anchor);
    }
    if target_us < min {
        min.abs_diff(target_us)
    } else if target_us > max {
        target_us.abs_diff(max)
    } else {
        0
    }
}

fn find_active_ring(
    cache: &CacheState,
    asset_id: &AssetId,
    fingerprint: &SourceFingerprint,
    target_us: TimeUs,
) -> Option<Arc<SharedPacketRing>> {
    let max_distance = u64::try_from(PACKET_TIME_CLUSTER_US).unwrap_or(4_000_000);
    cache
        .rings
        .iter()
        .filter_map(|(&ring_id, ring)| {
            if ring.asset_id() != asset_id || ring.fingerprint() != fingerprint {
                return None;
            }
            let distance = ring_cache_distance_us(ring, target_us);
            (distance <= max_distance).then_some((
                distance,
                Reverse(ring.inner.last_touch.load(Ordering::Relaxed)),
                ring_id,
                ring,
            ))
        })
        .min_by_key(|(distance, touch, ring_id, _)| (*distance, *touch, *ring_id))
        .map(|(_, _, _, ring)| Arc::clone(ring))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_failure_resets_published_span_for_initial_and_continuation_reads()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("audio.wav");
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&160_036_u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 1, 0]);
        wav.extend_from_slice(&8_000_u32.to_le_bytes());
        wav.extend_from_slice(&16_000_u32.to_le_bytes());
        wav.extend_from_slice(&[2, 0, 16, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&160_000_u32.to_le_bytes());
        wav.resize(160_044, 0);
        std::fs::write(&path, wav)?;
        for continuation in [false, true] {
            let cache = SharedPacketRingCache::new();
            let ring = cache.ring_for(&AssetId::from("a"), &path, 0)?;
            let window = ring.read_session_window(0, 0, 100_000, false, None, true)?;
            assert!(ring.inner.cache_max_us.load(Ordering::Relaxed) > 0);
            let cursor = if continuation {
                Some(window.cursor.ok_or("cursor")?)
            } else {
                None
            };
            cache.budget.limit.store(1, Ordering::Relaxed);
            let result = ring.read_session_window(0, 100_000, 2_000_000, false, cursor, true);
            assert!(matches!(result, Err(MediaError::PacketRingStale(_))));
            assert_eq!(ring.inner.cache_min_us.load(Ordering::Relaxed), TimeUs::MAX);
            assert_eq!(ring.inner.cache_max_us.load(Ordering::Relaxed), TimeUs::MIN);
            assert_eq!(cache.cached_bytes(), 0);
        }
        Ok(())
    }
}
