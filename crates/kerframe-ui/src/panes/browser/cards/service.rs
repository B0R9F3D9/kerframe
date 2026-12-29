//! Browser card request queue, worker pool and public thumbnail service.

use super::{
    Arc, Asset, AssetId, AssetKind, AssetStatus, AtomicBool, AtomicU64, BrowserCardsInner,
    BrowserFilmstripPrimitive, CardEvent, CardRef, CardSource, CardsState, Condvar, Decoded,
    Details, Duration, Instant, MAX_VISIBLE_QUEUE, Mutex, Ordering, Path, PathBuf, PoisonError,
    Priority, ProjectSnapshot, Request, ThumbnailBatchRequest, ThumbnailCache, TimeUs,
    VISIBLE_DEBOUNCE, directory, zone_target,
};
#[cfg(test)]
use crate::gpu_primitives::TileKey;

pub(crate) const FAST_CACHE_ENTRIES: usize = 64;
pub(crate) const EXACT_CACHE_ENTRIES: usize = 10;
pub(crate) const PREVIEW_CACHE_BUDGET_BYTES: u64 = 48 * 1024 * 1024;
use iced::advanced::image::{Handle, Image, Renderer};
use std::collections::VecDeque;

pub(crate) struct Job {
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) source: CardSource,
    pub(crate) token: u64,
    pub(crate) owner: std::sync::Weak<BrowserCardsInner>,
    pub(crate) run: Box<dyn FnOnce() + Send>,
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
    pub(crate) fn summary(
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
    pub(crate) fn get() -> &'static Self {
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

pub(crate) struct WorkerPool {
    preview: Arc<(Mutex<Option<Job>>, Condvar)>,
    visible: Arc<(Mutex<Vec<Job>>, Condvar)>,
    hover: Arc<(Mutex<Option<Job>>, Condvar)>,
}

impl WorkerPool {
    pub(crate) fn get() -> &'static Self {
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

    pub(crate) fn replace_preview(&self, job: Job) {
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
    pub(crate) inner: Arc<BrowserCardsInner>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewKey {
    pub path: PathBuf,
    pub source: u64,
    pub time: TimeUs,
    pub fast: bool,
    pub max_width: u32,
    pub max_height: u32,
}

#[derive(Clone)]
pub(crate) struct Picture {
    pub(crate) handle: Handle,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Picture {
    pub(crate) fn draw(
        &self,
        renderer: &mut iced::Renderer,
        bounds: iced::Rectangle,
        opacity: f32,
    ) {
        if bounds.width <= 0.0 || bounds.height <= 0.0 || self.width == 0 || self.height == 0 {
            return;
        }
        let scale = (bounds.width / self.width as f32).min(bounds.height / self.height as f32);
        let (width, height) = (self.width as f32 * scale, self.height as f32 * scale);
        renderer.draw_image(
            Image::new(self.handle.clone()).opacity(opacity.clamp(0.0, 1.0)),
            iced::Rectangle {
                x: bounds.center_x() - width / 2.0,
                y: bounds.center_y() - height / 2.0,
                width,
                height,
            },
            bounds,
        );
    }
}

#[derive(Default)]
pub(crate) struct Pictures(pub(crate) VecDeque<(PreviewKey, Picture)>);

impl Pictures {
    pub(crate) fn insert(&mut self, key: PreviewKey, picture: Picture) {
        self.0.retain(|(existing, _)| existing != &key);
        self.0.push_front((key, picture));
        let mut counts = [0usize; 2];
        let mut bytes = 0u64;
        self.0.retain(|(entry_key, entry_picture)| {
            let tier = usize::from(!entry_key.fast);
            counts[tier] = counts[tier].saturating_add(1);
            let limit = if entry_key.fast {
                FAST_CACHE_ENTRIES
            } else {
                EXACT_CACHE_ENTRIES
            };
            let size = 4 * u64::from(entry_picture.width) * u64::from(entry_picture.height);
            let keep = counts[tier] <= limit
                && (bytes.saturating_add(size) <= PREVIEW_CACHE_BUDGET_BYTES || bytes == 0);
            if keep {
                bytes = bytes.saturating_add(size);
            }
            keep
        });
    }

    pub(crate) fn invalidate(&mut self, paths: &[PathBuf]) {
        self.0.retain(|(key, _)| !paths.contains(&key.path));
    }

    #[cfg(test)]
    pub(crate) fn keys(&self) -> Vec<PreviewKey> {
        self.0.iter().map(|(key, _)| key.clone()).collect()
    }
}
