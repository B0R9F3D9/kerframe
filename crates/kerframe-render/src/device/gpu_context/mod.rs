//! Unified render context shared by preview, export, MCP renders and headless tests.

use super::diagnostics::gpu_details;
use crate::SceneRenderOptions;
use crate::pipeline::common::device_validation_for;
use crate::scene::prepare_scene_with_override_and_options;
use crate::still::export_still_frame as still_export_still_frame;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::device::DeviceLostHandler;
use crate::device::background::BackgroundPacer;
use crate::device::present::PreviewPresentTracker;
use crate::scene::PreparedScene;
use crate::{Compositor, FrameTimings, PreviewOverride, RenderDevice, RenderError, RgbaFrame};
use kerframe_core::frames::FrameProvider;
use kerframe_core::{Project, TimeUs};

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
        gpu_details(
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
    pub fn new_for_export(
        hardware: &kerframe_core::settings::HardwareSettings,
    ) -> Result<Self, RenderError> {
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
        let context = Self::from_render_device(device)?;
        device_validation_for(context.device())?.share_with_ui();
        Ok(context)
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
    pub fn allocate_preview_target(&self, width: u32, height: u32) -> wgpu::Texture {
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
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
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

    pub fn present_tracker(&self) -> PreviewPresentTracker {
        self.present_tracker.clone()
    }

    #[cfg(test)]
    pub(crate) fn present_tracker_for_test(&self) -> PreviewPresentTracker {
        self.present_tracker.clone()
    }

    /// Returns `(foreground_active, credit)` pacing state for integration diagnostics.
    #[must_use]
    pub fn background_pacing_state(&self) -> (bool, bool) {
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
    pub fn set_preview_activity(&self, active: bool) {
        self.background.set_foreground_active(active);
    }

    /// Renders a preview frame through the shared compositor directly into `target_view`
    /// (`Rgba8UnormSrgb`, matching the logical width/height 1:1). Scene preparation and
    /// provider decoding run outside the compositor mutex and validation error scope; only the
    /// GPU submission part is serialized. Failed renders never credit background pacing and do
    /// not change foreground activity: the calling preview worker owns that transition.
    pub fn render_preview_to_view(
        &self,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        preview_override: Option<&PreviewOverride>,
        options: SceneRenderOptions,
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
        } = prepare_scene_with_override_and_options(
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

    /// Lazily creates one independent compositor per batch. Only a single frame holds a
    /// pacing credit, so callers may perform CPU work between submissions.
    pub fn background_renderer<'a>(
        &'a self,
        project: &'a Project,
        provider: &'a mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<impl FnMut(TimeUs) -> Result<RgbaFrame, RenderError> + 'a, RenderError> {
        let limit = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width.max(height) > limit {
            return Err(RenderError::InvalidConfig(format!(
                "invalid GPU frame size {width}x{height}"
            )));
        }

        let mut compositor = None;
        Ok(move |time_us| {
            self.run_background_job(|| {
                if self.is_lost() {
                    return Err(RenderError::DeviceLost(
                        "GPU lost during frame sampling".into(),
                    ));
                }
                let compositor = match &mut compositor {
                    Some(existing) => existing,
                    slot @ None => slot.insert(Compositor::new(&self.device)?),
                };

                compositor.render_rgba8_frame(
                    &self.device,
                    &self.queue,
                    project,
                    time_us,
                    provider,
                    width,
                    height,
                )
            })
            .ok_or_else(|| RenderError::DeviceLost("GPU context closed".into()))?
        })
    }

    /// Renders and atomically writes a full-resolution PNG/JPEG on a paced blocking worker.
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
            let compositor = Compositor::new(&self.device)?;
            still_export_still_frame(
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
            SceneRenderOptions::default(),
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
        options: SceneRenderOptions,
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
mod tests;
