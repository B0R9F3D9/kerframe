//! Background preview renderer with a latest-wins request mailbox, master-clock playback
//! scheduling, stale-frame invalidation and a 3-slot frame queue.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kerframe_core::{ProjectSnapshot, TimeUs};
use kerframe_media::MediaEngine;

use crate::{GpuContext, PreviewOverride, RenderError, RgbaFrame};

/// Number of reusable output texture slots owned by a preview worker.
pub const PREVIEW_RING_SLOTS: usize = 3;
/// Maximum number of completed preview frames retained for the UI queue.
pub const PREVIEW_QUEUE_DEPTH: usize = 3;
/// Default display refresh interval used for look-ahead scheduling.
pub const DEFAULT_VSYNC_INTERVAL: Duration = Duration::from_nanos(16_666_667);
/// Larger clock jumps invalidate queued playback frames as a seek/discontinuity.
const PLAYBACK_DISCONTINUITY_US: u64 = 500_000;

/// Preview resolution divisor selected by the toolbar (`Full | 1/2 | 1/4 | 1/8`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PreviewScale {
    #[default]
    Full,
    Half,
    Quarter,
    Eighth,
}

impl PreviewScale {
    #[must_use]
    pub const fn factor(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::Half => 0.5,
            Self::Quarter => 0.25,
            Self::Eighth => 0.125,
        }
    }

    #[must_use]
    pub fn scaled(self, width: u32, height: u32) -> (u32, u32) {
        let factor = self.factor();
        let scale = |value: u32| ((value as f32 * factor).round() as u32).max(1);
        (scale(width), scale(height))
    }
}

/// Audio-independent master clock consumed by the preview worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSample {
    pub playhead_us: TimeUs,
    pub playing: bool,
}

/// The preview crate does not depend on `kerframe-audio`; the composition root adapts the
/// transport clock through this interface.
pub trait MasterClock: Send + Sync {
    fn snapshot(&self) -> Option<ClockSample>;
}

/// Configuration for a background preview worker.
#[derive(Clone, Default)]
pub struct PreviewRendererConfig {
    pub clock: Option<Arc<dyn MasterClock>>,
    pub vsync_interval: Duration,
}

/// Latest preview request submitted by the UI; newer requests replace older pending ones.
#[derive(Clone, Debug)]
pub struct PreviewRequest {
    pub snapshot: Arc<ProjectSnapshot>,
    pub playhead_us: TimeUs,
    pub preview_scale: PreviewScale,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub preview_override: Option<PreviewOverride>,
}

fn hash_preview_override(hasher: &mut blake3::Hasher, preview_override: Option<&PreviewOverride>) {
    let Some(preview_override) = preview_override else {
        hasher.update(&[0]);
        return;
    };
    hasher.update(&[1]);
    for value in [
        preview_override.clip_id.as_str(),
        preview_override.target_track_id.as_str(),
    ] {
        hasher.update(&(value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }
    hasher.update(&preview_override.source_start.to_le_bytes());
    hasher.update(&preview_override.timeline_start.to_le_bytes());
}

impl PreviewRequest {
    #[must_use]
    pub fn render_dimensions(&self) -> (u32, u32) {
        self.preview_scale
            .scaled(self.viewport_width, self.viewport_height)
    }

    /// Quantizes the playhead to the canonical rounded boundary
    /// `frame_to_us_round(frame) <= playhead`, idempotently, for both rendering and
    /// `root_node_hash`, so 120 Hz redraws reuse one 30 FPS frame.
    #[must_use]
    pub fn render_playhead_us(&self) -> TimeUs {
        let playhead = self.playhead_us.max(0);
        let fps = self.snapshot.project().canvas.fps;
        let frame = fps.us_to_rounded_frame_floor(playhead);
        fps.frame_to_us_round(frame)
    }

    /// Hash of the view (snapshot identity, project revision, output dimensions and preview
    /// scale) without the playhead; two different projects with the same revision never share
    /// cached preview frames.
    #[must_use]
    pub fn view_key(&self) -> [u8; 32] {
        let (width, height) = self.render_dimensions();
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"kerframe-preview-view-v3");
        hasher.update(&self.snapshot.identity().to_le_bytes());
        hasher.update(&self.snapshot.revision().to_le_bytes());
        hasher.update(&width.to_le_bytes());
        hasher.update(&height.to_le_bytes());
        hasher.update(&self.preview_scale.factor().to_bits().to_le_bytes());
        hash_preview_override(&mut hasher, self.preview_override.as_ref());
        *hasher.finalize().as_bytes()
    }

    #[must_use]
    pub fn root_node_hash(&self) -> [u8; 32] {
        let (width, height) = self.render_dimensions();
        let playhead = self.render_playhead_us();
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"kerframe-preview-v3");
        hasher.update(&self.snapshot.identity().to_le_bytes());
        hasher.update(&self.snapshot.revision().to_le_bytes());
        hasher.update(&playhead.to_le_bytes());
        hasher.update(&width.to_le_bytes());
        hasher.update(&height.to_le_bytes());
        hasher.update(&self.preview_scale.factor().to_bits().to_le_bytes());
        hash_preview_override(&mut hasher, self.preview_override.as_ref());
        *hasher.finalize().as_bytes()
    }

    #[must_use]
    pub fn with_playhead(&self, playhead_us: TimeUs) -> Self {
        Self {
            playhead_us,
            ..self.clone()
        }
    }
}

/// Completed preview frame ready for `Primitive::prepare()`.
#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub pts_us: TimeUs,
    pub root_node_hash: [u8; 32],
    pub slot: usize,
    pub image: Arc<RgbaFrame>,
}

impl PreviewFrame {
    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.image.width, self.image.height)
    }
}

struct QueuedFrame {
    frame: Arc<PreviewFrame>,
    view_key: [u8; 32],
    epoch: u64,
}

struct SharedState {
    latest_request: Option<PreviewRequest>,
    has_new_request: bool,
    wake_sequence: u64,
    closed: bool,
    frames: VecDeque<QueuedFrame>,
    rendered: u64,
    last_error: Option<String>,
    current_view_key: Option<[u8; 32]>,
    current_request_hash: Option<[u8; 32]>,
    current_epoch: u64,
    completed_epoch: u64,
    completed_hash: Option<[u8; 32]>,
    error_epoch: u64,
    error_hash: Option<[u8; 32]>,
}

impl SharedState {
    fn new() -> Self {
        Self {
            latest_request: None,
            has_new_request: false,
            wake_sequence: 0,
            closed: false,
            frames: VecDeque::new(),
            rendered: 0,
            last_error: None,
            current_view_key: None,
            current_request_hash: None,
            current_epoch: 0,
            completed_epoch: 0,
            completed_hash: None,
            error_epoch: 0,
            error_hash: None,
        }
    }

    fn bump_epoch(&mut self) {
        self.current_epoch = self.current_epoch.wrapping_add(1);
        if self.current_epoch == 0 {
            self.current_epoch = 1;
        }
        self.completed_epoch = 0;
        self.completed_hash = None;
        self.error_epoch = 0;
        self.error_hash = None;
    }

    fn has_current_frame(&self, epoch: u64, view_key: [u8; 32], hash: [u8; 32]) -> bool {
        self.frames.iter().any(|queued| {
            queued.epoch == epoch
                && queued.view_key == view_key
                && queued.frame.root_node_hash == hash
        })
    }

    fn current_error(&self, epoch: u64, hash: [u8; 32]) -> bool {
        self.error_epoch == epoch && self.error_hash == Some(hash)
    }

    /// Removes every queued frame except an optional exact `(view_key, root_node_hash)` hit,
    /// which becomes the sole frame of the new epoch and completes the request without a
    /// re-render.
    fn begin_epoch(&mut self, view_key: [u8; 32], hash: [u8; 32]) {
        self.bump_epoch();
        let hit = self
            .frames
            .iter()
            .rev()
            .find(|queued| queued.view_key == view_key && queued.frame.root_node_hash == hash)
            .map(|queued| Arc::clone(&queued.frame));
        self.frames.clear();
        if let Some(frame) = hit {
            let epoch = self.current_epoch;
            self.frames.push_back(QueuedFrame {
                frame,
                view_key,
                epoch,
            });
            self.completed_epoch = epoch;
            self.completed_hash = Some(hash);
        }
    }

