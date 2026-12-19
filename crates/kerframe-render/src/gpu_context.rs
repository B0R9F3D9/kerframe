//! Unified render context shared by preview, export, MCP renders and headless tests.

use std::sync::{Condvar, Mutex, PoisonError};

use crate::{Compositor, PreviewOverride, RenderDevice, RenderError, RgbaFrame};
use kerframe_core::{Project, TimeUs};
use kerframe_media::FrameProvider;

struct BackgroundState {
    credit: bool,
    running: bool,
    foreground_active: bool,
    closed: bool,
}

struct RunningGuard<'a> {
    pacer: &'a BackgroundPacer,
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .pacer
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.running = false;
        self.pacer.ready.notify_all();
    }
}

/// Serializes optional background GPU work: paced to one submission per foreground frame
/// while foreground is active, and serialized only by `running` during idle.
struct BackgroundPacer {
    state: Mutex<BackgroundState>,
    ready: Condvar,
}

impl BackgroundPacer {
    fn new() -> Self {
        Self {
            state: Mutex::new(BackgroundState {
                credit: true,
                running: false,
                foreground_active: false,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn run<R>(&self, job: impl FnOnce() -> R) -> Option<R> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if state.closed {
                return None;
            }
            if !state.running && (!state.foreground_active || state.credit) {
                break;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.foreground_active {
            state.credit = false;
        }
        state.running = true;
        drop(state);
        let guard = RunningGuard { pacer: self };
        let result = job();
        drop(guard);
        Some(result)
    }

    fn foreground_frame(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.credit = true;
        self.ready.notify_all();
    }

    fn set_foreground_active(&self, active: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.foreground_active != active {
            state.foreground_active = active;
            state.credit = false;
            self.ready.notify_all();
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        self.ready.notify_all();
    }
}

/// Owns the single `wgpu::Device`/`Queue`, cached [`Compositor`], adapter metadata and
/// background-submission pacing used across Kerframe render paths.
pub struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    nv12_storage_supported: bool,
    p010_storage_supported: bool,
    compositor: Mutex<Compositor>,
    background: BackgroundPacer,
}

impl GpuContext {
    /// Creates the unified render device and compiles the shared compositor pipelines.
    pub fn new() -> Result<Self, RenderError> {
        let device = RenderDevice::new_headless()?;
        let compositor = Compositor::new(&device.device)?;
        Ok(Self {
            device: device.device,
            queue: device.queue,
            info: device.info,
            nv12_storage_supported: device.nv12_storage_supported,
            p010_storage_supported: device.p010_storage_supported,
            compositor: Mutex::new(compositor),
            background: BackgroundPacer::new(),
        })
    }

    #[must_use]
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    #[must_use]
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    #[must_use]
    pub fn info(&self) -> &wgpu::AdapterInfo {
        &self.info
    }

    #[must_use]
    pub fn nv12_storage_supported(&self) -> bool {
        self.nv12_storage_supported
    }

    #[must_use]
    pub fn p010_storage_supported(&self) -> bool {
        self.p010_storage_supported
    }

    /// Renders one CPU-visible RGBA8 preview/export frame through the shared compositor.
    pub fn render_rgba8(
        &self,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<RgbaFrame, RenderError> {
        self.render_rgba8_with_override(project, time_us, provider, width, height, None)
    }

    /// Renders one RGBA8 preview frame with an optional transient clip move override that is
    /// applied only to this render call and never mutates the project snapshot.
    pub fn render_rgba8_with_override(
        &self,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        preview_override: Option<&PreviewOverride>,
    ) -> Result<RgbaFrame, RenderError> {
        let compositor = self
            .compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        compositor.render_rgba8_frame_with_override(
            &self.device,
            &self.queue,
            project,
            time_us,
            provider,
            width,
            height,
            preview_override,
        )
    }

    /// Marks a foreground UI frame as completed, granting one background GPU submission
    /// while foreground work is active.
    pub fn foreground_frame_completed(&self) {
        self.background.foreground_frame();
    }

    /// Enables strict foreground pacing during playback/scrub or switches to idle mode where
    /// background jobs run back-to-back (serialized only by execution).
    pub fn set_foreground_active(&self, active: bool) {
        self.background.set_foreground_active(active);
    }

    /// Runs one paced background GPU/CPU job without starving foreground submissions.
    /// Returns `None` when the context is closed while the caller is waiting.
    pub fn run_background_job<R>(&self, job: impl FnOnce() -> R) -> Option<R> {
        self.background.run(job)
    }

    /// Wakes and releases background job waiters before shutdown.
    pub fn close(&self) {
        self.background.close();
    }
}

impl Drop for GpuContext {
    fn drop(&mut self) {
        self.background.close();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::GpuContext;

    #[test]
    fn gpu_context_is_shared_and_paces_background_jobs_when_foreground_active()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        assert!(!context.info().name.is_empty());
        assert!(context.device().limits().max_texture_dimension_2d >= 2048);
        let context = Arc::new(context);
        context.set_foreground_active(true);
        let ran = Arc::new(AtomicUsize::new(0));
        context.foreground_frame_completed();
        assert_eq!(
            context.run_background_job(|| {
                ran.fetch_add(1, Ordering::Relaxed);
            }),
            Some(())
        );
        assert_eq!(ran.load(Ordering::Relaxed), 1);

        let worker_context = Arc::clone(&context);
        let worker_ran = Arc::clone(&ran);
        let handle = std::thread::spawn(move || {
            worker_context.run_background_job(|| {
                worker_ran.fetch_add(1, Ordering::Relaxed);
            })
        });
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(ran.load(Ordering::Relaxed), 1);
        context.foreground_frame_completed();
        assert_eq!(handle.join().map_err(|_| "worker panicked")?, Some(()));
        assert_eq!(ran.load(Ordering::Relaxed), 2);
        Ok(())
    }

    #[test]
    fn background_jobs_do_not_block_on_foreground_credit_while_idle()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let context = Arc::new(context);
        assert_eq!(context.run_background_job(|| 1), Some(1));
        let (done_tx, done_rx) = mpsc::channel();
        let worker_context = Arc::clone(&context);
        let handle = std::thread::spawn(move || {
            worker_context.run_background_job(|| {
                let _ = done_tx.send(2);
            })
        });
        match done_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(value) => assert_eq!(value, 2),
            Err(_) => {
                context.close();
                let _ = handle.join();
                return Err("idle background job waited for foreground credit".into());
            }
        }
        assert_eq!(handle.join().map_err(|_| "worker panicked")?, Some(()));

        context.set_foreground_active(true);
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let worker_context = Arc::clone(&context);
        let handle = std::thread::spawn(move || {
            worker_context.run_background_job(|| {
                let _ = blocked_tx.send(3);
            })
        });
        assert!(blocked_rx.recv_timeout(Duration::from_millis(20)).is_err());
        context.foreground_frame_completed();
        assert_eq!(blocked_rx.recv_timeout(Duration::from_secs(2)), Ok(3));
        assert_eq!(handle.join().map_err(|_| "worker panicked")?, Some(()));
        Ok(())
    }

    #[test]
    fn close_unblocks_waiters_and_panicking_job_releases_running_flag()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let context = Arc::new(context);
        context.set_foreground_active(true);
        context.foreground_frame_completed();
        assert_eq!(context.run_background_job(|| 1), Some(1));
        let worker_context = Arc::clone(&context);
        let handle = std::thread::spawn(move || worker_context.run_background_job(|| 2));
        std::thread::sleep(Duration::from_millis(20));
        context.close();
        assert_eq!(handle.join().map_err(|_| "worker panicked")?, None);

        let Ok(second) = GpuContext::new() else {
            return Ok(());
        };
        let second = Arc::new(second);
        second.set_foreground_active(true);
        second.foreground_frame_completed();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = second.run_background_job(|| panic!("background panic"));
        }));
        assert!(caught.is_err());
        second.foreground_frame_completed();
        assert_eq!(second.run_background_job(|| 3), Some(3));
        Ok(())
    }
}
