//! GPU primitive and pipeline for the analytic-SDF player overlay.

use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};
use iced::widget::shader::{Pipeline, Primitive, Viewport};
use iced::{Color, Rectangle};
use kerframe_core::Vec2;

pub const PLAYER_OVERLAY_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/player_overlay.wgsl"
));

static NEXT_OVERLAY_ID: AtomicU64 = AtomicU64::new(1);

#[must_use]
pub fn allocate_overlay_id() -> u64 {
    NEXT_OVERLAY_ID.fetch_add(1, Ordering::Relaxed)
}

/// Exact sRGB EOTF channel conversion (token colors are display-referred sRGB).
#[must_use]
pub fn srgb_to_linear(channel: f32) -> f32 {
    let c = channel.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[must_use]
pub fn srgb_to_linear_rgb(rgb: [f32; 3]) -> [f32; 3] {
    [
        srgb_to_linear(rgb[0]),
        srgb_to_linear(rgb[1]),
        srgb_to_linear(rgb[2]),
    ]
}

/// Converts a straight-alpha sRGB color into linear-light premultiplied RGBA.
#[must_use]
pub fn premultiplied_color(color: Color) -> [f32; 4] {
    let alpha = color.a.clamp(0.0, 1.0);
    let linear = srgb_to_linear_rgb([color.r, color.g, color.b]);
    [
        linear[0] * alpha,
        linear[1] * alpha,
        linear[2] * alpha,
        alpha,
    ]
}

/// 64-byte GPU overlay instance (`bytemuck::Pod`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct OverlayInstance {
    /// Segment: p0.xy, p1.xy. Rect: center.xy, half_size.xy. Circle: center.xy, radius, 0.
    pub geometry: [f32; 4],
    /// Segment: thickness, 0, 0, dash_period (>=0). Rect: angle, corner_radius, border, -1.
    /// Circle: 0, 0, border, -2.
    pub shape: [f32; 4],
    /// Linear-premultiplied fill color.
    pub fill: [f32; 4],
    /// Linear-premultiplied border color.
    pub border: [f32; 4],
}

impl OverlayInstance {
    #[must_use]
    pub fn segment(
        p0: Vec2,
        p1: Vec2,
        thickness_px: f32,
        dash_period_px: f32,
        color: Color,
    ) -> Self {
        Self::segment_linear(
            p0,
            p1,
            thickness_px,
            dash_period_px,
            premultiplied_color(color),
        )
    }

    #[must_use]
    pub fn segment_linear(
        p0: Vec2,
        p1: Vec2,
        thickness_px: f32,
        dash_period_px: f32,
        color: [f32; 4],
    ) -> Self {
        Self {
            geometry: [p0.x, p0.y, p1.x, p1.y],
            shape: [thickness_px.max(0.25), 0.0, 0.0, dash_period_px.max(0.0)],
            fill: color,
            border: [0.0; 4],
        }
    }

    #[must_use]
    pub fn filled_rect(
        center: Vec2,
        half_size: Vec2,
        angle_rad: f32,
        radius_px: f32,
        border_px: f32,
        fill: Color,
        border: Color,
    ) -> Self {
        Self::filled_rect_linear(
            center,
            half_size,
            angle_rad,
            radius_px,
            border_px,
            premultiplied_color(fill),
            premultiplied_color(border),
        )
    }

    #[must_use]
    pub fn filled_rect_linear(
        center: Vec2,
        half_size: Vec2,
        angle_rad: f32,
        radius_px: f32,
        border_px: f32,
        fill: [f32; 4],
        border: [f32; 4],
    ) -> Self {
        Self {
            geometry: [center.x, center.y, half_size.x, half_size.y],
            shape: [angle_rad, radius_px.max(0.0), border_px.max(0.0), -1.0],
            fill,
            border,
        }
    }

