//! Output compute pass and dense GPU readback.
//!
//! One compute shader (`shaders/output.wgsl`) produces all delivery formats into a dense
//! little-endian storage buffer laid out exactly as the rawvideo frame expected by FFmpeg:
//! - RGBA8: straight-alpha sRGB bytes (`Rgba8` output, unpremultiply threshold `a > 1/512`);
//! - NV12: display-referred sRGB OETF + BT.709 luma matrix, limited range 16..235 / 16..240,
//!   dense Y plane followed by interleaved U/V;
//! - YUV420P10: same display-referred sRGB OETF and BT.709 luma matrix, limited range
//!   64..940 / 64..960, exact integer codes written directly as dense little-endian `u16`
//!   planes (Y, U, V) with no `Rgba16Float` round-trip or CPU re-quantization.
//!
//! The common `width % 4 == 0` YUV path and all RGBA8 outputs use `shaders/output.wgsl`:
//! RGBA8 uses 32x4 workgroups and `pack4x8unorm`; NV12/10-bit use one 4x2-pixel thread per
//! 16x4 workgroup, write coalesced 64/128-byte row bursts (64-bit paired stores for 10-bit Y)
//! with no packing shared memory and exchange the left-sited chroma halo through two flat f32
//! SoA arrays and a single `workgroupBarrier()`, with no atomics and no `clear_buffer`. Only the rare even-width
//! `width % 4 == 2` fallback uses `shaders/output_atomic.wgsl` (`atomicOr` into a pre-cleared
//! buffer, since 2-byte samples straddle 32-bit word boundaries). Buffer allocation and copy
//! sizes are rounded up to a 4-byte multiple for `copy_buffer_to_buffer`; the host truncates
//! the mapped readback to the exact frame byte length.
//!
//! Readback is a single `copy_buffer_to_buffer` from the dense output buffer into a pooled
//! `MAP_READ` staging buffer (2-3 buffers circulate through [`StagingPool`]), followed by
//! `map_async` and bounded poll/callback waits so timeouts and map failures surface as
//! [`RenderError::Readback`]. Every staging buffer is unmapped on all paths, including error
//! returns and `Drop` of an abandoned [`PendingReadback`] (export cancellation/failure). [`PendingReadback::finish`] first tries a non-blocking
//! `PollType::Poll` so pipelined callers (export) usually drain completed frames without
//! blocking, and only falls back to a submission-scoped `PollType::Wait` with timeout.

use std::sync::mpsc;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::error::RenderError;
use std::sync::Arc;

use crate::pipeline::common::{
    DeviceValidation, KeepAlive, Lazy, SurfaceOutputPipeline, device_validation_for, storage_entry,
    texture_entry, try_build_surface_pipeline, uniform_entry,
};
use crate::pipeline::shaders::OutputParams;
use crate::pipeline::shaders::{
    OUTPUT_ATOMIC_WGSL, OUTPUT_PREVIEW_WGSL, OUTPUT_SURFACE_NV12_WGSL, OUTPUT_SURFACE_P010_WGSL,
    OUTPUT_WGSL,
};
use crate::pipeline::staging::StagingPool;

/// Maximum idle dense output buffers retained for reuse and cached bind groups.
const MAX_IDLE_OUTPUT_BUFFERS: usize = 4;
/// Upper bound for reusing a larger idle slot for a smaller frame; beyond this the slot is
/// treated as incompatible so a 4K export buffer is not dragged into small preview renders and
/// small preview buffers cannot starve 4K exports.
const OUTPUT_BUFFER_REUSE_SLACK_BYTES: u64 = 64 * 1024;

/// One reusable output slot: dense output buffer, its own 64-byte `OutputParams` uniform buffer
/// (so concurrent in-flight frames never race on shared parameters), and an optional bind group
/// cached for the current work-texture view.
struct PooledOutputSlot {
    output_buffer: wgpu::Buffer,
    capacity: u64,
    params_buffer: wgpu::Buffer,
    last_params: Option<OutputParams>,
    bind_group: Option<(wgpu::TextureView, wgpu::BindGroup)>,
}

#[derive(Default)]
struct OutputPassCacheInner {
    slots: Vec<PooledOutputSlot>,
    last_work_view: Option<wgpu::TextureView>,
}

/// Specializations of the unified dense output compute shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputPipelineKind {
    Rgba8,
    Nv12,
    P010le,
    Yuv420p,
    Planar10,
    Nv12Atomic,
    P010leAtomic,
    Yuv420pAtomic,
    Planar10Atomic,
    Yuv422p10le,
}

impl OutputPipelineKind {
    const COUNT: usize = 10;

    fn index(self) -> usize {
        match self {
            Self::Rgba8 => 0,
            Self::Nv12 => 1,
            Self::P010le => 2,
            Self::Yuv420p => 3,
            Self::Planar10 => 4,
            Self::Nv12Atomic => 5,
            Self::P010leAtomic => 6,
            Self::Yuv420pAtomic => 7,
            Self::Planar10Atomic => 8,
            Self::Yuv422p10le => 9,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Rgba8 => "kerframe-output-rgba8",
            Self::Nv12 => "kerframe-output-nv12",
            Self::P010le => "kerframe-output-p010le",
            Self::Yuv420p => "kerframe-output-yuv420p",
            Self::Planar10 => "kerframe-output-planar10",
            Self::Nv12Atomic => "kerframe-output-nv12-atomic",
            Self::P010leAtomic => "kerframe-output-p010le-atomic",
            Self::Yuv420pAtomic => "kerframe-output-yuv420p-atomic",
            Self::Planar10Atomic => "kerframe-output-planar10-atomic",
            Self::Yuv422p10le => "kerframe-output-yuv422p10le",
        }
    }

    fn entry_point(self) -> &'static str {
        match self {
            Self::Rgba8 => "cs_rgba8",
            Self::Nv12 | Self::Nv12Atomic => "cs_nv12",
            Self::P010le | Self::P010leAtomic => "cs_p010le",
            Self::Yuv420p | Self::Yuv420pAtomic => "cs_yuv420p",
            Self::Planar10 | Self::Planar10Atomic => "cs_yuv420p10",
            Self::Yuv422p10le => "cs_yuv422p10",
        }
    }

    fn is_atomic(self) -> bool {
        matches!(
            self,
            Self::Nv12Atomic
                | Self::P010leAtomic
                | Self::Yuv420pAtomic
                | Self::Planar10Atomic
                | Self::Yuv422p10le
        )
    }
}

