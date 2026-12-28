//! Unified render context shared by preview, export, MCP renders and headless tests.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::device::DeviceLostHandler;
use crate::device::background::BackgroundPacer;
use crate::device::present::PreviewPresentTracker;
use crate::scene::PreparedScene;
use crate::{Compositor, FrameTimings, PreviewOverride, RenderDevice, RenderError, RgbaFrame};
use kerframe_core::{Project, TimeUs};
use kerframe_media::FrameProvider;

/// Tier-2 GPU planar output format (`R8`/`RG8` for NV12, `R16`/`RG16` for P010).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanarPixelFormat {
    Nv12,
    P010,
}

/// Validated layout of a Tier-2 GPU planar copy into separate Y/UV plane textures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanarCopyLayout {
    pub format: PlanarPixelFormat,
    pub width: u32,
    pub height: u32,
    pub chroma_width: u32,
    pub chroma_height: u32,
    pub y_format: wgpu::TextureFormat,
    pub uv_format: wgpu::TextureFormat,
    pub y_texel_bytes: u32,
    pub uv_texel_bytes: u32,
}

impl PlanarCopyLayout {
    /// Byte length of the full-resolution Y plane.
    #[must_use]
    pub fn y_byte_len(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * u64::from(self.y_texel_bytes)
    }

    /// Byte length of the half-resolution interleaved UV plane.
    #[must_use]
    pub fn uv_byte_len(&self) -> u64 {
        u64::from(self.chroma_width)
            * u64::from(self.chroma_height)
            * u64::from(self.uv_texel_bytes)
    }
}

/// Result of encoding one Tier-2 GPU planar copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanarCopyReport {
    pub layout: PlanarCopyLayout,
    pub y_bytes_copied: u64,
    pub uv_bytes_copied: u64,
}

/// Owns the single `wgpu::Device`/`Queue`, cached [`Compositor`], adapter metadata and
/// background-submission pacing used across Kerframe render paths.
pub struct GpuContext {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    nv12_storage_supported: bool,
    p010_storage_supported: bool,
    tier2_nv12_supported: bool,
    tier2_p010_supported: bool,
    lost: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
    present_tracker: PreviewPresentTracker,
    pub(super) compositor: Mutex<Compositor>,
    background: BackgroundPacer,
}

impl GpuContext {
    pub fn diagnostics(&self) -> super::GpuDiagnosticDetails {
        super::diagnostics::gpu_details(
            &self.device,
            &self.info,
            self.nv12_storage_supported,
            self.p010_storage_supported,
        )
    }

    /// Creates the unified headless render device and compiles the shared compositor pipelines.
    pub fn new() -> Result<Self, RenderError> {
        let device = RenderDevice::new_headless()?;
        Self::from_render_device(device)
    }

    /// Creates an isolated export-only context; dropping it releases the export device
    /// without affecting the UI context.
    pub fn new_for_export(hardware: &kerframe_core::HardwareSettings) -> Result<Self, RenderError> {
        let device = RenderDevice::new_headless_for_policy(&hardware.gpu_adapter)?;
        Self::from_render_device(device)
    }

    /// Creates the unified render context from an adapter already selected by `iced_wgpu`
    /// (surface-compatible) for the GUI path. The returned device/queue are shared with the UI.
    pub fn from_adapter(
        adapter: &wgpu::Adapter,
        ui_features: wgpu::Features,
        ui_limits: &wgpu::Limits,
        device_lost_handler: Option<DeviceLostHandler>,
    ) -> Result<Self, RenderError> {
        let device = RenderDevice::from_adapter(
            adapter,
            ui_features,
            ui_limits,
            "kerframe-ui",
            device_lost_handler,
        )?;
        Self::from_render_device(device)
    }

    fn from_render_device(device: RenderDevice) -> Result<Self, RenderError> {
        let compositor = Compositor::new(&device.device)?;
        let lost = device.lost_flag();
        let closing = device.closing_flag();
        let present_tracker =
            PreviewPresentTracker::new(device.device.clone(), device.queue.clone());
        Ok(Self {
            device: device.device,
            queue: device.queue,
            info: device.info,
            nv12_storage_supported: device.nv12_storage_supported,
            p010_storage_supported: device.p010_storage_supported,
            tier2_nv12_supported: device.tier2_nv12_supported,
            tier2_p010_supported: device.tier2_p010_supported,
            lost,
            closing,
            present_tracker,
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

    /// Allocates one preview ring target texture with render-attachment and texture-binding usage.
    pub(crate) fn allocate_preview_target(&self, width: u32, height: u32) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-preview-slot"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: {
                let usage =
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
                #[cfg(test)]
                let usage = usage | wgpu::TextureUsages::COPY_SRC;
                usage
            },
            view_formats: &[],
        })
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

    #[must_use]
    pub fn tier2_nv12_supported(&self) -> bool {
        self.tier2_nv12_supported
    }

    #[must_use]
    pub fn tier2_p010_supported(&self) -> bool {
        self.tier2_p010_supported
    }

    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Records that the UI compositor presented a frame (`post_present` hook). The preview
    /// ring uses this signal to return slots only after the GPU has finished sampling them.
    pub fn record_presented(&self) {
        self.present_tracker.record_presented();
    }

    #[must_use]
    pub fn presented_epoch(&self) -> u64 {
        self.present_tracker.presented_epoch()
    }

    pub(crate) fn present_tracker(&self) -> PreviewPresentTracker {
        self.present_tracker.clone()
    }

    #[cfg(test)]
    pub(crate) fn present_tracker_for_test(&self) -> PreviewPresentTracker {
        self.present_tracker.clone()
    }

    #[cfg(test)]
    pub(crate) fn background_pacing_state_for_test(&self) -> (bool, bool) {
        self.background.pacing_state()
    }

    #[cfg(test)]
    pub(crate) fn preview_output_cache_stats(&self) -> (u64, usize) {
        self.compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .preview_output_cache_stats()
    }

