//! Offscreen `wgpu` compositor: renders a [`Project`] at a timeline timestamp into linear
//! premultiplied `Rgba16Float`, then converts it to RGBA8 sRGB, NV12 or 10-bit planar YUV420.
//!
//! # Pipeline per frame
//!
//! 1. [`crate::scene::prepare_scene`] walks the timeline bottom-to-top, samples animated
//!    transforms/layer parameters, requests decoded frames from the [`FrameProvider`] and
//!    computes clip-space geometry + a cache key per frame. Missing/failed frames become
//!    deterministic placeholders.
//! 2. Each decoded frame becomes a linear-light layer texture: YUV/P010/Gray/semi-transparent
//!    RGBA pass through the Input Convert Pass ([`crate::convert`]) into `Rgba16Float`; fully
//!    opaque RGBA/BGRA frames upload directly into an sRGB texture (`Rgba8UnormSrgb` /
//!    `Bgra8UnormSrgb`) with no render pass and no CPU/GPU premultiply. Converted layer textures
//!    are cached in a bounded LRU (`LayerFrameCache`) keyed by [`crate::scene::LayerFrameKey`]
//!    plus the generated mip-chain length so scrubbing/redrawing a static frame skips upload +
//!    convert while mip needs never reuse a texture with the wrong mip depth; eviction drops the
//!    cached texture view and no bind groups are retained by the cache.
//! 3. Every layer is drawn with one call of the Layer Uber-Shader ([`crate::layer_pass`]) into a
//!    single work texture. The transparent clear is folded into the first layer's render pass
//!    (`LoadOp::Clear`; `wgpu` 27 has no `DontCare`), and the first layer uses the blend-free
//!    `replace` pipeline because every blend mode over `D = 0` equals the source `S`. Normal/
//!    Add/Screen blend directly using cached pipelines. Multiply over a guaranteed opaque
//!    backdrop (`Da == 1`, tracked as `backdrop_opaque`) uses the fixed-function `Da == 1`
//!    blend state (`Dst / OneMinusSrcAlpha`) with no extra passes or textures. Multiply over a
//!    non-opaque backdrop (`Da < 1`) copies only the layer's screen-space AABB from the work
//!    texture into a small scratch texture and draws the layer directly into the work texture
//!    with `BACKDROP_MULTIPLY` evaluating the full W3C premultiplied formula. There is no
//!    full-resolution intermediate, ping-pong target or composite pass. Downscaled layer
//!    textures get a scale-limited mip chain generated on the GPU (`shaders/mipgen.wgsl`). A standalone
//!    clear pass is emitted only when a frame has no draws at all.
//! 4. The unified Output Compute Pass ([`crate::output_pass`], `shaders/output.wgsl` for aligned
//!    widths and `shaders/output_atomic.wgsl` for `width % 4 == 2`) reads the
//!    work texture once per pixel, applies the display-referred sRGB OETF and packs RGBA8 sRGB,
//!    NV12 or 10-bit planar YUV420 directly into a dense little-endian storage buffer, which is
//!    copied once into a pooled staging buffer, mapped asynchronously and returned. The work
//!    texture and Multiply backdrop scratch texture are reused across frames and recreated only
//!    when the canvas size changes or the AABB grows; MAP_READ staging buffers are unmapped on
//!    success, error, cancellation and drop.
//!
//! # Validation and limits
//!
//! Requested output dimensions, the project canvas and decoded source frames are validated
//! against `device.limits()` (`max_texture_dimension_2d`, dense buffer sizes against
//! `max_buffer_size` and `max_storage_buffer_binding_size`) before any GPU resource is created.
//! Oversized decoded frames degrade to the deterministic MissingMedia placeholder; oversized
//! output/project dimensions return [`RenderError::InvalidConfig`]. Every render operation runs
//! inside a `wgpu` validation error scope so validation errors become
//! [`RenderError::Validation`] instead of process panics.
//!
//! `Compositor` accepts the caller's `wgpu::Device`/`Queue` (GUI preview passes `iced_wgpu`
//! handles; export/MCP pass a headless [`crate::RenderDevice`]) and holds no global state beyond
//! its own pipelines and bounded layer-texture cache. Rendering is deterministic: identical
//! project, timestamp and provider frames on the same device produce identical bytes. The
//! texture cache is bounded (16 entries / 256 MiB) and keyed by asset id, requested source time,
//! frame PTS, dimensions, pixel format, color metadata and a cheap content fingerprint (full
//! hash for small planes, sampled head/tail/spread bytes for large planes), so it cannot affect
//! output even if a provider breaks the asset/time determinism contract.
//!
//! ```
//! use kerframe_render::{Compositor, RenderDevice};
//!
//! if let Ok(gpu) = RenderDevice::new_headless() {
//!     let compositor = Compositor::new(&gpu.device).expect("compositor builds on any wgpu device");
//!     // 2x2 transparent canvas -> NV12 black (Y = 16, UV = 128).
//!     let project = kerframe_core::Project::new(kerframe_core::CanvasSettings {
//!         width: 2,
//!         height: 2,
//!         fps: kerframe_core::Rational::new(30, 1),
//!         sample_rate: 48_000,
//!         color_space: kerframe_core::ColorSpace::Bt709,
//!     });
//!     struct Empty;
//!     impl kerframe_media::FrameProvider for Empty {
//!         fn frames(
//!             &mut self,
//!             _request: &kerframe_media::FrameRequest<'_>,
//!         ) -> Result<kerframe_media::FrameSet, kerframe_media::MediaError> {
//!             Err(kerframe_media::MediaError::Other("no frames".to_owned()))
//!         }
//!     }
//!     let mut provider = Empty;
//!     let frame = compositor
//!         .render_nv12(&gpu.device, &gpu.queue, &project, 0, &mut provider, 2, 2)
//!         .expect("transparent canvas renders");
//!     assert_eq!(frame.y, vec![16, 16, 16, 16]);
//!     assert_eq!(frame.uv, vec![128, 128]);
//! }
//! ```

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use kerframe_core::{BlendMode, PixelFormat, Project, TimeUs};
use kerframe_media::{FrameProvider, VideoFrame};

use crate::convert::{LayerFrameCache, encode_input_convert, frame_alpha_is_opaque};
use crate::device::RenderDevice;
use crate::error::RenderError;
use crate::frames::{Nv12Frame, P010Frame, RgbaFrame, Yuv420p10Frame, Yuv420pFrame};
use crate::gpu::{GpuResources, KeepAlive, create_texture, with_device_validation_scope};
use crate::layer_pass::{
    build_layer_uniforms, compute_layer_aabb, encode_clear_work, encode_layer_direct,
    encode_multiply_backdrop, layer_placeholder, layer_uniforms_buffer, required_mip_levels,
};
use crate::output_pass::{
    OutputFormat, OutputPassCache, OutputRange, PendingReadback, PreviewOutputCache,
    SurfaceOutputFormat, align_up_4, check_poll_result, encode_output, encode_output_to_surface,
    encode_preview_output, unpack_p010le, unpack_planar10_le,
};
use crate::scene::{
    LayerContent, LayerFrameKey, PreparedLayer, PreparedScene, PreviewOverride, prepare_scene,
    prepare_scene_with_override,
};

/// Wall-clock stage timings of one rendered frame.
///
/// `decode` is the time spent inside [`FrameProvider::frames`] calls; `composite` covers GPU
/// input conversion, layer compositing, output conversion and staging readback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameTimings {
    /// Time spent acquiring decoded frames from the provider.
    pub decode: Duration,
    /// Time spent converting, compositing, converting output and reading back to RAM.
    pub composite: Duration,
    /// Host-to-device layer uploads performed for this frame.
    pub upload_copies: u32,
    /// Device-to-host output readbacks performed for this frame.
    pub readback_copies: u32,
    /// Host-to-device bytes uploaded for layer textures in this frame.
    pub upload_bytes: u64,
    /// Device-to-host dense bytes read back for this frame.
    pub readback_bytes: u64,
    /// GPU-only scene composite pass duration when timestamp queries are enabled.
    pub gpu_composite: Option<Duration>,
    /// GPU-only output pass duration when timestamp queries are enabled.
    pub gpu_output: Option<Duration>,
    /// Host copy time from the mapped staging buffer.
    pub readback: Duration,
    /// Wait through staging map completion, excluding the host copy.
    pub gpu_wait: Duration,
    /// Wall-clock or GPU-timestamp timing source.
    pub timing_source: &'static str,
}