pub(crate) struct OutputPassPipelines {
    validation: Arc<DeviceValidation>,
    output_layout: wgpu::BindGroupLayout,
    output_shader: Lazy<wgpu::ShaderModule>,
    output_atomic_shader: Lazy<wgpu::ShaderModule>,
    output_pipelines: [Lazy<wgpu::ComputePipeline>; OutputPipelineKind::COUNT],
    preview_output_layout: wgpu::BindGroupLayout,
    output_preview_shader: Lazy<wgpu::ShaderModule>,
    preview_output_pipeline: Lazy<wgpu::RenderPipeline>,
    output_surface_nv12: Lazy<Option<SurfaceOutputPipeline>>,
    output_surface_p010: Lazy<Option<SurfaceOutputPipeline>>,
}

impl OutputPassPipelines {
    pub(crate) fn new(device: &wgpu::Device) -> Result<Self, RenderError> {
        let validation = device_validation_for(device)?;
        let output_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kerframe-output-layout"),
            entries: &[
                texture_entry(0, wgpu::ShaderStages::COMPUTE, true),
                uniform_entry(1, wgpu::ShaderStages::COMPUTE),
                storage_entry(2, wgpu::ShaderStages::COMPUTE, false),
            ],
        });
        let preview_output_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("kerframe-preview-output-layout"),
                entries: &[texture_entry(0, wgpu::ShaderStages::FRAGMENT, true)],
            });
        Ok(Self {
            validation,
            output_layout,
            output_shader: Lazy::new(),
            output_atomic_shader: Lazy::new(),
            output_pipelines: std::array::from_fn(|_| Lazy::new()),
            preview_output_layout,
            output_preview_shader: Lazy::new(),
            preview_output_pipeline: Lazy::new(),
            output_surface_nv12: Lazy::new(),
            output_surface_p010: Lazy::new(),
        })
    }

    pub(crate) fn output_pipeline(
        &self,
        kind: OutputPipelineKind,
    ) -> Result<&wgpu::ComputePipeline, RenderError> {
        if let Some(cached) = self.output_pipelines[kind.index()].get_cached() {
            return cached;
        }
        let shader = if kind.is_atomic() {
            self.validation.lazy_shader(
                &self.output_atomic_shader,
                "kerframe-output-atomic",
                OUTPUT_ATOMIC_WGSL,
            )?
        } else {
            self.validation
                .lazy_shader(&self.output_shader, "kerframe-output", OUTPUT_WGSL)?
        };
        let label = kind.label();
        self.output_pipelines[kind.index()].get(&self.validation, label, || {
            self.validation.build_compute_pipeline(
                label,
                &self.output_layout,
                shader,
                kind.entry_point(),
            )
        })
    }

    pub(crate) fn preview_output_pipeline(&self) -> Result<&wgpu::RenderPipeline, RenderError> {
        if let Some(cached) = self.preview_output_pipeline.get_cached() {
            return cached;
        }
        let label = "kerframe-preview-output";
        let shader =
            self.validation
                .lazy_shader(&self.output_preview_shader, label, OUTPUT_PREVIEW_WGSL)?;
        self.preview_output_pipeline
            .get(&self.validation, label, || {
                self.validation.build_render_pipeline(
                    label,
                    &self.preview_output_layout,
                    shader,
                    ("vs_main", "fs_main"),
                    wgpu::TextureFormat::Rgba8UnormSrgb,
                    None,
                    wgpu::PrimitiveTopology::TriangleList,
                    &[],
                )
            })
    }

    pub(crate) fn supports_nv12_surface(&self) -> bool {
        self.output_surface_nv12().is_some()
    }

    pub(crate) fn supports_p010_surface(&self) -> bool {
        self.output_surface_p010().is_some()
    }

    pub(crate) fn output_surface_nv12(&self) -> Option<&SurfaceOutputPipeline> {
        self.output_surface_pipeline(
            &self.output_surface_nv12,
            "kerframe-output-surface-nv12",
            wgpu::TextureFormat::R8Unorm,
            wgpu::TextureFormat::Rg8Unorm,
            OUTPUT_SURFACE_NV12_WGSL,
            "cs_nv12_storage",
        )
    }

    pub(crate) fn output_surface_p010(&self) -> Option<&SurfaceOutputPipeline> {
        if !self
            .validation
            .has_feature(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
        {
            return None;
        }
        self.output_surface_pipeline(
            &self.output_surface_p010,
            "kerframe-output-surface-p010",
            wgpu::TextureFormat::R16Unorm,
            wgpu::TextureFormat::Rg16Unorm,
            OUTPUT_SURFACE_P010_WGSL,
            "cs_p010_storage",
        )
    }

    fn output_surface_pipeline<'a>(
        &'a self,
        slot: &'a Lazy<Option<SurfaceOutputPipeline>>,
        label: &str,
        y_format: wgpu::TextureFormat,
        uv_format: wgpu::TextureFormat,
        source: &'static str,
        entry_point: &str,
    ) -> Option<&'a SurfaceOutputPipeline> {
        slot.get_optional(&self.validation, label, || {
            try_build_surface_pipeline(
                &self.validation,
                label,
                y_format,
                uv_format,
                source,
                entry_point,
            )
        })
    }

    pub(crate) fn encode_output_to_surface(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        work_view: &wgpu::TextureView,
        plane_y: &wgpu::TextureView,
        plane_uv: &wgpu::TextureView,
        width: u32,
        height: u32,
        surface_format: SurfaceOutputFormat,
        range: OutputRange,
        keep: &mut KeepAlive,
    ) -> Result<(), RenderError> {
        let (output_format, pipeline_pair) = match surface_format {
            SurfaceOutputFormat::Nv12 => (OutputFormat::Nv12, self.output_surface_nv12()),
            SurfaceOutputFormat::P010 => (OutputFormat::P010le, self.output_surface_p010()),
        };
        let Some(surface_gpu) = pipeline_pair else {
            return Err(RenderError::InvalidConfig(format!(
                "{surface_format:?} Tier-1 texture_storage_2d is unsupported by this GPU adapter"
            )));
        };
        output_format.validate_dimensions(width, height)?;
        let params = build_output_params(width, height, output_format, range, 0, 0);
        let params_buf = crate::pipeline::common::uniform_buffer(
            device,
            queue,
            "kerframe-output-surface-params",
            &params,
        );
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kerframe-output-surface-bind-group"),
            layout: &surface_gpu.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(work_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(plane_y),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(plane_uv),
                },
            ],
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("kerframe-output-surface-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&surface_gpu.pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(
                (width / 2).div_ceil(YUV_WORKGROUP_X),
                (height / 2).div_ceil(YUV_WORKGROUP_Y),
                1,
            );
        }
        keep.store_buffer(params_buf);
        keep.store_bind_group(bind_group);
        Ok(())
    }

    pub(crate) fn encode_preview_output(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        work_view: &wgpu::TextureView,
        work_generation: u64,
        preview_cache: &PreviewOutputCache,
        target_view: &wgpu::TextureView,
        keep: &mut KeepAlive,
    ) -> Result<(), RenderError> {
        let bind_group = preview_cache.bind_group(
            device,
            &self.preview_output_layout,
            work_view,
            work_generation,
        );
        let pipeline = self.preview_output_pipeline()?;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kerframe-preview-output-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        keep.store_bind_group(bind_group);
        Ok(())
    }

    pub(crate) fn encode_output(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        cache: &OutputPassCache,
        staging_pool: &StagingPool,
        work_view: &wgpu::TextureView,
        width: u32,
        height: u32,
        format: OutputFormat,
        range: OutputRange,
        queries: Option<&wgpu::QuerySet>,
        keep: &mut KeepAlive,
    ) -> Result<PendingReadback, RenderError> {
        let exact_bytes = format.byte_len(width, height)?;
        let aligned_bytes = align_up_4(exact_bytes)?;
        if exact_bytes > u64::from(u32::MAX) {
            return Err(RenderError::InvalidConfig(format!(
                "frame byte size {exact_bytes} exceeds the dense output indexing limit"
            )));
        }
        let buffer_bytes = aligned_bytes.max(4);
        let limits = device.limits();
        if buffer_bytes > limits.max_buffer_size {
            return Err(RenderError::InvalidConfig(format!(
                "dense output buffer requires {buffer_bytes} bytes, exceeding device max_buffer_size {}",
                limits.max_buffer_size
            )));
        }
        if buffer_bytes > u64::from(limits.max_storage_buffer_binding_size) {
            return Err(RenderError::InvalidConfig(format!(
                "dense output buffer requires {buffer_bytes} bytes, exceeding device max_storage_buffer_binding_size {}",
                limits.max_storage_buffer_binding_size
            )));
        }
        let pipeline = format.pipeline(self, width)?;

        let atomic_fallback = format.uses_atomic_fallback(width);
        let pixels = u64::from(width) * u64::from(height);
        let word_index = |value: u64| -> Result<u32, RenderError> {
            u32::try_from(value).map_err(|_| {
                RenderError::InvalidConfig(
                    "output word addressing exceeds the 32-bit storage index range".to_owned(),
                )
            })
        };
        let (plane1_base_words, plane2_base_words) = match format {
            OutputFormat::Rgba8 | OutputFormat::Yuv422p10le => (0, 0),
            _ if atomic_fallback => (0, 0),
            OutputFormat::Nv12 => (word_index(pixels / 4)?, 0),
            OutputFormat::P010le => (word_index(pixels / 2)?, 0),
            OutputFormat::Yuv420p => (
                word_index(pixels / 4)?,
                word_index((pixels + pixels / 4) / 4)?,
            ),
            OutputFormat::Planar10 => (
                word_index((2 * pixels) / 4)?,
                word_index((2 * pixels + pixels / 2) / 4)?,
            ),
        };
        let params = build_output_params(
            width,
            height,
            format,
            range,
            plane1_base_words,
            plane2_base_words,
        );
        let (staging_buffer, staging_capacity) =
            staging_pool.acquire(device, aligned_bytes, "kerframe-readback-staging")?;
        let mut slot = cache.acquire_slot(device, work_view, buffer_bytes);

        OutputPassCache::write_params(queue, &mut slot, &params);
        let bind_group =
            OutputPassCache::bind_group(device, &self.output_layout, &mut slot, work_view);

        if atomic_fallback {
            encoder.clear_buffer(&slot.output_buffer, 0, Some(aligned_bytes));
        }
        {
            let (groups_x, groups_y) = format.workgroups(width, height);
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("kerframe-output-compute-pass"),
                timestamp_writes: queries.map(|query_set| wgpu::ComputePassTimestampWrites {
                    query_set,
                    beginning_of_pass_write_index: Some(2),
                    end_of_pass_write_index: Some(3),
                }),
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(groups_x, groups_y, 1);
        }
        encoder.copy_buffer_to_buffer(&slot.output_buffer, 0, &staging_buffer, 0, aligned_bytes);

        keep.store_buffer(slot.output_buffer.clone());
        keep.store_buffer(slot.params_buffer.clone());
        keep.store_bind_group(bind_group);
        Ok(PendingReadback::new(
            staging_buffer,
            staging_capacity,
            exact_bytes as usize,
            slot,
        ))
    }
}

