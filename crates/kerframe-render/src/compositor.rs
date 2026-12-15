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
//!         fn frame(
//!             &mut self,
//!             _request: &kerframe_media::FrameRequest<'_>,
//!         ) -> Result<kerframe_media::DecodedFrame, kerframe_media::MediaError> {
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

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use kerframe_core::{BlendMode, Project, TimeUs};
use kerframe_media::{DecodedFrame, FrameProvider};

use crate::convert::{LayerFrameCache, encode_input_convert, frame_alpha_is_opaque};
use crate::device::RenderDevice;
use crate::error::RenderError;
use crate::frames::{Nv12Frame, RgbaFrame, Yuv420p10Frame};
use crate::gpu::{GpuResources, KeepAlive, create_texture};
use crate::layer_pass::{
    build_layer_uniforms, compute_layer_aabb, encode_clear_work, encode_layer_direct,
    encode_multiply_backdrop, layer_placeholder, layer_uniforms_buffer, required_mip_levels,
};
use crate::output_pass::{
    OutputFormat, OutputPassCache, OutputRange, PendingReadback, align_up_4, encode_output,
    unpack_planar10_le,
};
use crate::scene::{LayerContent, LayerFrameKey, PreparedLayer, PreparedScene, prepare_scene};

/// Wall-clock stage timings of one rendered frame.
///
/// `decode` is the time spent inside [`FrameProvider::frame`] calls; `composite` covers GPU
/// input conversion, layer compositing, output conversion and staging readback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameTimings {
    /// Time spent acquiring decoded frames from the provider.
    pub decode: Duration,
    /// Time spent converting, compositing, converting output and reading back to RAM.
    pub composite: Duration,
}

/// Rendered output converted into its public frame container.
pub(crate) enum FinishedOutput {
    /// Straight-alpha sRGB RGBA8 bytes.
    Rgba8(RgbaFrame),
    /// 8-bit limited-range NV12 planes.
    Nv12(Nv12Frame),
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
}

/// Reusable full-frame work texture, recreated when `(width, height)` changes; its stable view
/// is kept so output-pass bind groups can be cached.
struct ReusableTexture {
    width: u32,
    height: u32,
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
    multiply_scratch: Mutex<Option<ReusableScratch>>,
    output_cache: OutputPassCache,
}

impl Compositor {
    /// Compiles WGSL shaders and builds all cached pipelines on `device`.
    ///
    /// Returns [`RenderError::Validation`] if shader compilation or pipeline creation raises a
    /// `wgpu` validation error (captured via an error scope instead of panicking).
    pub fn new(device: &wgpu::Device) -> Result<Self, RenderError> {
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let gpu = GpuResources::new(device);
        let error = pollster::block_on(device.pop_error_scope());
        match error {
            Some(error) => Err(RenderError::Validation(error.to_string())),
            None => Ok(Self {
                gpu,
                layer_cache: Mutex::new(LayerFrameCache::default()),
                work_texture: Mutex::new(None),
                multiply_scratch: Mutex::new(None),
                output_cache: OutputPassCache::new(),
            }),
        }
    }