    fn find_current(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame>> {
        let view_key = self.current_view_key?;
        let epoch = self.current_epoch;
        self.frames
            .iter()
            .enumerate()
            .filter(|(_, queued)| {
                queued.epoch == epoch
                    && queued.view_key == view_key
                    && queued.frame.pts_us <= playhead_us
            })
            .max_by_key(|(index, queued)| (queued.frame.pts_us, *index))
            .map(|(_, queued)| Arc::clone(&queued.frame))
    }
}

/// Runs a caller-supplied preview rendering closure on a worker thread, keeps only the
/// newest queued request, cycles through [`PREVIEW_RING_SLOTS`] slots and publishes up to
/// [`PREVIEW_QUEUE_DEPTH`] frames.
pub struct PreviewRenderer {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    clock: Option<Arc<dyn MasterClock>>,
    vsync_interval: Duration,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

struct WorkerGuard {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    panic_message: Option<String>,
}

impl WorkerGuard {
    fn new(shared: Arc<(Mutex<SharedState>, Condvar)>, shutdown: Arc<AtomicBool>) -> Self {
        Self {
            shared,
            shutdown,
            panic_message: None,
        }
    }

    fn set_panic(&mut self, message: String) {
        self.panic_message = Some(message);
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        let (lock, ready) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let was_closed = state.closed;
        state.closed = true;
        if !was_closed {
            if let Some(message) = self.panic_message.take() {
                state.last_error = Some(message);
                state.error_epoch = state.current_epoch;
                state.error_hash = state.current_request_hash;
            } else if !self.shutdown.load(Ordering::Acquire) && state.last_error.is_none() {
                state.last_error = Some("preview worker stopped unexpectedly".to_owned());
                state.error_epoch = state.current_epoch;
                state.error_hash = state.current_request_hash;
            }
        } else if let Some(message) = self.panic_message.take() {
            state.last_error = Some(message);
            state.error_epoch = state.current_epoch;
            state.error_hash = state.current_request_hash;
        }
        ready.notify_all();
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "preview worker panicked".to_owned()
    }
}

impl PreviewRenderer {
    /// Spawns a preview worker using the paused latest-wins mode without a master clock.
    pub fn spawn<F>(render: F) -> Result<Self, RenderError>
    where
        F: FnMut(&PreviewRequest) -> Result<RgbaFrame, RenderError> + Send + 'static,
    {
        Self::spawn_with_config(render, PreviewRendererConfig::default())
    }

    /// Spawns a preview worker with an optional master clock and vsync interval.
    pub fn spawn_with_config<F>(
        mut render: F,
        config: PreviewRendererConfig,
    ) -> Result<Self, RenderError>
    where
        F: FnMut(&PreviewRequest) -> Result<RgbaFrame, RenderError> + Send + 'static,
    {
        let vsync_interval = if config.vsync_interval.is_zero() {
            DEFAULT_VSYNC_INTERVAL
        } else {
            config.vsync_interval
        };
        let shared = Arc::new((Mutex::new(SharedState::new()), Condvar::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shared = Arc::clone(&shared);
        let worker_shutdown = Arc::clone(&shutdown);
        let clock = config.clock;
        let worker_clock = clock.clone();
        let worker = thread::Builder::new()
            .name("kerframe-preview".to_owned())
            .spawn(move || {
                let mut guard =
                    WorkerGuard::new(Arc::clone(&worker_shared), Arc::clone(&worker_shutdown));
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_worker(
                        &mut render,
                        &worker_shared,
                        worker_clock.as_deref(),
                        vsync_interval,
                        &worker_shutdown,
                    );
                }));
                if let Err(payload) = outcome {
                    guard.set_panic(panic_message(payload.as_ref()));
                    drop(guard);
                    std::panic::resume_unwind(payload);
                }
            })?;
        Ok(Self {
            shared,
            clock,
            vsync_interval,
            shutdown,
            worker: Some(worker),
        })
    }

    /// Spawns the real GPU preview worker backed by the shared [`GpuContext`] compositor and
    /// a persistent [`MediaEngine`] owned by the worker thread.
    pub fn spawn_gpu(
        gpu: Arc<GpuContext>,
        project_dir: Option<PathBuf>,
        config: PreviewRendererConfig,
    ) -> Result<Self, RenderError> {
        let mut engine: Option<MediaEngine> = None;
        Self::spawn_with_config(
            move |request: &PreviewRequest| {
                let engine = engine.get_or_insert_with(|| {
                    let engine = MediaEngine::new();
                    match project_dir.as_ref() {
                        Some(dir) => engine.with_project_dir(dir.clone()),
                        None => engine,
                    }
                });
                let (width, height) = request.render_dimensions();
                gpu.render_rgba8_with_override(
                    request.snapshot.project(),
                    request.playhead_us,
                    engine,
                    width,
                    height,
                    request.preview_override.as_ref(),
                )
            },
            config,
        )
    }

    #[must_use]
    pub fn vsync_interval(&self) -> Duration {
        self.vsync_interval
    }

    /// Replaces the pending request (latest-wins) and wakes the worker. A new `(view_key,
    /// root_node_hash)` starts a new epoch, releases every stale CPU frame and preserves an
    /// exact ready hit so the request completes without a re-render.
    pub fn request(&self, request: PreviewRequest) {
        let view_key = request.view_key();
        let hash = request.root_node_hash();
        let (lock, ready) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let pair_changed =
            state.current_view_key != Some(view_key) || state.current_request_hash != Some(hash);
        if pair_changed {
            state.current_view_key = Some(view_key);
            state.current_request_hash = Some(hash);
            state.begin_epoch(view_key, hash);
            state.latest_request = Some(request);
            state.has_new_request = true;
        } else {
            let present = state.has_current_frame(state.current_epoch, view_key, hash);
            state.latest_request = Some(request);
            state.has_new_request = true;
            state.error_epoch = 0;
            state.error_hash = None;
            if present {
                state.completed_epoch = state.current_epoch;
                state.completed_hash = Some(hash);
            } else {
                state.completed_epoch = 0;
                state.completed_hash = None;
            }
        }
        ready.notify_all();
    }

    /// Explicitly clears the current view and releases all queued CPU frames (empty project or
    /// project switch).
    pub fn clear(&self) {
        let (lock, ready) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.bump_epoch();
        state.frames.clear();
        state.latest_request = None;
        state.has_new_request = false;
        state.current_view_key = None;
        state.current_request_hash = None;
        state.last_error = None;
        state.wake_sequence = state.wake_sequence.wrapping_add(1);
        if state.wake_sequence == 0 {
            state.wake_sequence = 1;
        }
        ready.notify_all();
    }

    /// Wakes the worker so it re-reads the master clock (for example on play/pause).
    pub fn wake(&self) {
        let (lock, ready) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.wake_sequence = state.wake_sequence.wrapping_add(1);
        if state.wake_sequence == 0 {
            state.wake_sequence = 1;
        }
        ready.notify_all();
    }

    /// Returns the latest ready frame of the current epoch with `pts_us <= playhead_us`.
    /// Frames from an older epoch or with a future PTS are never returned.
    #[must_use]
    pub fn frame_for(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame>> {
        let (lock, _) = &*self.shared;
        let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.find_current(playhead_us)
    }

    /// Returns the nearest ready frame with `pts_us <= playhead_us` that belongs to the
    /// current view/epoch. Stale frames from before a seek or scale change are never returned.
    #[must_use]
    pub fn frame_for_current(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame>> {
        self.frame_for(playhead_us)
    }

    /// True once the latest request either produced a current-epoch frame or failed with an
    /// error, and always true after the worker exits (including panic).
    #[must_use]
    pub fn is_current_complete(&self) -> bool {
        let (lock, _) = &*self.shared;
        let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return true;
        }
        let Some(hash) = state.current_request_hash else {
            return true;
        };
        let epoch = state.current_epoch;
        state.has_current_frame(epoch, state.current_view_key.unwrap_or([0; 32]), hash)
            || (state.completed_epoch == epoch && state.completed_hash == Some(hash))
            || (state.error_epoch == epoch && state.error_hash == Some(hash))
    }

    /// Error for the current request epoch, if its render failed or the worker stopped.
    #[must_use]
    pub fn current_error(&self) -> Option<String> {
        let (lock, _) = &*self.shared;
        let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return state.last_error.clone();
        }
        let hash = state.current_request_hash?;
        let epoch = state.current_epoch;
        (state.error_epoch == epoch && state.error_hash == Some(hash))
            .then(|| state.last_error.clone())
            .flatten()
    }