/// Reusable per-device output-pass resources. Each checked-out slot owns its parameter buffer
/// and bind group; cancelled frames drop the whole slot (no VRAM retained by the cache), while
/// completed frames return the slot to a bounded idle pool ordered by release time (LRU-style
/// eviction: the least recently returned idle slot is evicted first).
#[derive(Default)]
pub(crate) struct OutputPassCache {
    inner: Mutex<OutputPassCacheInner>,
}

fn slot_fits(capacity: u64, needed: u64) -> bool {
    capacity >= needed
        && capacity
            <= needed
                .saturating_mul(2)
                .max(OUTPUT_BUFFER_REUSE_SLACK_BYTES)
}

impl OutputPassCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn acquire_slot(
        &self,
        device: &wgpu::Device,
        work_view: &wgpu::TextureView,
        min_bytes: u64,
    ) -> PooledOutputSlot {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.last_work_view.as_ref() != Some(work_view) {
            for slot in &mut inner.slots {
                slot.bind_group = None;
            }
            inner.last_work_view = Some(work_view.clone());
        }
        let best = inner
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot_fits(slot.capacity, min_bytes))
            .min_by_key(|(_, slot)| slot.capacity)
            .map(|(index, _)| index);
        if let Some(index) = best {
            return inner.slots.remove(index);
        }
        let output_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-output-dense"),
            size: min_bytes,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-output-params"),
            size: size_of::<OutputParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        PooledOutputSlot {
            output_buffer,
            capacity: min_bytes,
            params_buffer,
            last_params: None,
            bind_group: None,
        }
    }

    /// Drops all idle slots (dense output buffers, per-slot parameter buffers and cached bind
    /// groups), returning their VRAM to the device. In-flight frames own their slots and are not
    /// affected.
    pub(crate) fn clear_idle(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.slots.clear();
        inner.last_work_view = None;
    }

    fn release_slot(&self, mut slot: PooledOutputSlot) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((view, _)) = slot.bind_group.as_ref()
            && inner.last_work_view.as_ref() != Some(view)
        {
            slot.bind_group = None;
        }
        if inner.slots.len() >= MAX_IDLE_OUTPUT_BUFFERS {
            inner.slots.remove(0);
        }
        inner.slots.push(slot);
    }

    fn write_params(queue: &wgpu::Queue, slot: &mut PooledOutputSlot, params: &OutputParams) {
        if slot.last_params != Some(*params) {
            queue.write_buffer(&slot.params_buffer, 0, bytemuck::bytes_of(params));
            slot.last_params = Some(*params);
        }
    }

    fn bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        slot: &mut PooledOutputSlot,
        work_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        if let Some((cached_view, bind_group)) = slot.bind_group.as_ref()
            && cached_view == work_view
        {
            return bind_group.clone();
        }
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kerframe-output-bind-group"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(work_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: slot.params_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: slot.output_buffer.as_entire_binding(),
                },
            ],
        });
        slot.bind_group = Some((work_view.clone(), bind_group.clone()));
        bind_group
    }
}

