//! Video decode queues for active viewport streams, keyed by asset, stream, lane and slot.
//! Workers share the decoded frame budget, hardware leases and packet readers.
use crate::packet_ring::l2_bytes;
use crate::paths::asset_path_candidates;
use crate::paths::fingerprint_file;
use crate::video::parallelism::available_cpus;
mod types;
pub use types::*;

use std::borrow::Borrow;
use std::cmp::Reverse;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded as channel_bounded};
use kerframe_core::model::render::RenderQuality;
use kerframe_core::settings::HardwareSettings;
use kerframe_core::{Asset, AssetId, AssetKind, AssetStatus, Project, TimeUs, TrackKind};

use crate::contract::{DecodeStats, FrameError, FrameProvider, FrameRequest, FrameSet, MediaError};
use crate::packet_ring::SharedPacketRingCache;
use crate::video::cache::SharedFrameCache;
use crate::video::parallelism::CpuDecodeLimiter;
use crate::video::{FrameCache, FrameCacheConfig, HwDecodeLimiter, MediaEngine};

/// Hard cap of pending requests retained per stream worker; the oldest lowest-priority
/// background request is evicted when full.
pub const MAX_PENDING_REQUESTS_PER_STREAM: usize = 24;

#[derive(Default)]
struct Counters {
    submitted: AtomicU64,
    completed: AtomicU64,
    cancelled: AtomicU64,
    superseded: AtomicU64,
    scrub_requests: AtomicU64,
    exact_requests: AtomicU64,
    prefetch_requests: AtomicU64,
    workers_spawned: AtomicU64,
    cut_lookahead_scheduled: AtomicU64,
    coalesced: AtomicU64,
    priority_counts: [AtomicU64; 6],
    decode_seeks: AtomicU64,
    frames_decoded: AtomicU64,
    frames_skipped: AtomicU64,
}

impl Counters {
    fn inc(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn add(counter: &AtomicU64, delta: u64) {
        if delta > 0 {
            counter.fetch_add(delta, Ordering::Relaxed);
        }
    }
}

/// Handle to one submitted request; await it or cancel it without blocking the UI.
pub struct MediaRequestHandle {
    id: u64,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<FrameSet, MediaError>>,
    wake: Option<Weak<StreamWorker>>,
}

impl MediaRequestHandle {
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    #[must_use]
    pub fn cancel_flag(&self) -> &Arc<AtomicBool> {
        &self.cancel
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.wake.as_ref().and_then(Weak::upgrade) {
            worker.notify();
        }
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn try_recv(&self) -> Option<Result<FrameSet, MediaError>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(crossbeam_channel::TryRecvError::Disconnected) => Some(Err(MediaError::Other(
                "media worker disconnected".to_owned(),
            ))),
        }
    }

    /// Blocking receive of the request result.
    pub fn wait(self) -> Result<FrameSet, MediaError> {
        match self.rx.recv() {
            Ok(result) => result,
            Err(_) => Err(MediaError::Other("media worker disconnected".to_owned())),
        }
    }

    /// Returns `None` on timeout (the request remains queued/running until cancelled).
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<FrameSet, MediaError>> {
        match self.rx.recv_timeout(timeout) {
            Ok(result) => Some(result),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => None,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => Some(Err(MediaError::Other(
                "media worker disconnected".to_owned(),
            ))),
        }
    }
}

struct QueuedRequest {
    id: u64,
    cancel: Arc<AtomicBool>,
    request: MediaRequest,
    reply: Sender<Result<FrameSet, MediaError>>,
}

struct ActiveRequest {
    id: u64,
    priority: MediaPriority,
    cancel_on_preempt: bool,
    cancel: Arc<AtomicBool>,
}

struct WorkerQueue {
    pending: VecDeque<QueuedRequest>,
    current: Option<ActiveRequest>,
    closed: bool,
    last_used: u64,
    last_foreground_pts_us: Option<TimeUs>,
}

impl WorkerQueue {
    fn preempt(&mut self, id: u64, priority: MediaPriority, counters: &Counters) {
        self.pending.retain(|old| {
            let cancellable =
                old.request.latest_wins || old.request.priority == MediaPriority::PlaybackPrefetch;
            if old.id >= id || !cancellable || old.request.priority > priority {
                return true;
            }
            old.cancel.store(true, Ordering::Release);
            Counters::inc(&counters.superseded);
            Counters::inc(&counters.cancelled);
            let _ = old.reply.try_send(Err(MediaError::Cancelled(
                "superseded by latest-wins request".to_owned(),
            )));
            false
        });
        if let Some(active) = &self.current
            && active.id < id
            && active.cancel_on_preempt
            && active.priority <= priority
            && !active.cancel.swap(true, Ordering::AcqRel)
        {
            Counters::inc(&counters.superseded);
        }
    }
}

