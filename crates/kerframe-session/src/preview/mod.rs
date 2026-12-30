//! Background preview renderer with a latest-wins request mailbox, master-clock playback
//! scheduling, stale-frame invalidation, a 4-slot GPU ring (queue depth 2) and CPU queue
//! depth 3.

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kerframe_core::frames::{FrameError, FrameProvider, FrameRequest, FrameSet};
use kerframe_core::settings::HardwareSettings;
use kerframe_core::{ProjectSnapshot, TimeUs};
use kerframe_media::{
    MediaDecodeMode, MediaPriority, MediaScheduler, MediaSchedulerConfig, SharedPacketRingCache,
};

use kerframe_render::device::present::{PreviewSlotLease, SlotShared};
use kerframe_render::{GpuContext, PreviewOverride, RenderError, RgbaFrame};

/// Preview payload rendered by a preview worker.
pub trait PreviewImage: Send + Sync + 'static {
    /// Logical dimensions of the rendered frame.
    fn dimensions(&self) -> (u32, u32);
    /// Ring slot selected by the payload; `None` lets the scheduler cycle slots itself.
    fn preferred_slot(&self) -> Option<usize> {
        None
    }
    /// Whether the payload owns a ring slot that the scheduler must reserve before rendering.
    const USES_RING_SLOT: bool = false;
    /// Maximum completed frames retained in the scheduler queue for this payload.
    const MAX_QUEUED_FRAMES: usize = PREVIEW_QUEUE_DEPTH;
}

impl PreviewImage for RgbaFrame {
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// GPU preview output: a view into one of the worker's [`PREVIEW_RING_SLOTS`]
/// `Rgba8UnormSrgb` output textures (linear premultiplied color encoded by the hardware sRGB
/// store) plus its slot lease.
#[derive(Debug)]
pub struct GpuPreviewImage {
    pub texture_view: wgpu::TextureView,
    pub width: u32,
    pub height: u32,
    pub slot: usize,
    pub frame_id: u64,
    lease: Option<PreviewSlotLease>,
}

impl GpuPreviewImage {
    /// Clone increments the lease so the slot cannot be recycled while both frames/bind groups
    /// still reference the texture.
    #[must_use]
    pub fn lease(&self) -> Option<PreviewSlotLease> {
        self.lease.clone()
    }

    /// Detached view-for-test/headless integration constructor without a ring lease.
    #[must_use]
    pub fn new_detached(
        texture_view: wgpu::TextureView,
        width: u32,
        height: u32,
        slot: usize,
        frame_id: u64,
    ) -> Self {
        Self {
            texture_view,
            width,
            height,
            slot,
            frame_id,
            lease: None,
        }
    }
}

impl Clone for GpuPreviewImage {
    fn clone(&self) -> Self {
        Self {
            texture_view: self.texture_view.clone(),
            width: self.width,
            height: self.height,
            slot: self.slot,
            frame_id: self.frame_id,
            lease: self.lease.clone(),
        }
    }
}

impl PreviewImage for GpuPreviewImage {
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn preferred_slot(&self) -> Option<usize> {
        Some(self.slot)
    }

    const USES_RING_SLOT: bool = true;
    const MAX_QUEUED_FRAMES: usize = PREVIEW_GPU_QUEUE_DEPTH;
}

/// Number of reusable GPU output texture slots owned by a preview worker: two ready frames,
/// one frame held by the UI bind-group lease and one in-flight render target.
pub const PREVIEW_RING_SLOTS: usize = 4;
/// Maximum number of completed CPU/headless preview frames retained for the UI queue.
pub const PREVIEW_QUEUE_DEPTH: usize = 3;
/// Maximum number of completed GPU preview frames retained ready in the ring queue.
pub(crate) const PREVIEW_GPU_QUEUE_DEPTH: usize = 2;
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
    /// Quality rank where larger means higher resolution (`Full = 4`, `Eighth = 1`).
    #[must_use]
    pub const fn quality_rank(self) -> u8 {
        match self {
            Self::Full => 4,
            Self::Half => 3,
            Self::Quarter => 2,
            Self::Eighth => 1,
        }
    }

    #[must_use]
    pub const fn from_quality_rank(rank: u8) -> Self {
        match rank {
            4 => Self::Full,
            3 => Self::Half,
            2 => Self::Quarter,
            _ => Self::Eighth,
        }
    }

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
        let divisor = match self {
            Self::Full => return (width.max(1), height.max(1)),
            Self::Half => 2_u64,
            Self::Quarter => 4_u64,
            Self::Eighth => 8_u64,
        };
        let scale = |value: u32| {
            let value = u64::from(value);
            ((value + divisor / 2) / divisor).max(1) as u32
        };
        (scale(width), scale(height))
    }
}

/// Audio-independent master clock consumed by the preview worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSample {
    pub playhead_us: TimeUs,
    pub playing: bool,
    pub speed_num: i32,
    pub speed_den: u32,
}