/// Maximum time to wait for the GPU submission to complete during blocking readback.
const READBACK_POLL_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum time to wait for a map callback after the device poll has completed.
const READBACK_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Horizontal chroma sample offset in luma pixels relative to the 2x2 block center.
///
/// `-0.5` places the chroma sample on the even luma column `2*bx`, matching the input
/// converter's `+0.25` chroma-texel `AVCHROMA_LOC_LEFT` sampling offset.
pub(crate) const CHROMA_OFFSET_X: f32 = -0.5;
/// Dither amplitude scale relative to one code LSB: `(ign - 0.5) * DITHER_SCALE` gives
/// +-0.495 LSB, keeping exact limited-range endpoints (16/235, 64/940, neutral chroma) exact.
pub(crate) const DITHER_SCALE: f32 = 0.99;
/// Wide RGBA8 workgroup edge (32x4 invocations): 128 output bytes per row per workgroup.
const RGBA8_WORKGROUP_X: u32 = 32;
const RGBA8_WORKGROUP_Y: u32 = 4;
/// 4x2-pixel YUV workgroup edge (16x4 invocations): 64 luma bytes per row per workgroup.
const YUV_WORKGROUP_X: u32 = 16;
const YUV_WORKGROUP_Y: u32 = 4;
/// Rare `width % 4 == 2` atomic fallback keeps one 2x2 block per invocation (8x8).
const ATOMIC_WORKGROUP: u32 = 8;

/// Output pixel format produced by the compute shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Straight-alpha sRGB RGBA8.
    Rgba8,
    /// 8-bit limited-range NV12 (dense semi-planar bytes).
    Nv12,
    /// 10-bit limited-range semi-planar P010LE (`sample << 6` dense bytes).
    P010le,
    /// 8-bit limited-range planar YUV420 (`yuv420p` dense bytes).
    Yuv420p,
    /// 10-bit limited-range planar YUV420 (`yuv420p10le` dense bytes).
    Planar10,
    /// Dense planar 10-bit 4:2:2 with full-height U and V planes.
    Yuv422p10le,
}

/// Output quantization range encoded into [`OutputParams`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputRange {
    /// Limited (TV) range: code values 16..235 / 16..240 (8-bit) or 64..940 / 64..960 (10-bit).
    Limited,
    /// Full (PC) range: code values 0..255 (8-bit) or 0..1023 (10-bit). Plumbed through
    /// [`OutputParams`] for future explicit full-range export; current public render paths
    /// always pass [`OutputRange::Limited`].
    Full,
}

impl OutputRange {
    /// Returns `[luma_offset, luma_range, chroma_center, chroma_range]`,
    /// `[chroma_clamp_min, chroma_clamp_max, 0, 0]` for `format`.
    pub(crate) fn params(self, format: OutputFormat) -> ([f32; 4], [f32; 4]) {
        let ten_bit = matches!(
            format,
            OutputFormat::P010le | OutputFormat::Planar10 | OutputFormat::Yuv422p10le
        );
        match (self, ten_bit) {
            (Self::Limited, false) => ([16.0, 219.0, 128.0, 224.0], [16.0, 240.0, 0.0, 0.0]),
            (Self::Limited, true) => ([64.0, 876.0, 512.0, 896.0], [64.0, 960.0, 0.0, 0.0]),
            (Self::Full, false) => ([0.0, 255.0, 128.0, 255.0], [0.0, 255.0, 0.0, 0.0]),
            (Self::Full, true) => ([0.0, 1023.0, 512.0, 1023.0], [0.0, 1023.0, 0.0, 0.0]),
        }
    }
}

impl OutputFormat {
    /// Returns whether `width` requires the atomic fallback because row words are not 4-byte aligned.
    fn uses_atomic_fallback(self, width: u32) -> bool {
        match self {
            Self::Rgba8 => false,
            Self::Yuv422p10le => true,
            Self::Yuv420p => !width.is_multiple_of(8),
            Self::Nv12 | Self::P010le | Self::Planar10 => !width.is_multiple_of(4),
        }
    }

    fn pipeline(
        self,
        pipelines: &OutputPassPipelines,
        width: u32,
    ) -> Result<&wgpu::ComputePipeline, RenderError> {
        let kind = match (self, self.uses_atomic_fallback(width)) {
            (Self::Rgba8, _) => OutputPipelineKind::Rgba8,
            (Self::Yuv422p10le, _) => OutputPipelineKind::Yuv422p10le,
            (Self::Nv12, false) => OutputPipelineKind::Nv12,
            (Self::P010le, false) => OutputPipelineKind::P010le,
            (Self::Yuv420p, false) => OutputPipelineKind::Yuv420p,
            (Self::Planar10, false) => OutputPipelineKind::Planar10,
            (Self::Nv12, true) => OutputPipelineKind::Nv12Atomic,
            (Self::P010le, true) => OutputPipelineKind::P010leAtomic,
            (Self::Yuv420p, true) => OutputPipelineKind::Yuv420pAtomic,
            (Self::Planar10, true) => OutputPipelineKind::Planar10Atomic,
        };
        pipelines.output_pipeline(kind)
    }