    #[must_use]
    pub fn circle(
        center: Vec2,
        radius_px: f32,
        border_px: f32,
        fill: Color,
        border: Color,
    ) -> Self {
        Self::circle_linear(
            center,
            radius_px,
            border_px,
            premultiplied_color(fill),
            premultiplied_color(border),
        )
    }

    #[must_use]
    pub fn circle_linear(
        center: Vec2,
        radius_px: f32,
        border_px: f32,
        fill: [f32; 4],
        border: [f32; 4],
    ) -> Self {
        Self {
            geometry: [center.x, center.y, radius_px.max(0.0), 0.0],
            shape: [0.0, 0.0, border_px.max(0.0), -2.0],
            fill,
            border,
        }
    }

    #[must_use]
    pub fn kind(&self) -> u32 {
        if self.shape[3] < -1.5 {
            2
        } else if self.shape[3] < -0.5 {
            1
        } else {
            0
        }
    }
}

fn content_revision(instances: &[OverlayInstance]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in (instances.len() as u64)
        .to_le_bytes()
        .iter()
        .chain(bytemuck::cast_slice::<OverlayInstance, u8>(instances))
    {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

struct OverlaySlot {
    buffer: wgpu::Buffer,
    capacity: usize,
    bind_group: wgpu::BindGroup,
}

struct SlotBuffers {
    slots: Vec<OverlaySlot>,
    current: BTreeMap<u64, (usize, u32, u64)>,
    previous: BTreeMap<u64, (usize, u32, u64)>,
    used_slots: BTreeSet<usize>,
    writes: u64,
}

impl SlotBuffers {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            current: BTreeMap::new(),
            previous: BTreeMap::new(),
            used_slots: BTreeSet::new(),
            writes: 0,
        }
    }

    fn create_slot(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        viewport_buffer: &wgpu::Buffer,
        capacity: usize,
    ) -> OverlaySlot {
        let capacity = capacity.max(1);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-player-overlay-instances"),
            size: (capacity * size_of::<OverlayInstance>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kerframe-player-overlay-bind-group"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: viewport_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: buffer.as_entire_binding(),
                },
            ],
        });
        OverlaySlot {
            buffer,
            capacity,
            bind_group,
        }
    }

    fn write(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        viewport_buffer: &wgpu::Buffer,
        id: u64,
        revision: u64,
        data: &[OverlayInstance],
    ) {
        let visible_len = data.len().min(u32::MAX as usize);
        let count = visible_len as u32;
        if let Some(&(_, existing_count, existing_revision)) = self.current.get(&id)
            && existing_count == count
            && existing_revision == revision
        {
            return;
        }
        let reusable_previous =
            self.previous
                .get(&id)
                .copied()
                .filter(|(slot, old_count, old_revision)| {
                    !self.used_slots.contains(slot)
                        && *old_count == count
                        && *old_revision == revision
                        && self
                            .slots
                            .get(*slot)
                            .is_some_and(|entry| entry.capacity >= visible_len)
                });
        let slot = if let Some((slot, _, _)) = reusable_previous {
            slot
        } else {
            let slot = self
                .current
                .get(&id)
                .map(|value| value.0)
                .or_else(|| (0..self.slots.len()).find(|slot| !self.used_slots.contains(slot)))
                .unwrap_or(self.slots.len());
            if self.slots.len() <= slot {
                let capacity = visible_len.max(1).next_power_of_two();
                self.slots
                    .push(Self::create_slot(device, layout, viewport_buffer, capacity));
            } else if self.slots[slot].capacity < visible_len {
                let capacity = visible_len.max(1).next_power_of_two();
                self.slots[slot] = Self::create_slot(device, layout, viewport_buffer, capacity);
            }
            if visible_len > 0 {
                queue.write_buffer(
                    &self.slots[slot].buffer,
                    0,
                    bytemuck::cast_slice(&data[..visible_len]),
                );
                self.writes = self.writes.saturating_add(1);
            }
            slot
        };
        self.used_slots.insert(slot);
        self.current.insert(id, (slot, count, revision));
    }

    fn draw_info(&self, id: u64) -> Option<(&wgpu::BindGroup, u32)> {
        let &(slot, count, _) = self.current.get(&id)?;
        if count == 0 {
            return None;
        }
        self.slots.get(slot).map(|entry| (&entry.bind_group, count))
    }

    fn slot_count(&self) -> usize {
        self.slots.len()
    }

    fn trim(&mut self) {
        self.previous = std::mem::take(&mut self.current);
        self.used_slots.clear();
    }
}

