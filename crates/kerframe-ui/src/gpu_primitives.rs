//! GPU instanced waveform/filmstrip primitives and `ThumbnailAtlas` metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};
use iced::widget::shader::{Pipeline, Primitive, Viewport};
use iced::{Color, Rectangle};
use kerframe_core::{AudioPeak, Clip, TimeRemap, TimeUs};
use kerframe_media::PeakBlock;

static NEXT_PRIMITIVE_ID: AtomicU64 = AtomicU64::new(1);

fn next_primitive_id() -> u64 {
    NEXT_PRIMITIVE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Shared per-frame slots for a `Pipeline` type: each primitive instance owns a slot keyed by
/// its stable id so multiple prepares in one frame never overwrite each other's vertex data.
struct SlotBuffers {
    buffers: Vec<wgpu::Buffer>,
    capacities: Vec<usize>,
    current: BTreeMap<u64, (usize, u32, u64)>,
    previous: BTreeMap<u64, (usize, u32, u64)>,
    used_slots: BTreeSet<usize>,
}

impl SlotBuffers {
    fn new() -> Self {
        Self {
            buffers: Vec::new(),
            capacities: Vec::new(),
            current: BTreeMap::new(),
            previous: BTreeMap::new(),
            used_slots: BTreeSet::new(),
        }
    }

    fn write<T: Pod>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        id: u64,
        revision: u64,
        data: &[T],
    ) {
        let visible_len = data.len().min(u32::MAX as usize);
        let count = visible_len as u32;
        if let Some(&(_, existing_count, existing_revision)) = self.current.get(&id)
            && existing_count == count
            && existing_revision == revision
        {
            return;
        }
        let previous = self.previous.get(&id).copied();
        let reusable_previous = previous.filter(|(slot, _, _)| !self.used_slots.contains(slot));
        let skip_write = reusable_previous.is_some_and(|(slot, old_count, old_revision)| {
            old_count == count
                && old_revision == revision
                && self
                    .capacities
                    .get(slot)
                    .is_some_and(|capacity| *capacity >= visible_len)
        });
        let slot = self
            .current
            .get(&id)
            .map(|value| value.0)
            .or_else(|| reusable_previous.map(|value| value.0))
            .or_else(|| (0..self.buffers.len()).find(|slot| !self.used_slots.contains(slot)))
            .unwrap_or(self.buffers.len());
        self.used_slots.insert(slot);
        if self.buffers.len() <= slot {
            let capacity = visible_len.max(1).next_power_of_two();
            self.buffers
                .push(create_vertex_buffer::<T>(device, capacity));
            self.capacities.push(capacity);
        } else if self.capacities[slot] < visible_len {
            let capacity = visible_len.next_power_of_two();
            self.buffers[slot] = create_vertex_buffer::<T>(device, capacity);
            self.capacities[slot] = capacity;
        }
        if visible_len > 0 && !skip_write {
            queue.write_buffer(
                &self.buffers[slot],
                0,
                bytemuck::cast_slice(&data[..visible_len]),
            );
        }
        self.current.insert(id, (slot, count, revision));
    }

    fn allocation(&self, id: u64) -> Option<(&wgpu::Buffer, u32)> {
        let (slot, count, _) = *self.current.get(&id)?;
        self.buffers
            .get(slot)
            .map(|buffer| (buffer, count))
            .filter(|(_, count)| *count > 0)
    }

    fn trim(&mut self) {
        self.previous = std::mem::take(&mut self.current);
        self.used_slots.clear();
    }
}

fn create_vertex_buffer<T>(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kerframe-instanced-vertices"),
        size: (capacity * size_of::<T>()).max(1) as u64,
        usage: wgpu::BufferUsages::VERTEX
            | wgpu::BufferUsages::COPY_DST
            | if cfg!(test) {
                wgpu::BufferUsages::COPY_SRC
            } else {
                wgpu::BufferUsages::empty()
            },
        mapped_at_creation: false,
    })
}

/// One instanced waveform bar in clip-space coordinates `[x0, y0, x1, y1]` + straight RGBA.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct PeakInstance {
    pub rect: [f32; 4],
    pub color: [f32; 4],
}

impl PeakInstance {
    #[must_use]
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32, color: Color) -> Self {
        Self {
            rect: [x0, y0, x1, y1],
            color: [color.r, color.g, color.b, color.a],
        }
    }
}

pub(crate) const PEAKS_WGSL: &str = include_str!("../../../shaders/peaks.wgsl");

pub struct PeaksPipeline {
    pipeline: wgpu::RenderPipeline,
    slots: SlotBuffers,
}

impl std::fmt::Debug for PeaksPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PeaksPipeline")
            .field("slots", &self.slots.buffers.len())
            .finish()
    }
}

impl Pipeline for PeaksPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kerframe-peaks-shader"),
            source: wgpu::ShaderSource::Wgsl(PEAKS_WGSL.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kerframe-peaks-pipeline-layout"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kerframe-peaks-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[("SRGB_TARGET", f64::from(format.is_srgb()))],
                    ..Default::default()
                },
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<PeakInstance>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 16,
                            shader_location: 1,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        Self {
            pipeline,
            slots: SlotBuffers::new(),
        }
    }

    fn trim(&mut self) {
        self.slots.trim();
    }
}

/// Instanced bar primitive for one audio clip waveform.
#[derive(Debug)]
pub struct PeaksPrimitive {
    bars: Arc<[PeakInstance]>,
    count: u32,
    id: u64,
}

impl Clone for PeaksPrimitive {
    fn clone(&self) -> Self {
        Self {
            bars: Arc::clone(&self.bars),
            count: self.count,
            id: self.id,
        }
    }
}

impl PeaksPrimitive {
    #[must_use]
    pub fn new(bars: Vec<PeakInstance>) -> Self {
        let count = u32::try_from(bars.len()).unwrap_or(u32::MAX);
        Self {
            bars: bars.into(),
            count,
            id: next_primitive_id(),
        }
    }

    #[must_use]
    pub fn bars(&self) -> &[PeakInstance] {
        &self.bars
    }

    #[must_use]
    pub fn count(&self) -> u32 {
        self.count
    }
}

impl Primitive for PeaksPrimitive {
    type Pipeline = PeaksPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        pipeline
            .slots
            .write(device, queue, self.id, 0, &self.bars[..self.count as usize]);
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        let Some((buffer, count)) = pipeline.slots.allocation(self.id) else {
            return true;
        };
        render_pass.set_pipeline(&pipeline.pipeline);
        render_pass.set_vertex_buffer(0, buffer.slice(..));
        render_pass.draw(0..6, 0..count);
        true
    }
}