    /// Marks an explicit shutdown so later `Destroyed` callbacks are ignored as teardown
    /// instead of triggering crash recovery.
    pub fn begin_shutdown(&self) {
        self.closing.store(true, Ordering::Release);
        self.background.close();
        self.present_tracker.notify();
    }

    /// Preview worker activity hook: true while playback/scrub/preview work is foreground,
    /// false while the worker is idle so background GPU jobs are not paced/blocked. The
    /// preview worker exclusively owns foreground-activity transitions and its cleanup guard.
    pub(crate) fn set_preview_activity(&self, active: bool) {
        self.background.set_foreground_active(active);
    }

    /// Renders a preview frame through the shared compositor directly into `target_view`
    /// (`Rgba8UnormSrgb`, matching the logical width/height 1:1). Scene preparation and
    /// provider decoding run outside the compositor mutex and validation error scope; only the
    /// GPU submission part is serialized. Failed renders never credit background pacing and do
    /// not change foreground activity: the calling preview worker owns that transition.
    pub(crate) fn render_preview_to_view(
        &self,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        preview_override: Option<&PreviewOverride>,
        options: crate::SceneRenderOptions,
        target_view: &wgpu::TextureView,
    ) -> Result<(u64, FrameTimings), RenderError> {
        if self.is_lost() {
            return Err(RenderError::DeviceLost(
                "UI GPU device was lost before preview render".to_owned(),
            ));
        }
        Compositor::validate_preview_target(&self.device, project, width, height, target_view)?;
        let limits = self.device.limits();
        let PreparedScene {
            layers,
            decode_time,
        } = crate::scene::prepare_scene_with_override_and_options(
            project,
            time_us,
            provider,
            width,
            height,
            limits.max_texture_dimension_2d,
            preview_override,
            options,
        );
        let result = {
            let compositor = self
                .compositor
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            compositor.render_prepared_preview_texture(
                &self.device,
                &self.queue,
                width,
                height,
                &layers,
                decode_time,
                target_view,
            )
        };
        let timings = result?;
        // Register completion strictly after the compositor's queue submission.
        let ticket = self.present_tracker.register_submit();
        self.background.foreground_frame();
        Ok((ticket, timings))
    }

    /// Validates and returns the Tier-2 GPU planar copy layout for `format` and `width`/`height`.
    pub fn planar_copy_layout(
        &self,
        format: PlanarPixelFormat,
        width: u32,
        height: u32,
    ) -> Result<PlanarCopyLayout, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidConfig(format!(
                "planar copy dimensions must be positive, got {width}x{height}"
            )));
        }
        if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(RenderError::OddDimensions { width, height });
        }
        let max_dim = self.device.limits().max_texture_dimension_2d;
        if width > max_dim || height > max_dim {
            return Err(RenderError::InvalidConfig(format!(
                "planar copy dimensions {width}x{height} exceed max_texture_dimension_2d {max_dim}"
            )));
        }
        let supported = match format {
            PlanarPixelFormat::Nv12 => self.tier2_nv12_supported,
            PlanarPixelFormat::P010 => self.tier2_p010_supported,
        };
        if !supported {
            return Err(RenderError::InvalidConfig(format!(
                "Tier-2 GPU planar copy for {format:?} is unavailable on this adapter/backend (requires separate-plane storage-write support{})",
                if format == PlanarPixelFormat::P010 {
                    " and TEXTURE_FORMAT_16BIT_NORM"
                } else {
                    ""
                }
            )));
        }
        let (y_format, uv_format, y_texel_bytes, uv_texel_bytes) = match format {
            PlanarPixelFormat::Nv12 => (
                wgpu::TextureFormat::R8Unorm,
                wgpu::TextureFormat::Rg8Unorm,
                1,
                2,
            ),
            PlanarPixelFormat::P010 => (
                wgpu::TextureFormat::R16Unorm,
                wgpu::TextureFormat::Rg16Unorm,
                2,
                4,
            ),
        };
        Ok(PlanarCopyLayout {
            format,
            width,
            height,
            chroma_width: width / 2,
            chroma_height: height / 2,
            y_format,
            uv_format,
            y_texel_bytes,
            uv_texel_bytes,
        })
    }

    /// Encodes a GPU-only copy of separate source planes into separate destination plane
    /// textures (for example plane textures backed by an `AVHWFramesContext` surface). The
    /// backend lowers these copies to `CopyTextureRegion` (DX12) / `vkCmdCopyImage` (Vulkan) /
    /// Metal blit commands with zero PCIe traffic.
    pub fn encode_tier2_planar_copy(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        layout: PlanarCopyLayout,
        source_y: &wgpu::Texture,
        source_uv: &wgpu::Texture,
        destination_y: &wgpu::Texture,
        destination_uv: &wgpu::Texture,
    ) -> Result<PlanarCopyReport, RenderError> {
        let expected = self.planar_copy_layout(layout.format, layout.width, layout.height)?;
        if expected != layout {
            return Err(RenderError::InvalidConfig(format!(
                "planar copy layout mismatch: expected {expected:?}, got {layout:?}"
            )));
        }
        validate_planar_texture(
            "source Y",
            source_y,
            layout.y_format,
            layout.width,
            layout.height,
            wgpu::TextureUsages::COPY_SRC,
        )?;
        validate_planar_texture(
            "source UV",
            source_uv,
            layout.uv_format,
            layout.chroma_width,
            layout.chroma_height,
            wgpu::TextureUsages::COPY_SRC,
        )?;
        validate_planar_texture(
            "destination Y",
            destination_y,
            layout.y_format,
            layout.width,
            layout.height,
            wgpu::TextureUsages::COPY_DST,
        )?;
        validate_planar_texture(
            "destination UV",
            destination_uv,
            layout.uv_format,
            layout.chroma_width,
            layout.chroma_height,
            wgpu::TextureUsages::COPY_DST,
        )?;
        encoder.copy_texture_to_texture(
            source_y.as_image_copy(),
            destination_y.as_image_copy(),
            wgpu::Extent3d {
                width: layout.width,
                height: layout.height,
                depth_or_array_layers: 1,
            },
        );
        encoder.copy_texture_to_texture(
            source_uv.as_image_copy(),
            destination_uv.as_image_copy(),
            wgpu::Extent3d {
                width: layout.chroma_width,
                height: layout.chroma_height,
                depth_or_array_layers: 1,
            },
        );
        Ok(PlanarCopyReport {
            layout,
            y_bytes_copied: layout.y_byte_len(),
            uv_bytes_copied: layout.uv_byte_len(),
        })
    }

    /// Renders a full-resolution still frame at `time_us` through the shared compositor and
    /// atomically writes PNG/JPEG. Runs as a paced background job so foreground preview work
    /// keeps priority; call from a blocking worker, never directly on the UI thread.
    pub fn export_still_frame(
        &self,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        path: &std::path::Path,
        format: Option<crate::still::StillFormat>,
    ) -> Result<crate::still::StillFrameResult, RenderError> {
        if self.is_lost() {
            return Err(RenderError::DeviceLost(
                "GPU device was lost before still frame export".to_owned(),
            ));
        }
        let job = || {
            let compositor = self
                .compositor
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            crate::still::export_still_frame(
                &self.device,
                &self.queue,
                &compositor,
                project,
                time_us,
                provider,
                path,
                format,
            )
        };
        self.run_background_job(job).unwrap_or_else(|| {
            Err(RenderError::DeviceLost(
                "render context closed before still frame export".to_owned(),
            ))
        })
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
        self.render_rgba8_with_override_and_options(
            project,
            time_us,
            provider,
            width,
            height,
            preview_override,
            crate::SceneRenderOptions::default(),
        )
    }

    /// Renders RGBA8 with preview override and scene render options (preview-only FX bypass).
    pub fn render_rgba8_with_override_and_options(
        &self,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        preview_override: Option<&PreviewOverride>,
        options: crate::SceneRenderOptions,
    ) -> Result<RgbaFrame, RenderError> {
        let compositor = self
            .compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        compositor.render_rgba8_frame_with_override_and_options(
            &self.device,
            &self.queue,
            project,
            time_us,
            provider,
            width,
            height,
            preview_override,
            options,
        )
    }

    /// Rebuilds the shared compositor caches (shader/pipeline objects, layer textures and
    /// output staging) without touching the project or the underlying device. The previous
    /// compositor remains installed if the rebuild fails.
    pub fn reset_pipeline_cache(&self) -> Result<(), RenderError> {
        let fresh = Compositor::new(&self.device)?;
        let mut compositor = self
            .compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        compositor.reset_pipeline_cache();
        *compositor = fresh;
        Ok(())
    }

    /// Releases idle L1 layer textures and output staging resources, returning the measured
    /// converted-layer bytes evicted.
    pub fn purge_l1_cache(&self) -> u64 {
        let compositor = self
            .compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let bytes = compositor.cached_layer_texture_bytes() as u64;
        compositor.reset_pipeline_cache();
        bytes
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
        self.begin_shutdown();
    }
}