    fn validate_dimensions(self, width: u32, height: u32) -> Result<(), RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidConfig(format!(
                "render dimensions must be positive, got {width}x{height}"
            )));
        }
        if matches!(
            self,
            Self::Nv12 | Self::P010le | Self::Yuv420p | Self::Planar10 | Self::Yuv422p10le
        ) && (!width.is_multiple_of(2) || !height.is_multiple_of(2))
        {
            return Err(RenderError::OddDimensions { width, height });
        }
        Ok(())
    }

    /// Exact byte length of the dense rawvideo frame.
    pub(crate) fn byte_len(self, width: u32, height: u32) -> Result<u64, RenderError> {
        self.validate_dimensions(width, height)?;
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or_else(|| RenderError::InvalidConfig("frame pixel count overflow".to_owned()))?;
        match self {
            Self::Rgba8 | Self::Yuv422p10le => pixels.checked_mul(4).ok_or_else(|| {
                RenderError::InvalidConfig("four-byte frame size overflow".to_owned())
            }),
            // NV12 / YUV420P: 1.5 bytes per pixel.
            Self::Nv12 | Self::Yuv420p => pixels
                .checked_add(pixels / 2)
                .ok_or_else(|| RenderError::InvalidConfig("YUV8 frame size overflow".to_owned())),
            // P010LE / YUV420P10LE: 1.5 samples/pixel * 2 bytes/sample = 3 bytes per pixel.
            Self::P010le | Self::Planar10 => pixels
                .checked_mul(3)
                .ok_or_else(|| RenderError::InvalidConfig("Y10 frame size overflow".to_owned())),
        }
    }

    fn workgroups(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::Yuv422p10le => (
                (width / 2).div_ceil(ATOMIC_WORKGROUP),
                height.div_ceil(ATOMIC_WORKGROUP),
            ),
            Self::Rgba8 => (
                width.div_ceil(RGBA8_WORKGROUP_X),
                height.div_ceil(RGBA8_WORKGROUP_Y),
            ),
            Self::Nv12 | Self::P010le | Self::Yuv420p | Self::Planar10
                if self.uses_atomic_fallback(width) =>
            {
                (
                    (width / 2).div_ceil(ATOMIC_WORKGROUP),
                    (height / 2).div_ceil(ATOMIC_WORKGROUP),
                )
            }
            Self::Yuv420p => (
                (width / 8).div_ceil(YUV_WORKGROUP_X),
                (height / 2).div_ceil(YUV_WORKGROUP_Y),
            ),
            Self::Nv12 | Self::P010le | Self::Planar10 => (
                (width / 4).div_ceil(YUV_WORKGROUP_X),
                (height / 2).div_ceil(YUV_WORKGROUP_Y),
            ),
        }
    }
}

/// Horizontal left-sited chroma weights `(prev, center)` for a block-center offset in luma
/// pixels (`[-0.5; 0.0]`); the shader derives `right = 1 - prev - center`.
fn chroma_weights(offset_x: f32) -> (f32, f32) {
    let offset = offset_x.clamp(-0.5, 0.0);
    (-0.5 * offset, 0.5)
}

/// Rounds a byte size up to the 4-byte alignment required by `copy_buffer_to_buffer`.
pub(crate) fn align_up_4(bytes: u64) -> Result<u64, RenderError> {
    bytes
        .checked_add(3)
        .map(|value| value / 4 * 4)
        .ok_or_else(|| RenderError::Readback("output frame byte size overflow".to_owned()))
}

/// A staging buffer recorded for GPU-to-host copy and returned ready for mapping.
pub(crate) struct PendingReadback {
    buffer: Option<wgpu::Buffer>,
    capacity: u64,
    exact_bytes: usize,
    output_slot: Option<PooledOutputSlot>,
    submission: Option<wgpu::SubmissionIndex>,
    map_rx: Option<mpsc::Receiver<Result<(), String>>>,
    map_result: Option<Result<(), String>>,
}

impl Drop for PendingReadback {
    fn drop(&mut self) {
        // Error returns, cancellation and dropped export queues must never leave a mapped/
        // mapping staging buffer behind: unmap defensively before dropping (no-op if unmapped).
        if let Some(buffer) = self.buffer.take() {
            buffer.unmap();
        }
        // An abandoned frame may still be in flight on the GPU, so its whole slot (buffer,
        // params, bind group) is dropped rather than returned to the reuse pool.
        drop(self.output_slot.take());
    }
}

impl PendingReadback {
    fn new(
        buffer: wgpu::Buffer,
        capacity: u64,
        exact_bytes: usize,
        output_slot: PooledOutputSlot,
    ) -> Self {
        Self {
            buffer: Some(buffer),
            capacity,
            exact_bytes,
            output_slot: Some(output_slot),
            submission: None,
            map_rx: None,
            map_result: None,
        }
    }

    /// Registers the asynchronous map callback for this staging buffer after queue submission.
    pub(crate) fn arm(&mut self, submission: wgpu::SubmissionIndex) {
        let Some(buffer) = self.buffer.as_ref() else {
            return;
        };
        let (sender, receiver) = mpsc::channel::<Result<(), String>>();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result.map_err(|error| error.to_string()));
            });
        self.submission = Some(submission);
        self.map_rx = Some(receiver);
    }

    fn collect_callback_nonblocking(&mut self) -> bool {
        if self.map_result.is_some() {
            return true;
        }
        let Some(receiver) = self.map_rx.as_ref() else {
            return false;
        };
        match receiver.try_recv() {
            Ok(result) => {
                self.map_result = Some(result);
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.map_result =
                    Some(Err("staging buffer map callback channel dropped".to_owned()));
                true
            }
        }
    }

    fn collect_callback_blocking(&mut self) -> Result<(), RenderError> {
        if self.map_result.is_some() {
            return Ok(());
        }
        let Some(receiver) = self.map_rx.take() else {
            return Err(RenderError::Readback(
                "staging buffer map callback was never armed".to_owned(),
            ));
        };
        match receiver.recv_timeout(READBACK_CALLBACK_TIMEOUT) {
            Ok(result) => {
                self.map_result = Some(result);
                Ok(())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(RenderError::Readback(format!(
                "staging buffer map callback timed out after {READBACK_CALLBACK_TIMEOUT:?}"
            ))),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(RenderError::Readback(
                "staging buffer map callback channel dropped".to_owned(),
            )),
        }
    }

    /// Completes readback and invokes `read` directly on the mapped staging bytes before unmapping
    /// and recycling the staging buffer into `pool` (zero intermediate `Vec<u8>` copy on export).
    pub(crate) fn finish_with<R, F>(
        mut self,
        device: &wgpu::Device,
        pool: &StagingPool,
        output_cache: &OutputPassCache,
        read: F,
    ) -> Result<R, RenderError>
    where
        F: FnOnce(&[u8]) -> Result<R, RenderError>,
    {
        if self.map_result.is_none() {
            let _ = device.poll(wgpu::PollType::Poll);
            self.collect_callback_nonblocking();
        }
        if self.map_result.is_none() {
            let submission = self.submission.take();
            let poll_result = device.poll(wgpu::PollType::Wait {
                submission_index: submission,
                timeout: Some(READBACK_POLL_TIMEOUT),
            });
            check_poll_result(poll_result)?;
            self.collect_callback_nonblocking();
            self.collect_callback_blocking()?;
        }
        match self.map_result.take() {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                return Err(RenderError::Readback(format!(
                    "staging buffer map failed: {error}"
                )));
            }
            None => {
                return Err(RenderError::Readback(
                    "staging buffer map callback never completed".to_owned(),
                ));
            }
        }

        let callback_result = {
            let Some(buffer) = self.buffer.as_ref() else {
                return Err(RenderError::Readback(
                    "staging buffer was already released".to_owned(),
                ));
            };
            let view = buffer.slice(..).get_mapped_range();
            match view.get(..self.exact_bytes) {
                Some(bytes) => read(bytes),
                None => Err(RenderError::Readback(format!(
                    "mapped staging buffer is shorter than {} bytes",
                    self.exact_bytes
                ))),
            }
        };
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.unmap();
        }
        if let Some(buffer) = self.buffer.take() {
            pool.release(buffer, self.capacity);
        }
        if let Some(slot) = self.output_slot.take() {
            output_cache.release_slot(slot);
        }
        callback_result
    }
}