    /// Releases all idle compositor GPU resources: the output-pass slot pool (dense output
    /// frames, per-slot parameter buffers and cached bind groups), idle readback staging buffers,
    /// the cached work texture and the Multiply backdrop scratch texture. In-flight frames own
    /// their handles until completion. Call after a large export when the editor is idle to
    /// return VRAM to the device on small GPUs.
    pub fn clear_output_buffer_pool(&self) {
        self.output_cache.clear_idle();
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
        let (frame, _timings) =
            self.render_rgba8_timed(device, queue, project, time_us, provider, width, height)?;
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
        match format {
            OutputFormat::Rgba8 => validate_dimensions(width, height)?,
            OutputFormat::Nv12 | OutputFormat::Planar10 => validate_even_dimensions(width, height)?,
        }
        let limits = device.limits();
        validate_project_canvas(project, &limits)?;
        validate_output_resources(device, width, height, format)?;
        with_validation_scope(device, || {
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
            let composite_started = Instant::now();
            let mut keep = KeepAlive::default();
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kerframe-output-encoder"),
            });
            let work_view = self.encode_scene(
                device,
                queue,
                &layers,
                width,
                height,
                &mut encoder,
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
                &mut keep,
            )?;
            let submission = queue.submit(Some(encoder.finish()));
            pending.arm(submission);
            let composite_time = composite_started.elapsed();
            Ok(PendingFrame {
                pending,
                width,
                height,
                format,
                timings: FrameTimings {
                    decode: decode_time,
                    composite: composite_time,
                },
            })
        })
    }

    /// Completes a pending frame readback and returns the dense rawvideo frame bytes.
    ///
    /// The returned bytes use the exact FFmpeg byte layouts (`rgba` / `nv12` /
    /// `yuv420p10le` little-endian). `FrameTimings::composite` includes the readback wait.
    pub(crate) fn finish_pending_bytes(
        &self,
        device: &wgpu::Device,
        frame: PendingFrame,
    ) -> Result<(Vec<u8>, FrameTimings), RenderError> {
        let PendingFrame {
            pending,
            width,
            height,
            format,
            mut timings,
        } = frame;
        let readback_started = Instant::now();
        let bytes = pending.finish(device, &self.gpu.staging_pool, &self.output_cache)?;
        timings.composite = timings.composite.saturating_add(readback_started.elapsed());
        let expected = usize::try_from(format.byte_len(width, height)?).map_err(|_| {
            RenderError::InvalidConfig("output frame byte length exceeds usize".to_owned())
        })?;
        if bytes.len() != expected {
            return Err(RenderError::Readback(format!(
                "dense output readback returned {} bytes, expected {expected}",
                bytes.len()
            )));
        }
        Ok((bytes, timings))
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
        let (bytes, timings) = self.finish_pending_bytes(device, frame)?;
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
        let pending = self.submit_output_timed(
            device,
            queue,
            project,
            time_us,
            provider,
            width,
            height,
            OutputFormat::Rgba8,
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

    /// Returns the layer texture view for a decoded frame, reusing the VRAM cache when the same
    /// [`LayerFrameKey`] and mip-chain length were converted before.
    fn acquire_layer_texture(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &DecodedFrame,
        cache_key: Option<&LayerFrameKey>,
        mip_levels: u32,
        keep: &mut KeepAlive,
    ) -> Result<wgpu::TextureView, RenderError> {
        if let Some(key) = cache_key {
            let cached = lock_layer_cache(&self.layer_cache).get(key, mip_levels);
            if let Some(view) = cached {
                keep.retain_texture(view.texture().clone());
                return Ok(view);
            }
        }
        let view =
            encode_input_convert(device, queue, encoder, &self.gpu, frame, mip_levels, keep)?;
        if let Some(key) = cache_key {
            lock_layer_cache(&self.layer_cache).insert(key.clone(), mip_levels, view.clone());
        }
        Ok(view)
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
    ) -> wgpu::TextureView {
        let mut slot = self
            .work_texture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let view = if let Some(cached) = slot
            .as_ref()
            .filter(|cached| cached.width == width && cached.height == height)
        {
            cached.view.clone()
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
            *slot = Some(ReusableTexture {
                width,
                height,
                view: view.clone(),
            });
            view
        };
        keep.retain_texture(view.texture().clone());
        view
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
        keep: &mut KeepAlive,
    ) -> Result<wgpu::TextureView, RenderError> {
        let work_view = self.acquire_work_texture(device, width, height, keep);
        let work_texture = work_view.texture().clone();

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
            let layer_view = match &layer.content {
                LayerContent::Frame(frame) => {
                    let mip_levels = required_mip_levels(layer, frame);
                    Some(self.acquire_layer_texture(
                        device,
                        queue,
                        encoder,
                        frame,
                        layer.cache_key.as_ref(),
                        mip_levels,
                        keep,
                    )?)
                }
                LayerContent::Placeholder => None,
            };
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

        for (layer, info) in layers.iter().zip(&infos) {
            if info.skipped {
                // Offscreen Multiply layer skipped during preparation.
                continue;
            }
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
                    keep,
                );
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
                    keep,
                );
            }
        }
        if !work_initialized {
            // Empty timeline or every layer skipped: the canvas must still be cleared to
            // transparent black.
            encode_clear_work(encoder, &work_view);
        }
        Ok(work_view)
    }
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

/// Runs a render closure inside a `wgpu` validation error scope so validation errors are returned
/// as [`RenderError::Validation`] instead of reaching the uncaptured error handler.
fn with_validation_scope<T>(
    device: &wgpu::Device,
    f: impl FnOnce() -> Result<T, RenderError>,
) -> Result<T, RenderError> {
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let result = f();
    let scope_error = pollster::block_on(device.pop_error_scope());
    match (result, scope_error) {
        (Err(error), _) => Err(error),
        (Ok(_), Some(error)) => Err(RenderError::Validation(error.to_string())),
        (Ok(value), None) => Ok(value),
    }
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
}