fn validate_planar_texture(
    role: &str,
    texture: &wgpu::Texture,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    required_usage: wgpu::TextureUsages,
) -> Result<(), RenderError> {
    if texture.format() != format {
        return Err(RenderError::InvalidConfig(format!(
            "planar copy {role} texture format {:?} does not match expected {format:?}",
            texture.format()
        )));
    }
    if texture.width() != width || texture.height() != height {
        return Err(RenderError::InvalidConfig(format!(
            "planar copy {role} texture is {}x{}, expected {width}x{height}",
            texture.width(),
            texture.height()
        )));
    }
    if !texture.usage().contains(required_usage) {
        return Err(RenderError::InvalidConfig(format!(
            "planar copy {role} texture is missing {required_usage:?} usage"
        )));
    }
    if texture.dimension() != wgpu::TextureDimension::D2 {
        return Err(RenderError::InvalidConfig(format!(
            "planar copy {role} texture must be D2, got {:?}",
            texture.dimension()
        )));
    }
    let ext = texture.size();
    if ext.depth_or_array_layers != 1 {
        return Err(RenderError::InvalidConfig(format!(
            "planar copy {role} texture must be a single-layer D2 texture, got {} layers",
            ext.depth_or_array_layers
        )));
    }
    if texture.sample_count() != 1 {
        return Err(RenderError::InvalidConfig(format!(
            "planar copy {role} texture must be single-sampled, got sample_count {}",
            texture.sample_count()
        )));
    }
    Ok(())
}

impl Drop for GpuContext {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        self.background.close();
        self.present_tracker.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::{GpuContext, PlanarPixelFormat};
    use crate::RenderError;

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
        crate::test_support::pause(Duration::from_millis(20));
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
        crate::test_support::pause(Duration::from_millis(20));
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