struct StreamWorker {
    queue: Mutex<WorkerQueue>,
    ready: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl StreamWorker {
    fn notify(&self) {
        // Take and drop the lock so a waiter is woken before notifying.
        let _guard = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        self.ready.notify_all();
    }

    fn is_idle(&self) -> bool {
        let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        !queue.closed && queue.current.is_none() && queue.pending.is_empty()
    }

    fn is_closed(&self) -> bool {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closed
    }

    fn close(&self) {
        {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            queue.closed = true;
            for queued in queue.pending.drain(..) {
                queued.cancel.store(true, Ordering::Release);
                let _ = queued
                    .reply
                    .try_send(Err(MediaError::Cancelled("scheduler closed".to_owned())));
            }
            if let Some(active) = queue.current.as_ref() {
                active.cancel.store(true, Ordering::Release);
            }
        }
        self.ready.notify_all();
        if let Some(handle) = self
            .handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }
}

struct SchedulerInner {
    cache: SharedFrameCache,
    config: MediaSchedulerConfig,
    workers: Mutex<rustc_hash::FxHashMap<MediaStreamKey, Arc<StreamWorker>>>,
    shared_rings: Arc<SharedPacketRingCache>,
    hw_limiter: Arc<HwDecodeLimiter>,
    cpu_limiter: Arc<CpuDecodeLimiter>,
    counters: Arc<Counters>,
    next_request_id: AtomicU64,
}

impl Drop for SchedulerInner {
    fn drop(&mut self) {
        let workers: Vec<Arc<StreamWorker>> = {
            let mut map = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
            map.drain().map(|(_, worker)| worker).collect()
        };
        for worker in workers {
            worker.close();
        }
    }
}

/// Unified asynchronous decode scheduler. Cheap to clone (`Arc` inside) and `Send + Sync`.
#[derive(Clone)]
pub struct MediaScheduler {
    inner: Arc<SchedulerInner>,
}

impl Default for MediaScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaScheduler {
    pub fn attach_telemetry(&self, t: Arc<kerframe_core::telemetry::TelemetryStore>) {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .attach_telemetry(t)
    }

    #[must_use]
    pub fn new() -> Self {
        Self::with_config(MediaSchedulerConfig::default())
    }

    #[must_use]
    pub fn with_config(config: MediaSchedulerConfig) -> Self {
        let rings = SharedPacketRingCache::for_hardware(&config.hardware);
        Self::with_config_and_shared_rings(config, Arc::new(rings))
    }

    #[must_use]
    pub fn with_config_and_shared_rings(
        config: MediaSchedulerConfig,
        shared_rings: Arc<SharedPacketRingCache>,
    ) -> Self {
        let hw_limiter = Arc::new(HwDecodeLimiter::from_settings(&config.hardware));
        let cpu_limiter = Arc::new(CpuDecodeLimiter::from_cpus(available_cpus()));
        let mut limits = config.frame_cache;
        let available = if config.shared_packet_rings {
            shared_rings.apply_hardware_limit(&config.hardware)
        } else {
            l2_bytes(&config.hardware)
        };
        let byte_budget = available.max(1);
        if limits.max_bytes == 0 || limits.max_bytes > byte_budget {
            limits.max_bytes = byte_budget;
        }
        Self {
            inner: Arc::new(SchedulerInner {
                cache: Arc::new(Mutex::new(FrameCache::new(limits))),
                config,
                workers: Mutex::new(rustc_hash::FxHashMap::default()),
                shared_rings,
                hw_limiter,
                cpu_limiter,
                counters: Arc::new(Counters::default()),
                next_request_id: AtomicU64::new(1),
            }),
        }
    }

    fn rebuild_with(self, change: impl FnOnce(&mut MediaSchedulerConfig)) -> Self {
        let mut config = self.inner.config.clone();
        change(&mut config);
        let rings = Arc::clone(&self.inner.shared_rings);
        Self::with_config_and_shared_rings(config, rings)
    }

    /// Builds a scheduler configured for `settings.json.hardware`.
    #[must_use]
    pub fn from_hardware(hardware: HardwareSettings) -> Self {
        Self::with_config(MediaSchedulerConfig {
            hardware,
            ..MediaSchedulerConfig::default()
        })
    }

    #[must_use]
    pub fn with_hardware_settings<S: Borrow<HardwareSettings>>(self, hardware: S) -> Self {
        self.rebuild_with(|config| config.hardware = hardware.borrow().clone())
    }

    #[must_use]
    pub fn with_hardware_decode(self, enabled: bool) -> Self {
        self.rebuild_with(|config| config.hardware_decode_enabled = enabled)
    }

    #[must_use]
    pub fn with_project_dir(self, project_dir: impl Into<PathBuf>) -> Self {
        let project_dir = project_dir.into();
        self.rebuild_with(|config| config.project_dir = Some(project_dir))
    }

    #[must_use]
    pub fn with_pts_index_cache_dir(self, dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        self.rebuild_with(|config| config.pts_cache_dir = Some(dir))
    }

    #[must_use]
    pub fn with_frame_cache_config(self, frame_cache: FrameCacheConfig) -> Self {
        self.rebuild_with(|config| config.frame_cache = frame_cache)
    }