/// Output format selected for [`Compositor::benchmark_frame_stages`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchOutputFormat {
    Rgba8,
    Nv12,
    P010le,
    Yuv420p,
    Yuv420p10le,
}

/// Execution paths used to produce a dense output frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct FramePaths {
    /// Layer compositing strategy.
    pub render_path: &'static str,
    /// Output transfer strategy.
    pub zero_copy_path: &'static str,
    /// Host transfer requirement.
    pub fallback_reason: &'static str,
    /// Output surface tier.
    pub output_tier: &'static str,
}
impl Default for FramePaths {
    fn default() -> Self {
        Self {
            render_path: "Raster",
            zero_copy_path: "RamStaging",
            fallback_reason: "dense host readback",
            output_tier: "Tier3",
        }
    }
}
/// Per-stage measurements for a single benchmarked frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BenchFrameTimings {
    /// Paths used for this frame.
    pub paths: FramePaths,
    /// CPU/decoder acquisition time inside [`FrameProvider::frames`].
    pub decode: Duration,
    /// CPU scene preparation, layer upload staging and command recording time.
    pub upload: Duration,
    /// GPU execution time after submission (uploads, input conversion and layer compositing).
    pub composite: Duration,
    /// GPU compute duration or CPU elapsed time through staging map completion.
    pub output: Duration,
    /// Host wait through staging map completion, overlapping GPU execution.
    pub gpu_wait: Duration,
    /// Dense host copy from the mapped staging buffer.
    pub readback: Duration,
    /// Invalid counter order or period makes this pair unusable.
    pub invalid_gpu_sample: bool,
    /// Output byte payload size read back on host.
    pub byte_len: usize,
    /// Host-to-device layer uploads performed for this frame.
    pub upload_copies: u32,
    /// Device-to-host output readbacks performed for this frame.
    pub readback_copies: u32,
    /// Host-to-device bytes uploaded for layer textures in this frame.
    pub upload_bytes: u64,
    /// Device-to-host dense bytes read back for this frame.
    pub readback_bytes: u64,
    /// Dense bytes read back for the frame (in the requested bench format).
    pub data: Vec<u8>,
    /// Stage clock.
    pub timing_source: &'static str,
}

/// Rendered output converted into its public frame container.
pub(crate) enum FinishedOutput {
    /// Straight-alpha sRGB RGBA8 bytes.
    Rgba8(RgbaFrame),
    /// 8-bit limited-range NV12 planes.
    Nv12(Nv12Frame),
    /// 10-bit limited-range P010LE planes (`sample << 6`).
    P010le(P010Frame),
    /// 8-bit limited-range planar YUV420 planes.
    Yuv420p(Yuv420pFrame),
    /// 10-bit limited-range planar YUV420 samples.
    Planar10(Yuv420p10Frame),
}

/// An in-flight frame whose output compute pass has been submitted but not yet read back.
///
/// Holding pending frames allows export to keep 2-3 GPU submissions in flight while the CPU
/// drains completed readbacks and writes them to `ffmpeg` (async N+2 pipelining).
pub(crate) struct PendingFrame {
    pending: PendingReadback,
    width: u32,
    height: u32,
    format: OutputFormat,
    timings: FrameTimings,
    gpu_timer: Option<PendingGpuTimer>,
}

struct PendingGpuTimer {
    _queries: wgpu::QuerySet,
    _resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    rx: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    submission: wgpu::SubmissionIndex,
    period: f32,
}

/// Reusable full-frame work texture, recreated when `(width, height)` changes; its stable view
/// is kept so output-pass bind groups can be cached.
struct ReusableTexture {
    width: u32,
    height: u32,
    generation: u64,
    /// Stable view (owning the texture) reused across frames so output-pass bind groups can be
    /// cached.
    view: wgpu::TextureView,
}

/// Reusable scratch texture (Multiply backdrop); callers create transient views as needed.
struct ReusableScratch {
    width: u32,
    height: u32,
    texture: wgpu::Texture,
}

/// Offscreen multi-layer compositor with cached pipelines and a bounded VRAM layer-texture cache.
///
/// Construct once per `wgpu::Device` and reuse across frames. All render methods take `&self`.
pub struct Compositor {
    gpu: GpuResources,
    layer_cache: Mutex<LayerFrameCache>,
    work_texture: Mutex<Option<ReusableTexture>>,
    next_work_generation: AtomicU64,
    preview_output_cache: PreviewOutputCache,
    multiply_scratch: Mutex<Option<ReusableScratch>>,
    output_cache: OutputPassCache,
    bench_timer: Mutex<Option<(wgpu::QuerySet, wgpu::Buffer, wgpu::Buffer)>>,
}

impl Compositor {
    /// Creates the compositor layouts and helper resources on `device`; WGSL modules and
    /// pipelines compile lazily on first use and cache validation failures.
    ///
    /// Returns [`RenderError::InvalidConfig`] for unsupported devices without a native `wgpu`
    /// HAL identity, and [`RenderError::Validation`] if helper resource creation raises a `wgpu`
    /// validation error (captured via an error scope instead of panicking); deferred pipeline
    /// compilation returns the same error from the render call that first requests the pipeline.
    pub fn new(device: &wgpu::Device) -> Result<Self, RenderError> {
        let gpu = with_device_validation_scope(device, GpuResources::new)?;
        Ok(Self {
            gpu,
            layer_cache: Mutex::new(LayerFrameCache::default()),
            work_texture: Mutex::new(None),
            next_work_generation: AtomicU64::new(0),
            preview_output_cache: PreviewOutputCache::new(),
            multiply_scratch: Mutex::new(None),
            output_cache: OutputPassCache::new(),
            bench_timer: Mutex::new(None),
        })
    }