    fn create_plane_texture(
        device: &wgpu::Device,
        label: &str,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        usage: wgpu::TextureUsages,
    ) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    }

    fn readback_plane(
        context: &GpuContext,
        texture: &wgpu::Texture,
        row_bytes: usize,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let aligned = row_bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
        let height = texture.height() as usize;
        let buffer = context.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("tier2-test-readback"),
            size: (aligned * height) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder =
            context
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("tier2-test-readback"),
                });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(aligned as u32),
                    rows_per_image: Some(height as u32),
                },
            },
            wgpu::Extent3d {
                width: texture.width(),
                height: texture.height(),
                depth_or_array_layers: 1,
            },
        );
        let submission = context.queue().submit(Some(encoder.finish()));
        let (tx, rx) = mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        context.device().poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(10)),
        })?;
        rx.recv_timeout(Duration::from_secs(10))??;
        let mapped = buffer.slice(..).get_mapped_range();
        let mut out = Vec::with_capacity(row_bytes * height);
        for row in 0..height {
            let start = row * aligned;
            out.extend_from_slice(&mapped[start..start + row_bytes]);
        }
        drop(mapped);
        buffer.unmap();
        Ok(out)
    }

    #[test]
    fn tier2_planar_copy_validates_layout_and_copies_gpu_planes()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        // Validation must reject odd or zero dimensions before touching support.
        assert!(matches!(
            context.planar_copy_layout(PlanarPixelFormat::Nv12, 3, 2),
            Err(RenderError::OddDimensions { .. })
        ));
        assert!(matches!(
            context.planar_copy_layout(PlanarPixelFormat::Nv12, 0, 2),
            Err(RenderError::InvalidConfig(_))
        ));
        if !context.tier2_nv12_supported() {
            assert!(matches!(
                context.planar_copy_layout(PlanarPixelFormat::Nv12, 4, 2),
                Err(RenderError::InvalidConfig(_))
            ));
            return Ok(());
        }
        let layout = context.planar_copy_layout(PlanarPixelFormat::Nv12, 4, 2)?;
        let copy_usage = wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING;
        let source_y = create_plane_texture(
            context.device(),
            "tier2-source-y",
            layout.y_format,
            layout.width,
            layout.height,
            copy_usage,
        );
        let source_uv = create_plane_texture(
            context.device(),
            "tier2-source-uv",
            layout.uv_format,
            layout.chroma_width,
            layout.chroma_height,
            copy_usage,
        );
        let destination_y = create_plane_texture(
            context.device(),
            "tier2-dest-y",
            layout.y_format,
            layout.width,
            layout.height,
            copy_usage,
        );
        let destination_uv = create_plane_texture(
            context.device(),
            "tier2-dest-uv",
            layout.uv_format,
            layout.chroma_width,
            layout.chroma_height,
            copy_usage,
        );
        let y_data = vec![16_u8, 32, 64, 128, 200, 235, 17, 18];
        let uv_data = vec![128_u8, 64, 200, 96];
        context.queue().write_texture(
            source_y.as_image_copy(),
            &y_data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(layout.width),
                rows_per_image: Some(layout.height),
            },
            wgpu::Extent3d {
                width: layout.width,
                height: layout.height,
                depth_or_array_layers: 1,
            },
        );
        context.queue().write_texture(
            source_uv.as_image_copy(),
            &uv_data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(layout.chroma_width * layout.uv_texel_bytes),
                rows_per_image: Some(layout.chroma_height),
            },
            wgpu::Extent3d {
                width: layout.chroma_width,
                height: layout.chroma_height,
                depth_or_array_layers: 1,
            },
        );
        let mut encoder =
            context
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("tier2-copy-test"),
                });
        let report = context.encode_tier2_planar_copy(
            &mut encoder,
            layout,
            &source_y,
            &source_uv,
            &destination_y,
            &destination_uv,
        )?;
        assert_eq!(report.y_bytes_copied, 8);
        assert_eq!(report.uv_bytes_copied, 4);
        context.queue().submit(Some(encoder.finish()));
        assert_eq!(
            readback_plane(&context, &destination_y, layout.width as usize)?,
            y_data
        );
        assert_eq!(
            readback_plane(
                &context,
                &destination_uv,
                (layout.chroma_width * layout.uv_texel_bytes) as usize
            )?,
            uv_data
        );

        // Wrong plane format/usage/size must be rejected with typed errors.
        let wrong_format = create_plane_texture(
            context.device(),
            "tier2-wrong-format",
            wgpu::TextureFormat::Rgba8Unorm,
            layout.width,
            layout.height,
            copy_usage,
        );
        let mut encoder = context
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        assert!(matches!(
            context.encode_tier2_planar_copy(
                &mut encoder,
                layout,
                &wrong_format,
                &source_uv,
                &destination_y,
                &destination_uv,
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        let missing_copy_dst = create_plane_texture(
            context.device(),
            "tier2-missing-usage",
            layout.y_format,
            layout.width,
            layout.height,
            wgpu::TextureUsages::TEXTURE_BINDING,
        );
        assert!(matches!(
            context.encode_tier2_planar_copy(
                &mut encoder,
                layout,
                &source_y,
                &source_uv,
                &missing_copy_dst,
                &destination_uv,
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        let wrong_size = create_plane_texture(
            context.device(),
            "tier2-wrong-size",
            layout.y_format,
            layout.width * 2,
            layout.height,
            copy_usage,
        );
        assert!(matches!(
            context.encode_tier2_planar_copy(
                &mut encoder,
                layout,
                &source_y,
                &source_uv,
                &wrong_size,
                &destination_uv,
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        Ok(())
    }

    use kerframe_core::{
        Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, ColorMetadata,
        PixelFormat, Project, Rational, Track, TrackId, TrackKind,
    };
    use kerframe_media::{FrameProvider, FrameRequest, FrameSet, MediaError, VideoFrame};

    struct PreviewMediaProvider {
        frame: VideoFrame,
    }

    impl FrameProvider for PreviewMediaProvider {
        fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
            Ok(FrameSet::single(self.frame.clone()))
        }
    }

    struct UnusedProvider;

    impl FrameProvider for UnusedProvider {
        fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
            Err(MediaError::Other("unused provider".to_owned()))
        }
    }

    fn preview_media_project(
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    ) -> (Project, PreviewMediaProvider) {
        let asset = kerframe_core::online_asset(Asset::new(
            AssetId::from("media"),
            AssetKind::Image,
            "media.raw",
            "",
            AssetMetadata {
                width,
                height,
                pixel_format: PixelFormat::Rgba,
                ..AssetMetadata::default()
            },
        ));
        let mut project = Project::new(CanvasSettings {
            width,
            height,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        project.assets.insert(asset.id.clone(), Arc::new(asset));
        let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "Video");
        track.clips.push(Arc::new(Clip::new_media(
            ClipId::from("clip"),
            AssetId::from("media"),
            0,
            0,
            1_000_000,
        )));
        project.push_track(track);
        let frame = VideoFrame::rgba8(width, height, pixels, ColorMetadata::default(), 0);
        (project, PreviewMediaProvider { frame })
    }

    fn create_preview_target(
        context: &GpuContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = context.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("preview-target-test"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    #[test]
    fn preview_output_bind_group_cache_reuses_on_same_work_and_clears_on_resize_clear()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let pixels = vec![255_u8; 4 * 4 * 4];
        let (project, mut provider) = preview_media_project(4, 4, pixels);
        let (_small_tex, small_view) =
            create_preview_target(&context, 4, 4, wgpu::TextureFormat::Rgba8UnormSrgb);
        let (_large_tex, large_view) =
            create_preview_target(&context, 8, 8, wgpu::TextureFormat::Rgba8UnormSrgb);
        assert_eq!(context.preview_output_cache_stats(), (0, 0));
        context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            4,
            4,
            None,
            crate::SceneRenderOptions::default(),
            &small_view,
        )?;
        assert_eq!(context.preview_output_cache_stats(), (1, 1));
        context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            4,
            4,
            None,
            crate::SceneRenderOptions::default(),
            &small_view,
        )?;
        assert_eq!(
            context.preview_output_cache_stats(),
            (1, 1),
            "stable work view must reuse the cached preview bind group"
        );
        // Resize recreates the work texture/view and invalidates the old bind group.
        context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            8,
            8,
            None,
            crate::SceneRenderOptions::default(),
            &large_view,
        )?;
        assert_eq!(context.preview_output_cache_stats(), (2, 1));
        context
            .compositor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear_output_buffer_pool();
        assert_eq!(context.preview_output_cache_stats(), (2, 0));
        context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            8,
            8,
            None,
            crate::SceneRenderOptions::default(),
            &large_view,
        )?;
        assert_eq!(context.preview_output_cache_stats(), (3, 1));
        Ok(())
    }

    #[test]
    fn preview_target_validation_runs_before_decode_and_checks_srgb_1to1()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let pixels = vec![0_u8; 4 * 4 * 4];
        let (project, mut provider) = preview_media_project(4, 4, pixels);
        let (_wrong_size_tex, wrong_size_view) =
            create_preview_target(&context, 2, 2, wgpu::TextureFormat::Rgba8UnormSrgb);
        assert!(matches!(
            context.render_preview_to_view(
                &project,
                0,
                &mut provider,
                4,
                4,
                None,
                crate::SceneRenderOptions::default(),
                &wrong_size_view
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        let (_wrong_format_tex, wrong_format_view) =
            create_preview_target(&context, 4, 4, wgpu::TextureFormat::Rgba8Unorm);
        assert!(matches!(
            context.render_preview_to_view(
                &project,
                0,
                &mut provider,
                4,
                4,
                None,
                crate::SceneRenderOptions::default(),
                &wrong_format_view
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        Ok(())
    }

    struct BlockingProvider {
        started: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        frame: VideoFrame,
    }

    impl FrameProvider for BlockingProvider {
        fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
            let _ = self.started.send(());
            let _ = self.release.recv_timeout(Duration::from_secs(5));
            Ok(FrameSet::single(self.frame.clone()))
        }
    }

    #[test]
    fn preview_decode_does_not_hold_compositor_lock_or_validation_scope()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let context = Arc::new(context);
        let (project, _) = preview_media_project(16, 16, vec![200_u8; 16 * 16 * 4]);
        let (_target_tex, target_view) =
            create_preview_target(&context, 16, 16, wgpu::TextureFormat::Rgba8UnormSrgb);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let frame = VideoFrame::rgba8(
            16,
            16,
            vec![200_u8; 16 * 16 * 4],
            ColorMetadata::default(),
            0,
        );
        let mut provider = BlockingProvider {
            started: started_tx,
            release: release_rx,
            frame,
        };
        let (preview_tx, preview_rx) = mpsc::channel();
        let preview_context = Arc::clone(&context);
        let preview_handle = std::thread::spawn(move || {
            let result = preview_context.render_preview_to_view(
                &project,
                0,
                &mut provider,
                16,
                16,
                None,
                crate::SceneRenderOptions::default(),
                &target_view,
            );
            let _ = preview_tx.send(result);
        });
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "blocking preview provider did not start")?;
        // While preview decode is blocked, another compositor render must proceed: the
        // provider is outside the compositor mutex and validation error scope.
        let (done_tx, done_rx) = mpsc::channel();
        let render_context = Arc::clone(&context);
        let render_handle = std::thread::spawn(move || {
            let mut empty = UnusedProvider;
            let empty_project = Project::new(CanvasSettings::default());
            let result = render_context.render_rgba8_with_override(
                &empty_project,
                0,
                &mut empty,
                16,
                16,
                None,
            );
            let _ = done_tx.send(result.map(|frame| frame.data.len()));
        });
        let Ok(other_result) = done_rx.recv_timeout(Duration::from_secs(2)) else {
            let _ = release_tx.send(());
            let _ = preview_handle.join();
            let _ = render_handle.join();
            return Err("compositor remained locked during preview provider decode".into());
        };
        assert!(
            other_result.is_ok(),
            "concurrent render failed: {other_result:?}"
        );
        let _ = release_tx.send(());
        let preview_result = preview_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "preview render did not finish after release")?;
        assert!(
            preview_result.is_ok(),
            "preview render failed: {preview_result:?}"
        );
        preview_handle
            .join()
            .map_err(|_| "preview thread panicked")?;
        render_handle.join().map_err(|_| "render thread panicked")?;
        Ok(())
    }

    #[test]
    fn preview_success_credits_background_once_and_error_or_close_never_hangs()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let context = Arc::new(context);
        let pixels = vec![100_u8; 8 * 8 * 4];
        let (project, mut provider) = preview_media_project(8, 8, pixels);
        let (_target_tex, target_view) =
            create_preview_target(&context, 8, 8, wgpu::TextureFormat::Rgba8UnormSrgb);
        context.set_foreground_active(true);
        context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            8,
            8,
            None,
            crate::SceneRenderOptions::default(),
            &target_view,
        )?;
        let (first_tx, first_rx) = mpsc::channel();
        let first_context = Arc::clone(&context);
        let first = std::thread::spawn(move || {
            first_context.run_background_job(|| {
                let _ = first_tx.send(());
            })
        });
        first_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "successful foreground preview did not grant background credit")?;
        assert_eq!(first.join().map_err(|_| "first job panicked")?, Some(()));

        let (second_tx, second_rx) = mpsc::channel();
        let second_context = Arc::clone(&context);
        let second = std::thread::spawn(move || {
            second_context.run_background_job(|| {
                let _ = second_tx.send(());
            })
        });
        assert!(
            second_rx.recv_timeout(Duration::from_millis(30)).is_err(),
            "one foreground frame must not grant duplicate background credits"
        );
        context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            8,
            8,
            None,
            crate::SceneRenderOptions::default(),
            &target_view,
        )?;
        second_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "second foreground frame did not grant credit")?;
        assert_eq!(second.join().map_err(|_| "second job panicked")?, Some(()));

        // A failed foreground render does not credit the background; the preview worker's
        // cleanup guard owns the activity release, and releasing it unblocks waiters.
        let (_bad_tex, bad_view) =
            create_preview_target(&context, 4, 4, wgpu::TextureFormat::Rgba8UnormSrgb);
        let (third_tx, third_rx) = mpsc::channel();
        let third_context = Arc::clone(&context);
        let third = std::thread::spawn(move || {
            third_context.run_background_job(|| {
                let _ = third_tx.send(());
            })
        });
        assert!(
            third_rx.recv_timeout(Duration::from_millis(30)).is_err(),
            "active pacing should hold the next job before the error"
        );
        assert!(
            context
                .render_preview_to_view(
                    &project,
                    0,
                    &mut provider,
                    8,
                    8,
                    None,
                    crate::SceneRenderOptions::default(),
                    &bad_view
                )
                .is_err()
        );
        assert!(
            third_rx.recv_timeout(Duration::from_millis(30)).is_err(),
            "a failed render must not credit or release foreground activity by itself"
        );
        context.set_foreground_active(false);
        third_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "worker activity cleanup left background job blocked")?;
        assert_eq!(third.join().map_err(|_| "third job panicked")?, Some(()));

        // Closing the context releases waiters during active foreground pacing.
        context.set_foreground_active(true);
        let (fourth_tx, fourth_rx) = mpsc::channel();
        let fourth_context = Arc::clone(&context);
        let fourth = std::thread::spawn(move || {
            fourth_context
                .run_background_job(|| {
                    let _ = fourth_tx.send(());
                })
                .is_some()
        });
        assert!(fourth_rx.recv_timeout(Duration::from_millis(30)).is_err());
        context.close();
        assert!(!fourth.join().map_err(|_| "fourth job panicked")?);
        Ok(())
    }

    #[test]
    fn spawn_gpu_activity_idle_and_error_do_not_block_background_jobs()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let context = Arc::new(context);
        let mut project = Project::new(CanvasSettings {
            width: 32,
            height: 18,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            kerframe_core::TextClipData::plain("pacing"),
            0,
            1_000_000,
        )));
        project.push_track(track);
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, project));
        let renderer = crate::PreviewRenderer::spawn_gpu(
            &context,
            None,
            crate::PreviewRendererConfig {
                clock: None,
                vsync_interval: Duration::from_millis(16),
            },
        )?;
        let req = crate::PreviewRequest {
            snapshot: Arc::clone(&snapshot),
            playhead_us: 0,
            preview_scale: crate::PreviewScale::Full,
            viewport_width: 32,
            viewport_height: 18,
            preview_override: None,
            interactive_scrub: false,
            bypass_all_fx: false,
            scrub_min_scale: crate::PreviewScale::Eighth,
        };
        renderer.request(req);
        if renderer.wait_rendered(1, Duration::from_secs(5)).is_none() {
            return Err("spawn_gpu did not render initial frame".into());
        }
        let (tx, rx) = mpsc::channel();
        let job_context = Arc::clone(&context);
        let handle = std::thread::spawn(move || {
            job_context.run_background_job(|| {
                let _ = tx.send(());
            })
        });
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "idle preview blocked background job")?;
        assert_eq!(handle.join().map_err(|_| "job panicked")?, Some(()));

        // Invalid preview target causes a render error; activity must return to idle and
        // background jobs must not be left waiting on a credit.
        let invalid_snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(
            2,
            Project::new(CanvasSettings {
                width: 0,
                height: 0,
                ..CanvasSettings::default()
            }),
        ));
        let bad_req = crate::PreviewRequest {
            snapshot: invalid_snapshot,
            playhead_us: 0,
            preview_scale: crate::PreviewScale::Full,
            viewport_width: 32,
            viewport_height: 18,
            preview_override: None,
            interactive_scrub: false,
            bypass_all_fx: false,
            scrub_min_scale: crate::PreviewScale::Eighth,
        };
        renderer.request(bad_req);
        let deadline = crate::test_support::deadline(Duration::from_secs(3));
        while renderer.current_error().is_none() {
            if deadline.expired() {
                return Err("invalid preview request did not fail".into());
            }
            crate::test_support::pause(Duration::from_millis(2));
        }
        let (tx, rx) = mpsc::channel();
        let job_context = Arc::clone(&context);
        let handle = std::thread::spawn(move || {
            job_context.run_background_job(|| {
                let _ = tx.send(());
            })
        });
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "failed preview left background job blocked")?;
        assert_eq!(handle.join().map_err(|_| "job panicked")?, Some(()));
        drop(renderer);
        Ok(())
    }

    struct ManualPreviewClock {
        playhead: std::sync::atomic::AtomicI64,
        playing: std::sync::atomic::AtomicBool,
    }

    impl ManualPreviewClock {
        fn new(playhead_us: i64, playing: bool) -> Self {
            Self {
                playhead: std::sync::atomic::AtomicI64::new(playhead_us),
                playing: std::sync::atomic::AtomicBool::new(playing),
            }
        }

        fn set(&self, playhead_us: i64, playing: bool) {
            self.playhead.store(playhead_us, Ordering::Release);
            self.playing.store(playing, Ordering::Release);
        }
    }

    impl crate::MasterClock for ManualPreviewClock {
        fn snapshot(&self) -> Option<crate::ClockSample> {
            Some(crate::ClockSample {
                playhead_us: self.playhead.load(Ordering::Acquire),
                playing: self.playing.load(Ordering::Acquire),
                speed_num: 1,
                speed_den: 1,
            })
        }
    }

    fn pacing_test_project() -> Project {
        let mut project = Project::new(CanvasSettings {
            width: 32,
            height: 18,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            kerframe_core::TextClipData::plain("pacing"),
            0,
            2_000_000,
        )));
        project.push_track(track);
        project
    }

    fn pacing_request(
        snapshot: Arc<kerframe_core::ProjectSnapshot>,
        playhead_us: i64,
    ) -> crate::PreviewRequest {
        crate::PreviewRequest {
            snapshot,
            playhead_us,
            preview_scale: crate::PreviewScale::Full,
            viewport_width: 32,
            viewport_height: 18,
            preview_override: None,
            interactive_scrub: false,
            bypass_all_fx: false,
            scrub_min_scale: crate::PreviewScale::Eighth,
        }
    }

    #[test]
    fn preview_worker_error_and_recovery_control_foreground_pacing()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let context = Arc::new(context);
        let valid = Arc::new(kerframe_core::ProjectSnapshot::new(
            1,
            pacing_test_project(),
        ));
        let invalid = Arc::new(kerframe_core::ProjectSnapshot::new(
            2,
            Project::new(CanvasSettings {
                width: 0,
                height: 0,
                ..CanvasSettings::default()
            }),
        ));
        let recovered = Arc::new(kerframe_core::ProjectSnapshot::new(
            3,
            pacing_test_project(),
        ));
        let clock = Arc::new(ManualPreviewClock::new(0, true));
        let clock_trait: Arc<dyn crate::MasterClock> = Arc::<ManualPreviewClock>::clone(&clock);
        let renderer = crate::PreviewRenderer::spawn_gpu(
            &context,
            None,
            crate::PreviewRendererConfig {
                clock: Some(clock_trait),
                vsync_interval: Duration::from_millis(40),
            },
        )?;
        renderer.request(pacing_request(Arc::clone(&valid), 0));
        if renderer.wait_rendered(2, Duration::from_secs(5)).is_none() {
            return Err("initial playback current+lookahead frames did not render".into());
        }
        let (active, credit) = context.background_pacing_state_for_test();
        assert!(active, "active playback must hold foreground pacing");
        assert!(
            credit,
            "a successful preview submission credits one background job"
        );

        // One foreground submission grants one job; the boolean credit does not accumulate.
        assert_eq!(context.run_background_job(|| 1), Some(1));
        let (active, credit) = context.background_pacing_state_for_test();
        assert!(active);
        assert!(!credit, "the consumed credit must be cleared");
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let job_context = Arc::clone(&context);
        let blocked_job = std::thread::spawn(move || {
            job_context.run_background_job(|| {
                let _ = blocked_tx.send(1);
            })
        });
        assert!(
            blocked_rx.recv_timeout(Duration::from_millis(60)).is_err(),
            "active playback without new GPU submits must not grant extra credits"
        );

        // Next foreground frame completes and unblocks exactly that pending background job.
        clock.set(100_000, true);
        renderer.wake();
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "next foreground preview frame did not grant a credit")?;
        assert_eq!(
            blocked_job.join().map_err(|_| "blocked job panicked")?,
            Some(())
        );
        // Wait for the lookahead submission of this clock sample so its credit is settled.
        if renderer.wait_rendered(4, Duration::from_secs(5)).is_none() {
            return Err("playback lookahead after clock advance did not render".into());
        }
        // Consume the settled boolean credit, then verify another job blocks.
        assert_eq!(context.run_background_job(|| 2), Some(2));
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let job_context = Arc::clone(&context);
        let blocked_job = std::thread::spawn(move || {
            job_context.run_background_job(|| {
                let _ = blocked_tx.send(2);
            })
        });
        assert!(
            blocked_rx.recv_timeout(Duration::from_millis(60)).is_err(),
            "settled playback must block background jobs without a new foreground frame"
        );

        // A failed foreground render releases background waiters without granting credit.
        let rendered_before_error = renderer.rendered_count();
        renderer.request(pacing_request(Arc::clone(&invalid), 100_000));
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "preview render error left background job blocked")?;
        assert_eq!(
            blocked_job.join().map_err(|_| "blocked job panicked")?,
            Some(())
        );
        let deadline = crate::test_support::deadline(Duration::from_secs(2));
        while renderer.current_error().is_none() {
            if deadline.expired() {
                return Err("invalid preview request did not surface an error".into());
            }
            crate::test_support::pause(Duration::from_millis(2));
        }
        let deadline = crate::test_support::deadline(Duration::from_secs(2));
        while context.background_pacing_state_for_test().0 {
            if deadline.expired() {
                return Err("worker error did not release foreground activity".into());
            }
            crate::test_support::pause(Duration::from_millis(1));
        }
        let (active, credit) = context.background_pacing_state_for_test();
        assert!(!active, "worker error must release foreground activity");
        assert!(!credit, "failed foreground render must not grant credit");
        assert_eq!(renderer.rendered_count(), rendered_before_error);

        // A subsequent valid request restores active playback pacing and credits one job.
        renderer.request(pacing_request(Arc::clone(&recovered), 100_000));
        if renderer
            .wait_rendered(rendered_before_error + 2, Duration::from_secs(5))
            .is_none()
        {
            return Err("recovered playback frames did not render".into());
        }
        let (active, credit) = context.background_pacing_state_for_test();
        assert!(
            active,
            "valid playback after an error must restore foreground activity"
        );
        assert!(credit);
        assert_eq!(context.run_background_job(|| 3), Some(3));
        let (blocked_tx, blocked_rx) = mpsc::channel();
        let job_context = Arc::clone(&context);
        let blocked_job = std::thread::spawn(move || {
            job_context.run_background_job(|| {
                let _ = blocked_tx.send(3);
            })
        });
        assert!(
            blocked_rx.recv_timeout(Duration::from_millis(60)).is_err(),
            "recovered playback must pace background jobs again"
        );
        clock.set(200_000, true);
        renderer.wake();
        blocked_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "recovered playback frame did not grant a credit")?;
        assert_eq!(
            blocked_job.join().map_err(|_| "blocked job panicked")?,
            Some(())
        );
        drop(renderer);
        let (active, credit) = context.background_pacing_state_for_test();
        assert!(!active, "dropping the preview worker releases activity");
        assert!(!credit);
        Ok(())
    }

    #[test]
    fn tier2_p010_planar_copy_and_texture_geometry_validation()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        if !context.tier2_p010_supported() {
            assert!(matches!(
                context.planar_copy_layout(PlanarPixelFormat::P010, 4, 2),
                Err(RenderError::InvalidConfig(_))
            ));
        } else {
            let layout = context.planar_copy_layout(PlanarPixelFormat::P010, 4, 2)?;
            let copy_usage = wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::TEXTURE_BINDING;
            let source_y = create_plane_texture(
                context.device(),
                "p010-source-y",
                layout.y_format,
                layout.width,
                layout.height,
                copy_usage,
            );
            let source_uv = create_plane_texture(
                context.device(),
                "p010-source-uv",
                layout.uv_format,
                layout.chroma_width,
                layout.chroma_height,
                copy_usage,
            );
            let destination_y = create_plane_texture(
                context.device(),
                "p010-dest-y",
                layout.y_format,
                layout.width,
                layout.height,
                copy_usage,
            );
            let destination_uv = create_plane_texture(
                context.device(),
                "p010-dest-uv",
                layout.uv_format,
                layout.chroma_width,
                layout.chroma_height,
                copy_usage,
            );
            let y_words: Vec<u16> = vec![64, 512, 940, 256, 128, 400, 700, 900];
            let uv_words: Vec<u16> = vec![512, 512, 600, 400];
            let y_bytes: Vec<u8> = y_words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let uv_bytes: Vec<u8> = uv_words.iter().flat_map(|w| w.to_le_bytes()).collect();
            context.queue().write_texture(
                source_y.as_image_copy(),
                &y_bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(layout.width * layout.y_texel_bytes),
                    rows_per_image: Some(layout.height),
                },
                wgpu::Extent3d {
                    width: layout.width,
                    height: layout.height,
                    depth_or_array_layers: 1,
                },
            );
            context.queue().write_texture(
                source_uv.as_image_copy(),
                &uv_bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(layout.chroma_width * layout.uv_texel_bytes),
                    rows_per_image: Some(layout.chroma_height),
                },
                wgpu::Extent3d {
                    width: layout.chroma_width,
                    height: layout.chroma_height,
                    depth_or_array_layers: 1,
                },
            );
            let mut encoder =
                context
                    .device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("p010-copy-test"),
                    });
            let report = context.encode_tier2_planar_copy(
                &mut encoder,
                layout,
                &source_y,
                &source_uv,
                &destination_y,
                &destination_uv,
            )?;
            assert_eq!(report.y_bytes_copied, 16);
            assert_eq!(report.uv_bytes_copied, 8);
            context.queue().submit(Some(encoder.finish()));
            assert_eq!(
                readback_plane(
                    &context,
                    &destination_y,
                    (layout.width * layout.y_texel_bytes) as usize
                )?,
                y_bytes
            );
            assert_eq!(
                readback_plane(
                    &context,
                    &destination_uv,
                    (layout.chroma_width * layout.uv_texel_bytes) as usize
                )?,
                uv_bytes
            );
        }

        // Texture shape validation rejects arrays, 3D textures and multisampled planes.
        let array = context.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("tier2-array"),
            size: wgpu::Extent3d {
                width: 4,
                height: 2,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        assert!(matches!(
            super::validate_planar_texture(
                "array",
                &array,
                wgpu::TextureFormat::R8Unorm,
                4,
                2,
                wgpu::TextureUsages::COPY_SRC,
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        let volume = context.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("tier2-d3"),
            size: wgpu::Extent3d {
                width: 4,
                height: 2,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        assert!(matches!(
            super::validate_planar_texture(
                "volume",
                &volume,
                wgpu::TextureFormat::R8Unorm,
                4,
                2,
                wgpu::TextureUsages::COPY_SRC,
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        let multisampled = context.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("tier2-msaa"),
            size: wgpu::Extent3d {
                width: 4,
                height: 2,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 2,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        assert!(matches!(
            super::validate_planar_texture(
                "msaa",
                &multisampled,
                wgpu::TextureFormat::R8Unorm,
                4,
                2,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        Ok(())
    }

    #[test]
    fn explicit_shutdown_ignores_teardown_destroyed_and_releases_background_waiters()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(context) = GpuContext::new() else {
            return Ok(());
        };
        let context = Arc::new(context);
        context.set_foreground_active(true);
        let (tx, rx) = mpsc::channel();
        let worker_context = Arc::clone(&context);
        let handle = std::thread::spawn(move || {
            worker_context
                .run_background_job(|| {
                    let _ = tx.send(());
                })
                .is_some()
        });
        assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        context.begin_shutdown();
        assert!(!handle.join().map_err(|_| "background worker panicked")?);
        assert!(!context.is_lost());
        // Destroying after explicit shutdown must not report a false device-lost event.
        context.device().destroy();
        for _ in 0..10 {
            let _ = context.device().poll(wgpu::PollType::Poll);
        }
        assert!(
            !context.is_lost(),
            "explicit teardown must not set the lost flag for Destroyed"
        );
        Ok(())
    }
}