/// Checks a `device.poll(Wait)` result, treating only actual completion statuses as success.
pub(crate) fn check_poll_result(
    result: Result<wgpu::PollStatus, wgpu::PollError>,
) -> Result<(), RenderError> {
    match result {
        Ok(wgpu::PollStatus::WaitSucceeded | wgpu::PollStatus::QueueEmpty) => Ok(()),
        Ok(other) => Err(RenderError::Readback(format!(
            "device poll did not complete readback: {other:?}"
        ))),
        Err(error) => Err(RenderError::Readback(format!(
            "device poll failed while waiting for readback: {error}"
        ))),
    }
}

fn build_output_params(
    width: u32,
    height: u32,
    format: OutputFormat,
    range: OutputRange,
    plane1_base_words: u32,
    plane2_base_words: u32,
) -> OutputParams {
    let (range_row, chroma_clamp_row) = range.params(format);
    let (w_prev, w_center) = chroma_weights(CHROMA_OFFSET_X);
    let dither_bias = 0.5 * DITHER_SCALE;
    OutputParams {
        row0: [
            range_row[0],
            range_row[1],
            range_row[0] + range_row[1],
            range_row[0] - dither_bias,
        ],
        row1: [
            DITHER_SCALE,
            chroma_clamp_row[0],
            chroma_clamp_row[1],
            range_row[2] - dither_bias,
        ],
        row2: [
            0.5 * range_row[3] / 1.8556,
            0.5 * range_row[3] / 1.5748,
            w_prev,
            w_center,
        ],
        row3: [width, height, plane1_base_words, plane2_base_words],
    }
}

/// Target surface format for Tier-1 direct `texture_storage_2d` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurfaceOutputFormat {
    Nv12,
    P010,
}

struct PreviewOutputCacheEntry {
    work_generation: u64,
    bind_group: wgpu::BindGroup,
}

#[derive(Default)]
struct PreviewOutputCacheInner {
    entry: Option<PreviewOutputCacheEntry>,
    creations: u64,
}

/// Bounded cache of the preview output bind group keyed by the stable work-texture
/// generation. Recreated/cleared work textures invalidate the entry and drop its bind group.
#[derive(Default)]
pub(crate) struct PreviewOutputCache {
    inner: Mutex<PreviewOutputCacheInner>,
}

impl PreviewOutputCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn bind_group(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        work_view: &wgpu::TextureView,
        work_generation: u64,
    ) -> wgpu::BindGroup {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = inner.entry.as_ref()
            && entry.work_generation == work_generation
        {
            return entry.bind_group.clone();
        }
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kerframe-preview-output-bind-group"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(work_view),
            }],
        });
        inner.entry = Some(PreviewOutputCacheEntry {
            work_generation,
            bind_group: bind_group.clone(),
        });
        inner.creations = inner.creations.saturating_add(1);
        bind_group
    }

    pub(crate) fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry = None;
    }

    #[cfg(test)]
    pub(crate) fn cached_entries(&self) -> usize {
        usize::from(
            self.inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry
                .is_some(),
        )
    }

    #[cfg(test)]
    pub(crate) fn creations(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .creations
    }
}

/// Splits dense `yuv420p10le` little-endian bytes into `u16` planar samples in `0..=1023`.
///
/// The GPU writes exact integer 10-bit codes directly, so this is a pure byte unpack with no
/// quantization; it also validates that samples stay within `0..=1023`.
pub(crate) fn unpack_planar10_le(
    bytes: &[u8],
    pixels: usize,
) -> Result<(Vec<u16>, Vec<u16>, Vec<u16>), RenderError> {
    let chroma_pixels = pixels / 4;
    let expected = pixels
        .checked_mul(3)
        .ok_or_else(|| RenderError::Readback("10-bit frame size overflow".to_owned()))?;
    if bytes.len() != expected {
        return Err(RenderError::Readback(format!(
            "dense yuv420p10le frame returned {} bytes, expected {expected}",
            bytes.len()
        )));
    }
    let mut samples = Vec::with_capacity(pixels + 2 * chroma_pixels);
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(RenderError::Readback(
            "dense yuv420p10le frame has an odd byte length".to_owned(),
        ));
    }
    for chunk in chunks {
        let sample = u16::from_le_bytes(*chunk);
        if sample > 1023 {
            return Err(RenderError::Readback(format!(
                "10-bit sample {sample} out of range 0..=1023"
            )));
        }
        samples.push(sample);
    }
    let y_end = pixels;
    let u_end = y_end + chroma_pixels;
    let v_end = u_end + chroma_pixels;
    let y = samples
        .get(..y_end)
        .ok_or_else(|| RenderError::Readback("Y10 plane out of bounds".to_owned()))?
        .to_vec();
    let u = samples
        .get(y_end..u_end)
        .ok_or_else(|| RenderError::Readback("U10 plane out of bounds".to_owned()))?
        .to_vec();
    let v = samples
        .get(u_end..v_end)
        .ok_or_else(|| RenderError::Readback("V10 plane out of bounds".to_owned()))?
        .to_vec();
    Ok((y, u, v))
}