/// Encodes visible audio peaks into clip-space GPU bars, mapping source peaks through
/// `clip.source_in` and clipping bars to the viewport/clip rectangle.
#[must_use]
pub fn encode_peak_bars(
    peaks: &[AudioPeak],
    step_us: TimeUs,
    clip: &Clip,
    viewport_start_us: TimeUs,
    viewport_end_us: TimeUs,
    viewport_x: Rectangle,
    color: Color,
) -> Vec<PeakInstance> {
    if peaks.is_empty()
        || matches!(clip.time_remap, TimeRemap::FreezeFrame { .. })
        || step_us <= 0
        || clip.duration <= 0
        || viewport_end_us <= viewport_start_us
        || viewport_x.width <= 0.0
        || viewport_x.height <= 0.0
    {
        return Vec::new();
    }
    let clip_timeline_start = clip.timeline_start;
    let clip_timeline_end = clip.timeline_end();
    let visible_start = viewport_start_us.max(clip_timeline_start);
    let visible_end = viewport_end_us.min(clip_timeline_end);
    if visible_end <= visible_start {
        return Vec::new();
    }
    let raw_speed = clip.speed();
    let speed = if raw_speed.is_finite() && raw_speed > 0.0 {
        raw_speed
    } else {
        1.0
    };
    let local_to_source = |local_us: TimeUs| -> TimeUs {
        kerframe_core::scale_time_us(local_us, speed).unwrap_or(local_us)
    };
    let source_to_local = |source_offset_us: TimeUs| -> TimeUs {
        (source_offset_us as f64 / speed).round() as TimeUs
    };
    let source_visible_start = clip
        .source_in
        .saturating_add(local_to_source(visible_start - clip_timeline_start));
    let source_visible_end = clip
        .source_in
        .saturating_add(local_to_source(visible_end - clip_timeline_start));
    if source_visible_end <= 0 {
        return Vec::new();
    }
    let first = usize::try_from(source_visible_start.max(0) / step_us).unwrap_or(usize::MAX);
    let last = usize::try_from(source_visible_end.max(0).saturating_add(step_us - 1) / step_us)
        .unwrap_or(usize::MAX);
    let start = first.min(peaks.len());
    let end = last.min(peaks.len());
    if start >= end {
        return Vec::new();
    }
    let span_us = viewport_end_us - viewport_start_us;
    let viewport_x0 = f64::from(viewport_x.x);
    let viewport_y0 = f64::from(viewport_x.y);
    let width = f64::from(viewport_x.width);
    let height = f64::from(viewport_x.height);
    let center_y = viewport_y0 + height * 0.5;
    let half_height = height * 0.46;
    let mut bars = Vec::with_capacity(end - start);
    for (peak_index, peak) in peaks[start..end].iter().enumerate() {
        let peak_index = start + peak_index;
        let peak_source_start = (peak_index as i64).saturating_mul(step_us);
        let sample_start = clip_timeline_start.saturating_add(source_to_local(
            peak_source_start.saturating_sub(clip.source_in),
        ));
        let sample_end = clip_timeline_start.saturating_add(source_to_local(
            peak_source_start
                .saturating_add(step_us)
                .saturating_sub(clip.source_in),
        ));
        let bar_start = sample_start.max(visible_start);
        let bar_end = sample_end.min(visible_end);
        if bar_end <= bar_start {
            continue;
        }
        let x0 = viewport_x0 + width * (bar_start - viewport_start_us) as f64 / span_us as f64;
        let x1 = viewport_x0 + width * (bar_end - viewport_start_us) as f64 / span_us as f64;
        let mut y_top = center_y - f64::from(peak.max.clamp(-1.0, 1.0)) * half_height;
        let mut y_bottom = center_y - f64::from(peak.min.clamp(-1.0, 1.0)) * half_height;
        let min_height = 1.0_f64.min(height);
        if y_bottom - y_top < min_height {
            let middle = (y_top + y_bottom) * 0.5;
            y_top = middle - min_height * 0.5;
            y_bottom = middle + min_height * 0.5;
        }
        y_top = y_top.clamp(viewport_y0, viewport_y0 + height);
        y_bottom = y_bottom.clamp(viewport_y0, viewport_y0 + height);
        let (clip_x0, clip_x1) = (
            ((x0 - viewport_x0) / width * 2.0 - 1.0) as f32,
            ((x1 - viewport_x0) / width * 2.0 - 1.0) as f32,
        );
        let (clip_y_top, clip_y_bottom) = (
            (1.0 - (y_top - viewport_y0) / height * 2.0) as f32,
            (1.0 - (y_bottom - viewport_y0) / height * 2.0) as f32,
        );
        bars.push(PeakInstance::new(
            clip_x0,
            clip_y_top,
            clip_x1,
            clip_y_bottom,
            color,
        ));
    }
    bars
}

/// Maximum bars emitted per clip; the desired `.peaks` mip level keeps real clips below this.
const MAX_PEAK_BARS_PER_CLIP: usize = 8192;

/// Encodes raw `i16` `.peaks` mip blocks into GPU bars mapped from source time through
/// `clip.source_in` and `clip.time_remap` into the clip's content rectangle and the canvas bounds.
#[must_use]
pub fn encode_peak_bars_i16(
    blocks: &[PeakBlock],
    block_span_us: TimeUs,
    clip: &Clip,
    viewport_start_us: TimeUs,
    viewport_end_us: TimeUs,
    canvas_width: f32,
    canvas_height: f32,
    content_rect: Rectangle,
    color: Color,
) -> Vec<PeakInstance> {
    if blocks.is_empty()
        || matches!(clip.time_remap, TimeRemap::FreezeFrame { .. })
        || block_span_us <= 0
        || clip.duration <= 0
        || viewport_end_us <= viewport_start_us
        || !canvas_width.is_finite()
        || !canvas_height.is_finite()
        || canvas_width <= 0.0
        || canvas_height <= 0.0
        || !content_rect.x.is_finite()
        || !content_rect.y.is_finite()
        || !content_rect.width.is_finite()
        || !content_rect.height.is_finite()
        || content_rect.width <= 0.0
        || content_rect.height <= 0.0
    {
        return Vec::new();
    }
    let clip_start = clip.timeline_start;
    let clip_end = clip.timeline_end();
    let visible_start = viewport_start_us.max(clip_start);
    let visible_end = viewport_end_us.min(clip_end);
    if visible_end <= visible_start {
        return Vec::new();
    }
    let raw_speed = clip.speed();
    let speed = if raw_speed.is_finite() && raw_speed > 0.0 {
        raw_speed
    } else {
        1.0
    };
    let source_start = clip
        .source_in
        .saturating_add(
            kerframe_core::scale_time_us(visible_start - clip_start, speed).unwrap_or(0),
        )
        .max(0);
    let source_end = clip
        .source_in
        .saturating_add(kerframe_core::scale_time_us(visible_end - clip_start, speed).unwrap_or(0))
        .max(0);
    if source_end <= source_start {
        return Vec::new();
    }
    let first = usize::try_from(source_start / block_span_us).unwrap_or(usize::MAX);
    let last = usize::try_from(
        source_end
            .saturating_add(block_span_us - 1)
            .div_euclid(block_span_us),
    )
    .unwrap_or(usize::MAX);
    let start = first.min(blocks.len());
    let end = last.min(blocks.len());
    if start >= end || end - start > MAX_PEAK_BARS_PER_CLIP {
        return Vec::new();
    }
    let clip_visible_span = (visible_end - visible_start) as f64;
    let width = f64::from(content_rect.width);
    let x_origin = f64::from(content_rect.x);
    let y_origin = f64::from(content_rect.y);
    let height = f64::from(content_rect.height);
    let center_y = y_origin + height * 0.5;
    let half_height = height * 0.46;
    let min_height = 1.0_f64.min(height);
    let canvas_w = f64::from(canvas_width);
    let canvas_h = f64::from(canvas_height);
    let mut bars = Vec::with_capacity(end - start);
    for (offset, block) in blocks[start..end].iter().enumerate() {
        let block_index = start + offset;
        let block_source_start = (block_index as i64).saturating_mul(block_span_us);
        let block_source_end = block_source_start.saturating_add(block_span_us);
        let local_to_timeline =
            |source_offset: TimeUs| -> TimeUs { (source_offset as f64 / speed).round() as TimeUs };
        let timeline_start = clip_start.saturating_add(local_to_timeline(
            block_source_start.saturating_sub(clip.source_in),
        ));
        let timeline_end = clip_start.saturating_add(local_to_timeline(
            block_source_end.saturating_sub(clip.source_in),
        ));
        let bar_start = timeline_start.max(visible_start);
        let bar_end = timeline_end.min(visible_end);
        if bar_end <= bar_start {
            continue;
        }
        let x0 = x_origin + width * (bar_start - visible_start) as f64 / clip_visible_span;
        let x1 = x_origin + width * (bar_end - visible_start) as f64 / clip_visible_span;
        let min_value = f32::from(block.min) / 32767.0;
        let max_value = f32::from(block.max) / 32767.0;
        let mut y_top = center_y - f64::from(max_value.clamp(-1.0, 1.0)) * half_height;
        let mut y_bottom = center_y - f64::from(min_value.clamp(-1.0, 1.0)) * half_height;
        if y_bottom - y_top < min_height {
            let middle = (y_top + y_bottom) * 0.5;
            y_top = middle - min_height * 0.5;
            y_bottom = middle + min_height * 0.5;
        }
        y_top = y_top.clamp(y_origin, y_origin + height);
        y_bottom = y_bottom.clamp(y_origin, y_origin + height);
        let clip_x0 = (x0 / canvas_w * 2.0 - 1.0) as f32;
        let clip_x1 = (x1 / canvas_w * 2.0 - 1.0) as f32;
        let clip_y_top = (1.0 - y_top / canvas_h * 2.0) as f32;
        let clip_y_bottom = (1.0 - y_bottom / canvas_h * 2.0) as f32;
        bars.push(PeakInstance::new(
            clip_x0,
            clip_y_top,
            clip_x1,
            clip_y_bottom,
            color,
        ));
    }
    bars
}