impl ClockSample {
    /// Signed playhead lead for one display refresh at the current shuttle speed.
    #[must_use]
    pub fn lookahead_delta_us(self, vsync_us: TimeUs) -> TimeUs {
        if self.speed_num == 0 || self.speed_den == 0 {
            return 0;
        }
        let delta = i128::from(vsync_us) * i128::from(self.speed_num) / i128::from(self.speed_den);
        delta.clamp(i128::from(TimeUs::MIN), i128::from(TimeUs::MAX)) as TimeUs
    }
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
    pub interactive_scrub: bool,
    /// Minimum effective preview scale allowed during Dynamic Scrub Downscale.
    pub scrub_min_scale: PreviewScale,
    /// Preview-only bypass of all clip effects/color grading (never affects export/MCP).
    pub bypass_all_fx: bool,
}

fn hash_preview_override_placement(
    hasher: &mut blake3::Hasher,
    preview_override: &PreviewOverride,
) {
    for value in [
        preview_override.clip_id.as_str(),
        preview_override.target_track_id.as_str(),
    ] {
        hasher.update(&(value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }
    if let Some((edge, t)) = preview_override.trim {
        hasher.update(&[edge as u8]);
        hasher.update(&t.to_le_bytes());
    }
    if let Some((edge, t)) = preview_override.video_fade {
        hasher.update(&[edge as u8 ^ 0x80]);
        hasher.update(&t.to_le_bytes());
    }
    hasher.update(&preview_override.source_start.to_le_bytes());
    hasher.update(&preview_override.timeline_start.to_le_bytes());
    if let Some(position) = preview_override.position {
        hasher.update(&[1]);
        hasher.update(&position.x.to_bits().to_le_bytes());
        hasher.update(&position.y.to_bits().to_le_bytes());
    } else {
        hasher.update(&[0]);
    }
    for value in [preview_override.scale, preview_override.rotation] {
        if let Some(value) = value {
            hasher.update(&[1]);
            hasher.update(&value.to_bits().to_le_bytes());
        } else {
            hasher.update(&[0]);
        }
    }
    if let Some(crop) = preview_override.crop {
        hasher.update(&[1]);
        for value in [crop.left, crop.right, crop.top, crop.bottom] {
            hasher.update(&value.to_bits().to_le_bytes());
        }
    } else {
        hasher.update(&[0]);
    }
    if let Some(fit) = preview_override.fit {
        hasher.update(&[1, fit as u8]);
    } else {
        hasher.update(&[0]);
    }
}

fn hash_preview_override(hasher: &mut blake3::Hasher, preview_override: Option<&PreviewOverride>) {
    let Some(preview_override) = preview_override else {
        hasher.update(&[0]);
        return;
    };
    hasher.update(&[1]);
    let mut placements = preview_override.placements();
    if let Some(root) = placements.next() {
        hash_preview_override_placement(hasher, root);
    }
    let count = preview_override.placements().skip(1).count();
    hasher.update(&(count as u64).to_le_bytes());
    for placement in placements {
        hash_preview_override_placement(hasher, placement);
    }
}

impl PreviewRequest {
    /// Effective scale for this request: active scrubbing lowers the render resolution by 1–2
    /// steps (Full -> Quarter, otherwise one step) clamped by `scrub_min_scale`, until the
    /// debounce sends the final full-quality request.
    #[must_use]
    pub fn effective_scale(&self) -> PreviewScale {
        if !self.interactive_scrub {
            return self.preview_scale;
        }
        let base = self.preview_scale.quality_rank();
        let down = match self.preview_scale {
            PreviewScale::Full => 2,
            PreviewScale::Half => 1,
            PreviewScale::Quarter => 1,
            PreviewScale::Eighth => 0,
        };
        let computed = base.saturating_sub(down).max(1);
        let floor = self.scrub_min_scale.quality_rank();
        PreviewScale::from_quality_rank(base.min(computed.max(floor)))
    }

    #[must_use]
    pub fn render_dimensions(&self) -> (u32, u32) {
        self.effective_scale()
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
        hasher.update(b"kerframe-preview-view-v5");
        hasher.update(&self.snapshot.identity().to_le_bytes());
        hasher.update(&self.snapshot.revision().to_le_bytes());
        hasher.update(&width.to_le_bytes());
        hasher.update(&height.to_le_bytes());
        hasher.update(&self.effective_scale().factor().to_bits().to_le_bytes());
        hasher.update(&[
            u8::from(self.interactive_scrub),
            u8::from(self.bypass_all_fx),
        ]);
        hash_preview_override(&mut hasher, self.preview_override.as_ref());
        *hasher.finalize().as_bytes()
    }

    #[must_use]
    pub fn root_node_hash(&self) -> [u8; 32] {
        let (width, height) = self.render_dimensions();
        let playhead = self.render_playhead_us();
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"kerframe-preview-v5");
        hasher.update(&self.snapshot.identity().to_le_bytes());
        hasher.update(&self.snapshot.revision().to_le_bytes());
        hasher.update(&playhead.to_le_bytes());
        hasher.update(&width.to_le_bytes());
        hasher.update(&height.to_le_bytes());
        hasher.update(&self.effective_scale().factor().to_bits().to_le_bytes());
        hasher.update(&[
            u8::from(self.interactive_scrub),
            u8::from(self.bypass_all_fx),
        ]);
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
pub struct PreviewFrame<I: PreviewImage = GpuPreviewImage> {
    pub pts_us: TimeUs,
    pub root_node_hash: [u8; 32],
    pub slot: usize,
    pub image: I,
}

impl<I: PreviewImage> PreviewFrame<I> {
    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        self.image.dimensions()
    }
}

struct QueuedFrame<I: PreviewImage> {
    selected: std::cell::Cell<bool>,
    frame: Arc<PreviewFrame<I>>,
    view_key: [u8; 32],
    epoch: u64,
}

struct SharedState<I: PreviewImage> {
    telemetry: Option<Arc<kerframe_core::telemetry::TelemetryStore>>,
    playing_at: Option<TimeUs>,
    latest_request: Option<PreviewRequest>,
    has_new_request: bool,
    wake_sequence: u64,
    closed: bool,
    frames: VecDeque<QueuedFrame<I>>,
    rendered: u64,
    last_error: Option<String>,
    current_view_key: Option<[u8; 32]>,
    current_request_hash: Option<[u8; 32]>,
    current_epoch: u64,
    completed_epoch: u64,
    completed_hash: Option<[u8; 32]>,
    error_epoch: u64,
    error_hash: Option<[u8; 32]>,
    /// Last displayed frame retained across a playback revision change until the new epoch
    /// publishes its first frame.
    fallback_frame: Option<Arc<PreviewFrame<I>>>,
    /// Playback direction from the master clock; reverse playback evicts the highest PTS frame
    /// first so the newest reverse look-ahead stays queued.
    reverse: bool,
}

impl<I: PreviewImage> SharedState<I> {
    fn new() -> Self {
        Self {
            telemetry: None,
            playing_at: None,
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
            fallback_frame: None,
            reverse: false,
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
        self.reverse = false;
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
    /// re-render. `fallback` keeps the displayed frame visible while a playback update renders.
    fn begin_epoch(
        &mut self,
        view_key: [u8; 32],
        hash: [u8; 32],
        fallback: Option<Arc<PreviewFrame<I>>>,
    ) {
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
                selected: false.into(),
                frame,
                view_key,
                epoch,
            });
            self.completed_epoch = epoch;
            self.completed_hash = Some(hash);
            self.fallback_frame = None;
        } else {
            self.fallback_frame = fallback;
        }
    }

    fn find_current(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame<I>>> {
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
            .or_else(|| self.fallback_frame.clone())
    }

    fn eviction_index(&self) -> Option<usize> {
        if self.reverse {
            self.frames
                .iter()
                .enumerate()
                .max_by_key(|(index, queued)| (queued.frame.pts_us, Reverse(*index)))
                .map(|(index, _)| index)
        } else {
            self.frames
                .iter()
                .enumerate()
                .min_by_key(|(index, queued)| (queued.frame.pts_us, *index))
                .map(|(index, _)| index)
        }
    }
}

/// UI-facing preview source abstraction implemented by the GPU preview renderer and by the
/// headless/raster test scheduler.
pub trait PreviewBackend: Send + Sync {
    fn background_scheduler(&self) -> Option<MediaScheduler> {
        None
    }

    fn attach_telemetry(&self, _store: Arc<kerframe_core::telemetry::TelemetryStore>) {}
    fn purge_l2(&self) -> u64 {
        0
    }

    fn request(&self, request: PreviewRequest);
    fn update_vsync_interval(&self, _interval: Duration) {}
    fn update_hardware(&self, _hardware: HardwareSettings) {}
    fn clear(&self);
    fn frame_for_current(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame<GpuPreviewImage>>>;
    fn current_view_key(&self) -> Option<[u8; 32]>;
    fn is_current_complete(&self) -> bool;
    fn current_error(&self) -> Option<String>;
}

impl PreviewBackend for PreviewRenderer<GpuPreviewImage> {
    fn update_vsync_interval(&self, interval: Duration) {
        self.set_vsync_interval(interval);
    }

    fn background_scheduler(&self) -> Option<MediaScheduler> {
        self.metrics.scheduler.try_lock().ok()?.clone()
    }

    fn attach_telemetry(&self, store: Arc<kerframe_core::telemetry::TelemetryStore>) {
        self.shared
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .telemetry = Some(Arc::clone(&store));
        let _ = self.metrics.store.set(store);
    }

    fn purge_l2(&self) -> u64 {
        let scheduler = self
            .metrics
            .scheduler
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        scheduler.map_or(0, |s| s.clear_frame_cache().0)
    }

    fn request(&self, request: PreviewRequest) {
        PreviewRenderer::request(self, request);
    }

    fn update_hardware(&self, hardware: HardwareSettings) {
        PreviewRenderer::update_hardware(self, hardware);
    }

    fn clear(&self) {
        PreviewRenderer::clear(self);
    }

    fn frame_for_current(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame<GpuPreviewImage>>> {
        PreviewRenderer::frame_for_current(self, playhead_us)
    }

    fn current_view_key(&self) -> Option<[u8; 32]> {
        PreviewRenderer::current_view_key(self)
    }

    fn is_current_complete(&self) -> bool {
        PreviewRenderer::is_current_complete(self)
    }

    fn current_error(&self) -> Option<String> {
        PreviewRenderer::current_error(self)
    }
}

/// Runs a caller-supplied preview rendering closure on a worker thread, keeps only the
/// newest queued request, cycles through [`PREVIEW_RING_SLOTS`] slots and publishes up to
/// [`PREVIEW_QUEUE_DEPTH`] CPU frames or [`PREVIEW_GPU_QUEUE_DEPTH`] GPU frames.
type ActivityHook = Arc<dyn Fn(bool) + Send + Sync>;
type ShutdownWake = Arc<dyn Fn() + Send + Sync>;

/// Short wait while a slot without leases is only waiting for its GPU completion callback:
/// DX12/Vulkan completion callbacks need the worker's non-blocking poll/submit cadence.
const GPU_COMPLETION_WAIT_TIMEOUT: Duration = Duration::from_millis(2);
/// Long wait is used only when every ring slot is still leased by the UI/queue.
const LEASED_SLOT_WAIT_TIMEOUT: Duration = Duration::from_millis(20);

fn slot_wait_timeout(mut active_refs: impl Iterator<Item = usize>) -> Duration {
    let Some(first) = active_refs.next() else {
        return GPU_COMPLETION_WAIT_TIMEOUT;
    };
    if first > 0 && active_refs.all(|active| active > 0) {
        LEASED_SLOT_WAIT_TIMEOUT
    } else {
        GPU_COMPLETION_WAIT_TIMEOUT
    }
}

/// Foreground-activity owner for the preview worker thread. Transitions call the hook at most
/// once per state change and dropping the guard always releases foreground activity, including
/// on early returns, worker panic unwinding, and shutdown.
struct WorkerActivity<'a> {
    hook: Option<&'a (dyn Fn(bool) + Send + Sync)>,
    active: bool,
}

impl<'a> WorkerActivity<'a> {
    fn new(hook: Option<&'a (dyn Fn(bool) + Send + Sync)>) -> Self {
        Self {
            hook,
            active: false,
        }
    }

    fn set(&mut self, active: bool) {
        if self.active != active {
            self.active = active;
            if let Some(hook) = self.hook {
                hook(active);
            }
        }
    }
}

impl Drop for WorkerActivity<'_> {
    fn drop(&mut self) {
        self.set(false);
    }
}

pub struct PreviewRenderer<I: PreviewImage = GpuPreviewImage> {
    shared: Arc<(Mutex<SharedState<I>>, Condvar)>,
    clock: Option<Arc<dyn MasterClock>>,
    vsync_ns: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    shutdown_wake: Option<ShutdownWake>,
    activity: Option<ActivityHook>,
    worker: Option<JoinHandle<()>>,
    metrics: Arc<PreviewMetrics>,
    hardware_updates: Option<Arc<Mutex<Option<HardwareSettings>>>>,
}

struct WorkerGuard<I: PreviewImage> {
    shared: Arc<(Mutex<SharedState<I>>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    panic_message: Option<String>,
}

impl<I: PreviewImage> WorkerGuard<I> {
    fn new(shared: Arc<(Mutex<SharedState<I>>, Condvar)>, shutdown: Arc<AtomicBool>) -> Self {
        Self {
            shared,
            shutdown,
            panic_message: None,
        }
    }

    fn run(
        shared: Arc<(Mutex<SharedState<I>>, Condvar)>,
        shutdown: Arc<AtomicBool>,
        body: impl FnOnce(),
    ) {
        let mut guard = Self::new(shared, shutdown);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
        if let Err(payload) = outcome {
            guard.panic_message = Some(panic_message(payload.as_ref()));
        }
        drop(guard);
    }
}

struct ActivityGuard(Option<ActivityHook>);

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        if let Some(activity) = self.0.take() {
            activity(false);
        }
    }
}

impl<I: PreviewImage> Drop for WorkerGuard<I> {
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

impl<I: PreviewImage> PreviewRenderer<I> {
    /// Spawns a preview worker using the paused latest-wins mode without a master clock.
    pub fn spawn<F>(render: F) -> Result<Self, RenderError>
    where
        F: FnMut(&PreviewRequest) -> Result<I, RenderError> + Send + 'static,
    {
        Self::spawn_with_config(render, PreviewRendererConfig::default())
    }

    /// Spawns a preview worker with an optional master clock and vsync interval.
    pub fn spawn_with_config<F>(
        render: F,
        config: PreviewRendererConfig,
    ) -> Result<Self, RenderError>
    where
        F: FnMut(&PreviewRequest) -> Result<I, RenderError> + Send + 'static,
    {
        Self::spawn_with_config_and_shutdown(
            render,
            config,
            Arc::new(AtomicBool::new(false)),
            None,
            None,
        )
    }

    fn spawn_with_config_and_shutdown<F>(
        mut render: F,
        config: PreviewRendererConfig,
        shutdown: Arc<AtomicBool>,
        activity: Option<ActivityHook>,
        shutdown_wake: Option<ShutdownWake>,
    ) -> Result<Self, RenderError>
    where
        F: FnMut(&PreviewRequest) -> Result<I, RenderError> + Send + 'static,
    {
        let vsync_ns = Arc::new(AtomicU64::new(interval_ns(config.vsync_interval)));
        let worker_vsync = Arc::clone(&vsync_ns);
        let shared = Arc::new((Mutex::new(SharedState::new()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let worker_shutdown = Arc::clone(&shutdown);
        let clock = config.clock;
        let worker_clock = clock.clone();
        let worker_activity = activity.clone();
        let worker = thread::Builder::new()
            .name("kerframe-preview".to_owned())
            .spawn(move || {
                let activity_guard = ActivityGuard(worker_activity);
                WorkerGuard::run(
                    Arc::clone(&worker_shared),
                    Arc::clone(&worker_shutdown),
                    move || {
                        run_worker(
                            &mut render,
                            &worker_shared,
                            worker_clock.as_deref(),
                            &worker_vsync,
                            &worker_shutdown,
                            activity_guard.0.as_deref(),
                        );
                    },
                );
            })?;
        Ok(Self {
            shared,
            clock,
            vsync_ns,
            shutdown,
            shutdown_wake,
            activity,
            worker: Some(worker),
            metrics: Default::default(),
            hardware_updates: None,
        })
    }

    #[must_use]
    pub fn vsync_interval(&self) -> Duration {
        Duration::from_nanos(self.vsync_ns.load(Ordering::Relaxed))
    }

    fn set_vsync_interval(&self, interval: Duration) {
        let ns = interval_ns(interval);
        if self.vsync_ns.swap(ns, Ordering::Relaxed) != ns {
            self.wake();
        }
    }

    /// Queues a hardware decode/cache configuration update for the preview worker without
    /// recreating the renderer or the shared packet-ring cache.
    pub fn update_hardware(&self, hardware: HardwareSettings) {
        if let Some(updates) = &self.hardware_updates {
            *updates.lock().unwrap_or_else(PoisonError::into_inner) = Some(hardware);
        }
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
            let preserve = state.current_view_key.is_some()
                && self
                    .clock
                    .as_ref()
                    .is_some_and(|clock| clock.snapshot().is_some_and(|sample| sample.playing));
            let fallback = preserve.then(|| {
                state
                    .find_current(request.playhead_us)
                    .or_else(|| state.frames.back().map(|queued| Arc::clone(&queued.frame)))
            });
            state.current_view_key = Some(view_key);
            state.current_request_hash = Some(hash);
            state.begin_epoch(view_key, hash, fallback.flatten());
            state.latest_request = Some(request);
            state.has_new_request = true;
        } else {
            let present = state.has_current_frame(state.current_epoch, view_key, hash);
            state.latest_request = Some(request);
            state.has_new_request = true;
            state.error_epoch = 0;
            state.error_hash = None;
            if present {
                state.fallback_frame = None;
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
        state.fallback_frame = None;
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

    /// Returns the ready frame of the current epoch for `playhead_us`: the latest frame with
    /// `pts_us <= playhead_us` in forward playback, or the nearest frame with
    /// `pts_us >= playhead_us` in reverse playback. Frames from an older epoch are never
    /// returned.
    #[must_use]
    pub fn frame_for(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame<I>>> {
        let (lock, _) = &*self.shared;
        let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let frame = state.find_current(playhead_us);
        if let Some(f) = &frame
            && let Some(q) = state.frames.iter().find(|q| Arc::ptr_eq(&q.frame, f))
        {
            q.selected.set(true)
        }
        frame
    }

    /// Returns the ready frame for `playhead_us` in the current view/epoch using the playback
    /// direction selection of [`Self::frame_for`]. Stale frames from before a seek or scale
    /// change are never returned.
    #[must_use]
    pub fn frame_for_current(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame<I>>> {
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
    pub fn wait_rendered(&self, count: u64, timeout: Duration) -> Option<Arc<PreviewFrame<I>>> {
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
    ) -> Option<Arc<PreviewFrame<I>>> {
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

/// GPU preview worker state owned exclusively by the preview worker thread.
struct GpuSlot {
    shared: Arc<SlotShared>,
    view: Option<wgpu::TextureView>,
    width: u32,
    height: u32,
    render_ticket: u64,
}

struct PreviewFrameProvider<'a> {
    scheduler: &'a MediaScheduler,
    playing: bool,
    interactive_scrub: bool,
}

impl PreviewFrameProvider<'_> {
    fn policy(&self) -> (MediaPriority, MediaDecodeMode) {
        if self.interactive_scrub {
            (MediaPriority::ScrubCurrent, MediaDecodeMode::ScrubKeyframe)
        } else if self.playing {
            (MediaPriority::PlaybackCurrent, MediaDecodeMode::Exact)
        } else {
            (MediaPriority::ScrubCurrent, MediaDecodeMode::Exact)
        }
    }
}

impl FrameProvider for PreviewFrameProvider<'_> {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        let (priority, mode) = self.policy();
        self.scheduler
            .decode_frame(request, priority, mode)
            .map_err(FrameError::from)
    }

    fn frames_batch(&mut self, requests: &[FrameRequest<'_>]) -> Vec<Result<FrameSet, FrameError>> {
        let (priority, mode) = self.policy();
        self.scheduler
            .decode_batch(requests, priority, mode)
            .into_iter()
            .map(|result| result.map_err(FrameError::from))
            .collect()
    }
}

fn prefetch_forward(interactive_scrub: bool, clock: Option<&dyn MasterClock>) -> bool {
    !interactive_scrub
        && clock
            .and_then(MasterClock::snapshot)
            .is_some_and(|sample| sample.playing && sample.speed_num > 0 && sample.speed_den > 0)
}

#[derive(Default)]
struct PreviewMetrics {
    store: std::sync::OnceLock<Arc<kerframe_core::telemetry::TelemetryStore>>,
    scheduler: Mutex<Option<MediaScheduler>>,
}

impl PreviewMetrics {
    fn install(&self, scheduler: MediaScheduler, h: &HardwareSettings) -> MediaScheduler {
        let current = scheduler.with_hardware_settings(h);
        if let Some(store) = self.store.get() {
            current.attach_telemetry(Arc::clone(store))
        }
        *self
            .scheduler
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(current.clone());
        current
    }
}

struct GpuPreviewWorker {
    metrics: Arc<PreviewMetrics>,
    gpu: Arc<GpuContext>,
    project_dir: Option<PathBuf>,
    hardware: HardwareSettings,
    shared_packet_rings: Arc<SharedPacketRingCache>,
    scheduler: Option<MediaScheduler>,
    last_prefetch: Option<(u64, u64, TimeUs)>,
    slots: Vec<GpuSlot>,
    next_frame_id: u64,
    shutdown: Arc<AtomicBool>,
    hardware_updates: Arc<Mutex<Option<HardwareSettings>>>,
}

impl GpuPreviewWorker {
    fn new(
        metrics: Arc<PreviewMetrics>,
        gpu: Arc<GpuContext>,
        project_dir: Option<PathBuf>,
        hardware: HardwareSettings,
        shared_packet_rings: Arc<SharedPacketRingCache>,
        shutdown: Arc<AtomicBool>,
        hardware_updates: Arc<Mutex<Option<HardwareSettings>>>,
    ) -> Self {
        let tracker = gpu.present_tracker();
        let slots = (0..PREVIEW_RING_SLOTS)
            .map(|_| GpuSlot {
                shared: SlotShared::new(tracker.clone()),
                view: None,
                width: 0,
                height: 0,
                render_ticket: 0,
            })
            .collect();
        Self {
            gpu,
            project_dir,
            hardware,
            shared_packet_rings,
            metrics,
            scheduler: None,
            last_prefetch: None,
            slots,
            next_frame_id: 1,
            shutdown,
            hardware_updates,
        }
    }

    fn apply_hardware_updates(&mut self) {
        let Some(hardware) = self
            .hardware_updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        if hardware == self.hardware {
            return;
        }
        self.hardware = hardware;
        if let Some(scheduler) = self.scheduler.take() {
            self.scheduler = Some(self.metrics.install(scheduler, &self.hardware));
        }
    }

    fn scheduler(&mut self) -> MediaScheduler {
        let project_dir = self.project_dir.clone();
        let hardware = self.hardware.clone();
        let shared_packet_rings = Arc::clone(&self.shared_packet_rings);
        self.scheduler
            .get_or_insert_with(|| {
                let config = MediaSchedulerConfig {
                    hardware,
                    project_dir: project_dir.clone(),
                    hardware_decode_enabled: true,
                    ..MediaSchedulerConfig::default()
                };
                let s = MediaScheduler::with_config_and_shared_rings(config, shared_packet_rings);
                self.metrics.install(s, &self.hardware)
            })
            .clone()
    }

    fn acquire_slot(&mut self, width: u32, height: u32) -> Result<usize, RenderError> {
        let tracker = self.gpu.present_tracker();
        loop {
            // Sample the wake generation before the liveness checks and scan so a lease drop,
            // completion callback, or shutdown wake between the predicate and wait cannot be
            // missed.
            let observed = tracker.change_sequence();
            if self.shutdown.load(Ordering::Acquire) {
                return Err(RenderError::Validation(
                    "preview worker shutting down".to_owned(),
                ));
            }
            if self.gpu.is_lost() {
                return Err(RenderError::DeviceLost(
                    "UI GPU device lost while waiting for a preview slot".to_owned(),
                ));
            }
            // One non-blocking poll per iteration lets queue completion callbacks run before
            // checking every slot without polling once per slot.
            tracker.poll();
            let free = self
                .slots
                .iter()
                .position(|slot| slot.shared.is_free(slot.render_ticket));
            if let Some(index) = free {
                let slot = &mut self.slots[index];
                if slot.view.is_none() || slot.width != width || slot.height != height {
                    // The worker is the only lease creator and a free slot has no active
                    // leases, so it stays free while its texture is recreated.
                    let texture = self.gpu.allocate_preview_target(width, height);
                    slot.view = Some(texture.create_view(&wgpu::TextureViewDescriptor::default()));
                    slot.width = width;
                    slot.height = height;
                }
                return Ok(index);
            }
            let timeout =
                slot_wait_timeout(self.slots.iter().map(|slot| slot.shared.active_refs()));
            tracker.wait_for_change(observed, timeout);
        }
    }

    fn render(
        &mut self,
        request: &PreviewRequest,
        clock: Option<&dyn MasterClock>,
    ) -> Result<GpuPreviewImage, RenderError> {
        self.apply_hardware_updates();
        let (width, height) = request.render_dimensions();

        let slot_index = self.acquire_slot(width, height)?;
        let scheduler = self.scheduler();
        let mut provider = PreviewFrameProvider {
            scheduler: &scheduler,
            playing: clock
                .and_then(MasterClock::snapshot)
                .is_some_and(|sample| sample.playing),
            interactive_scrub: request.interactive_scrub,
        };

        let view = self.slots[slot_index]
            .view
            .as_ref()
            .ok_or_else(|| RenderError::Validation("preview slot has no view".to_owned()))?
            .clone();

        // Interactive scrubbing lowers resolution and bypasses only heavy multi-pass FX; the
        // debounce-driven exact request restores the full effect chain and ColorGrade stays active.
        let (ticket, timings) = self.gpu.render_preview_to_view(
            request.snapshot.project(),
            request.playhead_us,
            &mut provider,
            width,
            height,
            request.preview_override.as_ref(),
            kerframe_render::SceneRenderOptions {
                bypass_all_fx: request.bypass_all_fx,
                interactive_scrub: request.interactive_scrub,
            },
            &view,
        )?;
        self.slots[slot_index].render_ticket = ticket;

        if let Some(t) = self.metrics.store.get() {
            let us = |d: Duration| d.as_secs_f32() * 1e6;
            t.record_preview(kerframe_core::telemetry::FrameTimingSample {
                decode_us: us(timings.decode),
                upload_us: us(timings.preview_upload),
                composite_us: us(timings
                    .composite
                    .saturating_sub(timings.preview_upload + timings.preview_output)),
                output_us: us(timings.preview_output),
                ui_us: 0.,
            });
        }

        let render_playhead = request.render_playhead_us();
        let identity = request.snapshot.identity();
        let revision = request.snapshot.revision();
        let should_prefetch = prefetch_forward(request.interactive_scrub, clock)
            && self
                .last_prefetch
                .is_none_or(|(last_identity, last_revision, last)| {
                    last_identity != identity
                        || last_revision != revision
                        || last.abs_diff(render_playhead) >= 200_000
                });

        if should_prefetch {
            self.last_prefetch = Some((identity, revision, render_playhead));
            let _ = scheduler.prefetch_project(
                request.snapshot.project(),
                render_playhead,
                kerframe_media::CUT_LOOKAHEAD_FRAMES,
            );
        }

        let lease = PreviewSlotLease::new(Arc::clone(&self.slots[slot_index].shared));
        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);

        Ok(GpuPreviewImage {
            texture_view: view,
            width,
            height,
            slot: slot_index,
            frame_id,
            lease: Some(lease),
        })
    }
}

impl PreviewRenderer<GpuPreviewImage> {
    /// Spawns the real GPU preview worker backed by the shared [`GpuContext`] compositor and
    /// a persistent [`kerframe_media::MediaEngine`] owned by the worker thread. Frames are written directly into
    /// the [`PREVIEW_RING_SLOTS`]-slot ring's `Rgba8UnormSrgb` (premultiplied linear encoded on
    /// store) textures and exposed as ordinary `wgpu::TextureView`s.
    pub fn spawn_gpu(
        gpu: &Arc<GpuContext>,
        project_dir: Option<PathBuf>,
        config: PreviewRendererConfig,
    ) -> Result<Self, RenderError> {
        Self::spawn_gpu_with_resources(gpu, project_dir, config, HardwareSettings::default())
    }

    /// Spawns the GPU preview worker with explicit hardware decoder settings.
    pub fn spawn_gpu_with_resources(
        gpu: &Arc<GpuContext>,
        project_dir: Option<PathBuf>,
        config: PreviewRendererConfig,
        hardware: HardwareSettings,
    ) -> Result<Self, RenderError> {
        let rings = SharedPacketRingCache::for_hardware(&hardware);
        Self::spawn_gpu_with_resources_and_shared_rings(
            gpu,
            project_dir,
            config,
            hardware,
            Arc::new(rings),
        )
    }

    /// Spawns the GPU preview worker sharing the composition root's packet-ring cache with
    /// audio playback workers.
    pub fn spawn_gpu_with_resources_and_shared_rings(
        gpu: &Arc<GpuContext>,
        project_dir: Option<PathBuf>,
        config: PreviewRendererConfig,
        hardware: HardwareSettings,
        shared_packet_rings: Arc<SharedPacketRingCache>,
    ) -> Result<Self, RenderError> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let hardware_updates = Arc::new(Mutex::new(None));
        let metrics = Arc::new(PreviewMetrics::default());
        let mut worker = GpuPreviewWorker::new(
            Arc::clone(&metrics),
            Arc::clone(gpu),
            project_dir,
            hardware,
            shared_packet_rings,
            Arc::clone(&shutdown),
            Arc::clone(&hardware_updates),
        );

        let activity_gpu = Arc::clone(gpu);
        let activity: ActivityHook = Arc::new(move |active| {
            activity_gpu.set_preview_activity(active);
        });
        let wake_gpu = Arc::clone(gpu);
        let shutdown_wake: ShutdownWake = Arc::new(move || {
            wake_gpu.present_tracker().notify();
        });
        let clock = config.clock.clone();
        let mut renderer = PreviewRenderer::<GpuPreviewImage>::spawn_with_config_and_shutdown(
            move |request: &PreviewRequest| worker.render(request, clock.as_deref()),
            config,
            shutdown,
            Some(activity),
            Some(shutdown_wake),
        )?;
        renderer.metrics = metrics;
        renderer.hardware_updates = Some(hardware_updates);
        Ok(renderer)
    }
}

impl<I: PreviewImage> Drop for PreviewRenderer<I> {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(wake) = &self.shutdown_wake {
            wake();
        }
        {
            let (lock, ready) = &*self.shared;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            ready.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(activity) = &self.activity {
            activity(false);
        }
        // Keep the clock handle alive until the worker has joined.
        drop(self.clock.take());
    }
}

fn wait_worker<I: PreviewImage>(
    shared: &(Mutex<SharedState<I>>, Condvar),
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

fn active_request<I: PreviewImage>(
    shared: &(Mutex<SharedState<I>>, Condvar),
) -> Option<ActiveRequest> {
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

fn render_and_publish<I, F>(
    render: &mut F,
    shared: &(Mutex<SharedState<I>>, Condvar),
    shutdown: &AtomicBool,
    request: &PreviewRequest,
    view_key: [u8; 32],
    epoch: u64,
    hash: [u8; 32],
    next_slot: &mut usize,
) -> RenderOutcome
where
    I: PreviewImage,
    F: FnMut(&PreviewRequest) -> Result<I, RenderError>,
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
    let outcome = render(request);
    match outcome {
        Ok(image) => {
            let preferred = image.preferred_slot();
            let slot = preferred.unwrap_or(*next_slot);
            let frame = Arc::new(PreviewFrame {
                pts_us: request.playhead_us,
                root_node_hash: hash,
                slot,
                image,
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
            // Evict an older completed frame only after this render really publishes;
            // errors and stale results keep the previously ready frames intact.
            state.fallback_frame = None;
            while state.frames.len() >= I::MAX_QUEUED_FRAMES {
                let Some(evict) = state.eviction_index() else {
                    break;
                };
                if let Some(old) = state.frames.remove(evict)
                    && !old.selected.get()
                    && state.playing_at.is_some_and(|p| old.frame.pts_us < p)
                    && let Some(t) = &state.telemetry
                {
                    t.dropped()
                }
            }
            state.frames.push_back(QueuedFrame {
                selected: false.into(),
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
            if preferred.is_none() {
                *next_slot = (*next_slot + 1) % PREVIEW_RING_SLOTS;
            }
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

fn interval_ns(interval: Duration) -> u64 {
    let interval = if interval.is_zero() {
        DEFAULT_VSYNC_INTERVAL
    } else {
        interval
    };

    u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX)
}

fn run_worker<I, F>(
    render: &mut F,
    shared: &Arc<(Mutex<SharedState<I>>, Condvar)>,
    clock: Option<&dyn MasterClock>,
    vsync_ns: &AtomicU64,
    shutdown: &AtomicBool,
    activity: Option<&(dyn Fn(bool) + Send + Sync)>,
) where
    I: PreviewImage,
    F: FnMut(&PreviewRequest) -> Result<I, RenderError>,
{
    let mut next_slot = 0usize;
    let mut last_clock_playhead: Option<TimeUs> = None;
    let mut observed_wake = 0u64;
    let mut activity_state = WorkerActivity::new(activity);

    while !shutdown.load(Ordering::Acquire) {
        let cycle = Instant::now();
        let active = active_request(shared);
        let sample = clock.and_then(MasterClock::snapshot).filter(|s| s.playing);
        let Some(mut active) = active else {
            last_clock_playhead = None;
            activity_state.set(false);
            wait_worker(shared, shutdown, None, &mut observed_wake);
            continue;
        };
        let ns = vsync_ns.load(Ordering::Relaxed);
        let vsync_interval = Duration::from_nanos(ns);
        let vsync_us = ns.div_ceil(1_000) as TimeUs;
        activity_state.set(true);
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
            state.begin_epoch(active.view_key, hash, None);
            active.epoch = state.current_epoch;
        }
        {
            let (lock, _) = shared.as_ref();
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if state.current_epoch == active.epoch {
                state.playing_at = playing_at;
                state.reverse = sample.is_some_and(|sample| sample.speed_num < 0);
            }
        }
        last_clock_playhead = playing_at;
        let mut submit = |request, key| {
            render_and_publish(
                render,
                shared,
                shutdown,
                &request,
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
        if result == RenderOutcome::Failed {
            activity_state.set(false);
        }
        if playing_at.is_some() && result != RenderOutcome::Failed {
            // Use the same clock sample for both frames even if rendering N took a full vsync.
            let ahead_playhead = sample.map_or(playhead.saturating_add(vsync_us), |sample| {
                let target = i128::from(playhead) + i128::from(sample.lookahead_delta_us(vsync_us));
                target.clamp(0, i128::from(TimeUs::MAX)) as TimeUs
            });
            let ahead = active.request.with_playhead(ahead_playhead);
            let ahead = ahead.with_playhead(ahead.render_playhead_us());
            let ahead_hash = ahead.root_node_hash();
            if ahead_hash != hash {
                match submit(ahead, ahead_hash) {
                    RenderOutcome::Stale => continue,
                    RenderOutcome::Failed => activity_state.set(false),
                    RenderOutcome::Cached | RenderOutcome::Published => {}
                }
            }
        }
        if playing_at.is_none() {
            activity_state.set(false);
        }
        drop(active);
        let timeout = playing_at.map(|_| vsync_interval.saturating_sub(cycle.elapsed()));
        wait_worker(shared, shutdown, timeout, &mut observed_wake);
    }
}

#[cfg(test)]
mod tests;
