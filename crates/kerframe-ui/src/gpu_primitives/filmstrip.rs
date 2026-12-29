//! Filmstrip pipelines, primitives and instance encoding.

use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use bytemuck::{Pod, Zeroable};
use iced::Rectangle;
use iced::widget::shader::{Pipeline, Primitive, Viewport};
use kerframe_core::TimeUs;

use super::atlas::{ATLAS_SIZE, ATLAS_TILE_HEIGHT, ATLAS_TILE_WIDTH, AtlasTile, FilmstripAtlas};
use super::slot_buffers::{SlotBuffers, next_primitive_id};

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

pub(crate) const FILMSTRIP_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/filmstrip.wgsl"
));

pub struct FilmstripPipeline<const ATLAS: u8 = 0> {
    pipeline: wgpu::RenderPipeline,
    pub(crate) slots: SlotBuffers,
    pub(crate) atlas_texture: wgpu::Texture,
    pub(crate) atlas_generation: u64,
    bind_group: wgpu::BindGroup,
}

impl<const ATLAS: u8> std::fmt::Debug for FilmstripPipeline<ATLAS> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FilmstripPipeline")
            .field("slots", &self.slots.buffer_count())
            .field("atlas_generation", &self.atlas_generation)
            .finish()
    }
}

impl<const ATLAS: u8> Pipeline for FilmstripPipeline<ATLAS> {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = filmstrip_shader(device);
        let layout = filmstrip_layout(device);
        let pipeline = filmstrip_render_pipeline(device, format, &shader, &layout);
        let (atlas_texture, bind_group) = filmstrip_atlas_resources(device, &layout);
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

fn filmstrip_shader(device: &wgpu::Device) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("kerframe-filmstrip-shader"),
        source: wgpu::ShaderSource::Wgsl(FILMSTRIP_WGSL.into()),
    })
}

fn filmstrip_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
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
    })
}

fn filmstrip_render_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kerframe-filmstrip-pipeline-layout"),
        bind_group_layouts: &[layout],
        push_constant_ranges: &[],
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("kerframe-filmstrip-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: shader,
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
            module: shader,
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
    })
}

fn filmstrip_atlas_resources(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> (wgpu::Texture, wgpu::BindGroup) {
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
        layout,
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
    (atlas_texture, bind_group)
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

    #[must_use]
    pub fn has_tiles(&self) -> bool {
        self.count > 0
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