    #[must_use]
    pub fn current_view_key(&self) -> Option<[u8; 32]> {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current_view_key
    }

    #[must_use]
    pub fn rendered_count(&self) -> u64 {
        let (lock, _) = &*self.shared;
        lock.lock().unwrap_or_else(PoisonError::into_inner).rendered
    }

    /// Blocks until at least `count` frames have been rendered, the worker closes, or
    /// `timeout` expires.
    pub fn wait_rendered(&self, count: u64, timeout: Duration) -> Option<Arc<PreviewFrame>> {
        let deadline = Instant::now().checked_add(timeout)?;
        let (lock, ready) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while state.rendered < count {
            if state.closed {
                return None;
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            let (next, _) = ready
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
        }
        state.frames.back().map(|queued| Arc::clone(&queued.frame))
    }

    /// Waits until the current epoch contains a frame matching `request`'s root hash, or the
    /// request fails/closes/times out.
    pub fn wait_for_request(
        &self,
        request: &PreviewRequest,
        timeout: Duration,
    ) -> Option<Arc<PreviewFrame>> {
        let deadline = Instant::now().checked_add(timeout)?;
        let view_key = request.view_key();
        let hash = request.root_node_hash();
        let (lock, ready) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let epoch = state.current_epoch;
            if state.current_request_hash == Some(hash)
                && state.current_view_key == Some(view_key)
                && let Some(queued) = state.frames.iter().rev().find(|queued| {
                    queued.epoch == epoch
                        && queued.view_key == view_key
                        && queued.frame.root_node_hash == hash
                })
            {
                return Some(Arc::clone(&queued.frame));
            }
            if state.current_request_hash == Some(hash)
                && state.current_view_key == Some(view_key)
                && state.error_epoch == epoch
                && state.error_hash == Some(hash)
            {
                return None;
            }
            if state.closed {
                return None;
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            let (next, _) = ready
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
        }
    }

    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_error
            .clone()
    }
}

impl Drop for PreviewRenderer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        {
            let (lock, ready) = &*self.shared;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            ready.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        // Keep the clock handle alive until the worker has joined.
        drop(self.clock.take());
    }
}