    /// Releases all idle compositor GPU resources: the output-pass slot pool (dense output
    /// frames, per-slot parameter buffers and cached bind groups), idle readback staging buffers,
    /// the cached work texture and the Multiply backdrop scratch texture. In-flight frames own
    /// their handles until completion. Call after a large export when the editor is idle to
    /// return VRAM to the device on small GPUs.
    pub fn clear_output_buffer_pool(&self) {
        self.output_cache.clear_idle();
        self.preview_output_cache.clear();
        self.gpu.staging_pool.clear_idle();
        self.work_texture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.multiply_scratch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    /// Whether the active GPU adapter supports direct `texture_storage_2d` NV12 plane writes.
    ///
    /// The first call compiles the Tier-1 compute pipeline; use it before direct surface output
    /// (or export tests), not in startup diagnostics.
    pub fn supports_nv12_surface(&self) -> bool {
        self.gpu.output_surface_nv12().is_some()
    }

    /// Whether the active GPU adapter supports direct `texture_storage_2d` P010 plane writes.
    ///
    /// The first call compiles the Tier-1 compute pipeline; use it before direct surface output
    /// (or export tests), not in startup diagnostics.
    pub fn supports_p010_surface(&self) -> bool {
        self.gpu.output_surface_p010().is_some()
    }

    /// Discards converted frames while preserving compiled pipelines and output resources.
    pub fn clear_layer_cache(&self) {
        lock_layer_cache(&self.layer_cache).clear();
    }

    /// Number of converted layer textures currently retained in the VRAM cache.
    pub fn cached_layer_texture_count(&self) -> usize {
        lock_layer_cache(&self.layer_cache).entry_count()
    }

    /// Estimated byte footprint of the converted layer textures currently cached in VRAM.
    pub fn cached_layer_texture_bytes(&self) -> usize {
        lock_layer_cache(&self.layer_cache).total_bytes()
    }

    /// Renders `project` at `time_us` into straight-alpha sRGB RGBA8 (`width * height * 4`).
    ///
    /// Any positive `width`/`height` is accepted; output dimensions must match the project
    /// canvas aspect for WYSIWYG preview/export comparisons.
    pub fn render_rgba8(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, RenderError> {
        let (frame, _timings) =
            self.render_rgba8_timed(device, queue, project, time_us, provider, width, height)?;
        Ok(frame.data)
    }

    /// Renders straight-alpha sRGB RGBA8 and returns dimensions plus byte data.
    pub fn render_rgba8_frame(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<RgbaFrame, RenderError> {
        self.render_rgba8_frame_with_override(
            device, queue, project, time_us, provider, width, height, None,
        )
    }

    /// Renders straight-alpha sRGB RGBA8 while applying an optional transient clip move override
    /// to scene preparation only. The caller's project is never mutated.
    pub fn render_rgba8_frame_with_override(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        preview_override: Option<&PreviewOverride>,
    ) -> Result<RgbaFrame, RenderError> {
        let (frame, _timings) = self.render_rgba8_timed_with_override(
            device,
            queue,
            project,
            time_us,
            provider,
            width,
            height,
            preview_override,
        )?;
        Ok(frame)
    }

    /// Renders `project` at `time_us` into display-referred sRGB + BT.709-matrix limited-range
    /// NV12 (codes 16..235 / 16..240).
    ///
    /// `width` and `height` must be positive and even ([`RenderError::OddDimensions`]).
    pub fn render_nv12(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Nv12Frame, RenderError> {
        let (frame, _timings) =
            self.render_nv12_timed(device, queue, project, time_us, provider, width, height)?;
        Ok(frame)
    }

    /// Renders `project` at `time_us` into 8-bit display-referred sRGB + BT.709-matrix
    /// limited-range planar YUV420 (`yuv420p` layout, exact codes 16..235 / 16..240).
    /// Requires positive, even dimensions.
    pub fn render_yuv420p(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Yuv420pFrame, RenderError> {
        let (frame, _timings) =
            self.render_yuv420p_timed(device, queue, project, time_us, provider, width, height)?;
        Ok(frame)
    }

    /// Renders `project` at `time_us` into 10-bit display-referred sRGB + BT.709-matrix
    /// limited-range semi-planar P010LE (`p010le` layout, `code << 6` in `[64..940]`/`[64..960]`).
    /// Requires positive, even dimensions.
    pub fn render_p010le(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<P010Frame, RenderError> {
        let (frame, _timings) =
            self.render_p010le_timed(device, queue, project, time_us, provider, width, height)?;
        Ok(frame)
    }

    /// Renders `project` at `time_us` into 10-bit display-referred sRGB + BT.709-matrix
    /// limited-range planar YUV420 (`yuv420p10le` sample layout, exact codes 64..940 /
    /// 64..960). Requires positive, even dimensions.
    pub fn render_yuv420p10(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Yuv420p10Frame, RenderError> {
        let (frame, _timings) =
            self.render_yuv420p10_timed(device, queue, project, time_us, provider, width, height)?;
        Ok(frame)
    }

    /// Convenience wrapper for [`Compositor::render_rgba8`] using a [`RenderDevice`].
    pub fn render_rgba8_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<RgbaFrame, RenderError> {
        self.render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Convenience wrapper for [`Compositor::render_nv12`] using a [`RenderDevice`].
    pub fn render_nv12_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Nv12Frame, RenderError> {
        self.render_nv12(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Convenience wrapper for [`Compositor::render_yuv420p`] using a [`RenderDevice`].
    pub fn render_yuv420p_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Yuv420pFrame, RenderError> {
        self.render_yuv420p(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Convenience wrapper for [`Compositor::render_p010le`] using a [`RenderDevice`].
    pub fn render_p010le_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<P010Frame, RenderError> {
        self.render_p010le(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Convenience wrapper for [`Compositor::render_yuv420p10`] using a [`RenderDevice`].
    pub fn render_yuv420p10_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Yuv420p10Frame, RenderError> {
        self.render_yuv420p10(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Renders directly into Tier-1 NV12 GPU storage plane textures (`R8Unorm` + `Rg8Unorm`) and
    /// reads them back to validate hardware surface output against [`Compositor::render_nv12_on`].
    pub fn render_nv12_surface_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Nv12Frame, RenderError> {
        let [y, uv] = self.render_surface_planes(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
            SurfaceOutputFormat::Nv12,
        )?;
        Ok(Nv12Frame {
            width,
            height,
            y,
            uv,
        })
    }

    /// Renders directly into Tier-1 P010 GPU storage plane textures (`R16Unorm` + `Rg16Unorm`) and
    /// reads them back to validate hardware surface output against [`Compositor::render_p010le_on`].
    pub fn render_p010_surface_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<P010Frame, RenderError> {
        let [y_bytes, uv_bytes] = self.render_surface_planes(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
            SurfaceOutputFormat::P010,
        )?;
        Ok(P010Frame {
            width,
            height,
            y: le_bytes_to_u16(&y_bytes),
            uv: le_bytes_to_u16(&uv_bytes),
        })
    }

    /// Renders the frame for MCP/CLI with the canvas aspect ratio limited to `max_width`.
    ///
    /// `max_width = None` or `Some(0)` renders at the full project canvas resolution. Otherwise
    /// the width is clamped to `max_width` (never upscaled) and the height is rounded from the
    /// canvas aspect ratio (at least 1 pixel). RGBA8 output does not require even dimensions.
    pub fn render_frame_rgba8(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        max_width: Option<u32>,
    ) -> Result<RgbaFrame, RenderError> {
        let (width, height) = scaled_dimensions(project, max_width)?;
        self.render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Renders one frame while separating GPU scene compositing from output conversion + readback
    /// so benchmarks (`kerframe bench`) can report exact per-stage percentiles.
    pub fn benchmark_frame_stages(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        bench_format: BenchOutputFormat,
        gpu_timing: bool,
        mut data: Vec<u8>,
    ) -> Result<BenchFrameTimings, RenderError> {
        self.gpu.ensure_device(device)?;
        let format = match bench_format {
            BenchOutputFormat::Rgba8 => OutputFormat::Rgba8,
            BenchOutputFormat::Nv12 => OutputFormat::Nv12,
            BenchOutputFormat::P010le => OutputFormat::P010le,
            BenchOutputFormat::Yuv420p => OutputFormat::Yuv420p,
            BenchOutputFormat::Yuv420p10le => OutputFormat::Planar10,
        };
        match format {
            OutputFormat::Rgba8 => validate_dimensions(width, height)?,
            OutputFormat::Nv12
            | OutputFormat::P010le
            | OutputFormat::Yuv420p
            | OutputFormat::Planar10 => validate_even_dimensions(width, height)?,
        }
        let limits = device.limits();
        validate_project_canvas(project, &limits)?;
        validate_output_resources(device, width, height, format)?;

        self.gpu.with_validation_scope(|device| {
            let PreparedScene {
                layers,
                decode_time,
            } = prepare_scene(
                project,
                time_us,
                provider,
                width,
                height,
                limits.max_texture_dimension_2d,
            );

            let timer = (gpu_timing && device.features().contains(wgpu::Features::TIMESTAMP_QUERY))
                .then(|| {
                    if let Some(timer) = self
                        .bench_timer
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                    {
                        return timer;
                    }
                    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
                        label: Some("bench stages"),
                        ty: wgpu::QueryType::Timestamp,
                        count: 4,
                    });
                    let buffer = |usage| {
                        device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("bench timestamps"),
                            size: 32,
                            usage,
                            mapped_at_creation: false,
                        })
                    };
                    (
                        queries,
                        buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
                        buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
                    )
                });
            let upload_started = Instant::now();
            let mut keep_scene = KeepAlive::default();
            let mut scene_encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kerframe-bench-scene"),
                });
            let queries = timer.as_ref().map(|(q, ..)| q);
            let (work_view, _work_generation, upload_copies, upload_bytes) = self.encode_scene(
                device,
                queue,
                &layers,
                width,
                height,
                &mut scene_encoder,
                queries,
                &mut keep_scene,
            )?;
            let upload = upload_started.elapsed();
            let composite_started = Instant::now();
            let mut out_encoder = if timer.is_some() {
                scene_encoder
            } else {
                let scene_sub = queue.submit(Some(scene_encoder.finish()));
                check_poll_result(device.poll(wgpu::PollType::Wait {
                    submission_index: Some(scene_sub),
                    timeout: Some(Duration::from_secs(30)),
                }))?;
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kerframe-bench-output"),
                })
            };
            let mut composite = composite_started.elapsed();
            let output_started = Instant::now();
            let mut keep_out = KeepAlive::default();
            let mut pending = encode_output(
                device,
                queue,
                &mut out_encoder,
                &self.gpu,
                &self.output_cache,
                &work_view,
                width,
                height,
                format,
                OutputRange::Limited,
                queries,
                &mut keep_out,
            )?;
            let (out_sub, mapped) = if let Some((q, resolve, read)) = &timer {
                out_encoder.resolve_query_set(q, 0..4, resolve, 0);
                out_encoder.copy_buffer_to_buffer(resolve, 0, read, 0, 32);
                let submission = queue.submit([out_encoder.finish()]);
                let (tx, rx) = mpsc::channel();
                read.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                    let _ = tx.send(r);
                });
                (submission, Some(rx))
            } else {
                (queue.submit(Some(out_encoder.finish())), None)
            };
            pending.arm(out_sub.clone());
            let wait_started = Instant::now();
            let (mut output, gpu_wait, readback) = pending.finish_with(
                device,
                &self.gpu.staging_pool,
                &self.output_cache,
                |bytes| {
                    let mapped_at = Instant::now();
                    data.clear();
                    data.extend_from_slice(bytes);
                    Ok((
                        mapped_at.duration_since(output_started),
                        mapped_at.duration_since(wait_started),
                        mapped_at.elapsed(),
                    ))
                },
            )?;
            let byte_len = data.len();

            let mut invalid_gpu_sample = false;
            let timing_source = if let (Some((queries, resolve, read)), Some(rx)) = (timer, mapped)
            {
                let mapped = match rx.try_recv() {
                    Ok(result) => result,
                    Err(_) => {
                        check_poll_result(device.poll(wgpu::PollType::Wait {
                            submission_index: Some(out_sub),
                            timeout: Some(Duration::from_secs(5)),
                        }))?;
                        rx.recv_timeout(Duration::from_secs(5))
                            .map_err(|e| RenderError::Validation(e.to_string()))?
                    }
                };
                mapped.map_err(|e| RenderError::Validation(e.to_string()))?;
                let bytes = read.slice(..).get_mapped_range();
                let ticks: &[u64] = bytemuck::cast_slice(&bytes);
                let period = queue.get_timestamp_period();
                if let (Some(c), Some(o)) = (
                    gpu_elapsed(ticks[0], ticks[1], period),
                    gpu_elapsed(ticks[2], ticks[3], period),
                ) {
                    composite = c;
                    output = o;
                } else {
                    invalid_gpu_sample = true;
                }
                drop(bytes);
                read.unmap();
                *self
                    .bench_timer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some((queries, resolve, read));
                "gpu-timestamps (upload CPU)"
            } else {
                "cpu-wall"
            };
            Ok(BenchFrameTimings {
                paths: FramePaths::default(),
                timing_source,
                gpu_wait,
                readback,
                invalid_gpu_sample,
                decode: decode_time,
                upload,
                composite,
                output,
                byte_len,
                upload_copies,
                readback_copies: 1,
                upload_bytes,
                readback_bytes: byte_len as u64,
                data,
            })
        })
    }

    /// Submits one frame's scene and output compute pass without waiting for readback.
    ///
    /// Validation runs exactly like the synchronous render methods. The returned
    /// [`PendingFrame`] must be completed through [`Compositor::finish_pending`] or
    /// [`Compositor::finish_pending_bytes`]; callers can keep several pending frames in flight
    /// (used by the export pipeline to overlap GPU rendering with host readback/pipe writes).
    pub(crate) fn submit_output_timed(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        format: OutputFormat,
    ) -> Result<PendingFrame, RenderError> {
        self.submit_output_timed_export(
            device, queue, project, time_us, provider, width, height, format, false,
        )
    }

    pub(crate) fn submit_output_timed_export(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        format: OutputFormat,
        gpu_timing: bool,
    ) -> Result<PendingFrame, RenderError> {
        self.submit_output_timed_with_override(
            device, queue, project, time_us, provider, width, height, format, None, gpu_timing,
        )
    }

    fn submit_output_timed_with_override(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        format: OutputFormat,
        preview_override: Option<&PreviewOverride>,
        gpu_timing: bool,
    ) -> Result<PendingFrame, RenderError> {
        self.submit_scene_timed(
            device,
            queue,
            project,
            width,
            height,
            format,
            gpu_timing,
            |limit| {
                prepare_scene_with_override(
                    project,
                    time_us,
                    provider,
                    width,
                    height,
                    limit,
                    preview_override,
                )
            },
        )
    }

    pub(crate) fn submit_prepared_timed_export(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        scene: PreparedScene,
        width: u32,
        height: u32,
        format: OutputFormat,
        gpu_timing: bool,
    ) -> Result<PendingFrame, RenderError> {
        self.submit_scene_timed(
            device,
            queue,
            project,
            width,
            height,
            format,
            gpu_timing,
            |_| scene,
        )
    }

    fn submit_scene_timed(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        width: u32,
        height: u32,
        format: OutputFormat,
        gpu_timing: bool,
        build: impl FnOnce(u32) -> PreparedScene,
    ) -> Result<PendingFrame, RenderError> {
        self.gpu.ensure_device(device)?;
        match format {
            OutputFormat::Rgba8 => validate_dimensions(width, height)?,
            OutputFormat::Nv12
            | OutputFormat::P010le
            | OutputFormat::Yuv420p
            | OutputFormat::Planar10 => validate_even_dimensions(width, height)?,
        }
        let limits = device.limits();
        validate_project_canvas(project, &limits)?;
        validate_output_resources(device, width, height, format)?;
        self.gpu.with_validation_scope(|device| {
            let PreparedScene {
                layers,
                decode_time,
            } = build(limits.max_texture_dimension_2d);
            let timer = (gpu_timing && device.features().contains(wgpu::Features::TIMESTAMP_QUERY))
                .then(|| create_stage_timer(device));
            let queries = timer.as_ref().map(|(queries, ..)| queries);
            let composite_started = Instant::now();
            let mut keep = KeepAlive::default();
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kerframe-output-encoder"),
            });
            let (work_view, _work_generation, upload_copies, upload_bytes) = self.encode_scene(
                device,
                queue,
                &layers,
                width,
                height,
                &mut encoder,
                queries,
                &mut keep,
            )?;
            let mut pending = encode_output(
                device,
                queue,
                &mut encoder,
                &self.gpu,
                &self.output_cache,
                &work_view,
                width,
                height,
                format,
                OutputRange::Limited,
                queries,
                &mut keep,
            )?;
            let (submission, map_rx) = if let Some((queries, resolve, read)) = &timer {
                encoder.resolve_query_set(queries, 0..4, resolve, 0);
                encoder.copy_buffer_to_buffer(resolve, 0, read, 0, 32);
                let submission = queue.submit([encoder.finish()]);
                let (tx, rx) = mpsc::channel();
                read.slice(..)
                    .map_async(wgpu::MapMode::Read, move |result| {
                        let _ = tx.send(result);
                    });
                (submission, Some(rx))
            } else {
                (queue.submit(Some(encoder.finish())), None)
            };
            pending.arm(submission.clone());
            let composite_time = composite_started.elapsed();
            let gpu_timer =
                timer
                    .zip(map_rx)
                    .map(|((queries, resolve, read), rx)| PendingGpuTimer {
                        _queries: queries,
                        _resolve: resolve,
                        read,
                        rx,
                        submission,
                        period: queue.get_timestamp_period(),
                    });
            Ok(PendingFrame {
                pending,
                width,
                height,
                format,
                timings: FrameTimings {
                    decode: decode_time,
                    composite: composite_time,
                    upload_copies,
                    readback_copies: 0,
                    upload_bytes,
                    readback_bytes: 0,
                    gpu_composite: None,
                    gpu_output: None,
                    readback: Duration::ZERO,
                    gpu_wait: Duration::ZERO,
                    timing_source: "cpu-wall",
                },
                gpu_timer,
            })
        })
    }

    /// Completes a pending frame readback and passes the dense rawvideo bytes straight to `read`
    /// while the staging buffer stays mapped, avoiding a duplicate host allocation.
    pub(crate) fn finish_pending_with<R, F>(
        &self,
        device: &wgpu::Device,
        frame: PendingFrame,
        read: F,
    ) -> Result<(R, FrameTimings), RenderError>
    where
        F: FnOnce(&[u8]) -> Result<R, RenderError>,
    {
        self.gpu.ensure_device(device)?;
        let PendingFrame {
            pending,
            width,
            height,
            format,
            mut timings,
            gpu_timer,
        } = frame;
        let expected = usize::try_from(format.byte_len(width, height)?).map_err(|_| {
            RenderError::InvalidConfig("output frame byte length exceeds usize".to_owned())
        })?;
        let mut host_copy = Duration::ZERO;
        let readback_started = Instant::now();
        let value = pending.finish_with(
            device,
            &self.gpu.staging_pool,
            &self.output_cache,
            |bytes| {
                if bytes.len() != expected {
                    return Err(RenderError::Readback(format!(
                        "dense output readback returned {} bytes, expected {expected}",
                        bytes.len()
                    )));
                }
                let copy_started = Instant::now();
                let result = read(bytes);
                host_copy = copy_started.elapsed();
                result
            },
        )?;
        let wait_total = readback_started.elapsed();
        timings.composite = timings.composite.saturating_add(wait_total);
        timings.readback_copies = timings.readback_copies.saturating_add(1);
        timings.readback_bytes = timings.readback_bytes.saturating_add(expected as u64);
        timings.readback = host_copy;
        timings.gpu_wait = wait_total.saturating_sub(host_copy);
        if let Some(timer) = gpu_timer {
            let mapped = match timer.rx.try_recv() {
                Ok(result) => result,
                Err(_) => {
                    let _ = device.poll(wgpu::PollType::Poll);
                    match timer.rx.try_recv() {
                        Ok(result) => result,
                        Err(_) => {
                            check_poll_result(device.poll(wgpu::PollType::Wait {
                                submission_index: Some(timer.submission),
                                timeout: Some(Duration::from_secs(5)),
                            }))?;
                            timer
                                .rx
                                .recv_timeout(Duration::from_secs(5))
                                .map_err(|error| RenderError::Validation(error.to_string()))?
                        }
                    }
                }
            };
            mapped.map_err(|error| RenderError::Validation(error.to_string()))?;
            let bytes = timer.read.slice(..).get_mapped_range();
            let ticks: &[u64] = bytemuck::cast_slice(&bytes);
            if let (Some(composite), Some(output)) = (
                gpu_elapsed(ticks[0], ticks[1], timer.period),
                gpu_elapsed(ticks[2], ticks[3], timer.period),
            ) {
                timings.gpu_composite = Some(composite);
                timings.gpu_output = Some(output);
                timings.timing_source = "gpu-timestamps";
            }
            drop(bytes);
            timer.read.unmap();
        }
        Ok((value, timings))
    }

    /// Completes a pending frame readback and converts it into its public frame container.
    pub(crate) fn finish_pending(
        &self,
        device: &wgpu::Device,
        frame: PendingFrame,
    ) -> Result<(FinishedOutput, FrameTimings), RenderError> {
        let width = frame.width;
        let height = frame.height;
        let format = frame.format;
        let (bytes, timings) =
            self.finish_pending_with(device, frame, |mapped| Ok(mapped.to_vec()))?;
        let pixels = pixel_count(width, height)?;
        match format {
            OutputFormat::Rgba8 => Ok((
                FinishedOutput::Rgba8(RgbaFrame {
                    width,
                    height,
                    data: bytes,
                }),
                timings,
            )),
            OutputFormat::Nv12 => {
                let mut y = bytes;
                if y.len() != pixels + pixels / 2 {
                    return Err(RenderError::Readback(format!(
                        "NV12 readback length {} does not match {width}x{height}",
                        y.len()
                    )));
                }
                let uv = y.split_off(pixels);
                Ok((
                    FinishedOutput::Nv12(Nv12Frame {
                        width,
                        height,
                        y,
                        uv,
                    }),
                    timings,
                ))
            }
            OutputFormat::P010le => {
                let (y, uv) = unpack_p010le(&bytes, pixels)?;
                Ok((
                    FinishedOutput::P010le(P010Frame {
                        width,
                        height,
                        y,
                        uv,
                    }),
                    timings,
                ))
            }
            OutputFormat::Yuv420p => {
                let chroma_pixels = pixels / 4;
                if bytes.len() != pixels + chroma_pixels * 2 {
                    return Err(RenderError::Readback(format!(
                        "YUV420P readback length {} does not match {width}x{height}",
                        bytes.len()
                    )));
                }
                let mut y = bytes;
                let mut u = y.split_off(pixels);
                let v = u.split_off(chroma_pixels);
                Ok((
                    FinishedOutput::Yuv420p(Yuv420pFrame {
                        width,
                        height,
                        y,
                        u,
                        v,
                    }),
                    timings,
                ))
            }
            OutputFormat::Planar10 => {
                let (y, u, v) = unpack_planar10_le(&bytes, pixels)?;
                Ok((
                    FinishedOutput::Planar10(Yuv420p10Frame {
                        width,
                        height,
                        y,
                        u,
                        v,
                    }),
                    timings,
                ))
            }
        }
    }

    /// Validates the preview render request, project canvas and sRGB target before any decode
    /// side effects or GPU resources are touched.
    pub(crate) fn validate_preview_target(
        device: &wgpu::Device,
        project: &Project,
        width: u32,
        height: u32,
        target_view: &wgpu::TextureView,
    ) -> Result<(), RenderError> {
        validate_dimensions(width, height)?;
        let limits = device.limits();
        validate_project_canvas(project, &limits)?;
        if width > limits.max_texture_dimension_2d || height > limits.max_texture_dimension_2d {
            return Err(RenderError::InvalidConfig(format!(
                "preview dimensions {width}x{height} exceed device max_texture_dimension_2d {}",
                limits.max_texture_dimension_2d
            )));
        }
        let target = target_view.texture();
        if target.format() != wgpu::TextureFormat::Rgba8UnormSrgb {
            return Err(RenderError::InvalidConfig(format!(
                "preview target must be Rgba8UnormSrgb, got {:?}",
                target.format()
            )));
        }
        if target.width() != width || target.height() != height {
            return Err(RenderError::InvalidConfig(format!(
                "preview target is {}x{}, expected {width}x{height}",
                target.width(),
                target.height()
            )));
        }
        if !target
            .usage()
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            return Err(RenderError::InvalidConfig(
                "preview target texture is missing RENDER_ATTACHMENT usage".to_owned(),
            ));
        }
        Ok(())
    }

    /// GPU part of a preview frame: takes an already prepared scene so decoding never holds the
    /// compositor lock or an open wgpu validation error scope.
    pub(crate) fn render_prepared_preview_texture(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        layers: &[PreparedLayer],
        decode_time: Duration,
        target_view: &wgpu::TextureView,
    ) -> Result<FrameTimings, RenderError> {
        self.gpu.ensure_device(device)?;
        let target = target_view.texture();
        if target.width() != width || target.height() != height {
            return Err(RenderError::InvalidConfig(format!(
                "preview target is {}x{}, expected {width}x{height}",
                target.width(),
                target.height()
            )));
        }
        self.gpu.with_validation_scope(|device| {
            let composite_started = Instant::now();
            let mut keep = KeepAlive::default();
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kerframe-preview-encoder"),
            });
            let (work_view, work_generation, upload_copies, upload_bytes) = self.encode_scene(
                device,
                queue,
                layers,
                width,
                height,
                &mut encoder,
                None,
                &mut keep,
            )?;
            let work_texture = work_view.texture();
            if work_texture.width() != width
                || work_texture.height() != height
                || work_texture.width() != target.width()
                || work_texture.height() != target.height()
            {
                return Err(RenderError::InvalidConfig(format!(
                    "preview work texture is {}x{}, target is {}x{}, expected logical {width}x{height} (1:1)",
                    work_texture.width(),
                    work_texture.height(),
                    target.width(),
                    target.height()
                )));
            }
            encode_preview_output(
                device,
                &mut encoder,
                &self.gpu,
                &work_view,
                work_generation,
                &self.preview_output_cache,
                target_view,
                &mut keep,
            )?;
            let _submission = queue.submit(Some(encoder.finish()));
            Ok(FrameTimings {
                decode: decode_time,
                composite: composite_started.elapsed(),
                upload_copies,
                readback_copies: 0,
                upload_bytes,
                readback_bytes: 0,
                gpu_composite: None,
                gpu_output: None,
                readback: Duration::ZERO,
                gpu_wait: Duration::ZERO,
                timing_source: "cpu-wall",
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn preview_output_cache_stats(&self) -> (u64, usize) {
        (
            self.preview_output_cache.creations(),
            self.preview_output_cache.cached_entries(),
        )
    }

    /// Internal RGBA8 render with stage timings for export accounting.
    pub(crate) fn render_rgba8_timed(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<(RgbaFrame, FrameTimings), RenderError> {
        self.render_rgba8_timed_with_override(
            device, queue, project, time_us, provider, width, height, None,
        )
    }

    pub(crate) fn render_rgba8_timed_with_override(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        preview_override: Option<&PreviewOverride>,
    ) -> Result<(RgbaFrame, FrameTimings), RenderError> {
        let pending = self.submit_output_timed_with_override(
            device,
            queue,
            project,
            time_us,
            provider,
            width,
            height,
            OutputFormat::Rgba8,
            preview_override,
            false,
        )?;
        let (output, timings) = self.finish_pending(device, pending)?;
        match output {
            FinishedOutput::Rgba8(frame) => Ok((frame, timings)),
            _ => Err(RenderError::Validation(
                "RGBA8 output pass returned a non-RGBA8 frame".to_owned(),
            )),
        }
    }

    /// Internal NV12 render with stage timings for export accounting.
    pub(crate) fn render_nv12_timed(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<(Nv12Frame, FrameTimings), RenderError> {
        let pending = self.submit_output_timed(
            device,
            queue,
            project,
            time_us,
            provider,
            width,
            height,
            OutputFormat::Nv12,
        )?;
        let (output, timings) = self.finish_pending(device, pending)?;
        match output {
            FinishedOutput::Nv12(frame) => Ok((frame, timings)),
            _ => Err(RenderError::Validation(
                "NV12 output pass returned a non-NV12 frame".to_owned(),
            )),
        }
    }

    /// Internal 8-bit planar YUV420 render with stage timings.
    pub(crate) fn render_yuv420p_timed(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<(Yuv420pFrame, FrameTimings), RenderError> {
        let pending = self.submit_output_timed(
            device,
            queue,
            project,
            time_us,
            provider,
            width,
            height,
            OutputFormat::Yuv420p,
        )?;
        let (output, timings) = self.finish_pending(device, pending)?;
        match output {
            FinishedOutput::Yuv420p(frame) => Ok((frame, timings)),
            _ => Err(RenderError::Validation(
                "YUV420P output pass returned a non-YUV420P frame".to_owned(),
            )),
        }
    }

    /// Internal 10-bit P010LE render with stage timings.
    pub(crate) fn render_p010le_timed(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<(P010Frame, FrameTimings), RenderError> {
        let pending = self.submit_output_timed(
            device,
            queue,
            project,
            time_us,
            provider,
            width,
            height,
            OutputFormat::P010le,
        )?;
        let (output, timings) = self.finish_pending(device, pending)?;
        match output {
            FinishedOutput::P010le(frame) => Ok((frame, timings)),
            _ => Err(RenderError::Validation(
                "P010LE output pass returned a non-P010 frame".to_owned(),
            )),
        }
    }

    /// Internal 10-bit planar YUV420 render with stage timings for export accounting.
    pub(crate) fn render_yuv420p10_timed(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<(Yuv420p10Frame, FrameTimings), RenderError> {
        let pending = self.submit_output_timed(
            device,
            queue,
            project,
            time_us,
            provider,
            width,
            height,
            OutputFormat::Planar10,
        )?;
        let (output, timings) = self.finish_pending(device, pending)?;
        match output {
            FinishedOutput::Planar10(frame) => Ok((frame, timings)),
            _ => Err(RenderError::Validation(
                "10-bit output pass returned a non-planar frame".to_owned(),
            )),
        }
    }

    fn render_surface_planes(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        surface_format: SurfaceOutputFormat,
    ) -> Result<[Vec<u8>; 2], RenderError> {
        self.gpu.ensure_device(device)?;
        validate_even_dimensions(width, height)?;
        let limits = device.limits();
        validate_project_canvas(project, &limits)?;
        if width > limits.max_texture_dimension_2d || height > limits.max_texture_dimension_2d {
            return Err(RenderError::InvalidConfig(format!(
                "render dimensions {width}x{height} exceed device max_texture_dimension_2d {}",
                limits.max_texture_dimension_2d
            )));
        }
        let (y_fmt, uv_fmt, bpe) = match surface_format {
            SurfaceOutputFormat::Nv12 => (
                wgpu::TextureFormat::R8Unorm,
                wgpu::TextureFormat::Rg8Unorm,
                1_u32,
            ),
            SurfaceOutputFormat::P010 => (
                wgpu::TextureFormat::R16Unorm,
                wgpu::TextureFormat::Rg16Unorm,
                2_u32,
            ),
        };
        let chroma_w = width / 2;
        let chroma_h = height / 2;

        self.gpu.with_validation_scope(|device| {
            let PreparedScene { layers, .. } = prepare_scene(
                project,
                time_us,
                provider,
                width,
                height,
                limits.max_texture_dimension_2d,
            );
            let mut keep = KeepAlive::default();
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kerframe-surface-encoder"),
            });
            let (work_view, _work_generation, _, _) = self.encode_scene(
                device,
                queue,
                &layers,
                width,
                height,
                &mut encoder,
                None,
                &mut keep,
            )?;

            let usages = wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC;
            let y_tex = create_texture(device, "kerframe-surface-y", width, height, y_fmt, usages);
            let uv_tex = create_texture(
                device,
                "kerframe-surface-uv",
                chroma_w,
                chroma_h,
                uv_fmt,
                usages,
            );
            let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let uv_view = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());

            encode_output_to_surface(
                device,
                queue,
                &mut encoder,
                &self.gpu,
                &work_view,
                &y_view,
                &uv_view,
                width,
                height,
                surface_format,
                OutputRange::Limited,
                &mut keep,
            )?;

            let specs = [
                SurfacePlaneCopy::prepare(device, &mut encoder, &y_tex, width, height, bpe),
                SurfacePlaneCopy::prepare(
                    device,
                    &mut encoder,
                    &uv_tex,
                    chroma_w,
                    chroma_h,
                    bpe * 2,
                ),
            ];
            let submission = queue.submit(Some(encoder.finish()));
            let [y_copy, uv_copy] = specs;
            Ok([
                y_copy.finish(device, submission.clone())?,
                uv_copy.finish(device, submission)?,
            ])
        })
    }

    /// Returns the layer texture view for a decoded frame, reusing the VRAM cache when the same
    /// [`LayerFrameKey`] and mip-chain length were converted before.
    fn acquire_layer_texture(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &VideoFrame,
        cache_key: Option<&LayerFrameKey>,
        mip_levels: u32,
        keep: &mut KeepAlive,
    ) -> Result<(wgpu::TextureView, Option<u64>), RenderError> {
        if let Some(key) = cache_key {
            let cached = lock_layer_cache(&self.layer_cache).get(key, mip_levels);
            if let Some(view) = cached {
                keep.retain_texture(view.texture().clone());
                return Ok((view, None));
            }
        }
        let view =
            encode_input_convert(device, queue, encoder, &self.gpu, frame, mip_levels, keep)?;
        if let Some(key) = cache_key {
            lock_layer_cache(&self.layer_cache).insert(key.clone(), mip_levels, view.clone());
        }
        Ok((view, Some(frame_upload_bytes(frame))))
    }

    /// Returns the reusable full-frame work texture view for `(width, height)`, recreating the
    /// texture and its stable view only when the canvas size changes, and retains a handle until
    /// submission.
    fn acquire_work_texture(
        &self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        keep: &mut KeepAlive,
    ) -> (wgpu::TextureView, u64) {
        let mut slot = self
            .work_texture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (view, generation) = if let Some(cached) = slot
            .as_ref()
            .filter(|cached| cached.width == width && cached.height == height)
        {
            (cached.view.clone(), cached.generation)
        } else {
            let texture = create_texture(
                device,
                "kerframe-work",
                width,
                height,
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
            );
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let generation = self
                .next_work_generation
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1)
                .max(1);
            self.preview_output_cache.clear();
            *slot = Some(ReusableTexture {
                width,
                height,
                generation,
                view: view.clone(),
            });
            (view, generation)
        };
        keep.retain_texture(view.texture().clone());
        (view, generation)
    }

    /// Returns the reusable Multiply backdrop scratch texture with capacity at least
    /// `width x height`, growing (never shrinking) only when a larger AABB appears.
    fn acquire_multiply_scratch(
        &self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        keep: &mut KeepAlive,
    ) -> wgpu::Texture {
        let mut slot = self
            .multiply_scratch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let texture = if let Some(cached) = slot
            .as_ref()
            .filter(|cached| cached.width >= width && cached.height >= height)
        {
            cached.texture.clone()
        } else {
            let texture = create_texture(
                device,
                "kerframe-multiply-backdrop",
                width,
                height,
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            );
            *slot = Some(ReusableScratch {
                width,
                height,
                texture: texture.clone(),
            });
            texture
        };
        keep.retain_texture(texture.clone());
        texture
    }

    /// Encodes input conversion + layer draws into `encoder`, returning the single reusable work
    /// texture view (no ping-pong or full-resolution Multiply staging exists).
    fn encode_scene(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layers: &[PreparedLayer],
        width: u32,
        height: u32,
        encoder: &mut wgpu::CommandEncoder,
        queries: Option<&wgpu::QuerySet>,
        keep: &mut KeepAlive,
    ) -> Result<(wgpu::TextureView, u64, u32, u64), RenderError> {
        let (work_view, work_generation) = self.acquire_work_texture(device, width, height, keep);
        let work_texture = work_view.texture().clone();
        keep.scene_start = queries.cloned();
        let mut uploaded_copies = 0_u32;
        let mut uploaded_bytes = 0_u64;

        // Prepare layer textures, uniforms metadata and the Multiply/opaque-backdrop state
        // machine before recording draws so the single per-frame storage buffer can be uploaded
        // once with the correct placeholder flags and backdrop AABB origins.
        struct DrawInfo {
            layer_index: u32,
            layer_view: Option<wgpu::TextureView>,
            placeholder: bool,
            scratch_aabb: Option<crate::layer_pass::LayerAabb>,
            backdrop_origin: [u32; 2],
            first_layer: bool,
            backdrop_opaque: bool,
            skipped: bool,
        }

        let mut work_initialized = false;
        let mut backdrop_opaque = false;
        // Skip opaque-backdrop certification work (including the RGBA alpha scan) on frames
        // without any Multiply layer.
        let track_backdrop_opacity = layers
            .iter()
            .any(|layer| layer.blend_mode == BlendMode::Multiply);
        let mut infos: Vec<DrawInfo> = Vec::with_capacity(layers.len());

        for (index, layer) in layers.iter().enumerate() {
            let layer_index = u32::try_from(index).map_err(|_| {
                RenderError::InvalidConfig("layer count exceeds storage instance limit".to_owned())
            })?;
            // Multiply over a non-opaque, already-drawn backdrop: copy only the layer AABB into
            // a scratch texture and evaluate the W3C formula directly in the layer shader.
            let scratch_aabb = if layer.blend_mode == BlendMode::Multiply
                && !backdrop_opaque
                && work_initialized
            {
                match compute_layer_aabb(layer, width, height) {
                    Some(aabb) => Some(aabb),
                    None => {
                        infos.push(DrawInfo {
                            layer_index,
                            layer_view: None,
                            placeholder: layer_placeholder(layer, None),
                            scratch_aabb: None,
                            backdrop_origin: [0, 0],
                            first_layer: false,
                            backdrop_opaque,
                            skipped: true,
                        });
                        continue;
                    }
                }
            } else {
                None
            };
            let (layer_view, uploaded) = match &layer.content {
                LayerContent::Frame(frame) => {
                    let mip_levels = required_mip_levels(layer, frame);
                    let (view, uploaded_bytes) = self.acquire_layer_texture(
                        device,
                        queue,
                        encoder,
                        frame,
                        layer.cache_key.as_ref(),
                        mip_levels,
                        keep,
                    )?;
                    (Some(view), uploaded_bytes)
                }
                LayerContent::Placeholder => (None, None),
            };
            if let Some(bytes) = uploaded {
                uploaded_copies = uploaded_copies.saturating_add(1);
                uploaded_bytes = uploaded_bytes.saturating_add(bytes);
            }
            let placeholder = layer_placeholder(layer, layer_view.as_ref());
            let backdrop_origin = scratch_aabb.map(|aabb| [aabb.x, aabb.y]).unwrap_or([0, 0]);
            infos.push(DrawInfo {
                layer_index,
                layer_view,
                placeholder,
                scratch_aabb,
                backdrop_origin,
                first_layer: !work_initialized,
                backdrop_opaque,
                skipped: false,
            });
            work_initialized = true;
            if track_backdrop_opacity && layer_makes_backdrop_opaque(layer) {
                backdrop_opaque = true;
            }
        }

        let uniforms: Vec<_> = layers
            .iter()
            .zip(&infos)
            .map(|(layer, info)| {
                build_layer_uniforms(layer, width, height, info.placeholder, info.backdrop_origin)
            })
            .collect();
        let uniform_buffer = layer_uniforms_buffer(device, queue, &uniforms);
        keep.store_buffer(uniform_buffer.clone());

        let last = queries.and_then(|_| infos.iter().rfind(|i| !i.skipped).map(|i| i.layer_index));
        for (layer, info) in layers.iter().zip(&infos) {
            if info.skipped {
                // Offscreen Multiply layer skipped during preparation.
                continue;
            }
            let start = keep.take_scene_start().is_some();
            let timestamps = queries
                .filter(|_| start || last == Some(info.layer_index))
                .map(|query_set| wgpu::RenderPassTimestampWrites {
                    query_set,
                    beginning_of_pass_write_index: start.then_some(0),
                    end_of_pass_write_index: (last == Some(info.layer_index)).then_some(1),
                });
            if let Some(aabb) = info.scratch_aabb {
                let scratch = self.acquire_multiply_scratch(device, aabb.width, aabb.height, keep);
                encode_multiply_backdrop(
                    device,
                    encoder,
                    &self.gpu,
                    layer,
                    info.layer_index,
                    info.layer_view.as_ref(),
                    &uniform_buffer,
                    &work_texture,
                    &work_view,
                    &scratch,
                    aabb,
                    timestamps,
                    keep,
                )?;
            } else {
                // Fold the transparent clear into the first draw. Over D = 0 every blend mode
                // (including W3C Multiply) equals the premultiplied source S, so the first layer
                // uses the blend-free `replace` pipeline.
                let load_op = if info.first_layer {
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                } else {
                    wgpu::LoadOp::Load
                };
                encode_layer_direct(
                    device,
                    encoder,
                    &self.gpu,
                    layer,
                    info.layer_index,
                    info.layer_view.as_ref(),
                    &uniform_buffer,
                    &work_view,
                    load_op,
                    info.first_layer,
                    info.backdrop_opaque,
                    timestamps,
                    keep,
                )?;
            }
        }
        if !work_initialized {
            // Empty timeline or every layer skipped: the canvas must still be cleared to
            // transparent black.
            let start = keep.take_scene_start().is_some();
            encode_clear_work(
                encoder,
                &work_view,
                queries.map(|query_set| wgpu::RenderPassTimestampWrites {
                    query_set,
                    beginning_of_pass_write_index: start.then_some(0),
                    end_of_pass_write_index: Some(1),
                }),
            );
        }
        Ok((work_view, work_generation, uploaded_copies, uploaded_bytes))
    }
}

fn create_stage_timer(device: &wgpu::Device) -> (wgpu::QuerySet, wgpu::Buffer, wgpu::Buffer) {
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("bench stages"),
        ty: wgpu::QueryType::Timestamp,
        count: 4,
    });
    let buffer = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bench timestamps"),
            size: 32,
            usage,
            mapped_at_creation: false,
        })
    };
    (
        queries,
        buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
        buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
    )
}

fn frame_upload_bytes(frame: &VideoFrame) -> u64 {
    let width = u64::from(frame.meta.width);
    let height = u64::from(frame.meta.height);
    let pixels = width.saturating_mul(height);
    match frame.meta.format {
        PixelFormat::Nv12 | PixelFormat::Yuv420p => pixels.saturating_mul(3) / 2,
        PixelFormat::Yuva420p => pixels.saturating_mul(2),
        PixelFormat::P010 => pixels.saturating_mul(3),
        PixelFormat::Gray => pixels,
        _ => pixels.saturating_mul(4),
    }
}

fn gpu_elapsed(start: u64, end: u64, period: f32) -> Option<Duration> {
    if !period.is_finite() || period <= 0. {
        return None;
    }
    Duration::try_from_secs_f64(end.checked_sub(start)? as f64 * f64::from(period) * 1e-9).ok()
}

fn lock_layer_cache(cache: &Mutex<LayerFrameCache>) -> MutexGuard<'_, LayerFrameCache> {
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether drawing `layer` guarantees every pixel of the canvas ends up with alpha `1.0` with
/// Normal blending: an opaque source, opacity 1, no rounded corners/border, Normal blend, and a
/// quad covering the entire clip-space viewport.
///
/// All later layer pipelines preserve `alpha = 1` when `Da == 1` (Normal/Add/Screen and the
/// opaque Multiply blend state all use alpha `One / OneMinusSrcAlpha`), so the flag can stay set
/// for the rest of the frame.
fn layer_makes_backdrop_opaque(layer: &PreparedLayer) -> bool {
    layer.blend_mode == BlendMode::Normal
        && layer.opacity == 1.0
        && layer.corner_radius == 0.0
        && layer.border_width == 0.0
        && layer.geometry.covers_clip_viewport()
        && match &layer.content {
            LayerContent::Placeholder => true,
            LayerContent::Frame(frame) => frame_alpha_is_opaque(frame),
        }
}

fn validate_output_resources(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: OutputFormat,
) -> Result<(), RenderError> {
    let limits = device.limits();
    let max_dim = limits.max_texture_dimension_2d;
    if width > max_dim || height > max_dim {
        return Err(RenderError::InvalidConfig(format!(
            "render dimensions {width}x{height} exceed device max_texture_dimension_2d {max_dim}"
        )));
    }
    pixel_count(width, height)?;
    let exact_bytes = format.byte_len(width, height)?;
    let aligned_bytes = align_up_4(exact_bytes)?;
    if aligned_bytes > limits.max_buffer_size {
        return Err(RenderError::InvalidConfig(format!(
            "{format:?} dense output/staging buffer requires {aligned_bytes} bytes, exceeding device max_buffer_size {}",
            limits.max_buffer_size
        )));
    }
    if aligned_bytes > u64::from(limits.max_storage_buffer_binding_size) {
        return Err(RenderError::InvalidConfig(format!(
            "{format:?} dense output buffer requires {aligned_bytes} bytes, exceeding device max_storage_buffer_binding_size {}",
            limits.max_storage_buffer_binding_size
        )));
    }
    Ok(())
}

fn validate_project_canvas(project: &Project, limits: &wgpu::Limits) -> Result<(), RenderError> {
    let canvas = &project.canvas;
    if canvas.width == 0 || canvas.height == 0 {
        return Err(RenderError::InvalidConfig(format!(
            "project canvas must be positive, got {}x{}",
            canvas.width, canvas.height
        )));
    }
    let max_dim = limits.max_texture_dimension_2d;
    if canvas.width > max_dim || canvas.height > max_dim {
        return Err(RenderError::InvalidConfig(format!(
            "project canvas {}x{} exceeds device max_texture_dimension_2d {max_dim}",
            canvas.width, canvas.height
        )));
    }
    Ok(())
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidConfig(format!(
            "render dimensions must be positive, got {width}x{height}"
        )));
    }
    Ok(())
}

fn validate_even_dimensions(width: u32, height: u32) -> Result<(), RenderError> {
    validate_dimensions(width, height)?;
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(RenderError::OddDimensions { width, height });
    }
    Ok(())
}