/// Pipeline shared by all `PlayerOverlayPrimitive` instances.
pub struct PlayerOverlayPipeline {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    viewport_buffer: wgpu::Buffer,
    slots: SlotBuffers,
    last_viewport: Option<(u32, u32, u32, u32)>,
}

impl std::fmt::Debug for PlayerOverlayPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PlayerOverlayPipeline")
            .field("slots", &self.slots.slot_count())
            .field("writes", &self.slots.writes)
            .finish()
    }
}

impl PlayerOverlayPipeline {
    #[cfg(test)]
    pub(crate) fn write_count(&self) -> u64 {
        self.slots.writes
    }
}

impl Pipeline for PlayerOverlayPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kerframe-player-overlay-shader"),
            source: wgpu::ShaderSource::Wgsl(PLAYER_OVERLAY_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kerframe-player-overlay-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kerframe-player-overlay-pipeline-layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kerframe-player-overlay-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[("SRGB_TARGET", if format.is_srgb() { 1.0 } else { 0.0 })],
                    ..Default::default()
                },
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let viewport_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-player-overlay-viewport"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            layout,
            viewport_buffer,
            slots: SlotBuffers::new(),
            last_viewport: None,
        }
    }

    fn trim(&mut self) {
        self.slots.trim();
    }
}

/// Instanced analytic-SDF overlay primitive (segments, rounded rectangles and circles).
#[derive(Clone, Debug)]
pub struct PlayerOverlayPrimitive {
    instances: Arc<[OverlayInstance]>,
    id: u64,
    revision: u64,
}

impl PlayerOverlayPrimitive {
    #[must_use]
    pub fn new(instances: Vec<OverlayInstance>) -> Self {
        Self::with_id(allocate_overlay_id(), instances)
    }

    #[must_use]
    pub fn with_id(id: u64, instances: Vec<OverlayInstance>) -> Self {
        let revision = content_revision(&instances);
        Self {
            instances: instances.into(),
            id,
            revision,
        }
    }

    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn instances(&self) -> &[OverlayInstance] {
        &self.instances
    }
}

impl Primitive for PlayerOverlayPrimitive {
    type Pipeline = PlayerOverlayPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let dpi = viewport.scale_factor();
        let key = (
            bounds.width.to_bits(),
            bounds.height.to_bits(),
            dpi.to_bits(),
            1,
        );
        if pipeline.last_viewport != Some(key) {
            let uniform: [f32; 4] = [bounds.width.max(1.0), bounds.height.max(1.0), dpi, 0.0];
            queue.write_buffer(&pipeline.viewport_buffer, 0, bytemuck::cast_slice(&uniform));
            pipeline.last_viewport = Some(key);
        }
        pipeline.slots.write(
            device,
            queue,
            &pipeline.layout,
            &pipeline.viewport_buffer,
            self.id,
            self.revision,
            &self.instances,
        );
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        let Some((bind_group, count)) = pipeline.slots.draw_info(self.id) else {
            return true;
        };
        render_pass.set_pipeline(&pipeline.pipeline);
        render_pass.set_bind_group(0, bind_group, &[]);
        render_pass.draw(0..4, 0..count);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_instance_is_sixty_four_bytes() {
        assert_eq!(size_of::<OverlayInstance>(), 64);
    }
}