/// Fixed 2048×2048 tile atlas metadata for I-frame filmstrip thumbnails.
pub const ATLAS_SIZE: u32 = 2048;
pub const ATLAS_TILE_WIDTH: u32 = 160;
pub const ATLAS_TILE_HEIGHT: u32 = 90;
pub const ATLAS_TILE_BYTES: usize = ATLAS_TILE_WIDTH as usize * ATLAS_TILE_HEIGHT as usize * 4;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TileKey {
    pub asset_fingerprint: u64,
    pub stream_index: u32,
    pub pts_us: TimeUs,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AtlasTile {
    pub slot: usize,
    pub x: u32,
    pub y: u32,
    pub generation: u64,
}

#[derive(Debug)]
struct Slot {
    key: Option<TileKey>,
    last_used: u64,
    generation: u64,
}

/// LRU metadata over a `2048×2048` Rgba8UnormSrgb UI-device texture with `160×90` tiles.
#[derive(Debug)]
pub struct ThumbnailAtlas {
    slots: Vec<Slot>,
    lookup: BTreeMap<TileKey, usize>,
    clock: u64,
    next_generation: u64,
}

impl Default for ThumbnailAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbnailAtlas {
    #[must_use]
    pub fn new() -> Self {
        let columns = ATLAS_SIZE / ATLAS_TILE_WIDTH;
        let rows = ATLAS_SIZE / ATLAS_TILE_HEIGHT;
        Self::with_capacity((columns * rows) as usize)
    }

    /// Creates an atlas that uses only the first `capacity` slots of the shared 2048×2048 texture.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let max_capacity =
            ((ATLAS_SIZE / ATLAS_TILE_WIDTH) * (ATLAS_SIZE / ATLAS_TILE_HEIGHT)) as usize;
        let capacity = capacity.clamp(1, max_capacity.max(1));
        Self {
            slots: (0..capacity)
                .map(|_| Slot {
                    key: None,
                    last_used: 0,
                    generation: 0,
                })
                .collect(),
            lookup: BTreeMap::new(),
            clock: 0,
            next_generation: 0,
        }
    }

    #[must_use]
    pub const fn columns() -> u32 {
        ATLAS_SIZE / ATLAS_TILE_WIDTH
    }

    #[must_use]
    pub const fn rows() -> u32 {
        ATLAS_SIZE / ATLAS_TILE_HEIGHT
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.lookup.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lookup.is_empty()
    }

    /// Returns an existing tile or evicts the least recently used slot for `key`.
    /// `generation` changes only when a slot receives new tile content.
    pub fn allocate(&mut self, key: TileKey) -> AtlasTile {
        self.clock = self.clock.saturating_add(1);
        if let Some(&slot) = self.lookup.get(&key) {
            self.slots[slot].last_used = self.clock;
            return Self::tile(slot, self.slots[slot].generation);
        }
        let slot = self
            .slots
            .iter()
            .enumerate()
            .find(|(_, slot)| slot.key.is_none())
            .map(|(index, _)| index)
            .unwrap_or_else(|| {
                self.slots
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, slot)| slot.last_used)
                    .map(|(index, _)| index)
                    .unwrap_or(0)
            });
        if let Some(old) = self.slots[slot].key.take() {
            self.lookup.remove(&old);
        }
        self.next_generation = self.next_generation.saturating_add(1);
        self.slots[slot].key = Some(key.clone());
        self.slots[slot].last_used = self.clock;
        self.slots[slot].generation = self.next_generation;
        self.lookup.insert(key, slot);
        Self::tile(slot, self.slots[slot].generation)
    }

    /// Returns whether `key` is currently resident without changing LRU order.
    #[must_use]
    pub fn contains(&self, key: &TileKey) -> bool {
        self.lookup.contains_key(key)
    }

    /// Looks up an existing tile and marks it recently used without allocating a new slot.
    pub fn get(&mut self, key: &TileKey) -> Option<AtlasTile> {
        let slot = *self.lookup.get(key)?;
        self.clock = self.clock.saturating_add(1);
        self.slots[slot].last_used = self.clock;
        Some(Self::tile(slot, self.slots[slot].generation))
    }

    /// Evicts all tiles while keeping slot generations monotonic across project switches.
    /// Returns the new generation floor that exceeds every previously handed out generation.
    pub fn clear(&mut self) -> u64 {
        for slot in &mut self.slots {
            slot.key = None;
            slot.last_used = 0;
            slot.generation = 0;
        }
        self.lookup.clear();
        self.clock = 0;
        self.next_generation = self.next_generation.saturating_add(1);
        self.next_generation
    }

    fn tile(slot: usize, generation: u64) -> AtlasTile {
        let columns = Self::columns();
        let column = slot as u32 % columns;
        let row = slot as u32 / columns;
        AtlasTile {
            slot,
            x: column * ATLAS_TILE_WIDTH,
            y: row * ATLAS_TILE_HEIGHT,
            generation,
        }
    }

    /// Pixels of the atlas texture as `(width, height, rgba8_len)`.
    #[must_use]
    pub const fn texture_descriptor() -> (u32, u32, usize) {
        (
            ATLAS_SIZE,
            ATLAS_SIZE,
            (ATLAS_SIZE as usize) * (ATLAS_SIZE as usize) * 4,
        )
    }
}

/// One `160×90` RGBA8 tile with the monotonic content generation of its atlas slot.
#[derive(Clone, Debug)]
pub struct FilmstripTileUpdate {
    pub x: u32,
    pub y: u32,
    pub generation: u64,
    pub rgba: Arc<[u8]>,
}

impl FilmstripTileUpdate {
    #[must_use]
    pub fn new(x: u32, y: u32, generation: u64, rgba: Arc<[u8]>) -> Self {
        Self {
            x,
            y,
            generation,
            rgba,
        }
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.rgba.len() == ATLAS_TILE_BYTES
            && self.x.is_multiple_of(ATLAS_TILE_WIDTH)
            && self.y.is_multiple_of(ATLAS_TILE_HEIGHT)
    }
}

/// Snapshot of live filmstrip atlas tiles for one UI frame.
///
/// `tiles` carries all currently cached tiles with per-tile slot generations. The pipeline
/// uploads every tile newer than its applied generation, so a skipped UI frame cannot strand
/// a dirty tile, and a stale primitive cannot overwrite newer GPU tiles.
#[derive(Clone, Debug)]
pub struct FilmstripAtlas {
    pub generation: u64,
    pub tiles: Arc<[FilmstripTileUpdate]>,
    upload_ack: Option<Arc<AtomicU64>>,
}

impl FilmstripAtlas {
    #[must_use]
    pub fn new(generation: u64, tiles: impl Into<Arc<[FilmstripTileUpdate]>>) -> Self {
        Self {
            generation,
            tiles: tiles.into(),
            upload_ack: None,
        }
    }

    #[must_use]
    pub fn with_ack(mut self, ack: Arc<AtomicU64>) -> Self {
        self.upload_ack = Some(ack);
        self
    }

    #[must_use]
    pub fn should_publish_to(&self, uploaded_generation: u64) -> bool {
        self.generation > uploaded_generation
    }

    pub fn tiles_after(
        &self,
        uploaded_generation: u64,
    ) -> impl Iterator<Item = &FilmstripTileUpdate> + '_ {
        self.tiles
            .iter()
            .filter(move |tile| tile.generation > uploaded_generation)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct FilmstripInstance {
    pub rect: [f32; 4],
    pub uv: [f32; 4],
}

impl FilmstripInstance {
    #[must_use]
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32, uv: [f32; 4]) -> Self {
        Self {
            rect: [x0, y0, x1, y1],
            uv,
        }
    }
}

pub(crate) const FILMSTRIP_WGSL: &str = include_str!("../../../shaders/filmstrip.wgsl");

pub struct FilmstripPipeline<const ATLAS: u8 = 0> {
    pipeline: wgpu::RenderPipeline,
    slots: SlotBuffers,
    atlas_texture: wgpu::Texture,
    atlas_generation: u64,
    bind_group: wgpu::BindGroup,
}

impl<const ATLAS: u8> std::fmt::Debug for FilmstripPipeline<ATLAS> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FilmstripPipeline")
            .field("slots", &self.slots.buffers.len())
            .field("atlas_generation", &self.atlas_generation)
            .finish()
    }
}