    #[must_use]
    pub fn config(&self) -> &MediaSchedulerConfig {
        &self.inner.config
    }

    #[must_use]
    pub fn shared_packet_rings(&self) -> &Arc<SharedPacketRingCache> {
        &self.inner.shared_rings
    }

    /// Reuses an existing process/composition-root shared packet ring cache.
    #[must_use]
    pub fn with_shared_packet_rings(self, shared_rings: Arc<SharedPacketRingCache>) -> Self {
        Self::with_config_and_shared_rings(self.inner.config.clone(), shared_rings)
    }

    /// Independent decoder sessions share the viewport decode budget and optional L2 cache.
    #[must_use]
    pub fn background_engine(&self, engine: MediaEngine, quality: RenderQuality) -> MediaEngine {
        let engine = engine
            .with_hw_decode_limiter(Arc::clone(&self.inner.hw_limiter))
            .with_cpu_decode_limiter(Arc::clone(&self.inner.cpu_limiter));

        if quality == RenderQuality::Preview {
            engine.with_shared_cache(Arc::clone(&self.inner.cache))
        } else {
            engine
        }
    }

    fn cached(&self, request: &MediaRequest) -> Option<FrameSet> {
        if request.mode != MediaDecodeMode::Exact
            || (request.latest_wins && request.priority != MediaPriority::ScrubCurrent)
            || request.offsets.as_slice() != [0]
            || request.stream_index.is_some()
            || request.asset.status != AssetStatus::Online
            || !matches!(request.asset.kind, AssetKind::Video | AssetKind::Image)
        {
            return None;
        }
        let (key, source) = self
            .inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .candidate(&request.asset.id, cache_target(request))?;
        let current =
            asset_path_candidates(&request.asset, self.inner.config.project_dir.as_deref())
                .iter()
                .find_map(|path| fingerprint_file(path))?;
        if current != source {
            return None;
        }
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_file(&key, &source)
            .map(FrameSet::single)
    }

    fn preempt_cached_worker(&self, request: &MediaRequest, id: u64) {
        if !request.latest_wins {
            return;
        }
        let key = request.stream_key();
        let worker = self
            .inner
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned();
        if let Some(worker) = worker {
            let mut queue = worker.queue.lock().unwrap_or_else(PoisonError::into_inner);
            queue.preempt(id, request.priority, &self.inner.counters);
            queue.last_foreground_pts_us = Some(request.target_pts_us);
        }
    }

    fn supersede_duplicate_pending(&self, queue: &mut WorkerQueue, request: &MediaRequest) {
        // Deduplicate identical cancellable pending frame requests: replace the old entry
        // and cancel its waiter so callers observe the newest submission. Independent
        // non-cancellable waiters keep their own queued entry.
        if let Some(existing_index) = queue.pending.iter().position(|old| {
            (old.request.latest_wins || old.request.priority == MediaPriority::PlaybackPrefetch)
                && old.request.target_pts_us == request.target_pts_us
                && old.request.mode == request.mode
                && old.request.offsets == request.offsets
                && old.request.priority == request.priority
        }) && let Some(old) = queue.pending.remove(existing_index)
        {
            old.cancel.store(true, Ordering::Release);
            Counters::inc(&self.inner.counters.superseded);
            Counters::inc(&self.inner.counters.cancelled);
            let _ = old.reply.try_send(Err(MediaError::Cancelled(
                "superseded duplicate".to_owned(),
            )));
        }
    }

    fn evict_stale_prefetch(&self, queue: &mut WorkerQueue, request: &MediaRequest) {
        // A foreground exact frame supersedes pending playback prefetch targets that are
        // already behind it in the current playback direction (for example after decoding
        // lag or during reverse playback). Targets at the current frame are kept and hit
        // the frame cache after the foreground decode.
        if request.priority < MediaPriority::PlaybackCurrent {
            return;
        }
        let cutoff = request.target_pts_us;
        let forward = queue
            .last_foreground_pts_us
            .is_none_or(|previous| cutoff >= previous);
        queue.last_foreground_pts_us = Some(cutoff);
        if request.mode != MediaDecodeMode::Exact {
            return;
        }
        let mut retained = VecDeque::with_capacity(queue.pending.len());
        while let Some(old) = queue.pending.pop_front() {
            let stale = old.request.priority == MediaPriority::PlaybackPrefetch
                && if forward {
                    old.request.target_pts_us < cutoff
                } else {
                    old.request.target_pts_us > cutoff
                };
            if stale {
                old.cancel.store(true, Ordering::Release);
                Counters::inc(&self.inner.counters.superseded);
                Counters::inc(&self.inner.counters.cancelled);
                let _ = old.reply.try_send(Err(MediaError::Cancelled(
                    "stale playback prefetch behind foreground frame".to_owned(),
                )));
            } else {
                retained.push_back(old);
            }
        }
        queue.pending = retained;
    }