/// Splits dense `p010le` little-endian bytes (`(width*height) + (width*height/2)` `u16`s) into
/// `Y` and interleaved `UV` `u16` planes, validating MSB alignment (`sample & 0x3F == 0`).
pub(crate) fn unpack_p010le(
    bytes: &[u8],
    pixels: usize,
) -> Result<(Vec<u16>, Vec<u16>), RenderError> {
    let chroma_samples = pixels / 2;
    let expected = pixels
        .checked_mul(3)
        .ok_or_else(|| RenderError::Readback("P010LE frame size overflow".to_owned()))?;
    if bytes.len() != expected {
        return Err(RenderError::Readback(format!(
            "dense p010le frame returned {} bytes, expected {expected}",
            bytes.len()
        )));
    }
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(RenderError::Readback(
            "dense p010le frame has an odd byte length".to_owned(),
        ));
    }
    let mut words = Vec::with_capacity(pixels + chroma_samples);
    for chunk in chunks {
        words.push(u16::from_le_bytes(*chunk));
    }
    let y = words
        .get(..pixels)
        .ok_or_else(|| RenderError::Readback("P010LE Y plane out of bounds".to_owned()))?
        .to_vec();
    let uv = words
        .get(pixels..pixels + chroma_samples)
        .ok_or_else(|| RenderError::Readback("P010LE UV plane out of bounds".to_owned()))?
        .to_vec();
    Ok((y, uv))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_output_sizes_match_ffmpeg_rawvideo_layouts() {
        assert_eq!(OutputFormat::Rgba8.byte_len(2, 2).unwrap(), 16);
        assert_eq!(OutputFormat::Rgba8.byte_len(322, 182).unwrap(), 234_416);
        assert_eq!(OutputFormat::Nv12.byte_len(2, 2).unwrap(), 6);
        assert_eq!(align_up_4(6).unwrap(), 8);
        assert_eq!(OutputFormat::Nv12.byte_len(320, 180).unwrap(), 86_400);
        assert_eq!(OutputFormat::Nv12.byte_len(322, 182).unwrap(), 87_906);
        assert_eq!(align_up_4(87_906).unwrap(), 87_908);
        assert_eq!(OutputFormat::Planar10.byte_len(2, 2).unwrap(), 12);
        assert_eq!(OutputFormat::Planar10.byte_len(322, 182).unwrap(), 175_812);
        assert_eq!(align_up_4(175_812).unwrap(), 175_812);
        assert!(matches!(
            OutputFormat::Nv12.byte_len(321, 180),
            Err(RenderError::OddDimensions { .. })
        ));
        assert!(matches!(
            OutputFormat::Planar10.byte_len(0, 180),
            Err(RenderError::InvalidConfig(_))
        ));
    }

    #[test]
    fn atomic_fallback_selection_and_range_params() {
        assert!(!OutputFormat::Rgba8.uses_atomic_fallback(322));
        assert!(!OutputFormat::Nv12.uses_atomic_fallback(320));
        assert!(OutputFormat::Nv12.uses_atomic_fallback(322));
        assert!(!OutputFormat::P010le.uses_atomic_fallback(320));
        assert!(OutputFormat::P010le.uses_atomic_fallback(322));
        assert!(!OutputFormat::Yuv420p.uses_atomic_fallback(320));
        assert!(OutputFormat::Yuv420p.uses_atomic_fallback(324));
        assert!(OutputFormat::Yuv420p.uses_atomic_fallback(322));
        assert!(!OutputFormat::Planar10.uses_atomic_fallback(3840));
        assert!(OutputFormat::Planar10.uses_atomic_fallback(322));
        let (limited, clamp) = OutputRange::Limited.params(OutputFormat::Nv12);
        assert_eq!(limited, [16.0, 219.0, 128.0, 224.0]);
        assert_eq!(clamp, [16.0, 240.0, 0.0, 0.0]);
        let (full, clamp) = OutputRange::Full.params(OutputFormat::Planar10);
        assert_eq!(full, [0.0, 1023.0, 512.0, 1023.0]);
        assert_eq!(clamp, [0.0, 1023.0, 0.0, 0.0]);
        let (p010_lim, _) = OutputRange::Limited.params(OutputFormat::P010le);
        assert_eq!(p010_lim, [64.0, 876.0, 512.0, 896.0]);
    }

    #[test]
    fn chroma_weights_match_left_sited_and_centered_filters() {
        let (prev, center) = chroma_weights(CHROMA_OFFSET_X);
        let right = 1.0 - prev - center;
        assert!((prev - 0.25).abs() < 1e-6);
        assert!((center - 0.5).abs() < 1e-6);
        assert!((right - 0.25).abs() < 1e-6);
        let (prev, center) = chroma_weights(0.0);
        assert_eq!((prev, center, 1.0 - prev - center), (0.0, 0.5, 0.5));
        // Out-of-range offsets clamp to the documented [-0.5; 0.0] siting window.
        assert_eq!(chroma_weights(2.0), (0.0, 0.5));
        let (prev, center) = chroma_weights(-2.0);
        assert_eq!((prev, center, 1.0 - prev - center), (0.25, 0.5, 0.25));
    }

    #[test]
    fn wide_workgroup_grids_match_store_layouts() {
        assert_eq!(OutputFormat::Rgba8.workgroups(320, 180), (10, 45));
        assert_eq!(OutputFormat::Nv12.workgroups(320, 180), (5, 23));
        assert_eq!(OutputFormat::Yuv420p.workgroups(320, 180), (3, 23));
        assert_eq!(OutputFormat::P010le.workgroups(320, 180), (5, 23));
        assert_eq!(OutputFormat::Planar10.workgroups(320, 180), (5, 23));
        // Aligned width not multiple of the 64-pixel workgroup: tail workgroup is partial.
        assert_eq!(OutputFormat::Nv12.workgroups(324, 182), (6, 23));
        assert_eq!(OutputFormat::Planar10.workgroups(324, 182), (6, 23));
        // Yuv420p falls back to 8x8 atomics for width % 8 != 0.
        assert_eq!(OutputFormat::Yuv420p.workgroups(324, 182), (21, 12));
        // RGBA8 accepts odd dimensions and uses 32x4 workgroups.
        assert_eq!(OutputFormat::Rgba8.workgroups(321, 181), (11, 46));
        // width % 4 == 2 keeps the 8x8 one-block-per-thread atomic fallback grid.
        assert_eq!(OutputFormat::Nv12.workgroups(322, 182), (21, 12));
        assert_eq!(OutputFormat::Planar10.workgroups(2, 2), (1, 1));
    }

    #[test]
    fn align_up_4_rounds_to_copy_alignment() {
        assert_eq!(align_up_4(0).unwrap(), 0);
        assert_eq!(align_up_4(1).unwrap(), 4);
        assert_eq!(align_up_4(4).unwrap(), 4);
        assert_eq!(align_up_4(5).unwrap(), 8);
        assert!(align_up_4(u64::MAX).is_err());
    }

    fn headless_gpu() -> crate::device::RenderDevice {
        match crate::device::RenderDevice::new_headless() {
            Ok(gpu) => gpu,
            Err(error) => panic!("headless GPU must be available for output_pass tests: {error}"),
        }
    }

    #[test]
    fn clear_idle_drops_pooled_slots_and_work_view_reference() {
        let gpu = headless_gpu();
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-output-cache-test"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let cache = OutputPassCache::new();
        let slot = cache.acquire_slot(&gpu.device, &view, 64);
        cache.release_slot(slot);
        {
            let inner = cache.inner.lock().unwrap();
            assert_eq!(inner.slots.len(), 1);
            assert!(inner.last_work_view.is_some());
        }
        cache.clear_idle();
        let inner = cache.inner.lock().unwrap();
        assert!(inner.slots.is_empty());
        assert!(inner.last_work_view.is_none());
    }

    #[test]
    fn slot_fits_respects_size_window_and_saturation() {
        let four_k = 3840_u64 * 2160 * 4;
        let preview = 320_u64 * 180 * 4;
        // A 4K idle slot is not reused for small preview frames and vice versa.
        assert!(!slot_fits(four_k, preview));
        assert!(slot_fits(preview, preview));
        assert!(slot_fits(preview * 2, preview));
        assert!(!slot_fits(preview * 2 + 1, preview));
        // The 64 KiB floor allows small preview buffers to be reused by even smaller frames.
        assert!(slot_fits(64 * 1024, 8));
        assert!(slot_fits(80_000, 40_000));
        // Saturated multiplication/upper boundary must not overflow or panic.
        assert!(slot_fits(u64::MAX, u64::MAX));
        assert!(!slot_fits(64, u64::MAX));
    }

    #[test]
    fn poll_result_requires_completion_and_reports_errors() {
        assert!(check_poll_result(Ok(wgpu::PollStatus::WaitSucceeded)).is_ok());
        assert!(check_poll_result(Ok(wgpu::PollStatus::QueueEmpty)).is_ok());
        assert!(matches!(
            check_poll_result(Ok(wgpu::PollStatus::Poll)),
            Err(RenderError::Readback(_))
        ));
        assert!(matches!(
            check_poll_result(Err(wgpu::PollError::Timeout)),
            Err(RenderError::Readback(_))
        ));
        assert!(matches!(
            check_poll_result(Err(wgpu::PollError::WrongSubmissionIndex(1, 0))),
            Err(RenderError::Readback(_))
        ));
    }

    #[test]
    fn unpack_planar10_le_preserves_exact_codes_and_rejects_out_of_range() {
        let pixels = 4;
        let mut bytes = Vec::new();
        for sample in [64_u16, 100, 200, 940] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        // 4 Y samples + 1 U + 1 V = 6 samples = 12 bytes.
        bytes.extend_from_slice(&512_u16.to_le_bytes());
        bytes.extend_from_slice(&960_u16.to_le_bytes());
        let (y, u, v) = unpack_planar10_le(&bytes, pixels).unwrap();
        assert_eq!(y, vec![64, 100, 200, 940]);
        assert_eq!(u, vec![512]);
        assert_eq!(v, vec![960]);

        bytes[0..2].copy_from_slice(&1024_u16.to_le_bytes());
        assert!(matches!(
            unpack_planar10_le(&bytes, pixels),
            Err(RenderError::Readback(_))
        ));
        assert!(matches!(
            unpack_planar10_le(&bytes[..10], pixels),
            Err(RenderError::Readback(_))
        ));
    }

    #[test]
    fn pending_readback_error_closure_unmaps_and_returns_buffer_and_slot() {
        let gpu = headless_gpu();
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-readback-test-tex"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let cache = OutputPassCache::new();
        let pool = StagingPool::new();
        let slot = cache.acquire_slot(&gpu.device, &view, 64);
        let (buffer, capacity) = pool.acquire(&gpu.device, 64, "test-staging").unwrap();
        let submission = gpu.queue.submit(std::iter::empty());
        let mut pending = PendingReadback::new(buffer, capacity, 64, slot);
        pending.arm(submission);

        let err = pending.finish_with(&gpu.device, &pool, &cache, |_| -> Result<(), RenderError> {
            Err(RenderError::Readback("forced closure error".to_owned()))
        });
        assert!(matches!(err, Err(RenderError::Readback(_))));
        assert_eq!(cache.inner.lock().unwrap().slots.len(), 1);

        // Re-acquiring must reuse the unmapped buffer from the pool and allow mapping again.
        let (reused_buf, reused_cap) = pool.acquire(&gpu.device, 64, "reused-staging").unwrap();
        assert_eq!(reused_cap, capacity);
        let slot2 = cache.acquire_slot(&gpu.device, &view, 64);
        let sub2 = gpu.queue.submit(std::iter::empty());
        let mut pending2 = PendingReadback::new(reused_buf, reused_cap, 16, slot2);
        pending2.arm(sub2);
        let bytes = pending2
            .finish_with(&gpu.device, &pool, &cache, |slice| Ok(slice.to_vec()))
            .unwrap();
        assert_eq!(bytes.len(), 16);
        assert_eq!(cache.inner.lock().unwrap().slots.len(), 1);
    }

    #[test]
    fn dropping_armed_pending_readback_unmaps_and_drops_in_flight_resources() {
        let gpu = headless_gpu();
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-readback-drop-tex"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let cache = OutputPassCache::new();
        let pool = StagingPool::new();
        let slot = cache.acquire_slot(&gpu.device, &view, 64);
        let (buffer, capacity) = pool.acquire(&gpu.device, 64, "drop-staging").unwrap();
        let submission = gpu.queue.submit(std::iter::empty());
        let mut pending = PendingReadback::new(buffer, capacity, 64, slot);
        pending.arm(submission.clone());
        drop(pending);

        let poll = gpu.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(READBACK_POLL_TIMEOUT),
        });
        assert!(check_poll_result(poll).is_ok());
        assert!(cache.inner.lock().unwrap().slots.is_empty());
    }
}