fn wait_worker(
    shared: &(Mutex<SharedState>, Condvar),
    shutdown: &AtomicBool,
    timeout: Option<Duration>,
    observed_wake: &mut u64,
) {
    let (lock, ready) = shared;
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let deadline = timeout.and_then(|duration| Instant::now().checked_add(duration));
    loop {
        if shutdown.load(Ordering::Acquire) || state.closed {
            *observed_wake = state.wake_sequence;
            return;
        }
        if state.has_new_request || state.wake_sequence != *observed_wake {
            *observed_wake = state.wake_sequence;
            return;
        }
        match timeout {
            None => {
                state = ready.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
            Some(duration) => {
                if duration.is_zero() {
                    *observed_wake = state.wake_sequence;
                    return;
                }
                let remaining = match deadline {
                    Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                    None => duration,
                };
                if remaining.is_zero() {
                    *observed_wake = state.wake_sequence;
                    return;
                }
                let (next, result) = ready
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(PoisonError::into_inner);
                state = next;
                if result.timed_out() {
                    *observed_wake = state.wake_sequence;
                    return;
                }
            }
        }
    }
}

struct ActiveRequest {
    request: PreviewRequest,
    view_key: [u8; 32],
    epoch: u64,
}

fn active_request(shared: &(Mutex<SharedState>, Condvar)) -> Option<ActiveRequest> {
    let (lock, _) = shared;
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.closed {
        return None;
    }
    state.has_new_request = false;
    let request = state.latest_request.clone()?;
    let view_key = state.current_view_key?;
    Some(ActiveRequest {
        request,
        view_key,
        epoch: state.current_epoch,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RenderOutcome {
    Cached,
    Published,
    Failed,
    Stale,
}

fn render_and_publish<F>(
    render: &mut F,
    shared: &(Mutex<SharedState>, Condvar),
    shutdown: &AtomicBool,
    request: PreviewRequest,
    view_key: [u8; 32],
    epoch: u64,
    hash: [u8; 32],
    next_slot: &mut usize,
) -> RenderOutcome
where
    F: FnMut(&PreviewRequest) -> Result<RgbaFrame, RenderError>,
{
    {
        let state = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed || state.current_epoch != epoch || state.current_view_key != Some(view_key)
        {
            return RenderOutcome::Stale;
        }
        if state.has_current_frame(epoch, view_key, hash) {
            return RenderOutcome::Cached;
        }
        // A bad frame must not stall later PTS or retry on every display refresh.
        if state.current_error(epoch, hash) {
            return RenderOutcome::Failed;
        }
    }
    let outcome = render(&request);
    match outcome {
        Ok(image) => {
            let frame = Arc::new(PreviewFrame {
                pts_us: request.playhead_us,
                root_node_hash: hash,
                slot: *next_slot,
                image: Arc::new(image),
            });
            let (lock, ready) = shared;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if shutdown.load(Ordering::Acquire)
                || state.closed
                || state.current_epoch != epoch
                || state.current_view_key != Some(view_key)
            {
                return RenderOutcome::Stale;
            }
            if state.frames.len() >= PREVIEW_QUEUE_DEPTH {
                state.frames.pop_front();
            }
            state.frames.push_back(QueuedFrame {
                frame,
                view_key,
                epoch,
            });
            state.rendered = state.rendered.saturating_add(1);
            state.last_error = None;
            state.completed_epoch = epoch;
            state.completed_hash = Some(hash);
            state.error_epoch = 0;
            state.error_hash = None;
            *next_slot = (*next_slot + 1) % PREVIEW_RING_SLOTS;
            ready.notify_all();
            RenderOutcome::Published
        }
        Err(error) => {
            let message = error.to_string();
            let (lock, ready) = shared;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if shutdown.load(Ordering::Acquire)
                || state.closed
                || state.current_epoch != epoch
                || state.current_view_key != Some(view_key)
            {
                return RenderOutcome::Stale;
            }
            tracing::warn!(%error, "preview frame render failed");
            state.last_error = Some(message);
            state.error_epoch = epoch;
            state.error_hash = Some(hash);
            state.completed_epoch = 0;
            state.completed_hash = None;
            ready.notify_all();
            RenderOutcome::Failed
        }
    }
}

fn run_worker<F>(
    render: &mut F,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    clock: Option<&dyn MasterClock>,
    vsync_interval: Duration,
    shutdown: &AtomicBool,
) where
    F: FnMut(&PreviewRequest) -> Result<RgbaFrame, RenderError>,
{
    let vsync_us =
        TimeUs::try_from(vsync_interval.as_nanos().div_ceil(1_000)).unwrap_or(TimeUs::MAX / 2);
    let vsync_us = vsync_us.max(1);
    let mut next_slot = 0usize;
    let mut last_clock_playhead: Option<TimeUs> = None;
    let mut observed_wake = 0u64;

    while !shutdown.load(Ordering::Acquire) {
        let cycle = Instant::now();
        let active = active_request(shared);
        let sample = clock.and_then(MasterClock::snapshot).filter(|s| s.playing);
        let Some(mut active) = active else {
            last_clock_playhead = None;
            wait_worker(shared, shutdown, None, &mut observed_wake);
            continue;
        };
        let playing_at = sample.map(|s| s.playhead_us.max(0));
        let playhead = playing_at.unwrap_or(active.request.playhead_us);
        let current = active.request.with_playhead(playhead);
        let current = current.with_playhead(current.render_playhead_us());
        let hash = current.root_node_hash();
        if let (Some(previous), Some(now)) = (last_clock_playhead, playing_at)
            && now.abs_diff(previous) > PLAYBACK_DISCONTINUITY_US
        {
            let mut state = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            // A seek or clear during the clock read takes precedence over this sample.
            if state.current_epoch != active.epoch || state.has_new_request {
                continue;
            }
            state.begin_epoch(active.view_key, hash);
            active.epoch = state.current_epoch;
        }
        last_clock_playhead = playing_at;
        let mut submit = |request, key| {
            render_and_publish(
                render,
                shared,
                shutdown,
                request,
                active.view_key,
                active.epoch,
                key,
                &mut next_slot,
            )
        };
        let result = submit(current, hash);
        if result == RenderOutcome::Stale {
            continue;
        }
        if playing_at.is_some() && result != RenderOutcome::Failed {
            // Use the same clock sample for both frames even if rendering N took a full vsync.
            let ahead = active
                .request
                .with_playhead(playhead.saturating_add(vsync_us));
            let ahead = ahead.with_playhead(ahead.render_playhead_us());
            let ahead_hash = ahead.root_node_hash();
            if ahead_hash != hash && submit(ahead, ahead_hash) == RenderOutcome::Stale {
                continue;
            }
        }
        drop(active);
        let timeout = playing_at.map(|_| vsync_interval.saturating_sub(cycle.elapsed()));
        wait_worker(shared, shutdown, timeout, &mut observed_wake);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use kerframe_core::{
        CanvasSettings, Clip, ClipId, Project, ProjectSnapshot, Rational, TextClipData, Track,
        TrackId, TrackKind,
    };

    use super::{
        ClockSample, MasterClock, PREVIEW_QUEUE_DEPTH, PREVIEW_RING_SLOTS, PreviewRenderer,
        PreviewRendererConfig, PreviewRequest, PreviewScale,
    };
    use crate::{GpuContext, PreviewOverride, RenderError, RgbaFrame};

    fn project_with_canvas(width: u32, height: u32) -> Project {
        Project::new(CanvasSettings {
            width,
            height,
            ..CanvasSettings::default()
        })
    }

    fn snapshot(project: Project) -> Arc<ProjectSnapshot> {
        Arc::new(ProjectSnapshot::new(1, project))
    }

    fn request(
        snapshot: &Arc<ProjectSnapshot>,
        playhead_us: i64,
        preview_scale: PreviewScale,
    ) -> PreviewRequest {
        PreviewRequest {
            snapshot: Arc::clone(snapshot),
            playhead_us,
            preview_scale,
            viewport_width: 16,
            viewport_height: 16,
            preview_override: None,
        }
    }

    fn raster(request: &PreviewRequest) -> Result<RgbaFrame, RenderError> {
        let (width, height) = request.render_dimensions();
        Ok(RgbaFrame {
            width,
            height,
            data: vec![0; (width * height * 4) as usize],
        })
    }

    #[test]
    fn preview_override_changes_view_and_frame_hash_without_touching_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let snapshot = snapshot(project_with_canvas(16, 16));
        let base = request(&snapshot, 0, PreviewScale::Full);
        let moved_override = PreviewOverride {
            clip_id: ClipId::from("c1"),
            source_start: 0,
            target_track_id: TrackId::from("t2"),
            timeline_start: 100_000,
        };
        let mut moved = base.clone();
        moved.preview_override = Some(moved_override.clone());
        let mut moved_further = base.clone();
        moved_further.preview_override = Some(PreviewOverride {
            timeline_start: 200_000,
            ..moved_override.clone()
        });
        assert_ne!(base.view_key(), moved.view_key());
        assert_ne!(base.root_node_hash(), moved.root_node_hash());
        assert_ne!(moved.view_key(), moved_further.view_key());
        assert_ne!(moved.root_node_hash(), moved_further.root_node_hash());
        assert_eq!(
            moved.with_playhead(500_000).preview_override,
            Some(moved_override)
        );
        assert_eq!(snapshot.revision(), 1);
        assert!(snapshot.project().timeline.tracks.is_empty());
        Ok(())
    }

    #[test]
    fn real_gpu_preview_applies_override_without_mutating_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(gpu) = GpuContext::new() else {
            return Ok(());
        };
        let mut project = project_with_canvas(64, 36);
        let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            TextClipData::plain("preview"),
            0,
            1_000_000,
        )));
        project.timeline.tracks.push(Arc::new(track));
        let snapshot = Arc::new(ProjectSnapshot::new(1, project));
        let renderer = PreviewRenderer::spawn_gpu(
            Arc::new(gpu),
            None,
            PreviewRendererConfig {
                clock: None,
                vsync_interval: Duration::from_millis(16),
            },
        )?;
        let base = PreviewRequest {
            snapshot: Arc::clone(&snapshot),
            playhead_us: 0,
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
        };
        renderer.request(base.clone());
        let base_frame = renderer
            .wait_for_request(&base, Duration::from_secs(5))
            .ok_or("base GPU preview frame")?;
        assert!(
            base_frame
                .image
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] == 255)
        );

        let moved = PreviewRequest {
            snapshot: Arc::clone(&snapshot),
            preview_override: Some(PreviewOverride {
                clip_id: ClipId::from("title"),
                source_start: 0,
                target_track_id: TrackId::from("text"),
                timeline_start: 1_000_000,
            }),
            ..base
        };
        renderer.request(moved.clone());
        let moved_frame = renderer
            .wait_for_request(&moved, Duration::from_secs(5))
            .ok_or("overridden GPU preview frame")?;
        assert_ne!(moved_frame.root_node_hash, base_frame.root_node_hash);
        assert!(
            moved_frame
                .image
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 0),
            "moved-away clip must disappear from the transient preview"
        );
        let original = snapshot
            .project()
            .find_clip(&ClipId::from("title"))
            .ok_or("original clip")?
            .2;
        assert_eq!(original.timeline_start, 0);
        assert_eq!(snapshot.revision(), 1);
        Ok(())
    }

    struct TestClock {
        state: Mutex<ClockSample>,
        changed: Condvar,
    }

    impl TestClock {
        fn new(playhead_us: i64, playing: bool) -> Self {
            Self {
                state: Mutex::new(ClockSample {
                    playhead_us,
                    playing,
                }),
                changed: Condvar::new(),
            }
        }

        fn set(&self, playhead_us: i64, playing: bool) {
            if let Ok(mut state) = self.state.lock() {
                *state = ClockSample {
                    playhead_us,
                    playing,
                };
                self.changed.notify_all();
            }
        }
    }

    impl MasterClock for TestClock {
        fn snapshot(&self) -> Option<ClockSample> {
            self.state.lock().ok().map(|state| *state)
        }
    }

    struct GateClockState {
        sample: ClockSample,
        calls: usize,
        gated_calls: Vec<usize>,
        entered: Option<usize>,
        released: Vec<usize>,
    }

    struct GateClock {
        state: Mutex<GateClockState>,
        changed: Condvar,
    }

    impl GateClock {
        fn new(sample: ClockSample, gated_calls: &[usize]) -> Self {
            Self {
                state: Mutex::new(GateClockState {
                    sample,
                    calls: 0,
                    gated_calls: gated_calls.to_vec(),
                    entered: None,
                    released: Vec::new(),
                }),
                changed: Condvar::new(),
            }
        }

        fn wait_entered(&self, call: usize, timeout: Duration) -> bool {
            let Some(deadline) = std::time::Instant::now().checked_add(timeout) else {
                return false;
            };
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                if state.entered == Some(call) {
                    return true;
                }
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                state = self
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
        }

        fn release(&self, call: usize) {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.released.push(call);
            self.changed.notify_all();
        }
    }

    impl MasterClock for GateClock {
        fn snapshot(&self) -> Option<ClockSample> {
            let mut state = self.state.lock().ok()?;
            state.calls += 1;
            let call = state.calls;
            if state.gated_calls.contains(&call) {
                state.entered = Some(call);
                self.changed.notify_all();
                while !state.released.contains(&call) {
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                if state.entered == Some(call) {
                    state.entered = None;
                }
            }
            Some(state.sample)
        }
    }

    #[test]
    fn preview_scale_rounds_viewport_and_never_produces_zero() {
        assert_eq!(PreviewScale::Full.scaled(1920, 1080), (1920, 1080));
        assert_eq!(PreviewScale::Half.scaled(1920, 1080), (960, 540));
        assert_eq!(PreviewScale::Quarter.scaled(1, 1), (1, 1));
        assert_eq!(PreviewScale::Eighth.scaled(1920, 1080), (240, 135));
        assert_eq!(PREVIEW_RING_SLOTS, 3);
        assert_eq!(PREVIEW_QUEUE_DEPTH, 3);
    }

    #[test]
    fn latest_wins_and_slot_ring_cycles_in_worker() -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let renderer = PreviewRenderer::spawn(raster)?;
        let mut seen = std::collections::BTreeSet::new();
        for (index, playhead_us) in [0_i64, 40_000, 80_000].into_iter().enumerate() {
            renderer.request(request(&project, playhead_us, PreviewScale::Half));
            let Some(frame) =
                renderer.wait_rendered(u64::try_from(index)? + 1, Duration::from_secs(2))
            else {
                return Err("preview worker did not publish a frame".into());
            };
            assert_eq!(frame.dimensions(), (8, 8));
            seen.insert(frame.slot);
        }
        assert_eq!(seen, std::collections::BTreeSet::from([0, 1, 2]));
        assert_eq!(PREVIEW_RING_SLOTS, 3);
        assert!(renderer.frame_for(100_000).is_some());
        Ok(())
    }

    #[test]
    fn frame_for_prefers_latest_pts_not_latest_completion_after_reverse_scrub()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let renderer = PreviewRenderer::spawn(raster)?;
        renderer.request(request(&project, 1_000_000, PreviewScale::Full));
        assert!(renderer.wait_rendered(1, Duration::from_secs(2)).is_some());
        renderer.request(request(&project, 500_000, PreviewScale::Full));
        let last = renderer
            .wait_rendered(2, Duration::from_secs(2))
            .ok_or("second frame")?;
        assert_eq!(last.pts_us, 500_000);
        let chosen = renderer.frame_for(1_500_000).ok_or("frame for 1.5s")?;
        assert_eq!(
            chosen.pts_us, 500_000,
            "old epoch frame must be released and never returned"
        );
        let before = renderer.frame_for(750_000).ok_or("frame for 0.75s")?;
        assert_eq!(before.pts_us, 500_000);
        assert!(
            renderer.frame_for(100_000).is_none(),
            "public frame_for must not return a future PTS"
        );
        let hash =
            |playhead_us| request(&project, playhead_us, PreviewScale::Full).root_node_hash();
        assert_eq!(hash(0), hash(10_000));
        assert_ne!(hash(0), hash(40_000));
        Ok(())
    }

    #[test]
    fn worker_renders_quantized_playhead_matching_root_node_hash()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let render_seen = Arc::clone(&seen);
        let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
            render_seen
                .lock()
                .map_err(|_| RenderError::Validation("seen lock poisoned".to_owned()))?
                .push(request.playhead_us);
            raster(request)
        })?;
        let request = request(&project, 40_000, PreviewScale::Full);
        let expected_playhead = request.render_playhead_us();
        let expected_hash = request.root_node_hash();
        let expected_at_quantized = request.with_playhead(expected_playhead).root_node_hash();
        assert_eq!(expected_hash, expected_at_quantized);
        assert_eq!(expected_playhead, 33_333);
        let boundary_request = request.with_playhead(33_333);
        assert_eq!(boundary_request.render_playhead_us(), 33_333);
        renderer.request(request);
        let frame = renderer
            .wait_rendered(1, Duration::from_secs(2))
            .ok_or("quantized frame")?;
        assert_eq!(frame.pts_us, expected_playhead);
        assert_eq!(frame.root_node_hash, expected_hash);
        assert_eq!(
            seen.lock().map_err(|_| "seen lock poisoned")?.as_slice(),
            &[expected_playhead]
        );
        Ok(())
    }

    #[test]
    fn render_playhead_is_idempotent_on_rounded_frame_boundaries()
    -> Result<(), Box<dyn std::error::Error>> {
        for fps in [Rational::new(30, 1), Rational::new(30_000, 1_001)] {
            let mut project = project_with_canvas(16, 16);
            project.canvas.fps = fps;
            let project = snapshot(project);
            for frame_index in 0..120 {
                let boundary = fps.frame_to_us_round(frame_index);
                let request = request(&project, boundary, PreviewScale::Full);
                assert_eq!(
                    request.render_playhead_us(),
                    boundary,
                    "fps={fps:?} frame={frame_index}"
                );
            }
        }
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let request = request(&project, 40_000, PreviewScale::Full);
        assert_eq!(request.render_playhead_us(), 33_333);
        Ok(())
    }

    #[test]
    fn paused_requests_are_latest_wins_deduplicated_and_never_return_stale_frames()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let renders = Arc::new(Mutex::new(Vec::new()));
        let render_log = Arc::clone(&renders);
        let started = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let started_worker = Arc::clone(&started);
        let release_worker = Arc::clone(&release);
        let blocker = Arc::new(AtomicBool::new(true));
        let blocker_worker = Arc::clone(&blocker);
        let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
            if let Ok(mut log) = render_log.lock() {
                log.push(request.playhead_us);
            }
            if blocker_worker.load(Ordering::Acquire) {
                let (lock, ready) = &*started_worker;
                if let Ok(mut state) = lock.lock() {
                    *state = true;
                    ready.notify_all();
                }
                let (lock, ready) = &*release_worker;
                if let Ok(mut state) = lock.lock() {
                    while !*state {
                        state = ready
                            .wait(state)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                }
            }
            raster(request)
        })?;
        let first = request(&project, 1_000_000, PreviewScale::Full);
        let second = request(&project, 500_000, PreviewScale::Full);
        renderer.request(first);
        {
            let (lock, ready) = &*started;
            let mut state = lock.lock().map_err(|_| "started lock poisoned")?;
            while !*state {
                state = ready
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
        renderer.request(second.clone());
        // The first render finishes after a newer request arrived; it must be discarded.
        {
            let (lock, ready) = &*release;
            let mut state = lock.lock().map_err(|_| "release lock poisoned")?;
            *state = true;
            ready.notify_all();
        }
        let selected = renderer
            .wait_for_request(&second, Duration::from_secs(2))
            .ok_or("second request frame")?;
        assert_eq!(selected.pts_us, 500_000);
        assert_eq!(
            renderer
                .frame_for_current(750_000)
                .ok_or("current frame")?
                .pts_us,
            500_000
        );
        assert!(
            renderer.frame_for_current(1_500_000).is_some(),
            "the current 500ms frame remains selected until the next request"
        );
        blocker.store(false, Ordering::Release);
        let before = renderer.rendered_count();
        let log_before = renders.lock().map_err(|_| "renders lock poisoned")?.len();
        for _ in 0..8 {
            renderer.request(second.clone());
        }
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(renderer.rendered_count(), before);
        assert_eq!(
            renders.lock().map_err(|_| "renders lock poisoned")?.len(),
            log_before
        );

        // Seeking forward bumps the epoch; old queued frames are never shown as current.
        let third = request(&project, 1_000_000, PreviewScale::Full);
        renderer.request(third.clone());
        assert!(
            renderer
                .frame_for_current(1_500_000)
                .is_none_or(|frame| frame.pts_us == 1_000_000)
        );
        let selected_third = renderer
            .wait_for_request(&third, Duration::from_secs(2))
            .ok_or("third request frame")?;
        assert_eq!(selected_third.pts_us, 1_000_000);
        assert_eq!(
            renderer
                .frame_for_current(1_500_000)
                .ok_or("third current frame")?
                .pts_us,
            1_000_000
        );
        Ok(())
    }

    #[test]
    fn scale_change_invalidates_old_frames_and_keeps_requested_dimensions()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = snapshot(project_with_canvas(16, 16));
        let renderer = PreviewRenderer::spawn(raster)?;
        let full = request(&project, 0, PreviewScale::Full);
        renderer.request(full.clone());
        let full_frame = renderer
            .wait_for_request(&full, Duration::from_secs(2))
            .ok_or("full frame")?;
        assert_eq!(full_frame.dimensions(), (16, 16));
        assert_eq!(
            renderer
                .frame_for_current(0)
                .map(|frame| frame.dimensions()),
            Some((16, 16))
        );

        for (scale, expected) in [
            (PreviewScale::Half, (8, 8)),
            (PreviewScale::Quarter, (4, 4)),
            (PreviewScale::Eighth, (2, 2)),
        ] {
            let changed = request(&project, 0, scale);
            renderer.request(changed.clone());
            assert!(
                renderer
                    .frame_for_current(0)
                    .is_none_or(|frame| frame.dimensions() == expected),
                "old scale frame must not be shown after switching to {scale:?}"
            );
            let frame = renderer
                .wait_for_request(&changed, Duration::from_secs(2))
                .ok_or("scaled frame")?;
            assert_eq!(frame.dimensions(), expected);
            assert_eq!(
                renderer
                    .frame_for_current(0)
                    .map(|frame| frame.dimensions()),
                Some(expected)
            );
        }
        Ok(())
    }

    #[test]
    fn master_clock_schedules_ahead_keeps_30fps_dedup_and_pauses_latest_wins()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let clock = Arc::new(TestClock::new(0, true));
        let seen = Arc::new(Mutex::new(VecDeque::new()));
        let seen_worker = Arc::clone(&seen);
        let clock_handle = Arc::clone(&clock);
        let clock_trait: Arc<dyn MasterClock> = clock_handle;
        let renderer = PreviewRenderer::spawn_with_config(
            move |request: &PreviewRequest| {
                if let Ok(mut log) = seen_worker.lock() {
                    log.push_back(request.playhead_us);
                }
                raster(request)
            },
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_millis(5),
            },
        )?;
        let initial = request(&project, 0, PreviewScale::Full);
        renderer.request(initial);
        let first = renderer
            .wait_rendered(1, Duration::from_secs(2))
            .ok_or("initial playback frame")?;
        assert_eq!(first.pts_us, 0);
        let initial_count = renderer.rendered_count();
        std::thread::sleep(Duration::from_millis(35));
        assert_eq!(
            renderer.rendered_count(),
            initial_count,
            "a 30 FPS frame must not be re-rendered on every wake-up"
        );

        clock.set(40_000, true);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = renderer.frame_for_current(40_000)
                && frame.pts_us == 33_333
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("worker did not render the next 30 FPS frame ahead of time".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        {
            let log = seen.lock().map_err(|_| "seen lock poisoned")?;
            assert!(log.contains(&0));
            assert!(
                log.contains(&33_333),
                "next-vsync look-ahead must render 33.3ms: {log:?}"
            );
            assert!(!log.contains(&66_667), "unexpected render beyond one vsync");
        }
        clock.set(70_000, true);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = renderer.frame_for_current(70_000)
                && frame.pts_us == 66_667
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                let log = seen.lock().map(|log| log.clone()).unwrap_or_default();
                return Err(
                    format!("worker did not render 66.6ms ahead of 70ms: seen={log:?}").into(),
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let before_paused = renderer.rendered_count();
        std::thread::sleep(Duration::from_millis(25));
        assert!(renderer.rendered_count() >= before_paused);
        assert!(renderer.frame_for_current(40_000).is_some());

        clock.set(33_333, false);
        let paused = request(&project, 33_333, PreviewScale::Full);
        renderer.request(paused.clone());
        let paused_frame = renderer
            .wait_for_request(&paused, Duration::from_secs(2))
            .ok_or("paused exact frame")?;
        assert_eq!(paused_frame.pts_us, 33_333);
        let paused_count = renderer.rendered_count();
        for _ in 0..4 {
            renderer.request(paused.clone());
        }
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(renderer.rendered_count(), paused_count);
        assert_eq!(
            renderer
                .frame_for_current(33_333)
                .ok_or("paused frame")?
                .pts_us,
            33_333
        );
        Ok(())
    }

    #[test]
    fn worker_wakes_for_request_submitted_between_take_and_wait()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let clock = Arc::new(GateClock::new(
            ClockSample {
                playhead_us: 0,
                playing: false,
            },
            &[1],
        ));
        let clock_handle = Arc::clone(&clock);
        let clock_trait: Arc<dyn MasterClock> = clock_handle;
        let renderer = PreviewRenderer::spawn_with_config(
            raster,
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_millis(5),
            },
        )?;
        assert!(
            clock.wait_entered(1, Duration::from_secs(2)),
            "worker did not reach the master clock snapshot"
        );
        let first = request(&project, 0, PreviewScale::Full);
        renderer.request(first.clone());
        clock.release(1);
        let frame = renderer
            .wait_for_request(&first, Duration::from_secs(2))
            .ok_or("request submitted before wait_worker was lost")?;
        assert_eq!(frame.pts_us, 0);
        Ok(())
    }

    struct CountingClock {
        sample: Mutex<ClockSample>,
        calls: AtomicUsize,
    }

    impl MasterClock for CountingClock {
        fn snapshot(&self) -> Option<ClockSample> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            self.sample.lock().ok().map(|sample| *sample)
        }
    }

    #[test]
    fn paused_worker_sleeps_without_vsync_polling_but_honors_wake()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = snapshot(project_with_canvas(16, 16));
        let clock = Arc::new(CountingClock {
            sample: Mutex::new(ClockSample {
                playhead_us: 0,
                playing: false,
            }),
            calls: AtomicUsize::new(0),
        });
        let clock_handle = Arc::clone(&clock);
        let clock_trait: Arc<dyn MasterClock> = clock_handle;
        let renderer = PreviewRenderer::spawn_with_config(
            raster,
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_millis(5),
            },
        )?;
        let paused = request(&project, 0, PreviewScale::Full);
        renderer.request(paused.clone());
        assert!(
            renderer
                .wait_for_request(&paused, Duration::from_secs(2))
                .is_some()
        );
        let calls = clock.calls.load(Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(
            clock.calls.load(Ordering::Acquire),
            calls,
            "paused worker must not wake on the playback vsync interval"
        );
        renderer.wake();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while clock.calls.load(Ordering::Acquire) <= calls {
            if std::time::Instant::now() >= deadline {
                return Err("wake did not reach the paused worker".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    #[test]
    fn seek_same_view_request_taken_before_epoch_change_is_discarded()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let clock = Arc::new(GateClock::new(
            ClockSample {
                playhead_us: 0,
                playing: false,
            },
            &[1, 2],
        ));
        let renders = Arc::new(Mutex::new(Vec::new()));
        let renders_worker = Arc::clone(&renders);
        let clock_handle = Arc::clone(&clock);
        let clock_trait: Arc<dyn MasterClock> = clock_handle;
        let renderer = PreviewRenderer::spawn_with_config(
            move |request: &PreviewRequest| {
                renders_worker
                    .lock()
                    .map_err(|_| RenderError::Validation("renders lock poisoned".to_owned()))?
                    .push(request.playhead_us);
                raster(request)
            },
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_millis(5),
            },
        )?;
        assert!(clock.wait_entered(1, Duration::from_secs(2)));
        let first = request(&project, 1_000_000, PreviewScale::Full);
        renderer.request(first.clone());
        clock.release(1);
        assert!(
            clock.wait_entered(2, Duration::from_secs(2)),
            "worker did not take the first request before the second snapshot"
        );
        assert!(
            renders
                .lock()
                .map_err(|_| "renders lock poisoned")?
                .is_empty()
        );
        let second = request(&project, 500_000, PreviewScale::Full);
        assert_eq!(first.view_key(), second.view_key());
        assert_ne!(first.root_node_hash(), second.root_node_hash());
        renderer.request(second.clone());
        clock.release(2);
        let frame = renderer
            .wait_for_request(&second, Duration::from_secs(2))
            .ok_or("second same-view request was not rendered")?;
        assert_eq!(frame.pts_us, 500_000);
        assert_eq!(
            renders
                .lock()
                .map_err(|_| "renders lock poisoned")?
                .as_slice(),
            &[500_000],
            "a request from the old epoch must never render under the new epoch"
        );
        assert_eq!(
            renderer
                .frame_for_current(500_000)
                .ok_or("current second frame")?
                .pts_us,
            500_000
        );
        Ok(())
    }

    #[test]
    fn playback_clock_jump_invalidates_old_epoch_and_renders_new_target()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let clock = Arc::new(TestClock::new(0, true));
        let clock_handle = Arc::clone(&clock);
        let clock_trait: Arc<dyn MasterClock> = clock_handle;
        let renderer = PreviewRenderer::spawn_with_config(
            raster,
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_millis(5),
            },
        )?;
        let initial = request(&project, 0, PreviewScale::Full);
        renderer.request(initial);
        let first = renderer
            .wait_rendered(1, Duration::from_secs(2))
            .ok_or("initial playback frame")?;
        assert_eq!(first.pts_us, 0);

        clock.set(1_000_000, true);
        renderer.wake();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = renderer.frame_for_current(1_000_000)
                && frame.pts_us == 1_000_000
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("clock jump target was not published in the new epoch".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    #[test]
    fn equal_revisions_in_different_projects_cannot_share_a_preview()
    -> Result<(), Box<dyn std::error::Error>> {
        let project_a = snapshot(project_with_canvas(16, 16));
        let mut next = project_with_canvas(16, 16);
        next.metadata.name = "Second project".to_owned();
        let project_b = snapshot(next);
        let first = request(&project_a, 0, PreviewScale::Full);
        let second = request(&project_b, 0, PreviewScale::Full);
        assert_eq!(project_a.revision(), project_b.revision());
        assert_ne!(first.view_key(), second.view_key());
        assert_ne!(first.root_node_hash(), second.root_node_hash());

        let renderer = PreviewRenderer::spawn(raster)?;
        let timeout = Duration::from_secs(2);
        renderer.request(first.clone());
        let initial = renderer
            .wait_for_request(&first, timeout)
            .ok_or("missing first frame")?;
        renderer.request(second.clone());
        let replacement = renderer
            .wait_for_request(&second, timeout)
            .ok_or("missing second frame")?;
        assert!(!Arc::ptr_eq(&initial, &replacement));
        assert_eq!(renderer.rendered_count(), 2);
        renderer.clear();
        assert!(renderer.frame_for(0).is_none());
        assert!(renderer.is_current_complete());
        Ok(())
    }

    #[test]
    fn playback_skips_a_failed_frame_and_resumes_without_a_new_request()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let clock = Arc::new(TestClock::new(0, true));
        let attempts = Arc::new(AtomicUsize::new(0));
        let failures = Arc::clone(&attempts);
        let renderer = PreviewRenderer::spawn_with_config(
            move |request| {
                if request.playhead_us == 0 {
                    failures.fetch_add(1, Ordering::Relaxed);
                    return Err(RenderError::Validation("damaged frame".into()));
                }
                raster(request)
            },
            PreviewRendererConfig {
                clock: Some(Arc::<TestClock>::clone(&clock)),
                vsync_interval: Duration::from_millis(5),
            },
        )?;
        let first = request(&project, 0, PreviewScale::Full);
        renderer.request(first.clone());
        let timeout = Duration::from_secs(2);
        assert!(renderer.wait_for_request(&first, timeout).is_none());
        assert!(renderer.current_error().is_some());
        clock.set(40_000, true);
        renderer.wake();
        let next = renderer
            .wait_rendered(1, timeout)
            .ok_or("playback stalled")?;
        assert_eq!(next.pts_us, 33_333);
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        assert!(renderer.last_error().is_none());
        Ok(())
    }

    #[test]
    fn render_errors_complete_the_request_and_worker_recovers()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = snapshot(project_with_canvas(16, 16));
        let fail = Arc::new(AtomicBool::new(true));
        let fail_worker = Arc::clone(&fail);
        let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
            if fail_worker.load(Ordering::Acquire) {
                return Err(RenderError::Validation(
                    "injected preview failure".to_owned(),
                ));
            }
            raster(request)
        })?;
        let failing = request(&project, 0, PreviewScale::Full);
        renderer.request(failing);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !renderer.is_current_complete() {
            if std::time::Instant::now() >= deadline {
                return Err("failed preview request never completed".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            renderer
                .current_error()
                .is_some_and(|error| error.contains("injected preview failure"))
        );
        assert!(renderer.frame_for_current(0).is_none());
        fail.store(false, Ordering::Release);
        let recovered = request(&project, 500_000, PreviewScale::Full);
        renderer.request(recovered.clone());
        assert!(
            renderer
                .wait_for_request(&recovered, Duration::from_secs(2))
                .is_some()
        );
        assert!(renderer.current_error().is_none());
        Ok(())
    }

    #[test]
    fn real_gpu_compositor_preview_connects_when_device_is_available()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(gpu) = GpuContext::new() else {
            return Ok(());
        };
        let gpu = Arc::new(gpu);
        let mut project = project_with_canvas(64, 36);
        let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            TextClipData::plain("preview"),
            0,
            1_000_000,
        )));
        project.timeline.tracks.push(Arc::new(track));
        let snapshot = snapshot(project);
        let renderer = PreviewRenderer::spawn_gpu(
            gpu,
            None,
            PreviewRendererConfig {
                clock: None,
                vsync_interval: Duration::from_millis(16),
            },
        )?;
        let full = PreviewRequest {
            snapshot: Arc::clone(&snapshot),
            playhead_us: 0,
            preview_scale: PreviewScale::Full,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
        };
        renderer.request(full.clone());
        let frame = renderer
            .wait_for_request(&full, Duration::from_secs(5))
            .ok_or("GPU compositor did not publish a preview frame")?;
        assert_eq!(frame.dimensions(), (64, 36));
        assert_eq!(frame.root_node_hash, full.root_node_hash());
        assert_eq!(frame.image.data.len(), 64 * 36 * 4);
        assert!(
            frame
                .image
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] == 255),
            "placeholder text clip must produce opaque pixels through the real compositor"
        );
        assert!(renderer.is_current_complete());
        let rendered = renderer.rendered_count();
        renderer.request(full);
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(renderer.rendered_count(), rendered);

        let half = PreviewRequest {
            snapshot,
            playhead_us: 0,
            preview_scale: PreviewScale::Half,
            viewport_width: 64,
            viewport_height: 36,
            preview_override: None,
        };
        renderer.request(half.clone());
        assert!(
            renderer
                .frame_for_current(0)
                .is_none_or(|frame| frame.dimensions() == (32, 18))
        );
        let frame = renderer
            .wait_for_request(&half, Duration::from_secs(5))
            .ok_or("GPU compositor half-scale frame")?;
        assert_eq!(frame.dimensions(), (32, 18));
        Ok(())
    }

    #[test]
    fn pause_after_playback_reuses_queued_frame_without_rerender()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let clock = Arc::new(TestClock::new(0, true));
        let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
        let renders = Arc::new(Mutex::new(Vec::new()));
        let render_log = Arc::clone(&renders);
        let renderer = PreviewRenderer::spawn_with_config(
            move |request: &PreviewRequest| {
                render_log
                    .lock()
                    .map_err(|_| RenderError::Validation("renders lock poisoned".to_owned()))?
                    .push(request.playhead_us);
                raster(request)
            },
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_millis(5),
            },
        )?;
        renderer.request(request(&project, 0, PreviewScale::Full));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while renderer.rendered_count() < 1 {
            if std::time::Instant::now() >= deadline {
                return Err("initial frame not rendered".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        clock.set(40_000, true);
        renderer.wake();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if renderer
                .frame_for_current(40_000)
                .is_some_and(|frame| frame.pts_us == 33_333)
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("look-ahead frame was not rendered".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        clock.set(40_000, false);
        let rendered_before = renderer.rendered_count();
        let calls_before = renders.lock().map_err(|_| "renders lock poisoned")?.len();
        let paused = request(&project, 40_000, PreviewScale::Full);
        renderer.request(paused.clone());
        assert!(
            renderer.is_current_complete(),
            "exact queued hit must complete the request immediately"
        );
        assert_eq!(
            renderer
                .frame_for_current(40_000)
                .ok_or("paused hit frame")?
                .pts_us,
            33_333
        );
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(renderer.rendered_count(), rendered_before);
        assert_eq!(
            renders.lock().map_err(|_| "renders lock poisoned")?.len(),
            calls_before
        );
        // Same-pair repeated request also stays a cache hit.
        renderer.request(paused);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(renderer.rendered_count(), rendered_before);
        Ok(())
    }

    #[test]
    fn epoch_change_releases_old_cpu_frames_and_preserves_exact_hit()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(60, 1);
        let project = snapshot(project);
        let clock = Arc::new(TestClock::new(0, true));
        let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
        let renderer = PreviewRenderer::spawn_with_config(
            raster,
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_nanos(16_666_667),
            },
        )?;
        renderer.request(request(&project, 0, PreviewScale::Full));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if renderer.rendered_count() >= 2 {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("60fps current + lookahead were not rendered".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // Snapshot both queued frames; 0ms will be dropped on epoch change, 16.667ms kept as hit.
        let first = renderer.frame_for_current(0).ok_or("first queued frame")?;
        let weak_first = Arc::downgrade(&first.image);
        drop(first);
        let second = renderer
            .frame_for_current(20_000)
            .ok_or("lookahead queued frame")?;
        assert_eq!(second.pts_us, 16_667);
        let weak_second = Arc::downgrade(&second.image);
        drop(second);
        clock.set(20_000, false);
        let paused = request(&project, 20_000, PreviewScale::Full);
        renderer.request(paused);
        assert!(renderer.is_current_complete());
        assert!(
            weak_first.upgrade().is_none(),
            "stale epoch CPU frame must be released"
        );
        assert!(
            weak_second.upgrade().is_some(),
            "exact requested hit must be preserved"
        );
        // Explicit clear releases every remaining queued CPU frame.
        renderer.clear();
        assert!(weak_second.upgrade().is_none());
        Ok(())
    }

    #[test]
    fn series_of_seeks_during_blocked_render_cancels_old_work()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(30, 1);
        let project = snapshot(project);
        let started = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let started_worker = Arc::clone(&started);
        let release_worker = Arc::clone(&release);
        let renders = Arc::new(Mutex::new(Vec::new()));
        let render_log = Arc::clone(&renders);
        let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
            render_log
                .lock()
                .map_err(|_| RenderError::Validation("renders lock poisoned".to_owned()))?
                .push(request.playhead_us);
            let (lock, ready) = &*started_worker;
            if let Ok(mut state) = lock.lock() {
                *state = true;
                ready.notify_all();
            }
            let (lock, ready) = &*release_worker;
            if let Ok(mut state) = lock.lock() {
                while !*state {
                    state = ready
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
            raster(request)
        })?;
        let first = request(&project, 0, PreviewScale::Full);
        renderer.request(first);
        {
            let (lock, ready) = &*started;
            let mut state = lock.lock().map_err(|_| "started lock poisoned")?;
            while !*state {
                state = ready
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
        let mut last = request(&project, 200_000, PreviewScale::Full);
        for playhead in [100_000, 300_000, 200_000] {
            last = request(&project, playhead, PreviewScale::Full);
            renderer.request(last.clone());
        }
        {
            let (lock, ready) = &*release;
            let mut state = lock.lock().map_err(|_| "release lock poisoned")?;
            *state = true;
            ready.notify_all();
        }
        let frame = renderer
            .wait_for_request(&last, Duration::from_secs(2))
            .ok_or("final seek frame")?;
        assert_eq!(frame.pts_us, 200_000);
        assert_eq!(
            renderer.rendered_count(),
            1,
            "only the final request may publish; blocked and intermediate seeks are stale"
        );
        let log = renders.lock().map_err(|_| "renders lock poisoned")?;
        assert_eq!(log.as_slice(), &[0, 200_000]);
        Ok(())
    }

    #[test]
    fn sixty_fps_renders_current_then_lookahead_after_first_request_view_change_and_jump()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(60, 1);
        let project = snapshot(project);
        let clock = Arc::new(TestClock::new(0, true));
        let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
        let renders = Arc::new(Mutex::new(Vec::new()));
        let render_log = Arc::clone(&renders);
        let renderer = PreviewRenderer::spawn_with_config(
            move |request: &PreviewRequest| {
                // Simulate a renderer slower than the 16.667 ms display interval.
                std::thread::sleep(Duration::from_millis(20));
                render_log
                    .lock()
                    .map_err(|_| RenderError::Validation("renders lock poisoned".to_owned()))?
                    .push((request.render_dimensions(), request.playhead_us));
                raster(request)
            },
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_nanos(16_666_667),
            },
        )?;
        renderer.request(request(&project, 0, PreviewScale::Full));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while renders.lock().map_err(|_| "renders lock poisoned")?.len() < 2 {
            if std::time::Instant::now() >= deadline {
                return Err("initial current + lookahead starved".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        {
            let log = renders.lock().map_err(|_| "renders lock poisoned")?;
            assert_eq!(
                &log[..2],
                &[((16, 16), 0), ((16, 16), 16_667)],
                "first request must deliver current N then lookahead N+1"
            );
        }
        // View change while playing: current first, then lookahead in the new view.
        renderer.request(request(&project, 0, PreviewScale::Half));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while renders.lock().map_err(|_| "renders lock poisoned")?.len() < 4 {
            if std::time::Instant::now() >= deadline {
                return Err("view-change current + lookahead starved".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        {
            let log = renders.lock().map_err(|_| "renders lock poisoned")?;
            assert_eq!(
                &log[2..4],
                &[((8, 8), 0), ((8, 8), 16_667)],
                "view change must deliver current then lookahead"
            );
        }
        // Clock jump: current frame at 1s first, then its lookahead at 1.016667s.
        clock.set(1_000_000, true);
        renderer.wake();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while renders.lock().map_err(|_| "renders lock poisoned")?.len() < 6 {
            if std::time::Instant::now() >= deadline {
                return Err("jump current + lookahead starved".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        {
            let log = renders.lock().map_err(|_| "renders lock poisoned")?;
            assert_eq!(
                &log[4..6],
                &[((8, 8), 1_000_000), ((8, 8), 1_016_667)],
                "clock jump must deliver current N <= playhead then N+1 lookahead"
            );
        }
        Ok(())
    }

    #[test]
    fn clock_jitter_and_reverse_decreasing_steps_keep_epoch_while_big_jump_resets()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = Rational::new(60, 1);
        let project = snapshot(project);
        let clock = Arc::new(TestClock::new(105_000, true));
        let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
        let renderer = PreviewRenderer::spawn_with_config(
            raster,
            PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_nanos(16_666_667),
            },
        )?;
        renderer.request(request(&project, 105_000, PreviewScale::Full));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if renderer
                .frame_for_current(105_000)
                .is_some_and(|frame| frame.pts_us == 100_000)
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("initial frame not ready".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        renderer
            .wait_rendered(2, Duration::from_secs(2))
            .ok_or("missing first lookahead")?;
        let baseline = renderer.rendered_count();
        // Micro-jitter backwards within the same frame must not reset the epoch or purge frames.
        clock.set(104_500, true);
        renderer.wake();
        std::thread::sleep(Duration::from_millis(25));
        assert!(
            renderer
                .frame_for_current(105_000)
                .is_some_and(|frame| frame.pts_us == 100_000)
        );
        assert_eq!(renderer.rendered_count(), baseline);
        // Ordinary reverse playback steps backwards without resetting the epoch.
        clock.set(88_334, true);
        renderer.wake();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = renderer.frame_for_current(88_334)
                && frame.pts_us == 83_333
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("reverse frame not ready".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            renderer
                .frame_for_current(105_000)
                .is_some_and(|frame| frame.pts_us == 100_000),
            "reverse step must keep previous epochs' frames in the same current epoch"
        );
        // A large clock jump is a discontinuity and purges the old epoch.
        clock.set(2_000_000, true);
        renderer.wake();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = renderer.frame_for_current(2_000_000)
                && frame.pts_us == 2_000_000
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("post-jump frame not ready".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            renderer.frame_for_current(105_000).is_none(),
            "large jump must purge old epoch frames"
        );
        Ok(())
    }

    #[test]
    fn worker_panic_sets_closed_wakes_waiters_and_reports_error()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = snapshot(project_with_canvas(16, 16));
        let renderer = PreviewRenderer::spawn(
            |_request: &PreviewRequest| -> Result<RgbaFrame, RenderError> {
                panic!("injected preview panic");
            },
        )?;
        let req = request(&project, 0, PreviewScale::Full);
        renderer.request(req.clone());
        let started = std::time::Instant::now();
        let result = renderer.wait_for_request(&req, Duration::from_secs(5));
        assert!(result.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "waiters must wake promptly on worker panic"
        );
        assert!(renderer.is_current_complete());
        let error = renderer.current_error().ok_or("panic error")?;
        assert!(error.contains("injected preview panic"), "error={error}");
        assert!(
            renderer
                .wait_rendered(1, Duration::from_millis(100))
                .is_none()
        );
        Ok(())
    }
}