impl<const ATLAS: u8> Pipeline for FilmstripPipeline<ATLAS> {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kerframe-filmstrip-shader"),
            source: wgpu::ShaderSource::Wgsl(FILMSTRIP_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kerframe-filmstrip-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kerframe-filmstrip-pipeline-layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kerframe-filmstrip-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<FilmstripInstance>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 16,
                            shader_location: 1,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(if format.is_srgb() {
                    "fs_main"
                } else {
                    "fs_main_encode"
                }),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-filmstrip-atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kerframe-filmstrip-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kerframe-filmstrip-bind-group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Self {
            pipeline,
            slots: SlotBuffers::new(),
            atlas_texture,
            atlas_generation: 0,
            bind_group,
        }
    }

    fn trim(&mut self) {
        self.slots.trim();
    }
}

/// Instanced filmstrip primitive sampling tiles from the UI-device `ThumbnailAtlas`.
#[derive(Debug)]
pub struct FilmstripPrimitive {
    tiles: Arc<[FilmstripInstance]>,
    atlas: Option<FilmstripAtlas>,
    count: u32,
    id: u64,
}

impl Clone for FilmstripPrimitive {
    fn clone(&self) -> Self {
        Self {
            tiles: Arc::clone(&self.tiles),
            atlas: self.atlas.clone(),
            count: self.count,
            id: self.id,
        }
    }
}

impl FilmstripPrimitive {
    #[must_use]
    pub fn new(tiles: Vec<FilmstripInstance>, atlas: Option<FilmstripAtlas>) -> Self {
        let count = u32::try_from(tiles.len()).unwrap_or(u32::MAX);
        Self {
            tiles: tiles.into(),
            atlas,
            count,
            id: next_primitive_id(),
        }
    }

    #[must_use]
    pub fn tiles(&self) -> &[FilmstripInstance] {
        &self.tiles
    }
}

impl Primitive for FilmstripPrimitive {
    type Pipeline = FilmstripPipeline<0>;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        prepare_filmstrip(
            &self.atlas,
            &self.tiles,
            self.count,
            self.id,
            0,
            pipeline,
            device,
            queue,
            bounds,
            viewport,
        );
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        draw_filmstrip(self.id, pipeline, render_pass)
    }
}

/// Browser-owned filmstrip primitive backed by its own GPU atlas texture and instance buffers.
#[derive(Debug)]
pub struct BrowserFilmstripPrimitive {
    tiles: Arc<[FilmstripInstance]>,
    atlas: Option<FilmstripAtlas>,
    count: u32,
    id: u64,
    revision: u64,
}

impl Clone for BrowserFilmstripPrimitive {
    fn clone(&self) -> Self {
        Self {
            tiles: Arc::clone(&self.tiles),
            atlas: self.atlas.clone(),
            count: self.count,
            id: self.id,
            revision: self.revision,
        }
    }
}

impl BrowserFilmstripPrimitive {
    pub(crate) fn replace_contents(&mut self, mut next: Self) {
        next.id = self.id;
        next.revision = self.revision.wrapping_add(1);
        *self = next;
    }
    #[cfg(test)]
    pub(crate) fn slot_id(&self) -> u64 {
        self.id
    }
    #[cfg(test)]
    pub(crate) fn revision_for_test(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn new(tiles: Vec<FilmstripInstance>, atlas: Option<FilmstripAtlas>) -> Self {
        let count = u32::try_from(tiles.len()).unwrap_or(u32::MAX);
        Self {
            tiles: tiles.into(),
            atlas,
            count,
            id: next_primitive_id(),
            revision: 0,
        }
    }

    #[must_use]
    pub fn tiles(&self) -> &[FilmstripInstance] {
        &self.tiles
    }
}

impl Primitive for BrowserFilmstripPrimitive {
    type Pipeline = FilmstripPipeline<1>;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        prepare_filmstrip(
            &self.atlas,
            &self.tiles,
            self.count,
            self.id,
            self.revision,
            pipeline,
            device,
            queue,
            bounds,
            viewport,
        );
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        draw_filmstrip(self.id, pipeline, render_pass)
    }
}

fn prepare_filmstrip<const ATLAS: u8>(
    atlas: &Option<FilmstripAtlas>,
    tiles: &Arc<[FilmstripInstance]>,
    count: u32,
    id: u64,
    revision: u64,
    pipeline: &mut FilmstripPipeline<ATLAS>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    _bounds: &Rectangle,
    _viewport: &Viewport,
) {
    if let Some(atlas) = atlas
        && atlas.should_publish_to(pipeline.atlas_generation)
    {
        for tile in atlas.tiles_after(pipeline.atlas_generation) {
            if !tile.is_valid()
                || tile.x > ATLAS_SIZE - ATLAS_TILE_WIDTH
                || tile.y > ATLAS_SIZE - ATLAS_TILE_HEIGHT
            {
                continue;
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &pipeline.atlas_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: tile.x,
                        y: tile.y,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                &tile.rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(ATLAS_TILE_WIDTH * 4),
                    rows_per_image: Some(ATLAS_TILE_HEIGHT),
                },
                wgpu::Extent3d {
                    width: ATLAS_TILE_WIDTH,
                    height: ATLAS_TILE_HEIGHT,
                    depth_or_array_layers: 1,
                },
            );
        }
        pipeline.atlas_generation = atlas.generation;
        if let Some(ack) = &atlas.upload_ack {
            ack.store(atlas.generation, Ordering::Release);
        }
    }
    pipeline
        .slots
        .write(device, queue, id, revision, &tiles[..count as usize]);
}

fn draw_filmstrip<const ATLAS: u8>(
    id: u64,
    pipeline: &FilmstripPipeline<ATLAS>,
    render_pass: &mut wgpu::RenderPass<'_>,
) -> bool {
    let Some((buffer, count)) = pipeline.slots.allocation(id) else {
        return true;
    };
    render_pass.set_pipeline(&pipeline.pipeline);
    render_pass.set_bind_group(0, &pipeline.bind_group, &[]);
    render_pass.set_vertex_buffer(0, buffer.slice(..));
    render_pass.draw(0..6, 0..count);
    true
}

/// Encodes visible atlas tiles as GPU instances clipped to the viewport.
#[must_use]
pub fn encode_filmstrip_tiles(
    tile_slots: &[(TimeUs, AtlasTile)],
    viewport_start_us: TimeUs,
    viewport_end_us: TimeUs,
    viewport_width: f32,
) -> Vec<FilmstripInstance> {
    if viewport_end_us <= viewport_start_us || viewport_width <= 0.0 {
        return Vec::new();
    }
    let span_us = (viewport_end_us - viewport_start_us) as f64;
    let width_px = f64::from(viewport_width);
    let tile_duration_us = (span_us * 0.08).max(1.0);
    let mut out = Vec::new();
    for &(pts_us, tile) in tile_slots {
        let start = pts_us as f64;
        let end = start + tile_duration_us;
        if end <= viewport_start_us as f64 || start >= viewport_end_us as f64 {
            continue;
        }
        let visible_start = start.max(viewport_start_us as f64);
        let visible_end = end.min(viewport_end_us as f64);
        if visible_end <= visible_start {
            continue;
        }
        let x0 = (visible_start - viewport_start_us as f64) / span_us * width_px;
        let x1 = (visible_end - viewport_start_us as f64) / span_us * width_px;
        let frac0 = ((visible_start - start) / tile_duration_us) as f32;
        let frac1 = ((visible_end - start) / tile_duration_us) as f32;
        let clip_x0 = (x0 / width_px * 2.0 - 1.0) as f32;
        let clip_x1 = (x1 / width_px * 2.0 - 1.0) as f32;
        if clip_x1 <= clip_x0 {
            continue;
        }
        let u0 = (tile.x as f32 + frac0 * ATLAS_TILE_WIDTH as f32) / ATLAS_SIZE as f32;
        let u1 = (tile.x as f32 + frac1 * ATLAS_TILE_WIDTH as f32) / ATLAS_SIZE as f32;
        let v0 = tile.y as f32 / ATLAS_SIZE as f32;
        let v1 = (tile.y + ATLAS_TILE_HEIGHT) as f32 / ATLAS_SIZE as f32;
        // Top NDC is +y and texture v=0 is the top row, so both axes run top-to-bottom.
        out.push(FilmstripInstance::new(
            clip_x0,
            0.9,
            clip_x1,
            -0.9,
            [u0, v0, u1, v1],
        ));
    }
    out
}