fn pixel_count(width: u32, height: u32) -> Result<usize, RenderError> {
    usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .ok_or_else(|| RenderError::InvalidConfig(format!("frame size {width}x{height} overflows")))
}

struct SurfacePlaneCopy {
    staging: wgpu::Buffer,
    row_bytes: usize,
    padded_bpr: usize,
    rows: usize,
}

impl SurfacePlaneCopy {
    fn prepare(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
        bytes_per_texel: u32,
    ) -> Self {
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
        let row_bytes = width as usize * bytes_per_texel as usize;
        let padded_bpr = row_bytes.div_ceil(align) * align;
        let rows = height as usize;
        let buf_size = (padded_bpr * rows).max(4) as u64;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-surface-readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr as u32),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        Self {
            staging,
            row_bytes,
            padded_bpr,
            rows,
        }
    }

    fn finish(
        self,
        device: &wgpu::Device,
        submission: wgpu::SubmissionIndex,
    ) -> Result<Vec<u8>, RenderError> {
        let (tx, rx) = mpsc::channel();
        self.staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res.map_err(|err| err.to_string()));
            });
        check_poll_result(device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(30)),
        }))?;
        match rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return Err(RenderError::Readback(format!(
                    "surface readback map failed: {error}"
                )));
            }
            Err(_) => {
                return Err(RenderError::Readback(
                    "surface readback map callback dropped".to_owned(),
                ));
            }
        }
        let mut out = Vec::with_capacity(self.row_bytes * self.rows);
        {
            let view = self.staging.slice(..).get_mapped_range();
            for row in 0..self.rows {
                let start = row * self.padded_bpr;
                out.extend_from_slice(&view[start..start + self.row_bytes]);
            }
        }
        self.staging.unmap();
        Ok(out)
    }
}