    fn enforce_pending_limit(&self, queue: &mut WorkerQueue) {
        while queue.pending.len() > MAX_PENDING_REQUESTS_PER_STREAM {
            let Some(evict_index) = evict_pending_index(&queue.pending) else {
                break;
            };
            if let Some(evicted) = queue.pending.remove(evict_index) {
                evicted.cancel.store(true, Ordering::Release);
                Counters::inc(&self.inner.counters.superseded);
                Counters::inc(&self.inner.counters.cancelled);
                let _ = evicted.reply.try_send(Err(MediaError::Cancelled(
                    "evicted by bounded per-stream queue".to_owned(),
                )));
            }
        }
    }

    /// Submits an asynchronous request and returns a handle for latest-wins/cancellation.
    pub fn submit(&self, request: MediaRequest) -> MediaRequestHandle {
        let id = self.inner.next_request_id.fetch_add(1, Ordering::Relaxed);
        let key = request.stream_key();
        let priority = request.priority;
        let mode = request.mode;
        Counters::inc(&self.inner.counters.submitted);
        Counters::inc(&self.inner.counters.priority_counts[usize::from(priority.rank())]);
        match mode {
            MediaDecodeMode::ScrubKeyframe => Counters::inc(&self.inner.counters.scrub_requests),
            MediaDecodeMode::Exact => Counters::inc(&self.inner.counters.exact_requests),
        }
        if priority <= MediaPriority::PlaybackPrefetch {
            Counters::inc(&self.inner.counters.prefetch_requests);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel_bounded(1);
        if let Some(frames) = self.cached(&request) {
            self.preempt_cached_worker(&request, id);
            Counters::inc(&self.inner.counters.completed);
            let _ = tx.try_send(Ok(frames));
            return MediaRequestHandle {
                id,
                cancel,
                rx,
                wake: None,
            };
        }
        let mut queued = Some(QueuedRequest {
            id,
            cancel: Arc::clone(&cancel),
            request,
            reply: tx,
        });
        loop {
            let worker = match self.worker_for(key.clone()) {
                Ok(worker) => worker,
                Err(message) => {
                    if let Some(queued) = queued.take() {
                        let _ = queued.reply.try_send(Err(MediaError::Other(message)));
                    }
                    return MediaRequestHandle {
                        id,
                        cancel,
                        rx,
                        wake: None,
                    };
                }
            };
            let mut queue = worker.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.closed {
                drop(queue);
                continue;
            }
            let queued = queued
                .take()
                .unwrap_or_else(|| unreachable!("queued request is retained across retries"));
            queue.last_used = id;
            self.supersede_duplicate_pending(&mut queue, &queued.request);
            if queued.request.latest_wins {
                queue.preempt(id, priority, &self.inner.counters);
            }
            self.evict_stale_prefetch(&mut queue, &queued.request);
            queue.pending.push_back(queued);
            self.enforce_pending_limit(&mut queue);
            worker.ready.notify_all();
            return MediaRequestHandle {
                id,
                cancel,
                rx,
                wake: Some(Arc::downgrade(&worker)),
            };
        }
    }

    /// Alias for [`Self::submit`].
    pub fn request(&self, request: MediaRequest) -> MediaRequestHandle {
        self.submit(request)
    }

    /// Submits a borrow-based [`FrameRequest`] with explicit priority/mode.
    pub fn submit_frame_request(
        &self,
        request: &FrameRequest<'_>,
        priority: MediaPriority,
        mode: MediaDecodeMode,
    ) -> MediaRequestHandle {
        self.submit(MediaRequest::from_frame_request(request, priority, mode))
    }

    /// Submits a borrowed exact request at `PlaybackCurrent` priority.
    pub fn request_frame(&self, request: &FrameRequest<'_>) -> MediaRequestHandle {
        self.submit_frame_request(
            request,
            MediaPriority::PlaybackCurrent,
            MediaDecodeMode::Exact,
        )
    }

    /// Submits a borrowed latest-wins scrub request.
    pub fn request_scrub(&self, request: &FrameRequest<'_>) -> MediaRequestHandle {
        self.submit_frame_request(
            request,
            MediaPriority::ScrubCurrent,
            MediaDecodeMode::ScrubKeyframe,
        )
    }

    /// Blocking decode helper (still runs on the stream's worker thread).
    pub fn decode(&self, request: MediaRequest) -> Result<FrameSet, MediaError> {
        self.submit(request).wait()
    }

    /// Blocking exact/scrub decode with an explicit queue priority.
    pub fn decode_frame(
        &self,
        request: &FrameRequest<'_>,
        priority: MediaPriority,
        mode: MediaDecodeMode,
    ) -> Result<FrameSet, MediaError> {
        self.submit_frame_request(request, priority, mode).wait()
    }

    pub fn decode_batch(
        &self,
        requests: &[FrameRequest<'_>],
        priority: MediaPriority,
        mode: MediaDecodeMode,
    ) -> Vec<Result<FrameSet, MediaError>> {
        let mut results = Vec::with_capacity(requests.len());
        for batch in requests.chunks(self.inner.config.max_workers.max(1)) {
            let mut handles = Vec::with_capacity(batch.len());
            for request in batch {
                handles.push(self.submit_frame_request(request, priority, mode));
            }
            results.extend(handles.into_iter().map(MediaRequestHandle::wait));
        }
        results
    }

    /// Fire-and-forget exact prefetch at the requested priority.
    pub fn prefetch(&self, request: MediaRequest) {
        // Speculative hits publish no frames. Foreground reads validate the file identity.
        if request.priority == MediaPriority::PlaybackPrefetch
            && request.mode == MediaDecodeMode::Exact
            && request.stream_index.is_none()
            && request.offsets.as_slice() == [0]
            && self
                .inner
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .candidate(&request.asset.id, cache_target(&request))
                .is_some()
        {
            return;
        }
        let _ = self.submit(request);
    }

    fn worker_for(&self, key: MediaStreamKey) -> Result<Arc<StreamWorker>, String> {
        let mut workers = self
            .inner
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(worker) = workers.get(&key) {
            if !worker.is_closed() {
                return Ok(Arc::clone(worker));
            }
            workers.remove(&key);
        }
        let max_workers = self.inner.config.max_workers.max(1);
        let worker = Arc::new(StreamWorker {
            queue: Mutex::new(WorkerQueue {
                pending: VecDeque::new(),
                current: None,
                closed: false,
                last_used: 0,
                last_foreground_pts_us: None,
            }),
            ready: Condvar::new(),
            handle: Mutex::new(None),
        });
        let config = self.inner.config.clone();
        let shared_rings = Arc::clone(&self.inner.shared_rings);
        let hw_limiter = Arc::clone(&self.inner.hw_limiter);
        let cpu_limiter = Arc::clone(&self.inner.cpu_limiter);
        let counters = Arc::clone(&self.inner.counters);
        let thread_worker = Arc::clone(&worker);
        let cache = Arc::clone(&self.inner.cache);
        let handle = thread::Builder::new()
            .name("kerframe-media-stream".to_owned())
            .spawn(move || {
                worker_loop(
                    &thread_worker,
                    cache,
                    &config,
                    &shared_rings,
                    &hw_limiter,
                    &cpu_limiter,
                    &counters,
                );
            })
            .map_err(|error| format!("failed to spawn media scheduler worker: {error}"))?;
        *worker.handle.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
        let mut victims = Vec::new();
        while workers.len() >= max_workers {
            let victim_key = workers
                .iter()
                .filter(|(_, worker)| worker.is_idle())
                .min_by_key(|(_, worker)| {
                    worker
                        .queue
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .last_used
                })
                .map(|(key, _)| key.clone());
            let Some(victim_key) = victim_key else {
                break;
            };
            if let Some(victim) = workers.remove(&victim_key) {
                victims.push(victim);
            }
        }
        Counters::inc(&self.inner.counters.workers_spawned);
        workers.insert(key, Arc::clone(&worker));
        drop(workers);
        for victim in victims {
            victim.close();
        }
        Ok(worker)
    }

    /// Latest-wins scrub request for one media stream/lane.
    pub fn scrub(&self, request: MediaRequest) -> MediaRequestHandle {
        let mut request = request
            .with_priority(MediaPriority::ScrubCurrent)
            .with_mode(MediaDecodeMode::ScrubKeyframe);
        request.latest_wins = true;
        self.submit(request)
    }

    /// Schedules playback prefetch frames `1..=frames` ahead for visible clips at `playhead_us`
    /// and pre-opens/seeds the next session near cuts in the 0.5–1.5 s look-ahead window.
    ///
    /// Returns the number of background requests queued.
    pub fn prefetch_project(&self, project: &Project, playhead_us: TimeUs, frames: usize) -> usize {
        self.prefetch_impl(project, playhead_us, frames, true, true)
            .0
    }

    fn frame_offset_us(fps: kerframe_core::Rational, step: usize) -> TimeUs {
        let step = i64::try_from(step).unwrap_or(i64::MAX);
        if fps.is_valid() {
            fps.frame_to_us_round(step)
        } else {
            step.saturating_mul(33_333)
        }
    }

    fn prefetch_impl(
        &self,
        project: &Project,
        playhead_us: TimeUs,
        frames: usize,
        include_active: bool,
        include_cut: bool,
    ) -> (usize, usize) {
        let frames = frames.clamp(CUT_LOOKAHEAD_MIN_FRAMES, CUT_LOOKAHEAD_MAX_FRAMES);
        let fps = project.canvas.fps;
        let mut scheduled = 0usize;
        let mut cut_scheduled = 0usize;
        for track in &project.timeline.tracks {
            if track.hidden || track.kind == TrackKind::Audio {
                continue;
            }
            let active_index = track.clips.iter().position(|clip| {
                clip.timeline_start <= playhead_us && playhead_us < clip.timeline_end()
            });
            let active_visual = active_index
                .and_then(|index| track.clips.get(index))
                .filter(|active| {
                    active.enabled && eligible_visual_asset(project, active.asset_id()).is_some()
                });
            if include_active && let Some(active_index) = active_index {
                let active = &track.clips[active_index];
                if active.enabled
                    && let Some(asset) = eligible_visual_asset(project, active.asset_id())
                {
                    let active_local = playhead_us.saturating_sub(active.timeline_start);
                    for step in 1..=frames {
                        let local = active_local.saturating_add(Self::frame_offset_us(fps, step));
                        if local >= active.duration {
                            break;
                        }
                        let Some(source_time) = active.source_time_at(local) else {
                            continue;
                        };
                        self.prefetch(
                            MediaRequest::new(asset.clone(), source_time)
                                .with_lane(Some(track.id.clone()), 0)
                                .with_priority(MediaPriority::PlaybackPrefetch),
                        );
                        scheduled = scheduled.saturating_add(1);
                    }
                }
            }
            if !include_cut {
                continue;
            }
            let upcoming_index = if let Some(active_index) = active_index {
                active_index.saturating_add(1)
            } else {
                track
                    .clips
                    .partition_point(|clip| clip.timeline_start < playhead_us)
            };
            let upcoming = track.clips.iter().skip(upcoming_index).find_map(|clip| {
                if !clip.enabled || clip.timeline_start < playhead_us {
                    return None;
                }
                if clip.timeline_start.saturating_sub(playhead_us) > CUT_LOOKAHEAD_HORIZON_US {
                    return None;
                }
                eligible_visual_asset(project, clip.asset_id()).map(|asset| (clip, asset))
            });
            // A same-asset jump cut shares the active clip's stream worker. Prefetching the
            // next source position would move that worker's cursor away from playback and
            // trigger seek thrash every display refresh; direct source continuation is safe.
            let upcoming = upcoming.filter(|(next, _)| {
                let Some(active) = active_visual else {
                    return true;
                };
                if active.asset_id() != next.asset_id() {
                    return true;
                }
                next.timeline_start >= active.timeline_end()
                    && active.source_time_at(active.duration) == next.source_time_at(0)
            });
            if let Some((next, asset)) = upcoming {
                for step in 0..frames {
                    let local = Self::frame_offset_us(fps, step);
                    if local >= next.duration {
                        break;
                    }
                    let Some(source_time) = next.source_time_at(local) else {
                        continue;
                    };
                    self.prefetch(
                        MediaRequest::new(asset.clone(), source_time)
                            .with_lane(Some(track.id.clone()), 0)
                            .with_priority(MediaPriority::PlaybackPrefetch),
                    );
                    scheduled = scheduled.saturating_add(1);
                    cut_scheduled = cut_scheduled.saturating_add(1);
                    Counters::inc(&self.inner.counters.cut_lookahead_scheduled);
                }
            }
        }
        (scheduled, cut_scheduled)
    }

    /// Cut Lookahead only (upcoming clip prefetch near the 0.5–1.5 s horizon).
    pub fn schedule_cut_lookahead(&self, project: &Project, playhead_us: TimeUs) -> usize {
        let (_, cut) = self.prefetch_impl(project, playhead_us, CUT_LOOKAHEAD_FRAMES, false, true);
        cut
    }

    /// Invalidates all decoders/rings for one asset (source replacement/relink).
    pub fn invalidate_asset(&self, asset_id: &AssetId) {
        self.inner.shared_rings.invalidate_asset(asset_id);
        let removed: Vec<Arc<StreamWorker>> = {
            let mut workers = self
                .inner
                .workers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut removed = Vec::new();
            workers.retain(|key, worker| {
                if &key.asset_id == asset_id {
                    removed.push(Arc::clone(worker));
                    false
                } else {
                    true
                }
            });
            removed
        };
        for worker in removed {
            worker.close();
        }
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_asset(asset_id);
    }

    /// Closes all workers and clears shared readers/caches.
    pub fn clear(&self) {
        let workers: Vec<Arc<StreamWorker>> = {
            let mut workers = self
                .inner
                .workers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            workers.drain().map(|(_, worker)| worker).collect()
        };
        for worker in workers {
            worker.close();
        }
        self.inner.shared_rings.clear();
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    #[must_use]
    pub fn stats(&self) -> MediaSchedulerStats {
        let workers = self
            .inner
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let active_workers = workers.len();
        let counters = &self.inner.counters;
        let ring_stats = self.inner.shared_rings.aggregate_stats();
        let reader_count = self.inner.shared_rings.reader_count();
        MediaSchedulerStats {
            cache: self
                .inner
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stats(),
            coalesced: counters.coalesced.load(Ordering::Relaxed),
            submitted: counters.submitted.load(Ordering::Relaxed),
            completed: counters.completed.load(Ordering::Relaxed),
            cancelled: counters.cancelled.load(Ordering::Relaxed),
            superseded: counters.superseded.load(Ordering::Relaxed),
            scrub_requests: counters.scrub_requests.load(Ordering::Relaxed),
            exact_requests: counters.exact_requests.load(Ordering::Relaxed),
            prefetch_requests: counters.prefetch_requests.load(Ordering::Relaxed),
            workers_spawned: counters.workers_spawned.load(Ordering::Relaxed),
            active_workers,
            cut_lookahead_scheduled: counters.cut_lookahead_scheduled.load(Ordering::Relaxed),
            priority_counts: std::array::from_fn(|index| {
                counters.priority_counts[index].load(Ordering::Relaxed)
            }),
            decode_seeks: counters.decode_seeks.load(Ordering::Relaxed),
            frames_decoded: counters.frames_decoded.load(Ordering::Relaxed),
            frames_skipped: counters.frames_skipped.load(Ordering::Relaxed),
            packet_rings: ring_stats,
            reader_count,
        }
    }

    /// Clears cached decoded frames and returns `(freed_bytes, evicted_entries)`.
    #[must_use]
    pub fn clear_frame_cache(&self) -> (u64, u64) {
        let mut cache = self
            .inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let stats = cache.stats();
        cache.clear();
        (stats.bytes as u64, stats.frames as u64)
    }

    /// Test hook: seeds the scheduler frame cache with a decoded frame.
    #[cfg(test)]
    pub(crate) fn insert_cached_frame_for_test(
        &self,
        key: crate::video::cache::FrameCacheKey,
        frame: crate::contract::VideoFrame,
    ) {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, frame);
    }

    /// Latest-wins scrub helper for a borrowed [`FrameRequest`].
    pub fn decode_scrub(&self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
        self.decode_frame(
            request,
            MediaPriority::ScrubCurrent,
            MediaDecodeMode::ScrubKeyframe,
        )
    }

    /// Synchronous exact frame request matching [`FrameProvider::frames`].
    pub fn frames(&self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
        self.decode_now(request)
    }

    /// Synchronous helper used by code that already holds `&mut MediaScheduler` as a provider.
    pub fn decode_now(&self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
        self.decode_frame(
            request,
            MediaPriority::PlaybackCurrent,
            MediaDecodeMode::Exact,
        )
    }
}

impl FrameProvider for MediaScheduler {
    fn frames_batch(&mut self, requests: &[FrameRequest<'_>]) -> Vec<Result<FrameSet, FrameError>> {
        self.decode_batch(
            requests,
            MediaPriority::PlaybackCurrent,
            MediaDecodeMode::Exact,
        )
        .into_iter()
        .map(|result| result.map_err(FrameError::from))
        .collect()
    }

    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        self.decode_now(request).map_err(FrameError::from)
    }
}

fn cache_target(request: &MediaRequest) -> TimeUs {
    if request.asset.kind == AssetKind::Image {
        0
    } else {
        request.target_pts_us.max(0)
    }
}

fn eligible_visual_asset(project: &Project, asset_id: Option<&AssetId>) -> Option<Asset> {
    let asset = project.assets.get(asset_id?)?;
    if asset.status != AssetStatus::Online
        || !matches!(asset.kind, AssetKind::Video | AssetKind::ImageSequence)
    {
        return None;
    }
    Some(asset.as_ref().clone())
}

fn select_pending_index(pending: &VecDeque<QueuedRequest>) -> Option<usize> {
    pending
        .iter()
        .enumerate()
        .max_by_key(|(_, queued)| (queued.request.priority.rank(), Reverse(queued.id)))
        .map(|(index, _)| index)
}

fn evict_pending_index(pending: &VecDeque<QueuedRequest>) -> Option<usize> {
    pending
        .iter()
        .enumerate()
        .min_by_key(|(_, queued)| (queued.request.priority.rank(), queued.id))
        .map(|(index, _)| index)
}

fn worker_loop(
    worker: &Arc<StreamWorker>,
    cache: SharedFrameCache,
    config: &MediaSchedulerConfig,
    shared_rings: &Arc<SharedPacketRingCache>,
    hw_limiter: &Arc<HwDecodeLimiter>,
    cpu_limiter: &Arc<CpuDecodeLimiter>,
    counters: &Arc<Counters>,
) {
    let mut engine = MediaEngine::new()
        .with_hardware_decode(config.hardware_decode_enabled)
        .with_hardware_settings(&config.hardware)
        .with_shared_cache(cache);
    engine = engine.with_hw_decode_limiter(Arc::clone(hw_limiter));
    engine = engine.with_cpu_decode_limiter(Arc::clone(cpu_limiter));
    if config.shared_packet_rings {
        engine = engine.with_shared_packet_rings(Arc::clone(shared_rings));
    }
    if let Some(dir) = config.project_dir.as_ref() {
        engine = engine.with_project_dir(dir.clone());
    }
    if let Some(dir) = config.pts_cache_dir.as_ref() {
        engine = engine.with_pts_index_cache_dir(dir.clone());
    }
    let mut last_engine_stats = DecodeStats::default();
    loop {
        let queued = {
            let mut queue = worker.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if queue.closed && queue.pending.is_empty() {
                    return;
                }
                if !queue.pending.is_empty() {
                    break;
                }
                queue = worker
                    .ready
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            let best_index = select_pending_index(&queue.pending).unwrap_or(0);
            let queued = queue
                .pending
                .remove(best_index)
                .unwrap_or_else(|| unreachable!("pending queue checked non-empty"));
            queue.current = Some(ActiveRequest {
                id: queued.id,
                priority: queued.request.priority,
                cancel_on_preempt: queued.request.latest_wins
                    || queued.request.priority == MediaPriority::PlaybackPrefetch,
                cancel: Arc::clone(&queued.cancel),
            });
            queued
        };
        if queued.cancel.load(Ordering::Acquire) {
            Counters::inc(&counters.cancelled);
            finish_active(worker);
            let _ = queued
                .reply
                .try_send(Err(MediaError::Cancelled("request cancelled".to_owned())));
            continue;
        }
        let result = decode_request(&mut engine, &queued.request, queued.cancel.as_ref());
        // Update engine decode diagnostics as deltas.
        let engine_stats = engine.decode_stats();
        Counters::add(
            &counters.decode_seeks,
            engine_stats.seeks.saturating_sub(last_engine_stats.seeks),
        );
        Counters::add(
            &counters.frames_decoded,
            engine_stats
                .frames_decoded
                .saturating_sub(last_engine_stats.frames_decoded),
        );
        Counters::add(
            &counters.frames_skipped,
            engine_stats
                .frames_skipped
                .saturating_sub(last_engine_stats.frames_skipped),
        );
        last_engine_stats = engine_stats;
        let superseded = {
            let mut queue = worker.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if let Ok(frames) = &result
                && !queued.cancel.load(Ordering::Acquire)
            {
                complete_matching(&mut queue.pending, &queued.request, frames, counters);
            }
            // The next layer batch can reuse this worker as soon as the reply becomes visible.
            let active = queue.current.take();
            queued.cancel.load(Ordering::Acquire)
                || active.is_none_or(|active| active.id != queued.id)
        };
        if superseded {
            Counters::inc(&counters.cancelled);
            let _ = queued
                .reply
                .try_send(Err(MediaError::Cancelled("request superseded".to_owned())));
        } else {
            Counters::inc(&counters.completed);
            match result {
                Ok(frames) => {
                    let _ = queued.reply.try_send(Ok(frames));
                }
                Err(error) => {
                    let _ = queued.reply.try_send(Err(error));
                }
            }
        }
    }
}

// Keep each waiter independently cancellable. A failed leader leaves its waiters queued.
fn complete_matching(
    pending: &mut VecDeque<QueuedRequest>,
    request: &MediaRequest,
    frames: &FrameSet,
    counters: &Counters,
) {
    if request.mode != MediaDecodeMode::Exact || request.latest_wins {
        return;
    }
    pending.retain(|other| {
        let next = &other.request;
        if next.mode != request.mode
            || next.latest_wins
            || next.target_pts_us != request.target_pts_us
            || next.offsets != request.offsets
            || next.asset != request.asset
            || other.cancel.load(Ordering::Acquire)
        {
            return true;
        }
        let _ = other.reply.try_send(Ok(frames.clone()));
        Counters::inc(&counters.coalesced);
        Counters::inc(&counters.completed);
        false
    });
}

fn finish_active(worker: &StreamWorker) {
    let mut queue = worker.queue.lock().unwrap_or_else(PoisonError::into_inner);
    queue.current = None;
}

fn decode_request(
    engine: &mut MediaEngine,
    request: &MediaRequest,
    cancel: &AtomicBool,
) -> Result<FrameSet, MediaError> {
    match request.mode {
        MediaDecodeMode::Exact => {
            let mut frame_request =
                FrameRequest::with_offsets(&request.asset, request.target_pts_us, request.offsets);
            if let Some(stream_index) = request.stream_index {
                frame_request = frame_request.from_stream(stream_index);
            }
            let frame_request = match request.virtual_track_lane.as_ref() {
                Some(lane) => frame_request.in_lane_slot(lane, request.lane_slot),
                None => frame_request,
            };
            engine.frames_with_cancel(&frame_request, Some(cancel))
        }
        MediaDecodeMode::ScrubKeyframe => {
            let offsets = request.offsets.as_slice();
            let period = request
                .asset
                .metadata
                .fps
                .filter(kerframe_core::Rational::is_valid)
                .map_or(33_333, |fps| fps.frame_to_us_round(1).max(1));
            let mut frames = Vec::with_capacity(offsets.len());
            for &offset in offsets {
                let target = if offset == 0 {
                    request.target_pts_us
                } else {
                    request
                        .target_pts_us
                        .saturating_add(i64::from(offset).saturating_mul(period))
                        .max(0)
                };
                let frame = engine.decode_scrub_frame_cancellable(
                    &request.asset,
                    target,
                    request.stream_index,
                    request.virtual_track_lane.as_ref(),
                    request.lane_slot,
                    Some(cancel),
                )?;
                frames.push(frame);
            }
            Ok(FrameSet { frames })
        }
    }
}

#[cfg(test)]
mod tests;