/// Encodes visible filmstrip tiles for one clip into canvas-local NDC instances clipped to
/// the clip's visible timeline span and the clip's content rectangle.
#[must_use]
pub fn encode_filmstrip_slots(
    slots: &[(TimeUs, TimeUs, AtlasTile)],
    clip_visible_start_us: TimeUs,
    clip_visible_end_us: TimeUs,
    canvas_width: f32,
    canvas_height: f32,
    content_rect: Rectangle,
) -> Vec<FilmstripInstance> {
    if slots.is_empty()
        || clip_visible_end_us <= clip_visible_start_us
        || !canvas_width.is_finite()
        || !canvas_height.is_finite()
        || canvas_width <= 0.0
        || canvas_height <= 0.0
        || !content_rect.x.is_finite()
        || !content_rect.y.is_finite()
        || !content_rect.width.is_finite()
        || !content_rect.height.is_finite()
        || content_rect.width <= 0.0
        || content_rect.height <= 0.0
    {
        return Vec::new();
    }
    let clip_span = (clip_visible_end_us - clip_visible_start_us) as f64;
    let x_origin = f64::from(content_rect.x);
    let y_origin = f64::from(content_rect.y);
    let width = f64::from(content_rect.width);
    let height = f64::from(content_rect.height);
    let canvas_w = f64::from(canvas_width);
    let canvas_h = f64::from(canvas_height);
    let y0 = (1.0 - y_origin / canvas_h * 2.0) as f32;
    let y1 = (1.0 - (y_origin + height) / canvas_h * 2.0) as f32;
    let mut out = Vec::with_capacity(slots.len());
    for &(slot_start_us, slot_end_us, tile) in slots {
        if slot_end_us <= slot_start_us
            || slot_end_us <= clip_visible_start_us
            || slot_start_us >= clip_visible_end_us
        {
            continue;
        }
        let visible_start = slot_start_us.max(clip_visible_start_us);
        let visible_end = slot_end_us.min(clip_visible_end_us);
        if visible_end <= visible_start {
            continue;
        }
        let x0 = x_origin + width * (visible_start - clip_visible_start_us) as f64 / clip_span;
        let x1 = x_origin + width * (visible_end - clip_visible_start_us) as f64 / clip_span;
        let clip_x0 = (x0 / canvas_w * 2.0 - 1.0) as f32;
        let clip_x1 = (x1 / canvas_w * 2.0 - 1.0) as f32;
        if clip_x1 <= clip_x0 {
            continue;
        }
        let slot_span = (slot_end_us - slot_start_us) as f64;
        let frac0 = ((visible_start - slot_start_us) as f64 / slot_span) as f32;
        let frac1 = ((visible_end - slot_start_us) as f64 / slot_span) as f32;
        let u0 = (tile.x as f32 + frac0 * ATLAS_TILE_WIDTH as f32) / ATLAS_SIZE as f32;
        let u1 = (tile.x as f32 + frac1 * ATLAS_TILE_WIDTH as f32) / ATLAS_SIZE as f32;
        let v0 = tile.y as f32 / ATLAS_SIZE as f32;
        let v1 = (tile.y + ATLAS_TILE_HEIGHT) as f32 / ATLAS_SIZE as f32;
        out.push(FilmstripInstance::new(
            clip_x0,
            y0,
            clip_x1,
            y1,
            [u0, v0, u1, v1],
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        ATLAS_TILE_BYTES, ATLAS_TILE_HEIGHT, ATLAS_TILE_WIDTH, AtlasTile, FilmstripAtlas,
        FilmstripPrimitive, FilmstripTileUpdate, PeaksPrimitive, ThumbnailAtlas, TileKey,
        encode_filmstrip_slots, encode_filmstrip_tiles, encode_peak_bars, encode_peak_bars_i16,
    };
    use iced::Color;
    use iced::Rectangle;
    use kerframe_core::{AssetId, AudioPeak, Clip, ClipId, TimeRemap};
    use kerframe_media::PeakBlock;

    #[test]
    fn peak_bars_cull_to_viewport_and_stay_inside_non_zero_bounds() {
        let peaks = vec![
            AudioPeak {
                min: -0.5,
                max: 0.5
            };
            100
        ];
        let clip = Clip::new_media(
            ClipId::from("clip"),
            AssetId::from("asset"),
            0,
            0,
            1_000_000,
        );
        let bars = encode_peak_bars(
            &peaks,
            10_000,
            &clip,
            200_000,
            400_000,
            Rectangle {
                x: 100.0,
                y: 40.0,
                width: 400.0,
                height: 100.0,
            },
            Color::WHITE,
        );
        assert_eq!(bars.len(), 20);
        assert!(
            bars.iter()
                .all(|bar| bar.rect[0] >= -1.0 && bar.rect[2] <= 1.0)
        );
        assert!(
            bars.iter()
                .all(|bar| bar.rect[1] >= -1.0 && bar.rect[3] <= 1.0)
        );
        assert!(PeaksPrimitive::new(bars).count() > 0);
    }

    #[test]
    fn peak_bars_respect_source_in_and_keep_silence_visible() {
        let peaks = vec![
            AudioPeak {
                min: -0.2,
                max: 0.2
            };
            30
        ];
        let clip = Clip::new_media(
            ClipId::from("clip"),
            AssetId::from("asset"),
            500_000,
            100_000,
            100_000,
        );
        let bars = encode_peak_bars(
            &peaks,
            10_000,
            &clip,
            500_000,
            600_000,
            Rectangle {
                x: 0.0,
                y: 0.0,
                width: 500.0,
                height: 100.0,
            },
            Color::WHITE,
        );
        assert_eq!(bars.len(), 10);
        assert!((bars[0].rect[0] + 1.0).abs() < 1e-4);
        assert!((bars[9].rect[2] - 1.0).abs() < 1e-4);

        let silence = vec![AudioPeak { min: 0.0, max: 0.0 }; 5];
        let silent_clip =
            Clip::new_media(ClipId::from("silent"), AssetId::from("asset"), 0, 0, 50_000);
        let silent_bars = encode_peak_bars(
            &silence,
            10_000,
            &silent_clip,
            0,
            50_000,
            Rectangle {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 40.0,
            },
            Color::WHITE,
        );
        assert_eq!(silent_bars.len(), 5);
        assert!(
            silent_bars
                .iter()
                .all(|bar| (bar.rect[1] - bar.rect[3]).abs() > 0.0)
        );
    }

    #[test]
    fn freeze_frame_clips_render_no_waveform_bars() {
        let peaks = vec![
            AudioPeak {
                min: -0.5,
                max: 0.5,
            };
            20
        ];
        let mut clip = Clip::new_media(
            ClipId::from("frozen"),
            AssetId::from("asset"),
            0,
            0,
            1_000_000,
        );
        clip.time_remap = TimeRemap::FreezeFrame {
            source_time_us: 100_000,
        };
        let bars = encode_peak_bars(
            &peaks,
            10_000,
            &clip,
            0,
            1_000_000,
            Rectangle {
                x: 0.0,
                y: 0.0,
                width: 500.0,
                height: 100.0,
            },
            Color::WHITE,
        );
        assert!(bars.is_empty());
        let blocks = vec![PeakBlock::new(-1000, 1000)];
        let bars = encode_peak_bars_i16(
            &blocks,
            10_000,
            &clip,
            0,
            1_000_000,
            800.0,
            300.0,
            Rectangle {
                x: 0.0,
                y: 0.0,
                width: 400.0,
                height: 100.0,
            },
            Color::WHITE,
        );
        assert!(bars.is_empty());
    }

    #[test]
    fn peak_bars_compress_source_timeline_for_sped_up_clips() {
        let peaks = vec![
            AudioPeak {
                min: -0.3,
                max: 0.3
            };
            100
        ];
        let mut clip = Clip::new_media(ClipId::from("clip"), AssetId::from("asset"), 0, 0, 500_000);
        clip.time_remap = TimeRemap::Constant {
            speed: 2.0,
            reverse: false,
        };
        let bars = encode_peak_bars(
            &peaks,
            10_000,
            &clip,
            0,
            500_000,
            Rectangle {
                x: 0.0,
                y: 0.0,
                width: 500.0,
                height: 100.0,
            },
            Color::WHITE,
        );
        assert_eq!(bars.len(), 100);
        assert!((bars[0].rect[0] + 1.0).abs() < 1e-4);
        assert!((bars[99].rect[2] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn thumbnail_atlas_evicts_lru_and_keeps_generation_on_hit() {
        let mut atlas = ThumbnailAtlas::new();
        assert_eq!(super::ATLAS_SIZE, 2048);
        assert_eq!(
            ThumbnailAtlas::texture_descriptor(),
            (2048, 2048, 16_777_216)
        );
        assert_eq!(ATLAS_TILE_WIDTH, 160);
        assert_eq!(ATLAS_TILE_HEIGHT, 90);
        assert_eq!(ATLAS_TILE_BYTES, 57_600);
        let capacity = atlas.capacity();
        assert_eq!(
            ThumbnailAtlas::columns() * ThumbnailAtlas::rows(),
            capacity as u32
        );
        let mut first = None;
        let mut third = None;
        for index in 0..capacity {
            let tile = atlas.allocate(TileKey {
                asset_fingerprint: 7,
                stream_index: 0,
                pts_us: index as i64,
            });
            if index == 0 {
                first = Some(tile);
            }
            if index == 2 {
                third = Some(tile);
            }
        }
        assert_eq!(atlas.len(), capacity);
        let Some(first) = first else {
            return;
        };
        let Some(third) = third else {
            return;
        };
        let first_key = TileKey {
            asset_fingerprint: 7,
            stream_index: 0,
            pts_us: 0,
        };
        let hit = atlas.allocate(first_key);
        assert_eq!(hit.generation, first.generation);
        let reused = atlas.allocate(TileKey {
            asset_fingerprint: 7,
            stream_index: 0,
            pts_us: 1,
        });
        assert_eq!(reused.generation, hit.generation.saturating_add(1));
        let evicted = atlas.allocate(TileKey {
            asset_fingerprint: 7,
            stream_index: 0,
            pts_us: 10_000,
        });
        assert_eq!(evicted.slot, third.slot);
        assert_ne!(evicted.generation, third.generation);
        assert_eq!(atlas.len(), capacity);
    }

    #[test]
    fn filmstrip_tiles_clip_left_edge_and_map_dirty_tile_uploads() {
        let tiles = vec![
            (
                950_000,
                AtlasTile {
                    slot: 0,
                    x: 0,
                    y: 0,
                    generation: 1,
                },
            ),
            (
                1_000_000,
                AtlasTile {
                    slot: 1,
                    x: ATLAS_TILE_WIDTH,
                    y: ATLAS_TILE_HEIGHT,
                    generation: 1,
                },
            ),
        ];
        let instances = encode_filmstrip_tiles(&tiles, 1_000_000, 2_000_000, 1_000.0);
        assert_eq!(instances.len(), 2);
        assert!(
            instances
                .iter()
                .all(|tile| tile.rect[0] >= -1.0 && tile.rect[2] <= 1.0)
        );
        assert!(
            instances[0].uv[0] > 0.0,
            "left-clipped tile crops its atlas UV"
        );
        assert_eq!(instances[0].rect[1], 0.9);
        assert_eq!(instances[0].rect[3], -0.9);
        assert!(instances[0].uv[1] < instances[0].uv[3]);
        assert!(
            FilmstripTileUpdate::new(
                0,
                0,
                1,
                std::sync::Arc::from(vec![0u8; ATLAS_TILE_BYTES].into_boxed_slice())
            )
            .is_valid()
        );
        let atlas = FilmstripAtlas::new(
            1,
            vec![FilmstripTileUpdate::new(
                0,
                0,
                1,
                std::sync::Arc::from(vec![0u8; ATLAS_TILE_BYTES].into_boxed_slice()),
            )],
        );
        let primitive = FilmstripPrimitive::new(instances, Some(atlas));
        assert_eq!(primitive.tiles().len(), 2);
    }

    #[test]
    fn filmstrip_atlas_generation_filters_skipped_frames_and_rejects_stale_primitive() {
        let tile_a = FilmstripTileUpdate::new(
            0,
            0,
            1,
            std::sync::Arc::from(vec![1u8; ATLAS_TILE_BYTES].into_boxed_slice()),
        );
        let tile_b = FilmstripTileUpdate::new(
            ATLAS_TILE_WIDTH,
            0,
            2,
            std::sync::Arc::from(vec![2u8; ATLAS_TILE_BYTES].into_boxed_slice()),
        );
        let frame_one = FilmstripAtlas::new(1, vec![tile_a.clone()]);
        let frame_two = FilmstripAtlas::new(2, vec![tile_a, tile_b]);

        // Pipeline missed generation 1; generation 2 snapshot still carries tile A (gen 1).
        assert!(frame_two.should_publish_to(0));
        let generations: Vec<u64> = frame_two
            .tiles_after(0)
            .map(|tile| tile.generation)
            .collect();
        assert_eq!(generations, vec![1, 2]);

        // Stale primitive with generation 1 must not overwrite applied generation 2.
        assert!(!frame_one.should_publish_to(2));
        assert_eq!(frame_one.tiles_after(2).count(), 0);
        assert_eq!(frame_two.tiles_after(1).count(), 1);
    }

    #[test]
    fn i16_peak_encoder_maps_source_in_speed_scale_pan_and_clips_to_canvas() {
        let blocks: Vec<PeakBlock> = (0..120)
            .map(|index| PeakBlock::new(-(index % 7) * 1000, (index % 5 + 1) * 4000))
            .collect();
        let mut clip = Clip::new_media(
            ClipId::from("audio"),
            AssetId::from("asset"),
            1_000_000,
            100_000,
            500_000,
        );
        clip.time_remap = TimeRemap::Constant {
            speed: 2.0,
            reverse: false,
        };
        let content_rect = Rectangle {
            x: 40.0,
            y: 20.0,
            width: 400.0,
            height: 100.0,
        };
        let bars = encode_peak_bars_i16(
            &blocks,
            10_000,
            &clip,
            1_000_000,
            1_500_000,
            800.0,
            300.0,
            content_rect,
            Color::WHITE,
        );
        assert_eq!(bars.len(), 100, "500ms at 2x covers 1s of 10ms blocks");
        let x_min = 40.0 / 800.0 * 2.0 - 1.0 - 1e-4;
        let x_max = 440.0 / 800.0 * 2.0 - 1.0 + 1e-4;
        let y_top = 1.0 - 20.0 / 300.0 * 2.0 + 1e-4;
        let y_bottom = 1.0 - 120.0 / 300.0 * 2.0 - 1e-4;
        assert!(bars.iter().all(|bar| bar.rect[0] >= x_min
            && bar.rect[2] <= x_max
            && bar.rect[3] >= y_bottom
            && bar.rect[1] <= y_top));
        assert!(
            bars.iter()
                .all(|bar| bar.rect[2] > bar.rect[0] && bar.rect[1] > bar.rect[3])
        );
        // Panning a narrower viewport keeps only bars in the visible time slice.
        let panned = encode_peak_bars_i16(
            &blocks,
            10_000,
            &clip,
            1_200_000,
            1_300_000,
            800.0,
            300.0,
            content_rect,
            Color::WHITE,
        );
        assert_eq!(panned.len(), 20);
        assert!(
            panned
                .iter()
                .all(|bar| bar.rect[0] >= x_min && bar.rect[2] <= x_max)
        );
        // Clip shorter than viewport clips bars at its own end and keeps silence visible.
        let silent = vec![PeakBlock::new(0, 0); 50];
        let short = Clip::new_media(
            ClipId::from("short"),
            AssetId::from("asset"),
            1_100_000,
            0,
            100_000,
        );
        let short_bars = encode_peak_bars_i16(
            &silent,
            10_000,
            &short,
            1_000_000,
            1_500_000,
            800.0,
            300.0,
            Rectangle {
                x: 120.0,
                y: 20.0,
                width: 80.0,
                height: 100.0,
            },
            Color::WHITE,
        );
        assert_eq!(short_bars.len(), 10);
        assert!(
            short_bars
                .iter()
                .all(|bar| (bar.rect[1] - bar.rect[3]).abs() > 0.0)
        );
    }

    #[test]
    fn filmstrip_slots_clip_uv_and_map_content_rect_with_ui_scale() {
        let slots = vec![
            (
                950_000,
                1_050_000,
                AtlasTile {
                    slot: 0,
                    x: 0,
                    y: 0,
                    generation: 1,
                },
            ),
            (
                1_050_000,
                1_150_000,
                AtlasTile {
                    slot: 1,
                    x: ATLAS_TILE_WIDTH,
                    y: ATLAS_TILE_HEIGHT,
                    generation: 1,
                },
            ),
        ];
        let rect = Rectangle {
            x: 40.0,
            y: 30.0,
            width: 300.0,
            height: 90.0,
        };
        let instances = encode_filmstrip_slots(&slots, 1_000_000, 1_100_000, 800.0, 400.0, rect);
        assert_eq!(instances.len(), 2);
        let x_min = 40.0 / 800.0 * 2.0 - 1.0 - 1e-4;
        let x_max = 340.0 / 800.0 * 2.0 - 1.0 + 1e-4;
        let y_top = 1.0 - 30.0 / 400.0 * 2.0;
        let y_bottom = 1.0 - 120.0 / 400.0 * 2.0;
        assert!(instances[0].uv[0] > 0.0, "clipped first tile crops U");
        assert!(instances[1].uv[2] <= (ATLAS_TILE_WIDTH * 2) as f32 / super::ATLAS_SIZE as f32);
        assert!(instances.iter().all(|tile| tile.rect[0] >= x_min
            && tile.rect[2] <= x_max
            && (tile.rect[1] - y_top).abs() < 1e-4
            && (tile.rect[3] - y_bottom).abs() < 1e-4));
    }

    #[test]
    fn atlas_clear_keeps_generation_floor_monotonic_across_project_switch() {
        let mut atlas = ThumbnailAtlas::new();
        let first = atlas.allocate(TileKey {
            asset_fingerprint: 1,
            stream_index: 0,
            pts_us: 0,
        });
        let floor = atlas.clear();
        assert!(floor > first.generation);
        assert!(atlas.is_empty());
        let next = atlas.allocate(TileKey {
            asset_fingerprint: 2,
            stream_index: 0,
            pts_us: 0,
        });
        assert!(next.generation > floor);
        assert_eq!(next.slot, 0);
    }

    #[test]
    fn browser_slot_rewrites_instances_and_clears_count() -> Result<(), Box<dyn std::error::Error>>
    {
        use super::{BrowserFilmstripPrimitive, FilmstripInstance, SlotBuffers};
        let Ok(gpu) = kerframe_render::GpuContext::new() else {
            return Ok(());
        };
        let device = gpu.device();
        let queue = gpu.queue();
        let tile = |v| FilmstripInstance {
            rect: [v; 4],
            uv: [v; 4],
        };
        let mut slots = SlotBuffers::new();
        let mut primitive = BrowserFilmstripPrimitive::new(vec![], None);
        let id = primitive.slot_id();
        for (index, data) in [
            vec![tile(1.), tile(2.)],
            vec![tile(3.)],
            vec![tile(4.)],
            vec![tile(5.); 4],
            vec![],
        ]
        .into_iter()
        .enumerate()
        {
            if index == 2 {
                slots.trim();
            }
            primitive.replace_contents(BrowserFilmstripPrimitive::new(data, None));
            assert_eq!(id, primitive.slot_id());
            slots.write(
                device,
                queue,
                id,
                primitive.revision_for_test(),
                primitive.tiles(),
            );
            let count = primitive.tiles().len();
            assert_eq!(
                slots.current[&id],
                (0, count as u32, primitive.revision_for_test())
            );
            if count == 0 {
                assert!(slots.allocation(id).is_none());
                continue;
            }
            let (source, _) = slots.allocation(id).ok_or("missing slot")?;
            let expected: &[u8] = bytemuck::cast_slice(primitive.tiles());
            let size = expected.len() as u64;
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(source, 0, &buffer, 0, size);
            let submission = queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
            let timeout = std::time::Duration::from_secs(10);
            device.poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(timeout),
            })?;
            rx.recv_timeout(timeout)??;
            assert_eq!(&*buffer.slice(..).get_mapped_range(), expected);
            buffer.unmap();
        }
        Ok(())
    }

    #[test]
    fn peaks_and_filmstrip_primitives_prepare_draw_and_cache_uploads_on_headless_device() {
        let Ok(gpu) = kerframe_render::GpuContext::new() else {
            return;
        };
        use super::{FilmstripInstance, FilmstripPipeline, PeakInstance, PeaksPipeline};
        use iced::Size;
        use iced::widget::shader::{Pipeline, Primitive, Viewport};
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let bounds = Rectangle {
            x: 40.0,
            y: 20.0,
            width: 160.0,
            height: 90.0,
        };
        let viewport = Viewport::with_physical_size(Size::new(160, 90), 1.0);
        let target = gpu.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-test-target"),
            size: wgpu::Extent3d {
                width: 160,
                height: 90,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut peaks_pipeline = PeaksPipeline::new(gpu.device(), gpu.queue(), format);
        let peaks =
            PeaksPrimitive::new(vec![PeakInstance::new(-0.5, 0.5, 0.5, -0.5, Color::WHITE)]);
        peaks.prepare(
            &mut peaks_pipeline,
            gpu.device(),
            gpu.queue(),
            &bounds,
            &viewport,
        );
        peaks.prepare(
            &mut peaks_pipeline,
            gpu.device(),
            gpu.queue(),
            &bounds,
            &viewport,
        );
        assert!(peaks_pipeline.slots.allocation(peaks.id).is_some());
        assert_eq!(
            peaks_pipeline.slots.buffers.len(),
            1,
            "duplicate prepare before trim must reuse the existing buffer"
        );
        let tile_update = FilmstripTileUpdate::new(
            0,
            0,
            1,
            std::sync::Arc::from(vec![128u8; ATLAS_TILE_BYTES].into_boxed_slice()),
        );
        let mut filmstrip_pipeline = FilmstripPipeline::new(gpu.device(), gpu.queue(), format);
        let atlas_size = filmstrip_pipeline.atlas_texture.size();
        assert_eq!((atlas_size.width, atlas_size.height), (2048, 2048));
        let filmstrip = FilmstripPrimitive::new(
            vec![FilmstripInstance::new(
                -0.5,
                0.5,
                0.5,
                -0.5,
                [0.0, 0.0, 0.3, 0.3],
            )],
            Some(FilmstripAtlas::new(1, vec![tile_update])),
        );
        filmstrip.prepare(
            &mut filmstrip_pipeline,
            gpu.device(),
            gpu.queue(),
            &bounds,
            &viewport,
        );
        filmstrip.prepare(
            &mut filmstrip_pipeline,
            gpu.device(),
            gpu.queue(),
            &bounds,
            &viewport,
        );
        assert_eq!(filmstrip_pipeline.atlas_generation, 1);
        assert_eq!(
            filmstrip_pipeline.slots.buffers.len(),
            1,
            "duplicate prepare before trim must reuse the existing buffer"
        );
        let mut encoder = gpu
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kerframe-test-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kerframe-test-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            assert!(peaks.draw(&peaks_pipeline, &mut pass));
            assert!(filmstrip.draw(&filmstrip_pipeline, &mut pass));
        }
        let _ = gpu.queue().submit(Some(encoder.finish()));
        let _ = gpu.device().poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
    }
    fn render_filmstrip_pixel(
        gpu: &kerframe_render::GpuContext,
        tile_pixel: [u8; 4],
        target_format: wgpu::TextureFormat,
    ) -> Result<[u8; 4], Box<dyn std::error::Error>> {
        use super::{ATLAS_SIZE, FilmstripInstance, FilmstripPipeline};
        use iced::Size;
        use iced::widget::shader::{Pipeline, Primitive, Viewport};
        let device = gpu.device();
        let queue = gpu.queue();
        let tile = std::sync::Arc::from(
            tile_pixel
                .iter()
                .copied()
                .cycle()
                .take(ATLAS_TILE_BYTES)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        let atlas = FilmstripAtlas::new(1, vec![FilmstripTileUpdate::new(0, 0, 1, tile)]);
        let primitive = FilmstripPrimitive::new(
            vec![FilmstripInstance::new(
                -1.0,
                1.0,
                1.0,
                -1.0,
                [
                    0.0,
                    0.0,
                    ATLAS_TILE_WIDTH as f32 / ATLAS_SIZE as f32,
                    ATLAS_TILE_HEIGHT as f32 / ATLAS_SIZE as f32,
                ],
            )],
            Some(atlas),
        );
        let mut pipeline = FilmstripPipeline::new(device, queue, target_format);
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        let viewport = Viewport::with_physical_size(Size::new(1, 1), 1.0);
        primitive.prepare(&mut pipeline, device, queue, &bounds, &viewport);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-filmstrip-encode-target"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kerframe-filmstrip-encode-encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kerframe-filmstrip-encode-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
            assert!(primitive.draw(&pipeline, &mut pass));
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-filmstrip-encode-readback"),
            size: 256,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let submission = queue.submit(Some(encoder.finish()));
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(10)),
        })?;
        rx.recv_timeout(std::time::Duration::from_secs(10))??;
        let mapped = buffer.slice(..).get_mapped_range();
        let pixel = [mapped[0], mapped[1], mapped[2], mapped[3]];
        drop(mapped);
        buffer.unmap();
        Ok(pixel)
    }

    fn render_peaks_pixel(
        gpu: &kerframe_render::GpuContext,
        color: [f32; 4],
        target_format: wgpu::TextureFormat,
    ) -> Result<[u8; 4], Box<dyn std::error::Error>> {
        use super::{PeakInstance, PeaksPipeline};
        use iced::Size;
        use iced::widget::shader::{Pipeline, Primitive, Viewport};
        let device = gpu.device();
        let queue = gpu.queue();
        let primitive = PeaksPrimitive::new(vec![PeakInstance {
            rect: [-1.0, -1.0, 1.0, 1.0],
            color,
        }]);
        let mut pipeline = PeaksPipeline::new(device, queue, target_format);
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        let viewport = Viewport::with_physical_size(Size::new(1, 1), 1.0);
        primitive.prepare(&mut pipeline, device, queue, &bounds, &viewport);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-peaks-decode-target"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kerframe-peaks-decode-encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kerframe-peaks-decode-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
            assert!(primitive.draw(&pipeline, &mut pass));
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-peaks-decode-readback"),
            size: 256,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let submission = queue.submit(Some(encoder.finish()));
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(10)),
        })?;
        rx.recv_timeout(std::time::Duration::from_secs(10))??;
        let mapped = buffer.slice(..).get_mapped_range();
        let pixel = [mapped[0], mapped[1], mapped[2], mapped[3]];
        drop(mapped);
        buffer.unmap();
        Ok(pixel)
    }

    #[test]
    fn peaks_decode_clamps_zero_and_out_of_range_colors_without_nan()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(gpu) = kerframe_render::GpuContext::new() else {
            return Ok(());
        };
        for format in [
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Rgba8Unorm,
        ] {
            let black = render_peaks_pixel(&gpu, [0.0, 0.0, 0.0, 1.0], format)?;
            assert_eq!(
                black,
                [0, 0, 0, 255],
                "{format:?}: zero peak color must stay black"
            );
            let negative = render_peaks_pixel(&gpu, [-1.0, -0.055, -0.25, 1.0], format)?;
            assert_eq!(
                negative,
                [0, 0, 0, 255],
                "{format:?}: negative peak color must clamp to black without NaN"
            );
            let high = render_peaks_pixel(&gpu, [1.5, 1.0, 2.0, 1.0], format)?;
            assert_eq!(
                high,
                [255, 255, 255, 255],
                "{format:?}: out-of-range peak color must clamp to white"
            );
            let mid = render_peaks_pixel(&gpu, [0.5, 0.25, 0.75, 1.0], format)?;
            for (actual, expected) in mid[..3].iter().zip([128_u8, 64, 191]) {
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "{format:?}: midtone peak color expected ~{expected}, got {mid:?}"
                );
            }
            assert_eq!(mid[3], 255);
        }
        Ok(())
    }

    #[test]
    fn filmstrip_encode_guards_zero_and_encodes_low_and_midtones_once()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_render::color::{linear_to_srgb, srgb_to_linear};
        let Ok(gpu) = kerframe_render::GpuContext::new() else {
            return Ok(());
        };
        for format in [
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Rgba8Unorm,
        ] {
            // c == 0.0 must take the linear branch without NaN from pow/log2.
            let black = render_filmstrip_pixel(&gpu, [0, 0, 0, 255], format)?;
            assert_eq!(
                black,
                [0, 0, 0, 255],
                "{format:?}: black filmstrip pixel must stay zero without NaN"
            );
            let transparent = render_filmstrip_pixel(&gpu, [0, 0, 0, 0], format)?;
            assert_eq!(
                transparent,
                [0, 0, 0, 0],
                "{format:?}: transparent black filmstrip pixel must stay zero"
            );

            // Values below the 0.0031308 linear threshold use the linear branch; midtones use
            // the safe exp2/log2 form. Partial alpha exercises the premultiplied output.
            for source in [[1_u8, 1, 1, 128], [128, 128, 128, 128]] {
                let pixel = render_filmstrip_pixel(&gpu, source, format)?;
                if source[0] >= 128 {
                    assert!(
                        pixel[0] > 0,
                        "{format:?}: midpoint must encode to a non-zero channel: {pixel:?}"
                    );
                }
                let sample_linear = srgb_to_linear(f32::from(source[0]) / 255.0);
                let alpha = f32::from(source[3]) / 255.0;
                let expected_channel = if format.is_srgb() {
                    linear_to_srgb(sample_linear * alpha)
                } else {
                    linear_to_srgb(sample_linear) * alpha
                };
                let expected = (expected_channel * 255.0).round() as u8;
                assert!(
                    pixel[0].abs_diff(expected) <= 1,
                    "{format:?}: source={source:?} expected ~{expected}, got {pixel:?}"
                );
                assert_eq!(pixel[3], source[3]);
                assert_eq!(pixel[0], pixel[1]);
                assert_eq!(pixel[1], pixel[2]);
            }
        }
        Ok(())
    }
    #[test]
    fn timeline_and_browser_filmstrip_atlases_are_independent() {
        let Ok(gpu) = kerframe_render::GpuContext::new() else {
            return;
        };
        use super::{
            BrowserFilmstripPrimitive, FilmstripInstance, FilmstripPipeline, FilmstripPrimitive,
            FilmstripTileUpdate,
        };
        use iced::Size;
        use iced::widget::shader::{Pipeline, Primitive, Viewport};
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 160.0,
            height: 90.0,
        };
        let viewport = Viewport::with_physical_size(Size::new(160, 90), 1.0);
        let rgba: std::sync::Arc<[u8]> = vec![120u8; ATLAS_TILE_BYTES].into_boxed_slice().into();
        let mut timeline_pipeline = FilmstripPipeline::<0>::new(gpu.device(), gpu.queue(), format);
        let mut browser_pipeline = FilmstripPipeline::<1>::new(gpu.device(), gpu.queue(), format);
        let timeline = FilmstripPrimitive::new(
            vec![FilmstripInstance::new(
                -0.5,
                0.5,
                0.5,
                -0.5,
                [0.0, 0.0, 0.3, 0.3],
            )],
            Some(FilmstripAtlas::new(
                5,
                vec![FilmstripTileUpdate::new(
                    0,
                    0,
                    5,
                    std::sync::Arc::clone(&rgba),
                )],
            )),
        );
        let browser = BrowserFilmstripPrimitive::new(
            vec![FilmstripInstance::new(
                -0.5,
                0.5,
                0.5,
                -0.5,
                [0.0, 0.0, 0.3, 0.3],
            )],
            Some(FilmstripAtlas::new(
                2,
                vec![FilmstripTileUpdate::new(0, 0, 2, rgba)],
            )),
        );
        timeline.prepare(
            &mut timeline_pipeline,
            gpu.device(),
            gpu.queue(),
            &bounds,
            &viewport,
        );
        browser.prepare(
            &mut browser_pipeline,
            gpu.device(),
            gpu.queue(),
            &bounds,
            &viewport,
        );
        assert_eq!(timeline_pipeline.atlas_generation, 5);
        assert_eq!(browser_pipeline.atlas_generation, 2);
        assert_eq!(timeline_pipeline.slots.buffers.len(), 1);
        assert_eq!(browser_pipeline.slots.buffers.len(), 1);
        let stale_browser = BrowserFilmstripPrimitive::new(
            browser.tiles().to_vec(),
            Some(FilmstripAtlas::new(1, Vec::new())),
        );
        stale_browser.prepare(
            &mut browser_pipeline,
            gpu.device(),
            gpu.queue(),
            &bounds,
            &viewport,
        );
        assert_eq!(browser_pipeline.atlas_generation, 2);
        assert_eq!(timeline_pipeline.atlas_generation, 5);
    }
}