fn le_bytes_to_u16(bytes: &[u8]) -> Vec<u16> {
    let (chunks, _) = bytes.as_chunks::<2>();
    chunks
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect()
}

fn scaled_dimensions(project: &Project, max_width: Option<u32>) -> Result<(u32, u32), RenderError> {
    let canvas = &project.canvas;
    if canvas.width == 0 || canvas.height == 0 {
        return Err(RenderError::InvalidConfig(format!(
            "project canvas must be positive, got {}x{}",
            canvas.width, canvas.height
        )));
    }
    let full_width = canvas.width;
    let full_height = canvas.height;
    let width = match max_width {
        Some(limit) if limit > 0 && limit < full_width => limit,
        _ => return Ok((full_width, full_height)),
    };
    let numerator = u64::from(full_height) * u64::from(width);
    let denominator = u64::from(full_width);
    let height = ((numerator + denominator / 2) / denominator).max(1);
    let height = u32::try_from(height).unwrap_or(full_height);
    Ok((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_core::{CanvasSettings, ColorSpace, Rational};

    fn project_with_canvas(width: u32, height: u32) -> Project {
        Project::new(CanvasSettings {
            width,
            height,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: ColorSpace::Bt709,
        })
    }

    #[test]
    fn scaled_dimensions_preserve_aspect_and_never_upscale() {
        let project = project_with_canvas(1920, 1080);
        assert_eq!(scaled_dimensions(&project, None).unwrap(), (1920, 1080));
        assert_eq!(scaled_dimensions(&project, Some(0)).unwrap(), (1920, 1080));
        assert_eq!(
            scaled_dimensions(&project, Some(4000)).unwrap(),
            (1920, 1080)
        );
        assert_eq!(scaled_dimensions(&project, Some(960)).unwrap(), (960, 540));
        assert_eq!(scaled_dimensions(&project, Some(1)).unwrap(), (1, 1));
    }

    #[test]
    fn gpu_time_distinguishes_quantization_from_invalid_counters() {
        assert_eq!(gpu_elapsed(7, 7, 1.), Some(Duration::ZERO));
        assert_eq!(gpu_elapsed(7, 6, 1.), None);
        for period in [0., -1., f32::NAN, f32::INFINITY, f32::MAX] {
            assert_eq!(gpu_elapsed(0, u64::MAX, period), None);
        }
    }
    #[test]
    fn dimension_validation_rejects_zero_and_odd_for_yuv() {
        assert!(validate_dimensions(0, 180).is_err());
        assert!(validate_dimensions(320, 0).is_err());
        assert!(validate_dimensions(321, 181).is_ok());
        assert!(matches!(
            validate_even_dimensions(321, 180),
            Err(RenderError::OddDimensions { .. })
        ));
        assert!(validate_even_dimensions(320, 180).is_ok());
    }

    #[test]
    fn compositors_on_cloned_device_share_validation_scope() {
        let Ok(device) = RenderDevice::new_headless() else {
            return;
        };
        let cloned = device.device.clone();
        let first = Compositor::new(&device.device).expect("first compositor");
        let second = Compositor::new(&cloned).expect("second compositor on clone");
        assert!(first.gpu.shares_validation_scope_with(&second.gpu));
    }

    struct PanicProvider;

    impl FrameProvider for PanicProvider {
        fn frames(
            &mut self,
            _request: &kerframe_media::FrameRequest<'_>,
        ) -> Result<kerframe_media::FrameSet, kerframe_media::MediaError> {
            panic!("foreign device must be rejected before provider decoding");
        }
    }

    #[test]
    fn compositor_rejects_foreign_device() {
        let (Ok(device), Ok(other)) = (RenderDevice::new_headless(), RenderDevice::new_headless())
        else {
            return;
        };
        let compositor = Compositor::new(&device.device).expect("compositor");
        assert!(compositor.gpu.ensure_device(&device.device).is_ok());
        assert!(
            matches!(
                compositor.gpu.ensure_device(&other.device),
                Err(RenderError::InvalidConfig(_))
            ),
            "foreign devices must be rejected even when wgpu DeviceIds collide"
        );

        let project = project_with_canvas(640, 360);
        let mut provider = PanicProvider;
        assert!(matches!(
            compositor.render_rgba8(
                &other.device,
                &device.queue,
                &project,
                0,
                &mut provider,
                640,
                360,
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        assert!(matches!(
            compositor.render_frame_rgba8(&other, &project, 0, &mut provider, None),
            Err(RenderError::InvalidConfig(_))
        ));
        assert!(matches!(
            compositor.benchmark_frame_stages(
                &other.device,
                &device.queue,
                &project,
                0,
                &mut provider,
                640,
                360,
                BenchOutputFormat::Rgba8,
                false,
                Vec::new(),
            ),
            Err(RenderError::InvalidConfig(_))
        ));
        assert!(matches!(
            compositor.render_nv12_surface_on(&other, &project, 0, &mut provider, 640, 360),
            Err(RenderError::InvalidConfig(_))
        ));
    }
}
