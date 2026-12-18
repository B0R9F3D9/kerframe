//! Preview player shader widget and lock-free VU/LUFS meter widget.

use std::mem::size_of;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use iced::widget::canvas::{self, Frame};
use iced::widget::shader::{self, Pipeline, Primitive, Viewport};
use iced::{Color, Point, Rectangle, Size, Theme};
use kerframe_audio::PlaybackMeters;
use kerframe_render::PreviewFrame;

use crate::fonts;
use crate::theme::ThemeTokens;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct PlayerVertex {
    position: [f32; 2],
    uv: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct BackgroundVertex {
    position: [f32; 2],
    color: [f32; 4],
}

const PLAYER_WGSL: &str = r#"
struct VsOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
) -> VsOutput {
    var out: VsOutput;
    out.position = vec4<f32>(position, 0.0, 1.0);
    out.uv = uv;
    return out;
}

@group(0) @binding(0) var frame_texture: texture_2d<f32>;
@group(0) @binding(1) var frame_sampler: sampler;

@fragment
fn fs_main(in: VsOutput) -> @location(0) vec4<f32> {
    let sample = textureSample(frame_texture, frame_sampler, in.uv);
    return vec4<f32>(sample.rgb * sample.a, sample.a);
}
"#;

const BACKGROUND_WGSL: &str = r#"
struct BgOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
) -> BgOutput {
    var out: BgOutput;
    out.position = vec4<f32>(position, 0.0, 1.0);
    out.color = color;
    return out;
}

@fragment
fn fs_main(in: BgOutput) -> @location(0) vec4<f32> {
    return vec4<f32>(in.color.rgb * in.color.a, in.color.a);
}
"#;

pub struct PlayerPipeline {
    pipeline: wgpu::RenderPipeline,
    vertex_buffer: wgpu::Buffer,
    background_pipeline: wgpu::RenderPipeline,
    background_buffer: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    bind_group: wgpu::BindGroup,
    texture: wgpu::Texture,
    frame_key: Option<PlayerFrameKey>,
    active_session: Option<u64>,
    upload_count: u64,
    sampled_size: (u32, u32),
    last_bounds: Option<(u32, u32)>,
    last_background: Option<Color>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PlayerFrameKey {
    session: u64,
    root_node_hash: [u8; 32],
    pts_us: kerframe_core::TimeUs,
    width: u32,
    height: u32,
}

impl std::fmt::Debug for PlayerPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PlayerPipeline")
            .field("sampled_size", &self.sampled_size)
            .finish()
    }
}

impl Pipeline for PlayerPipeline {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kerframe-player-shader"),
            source: wgpu::ShaderSource::Wgsl(PLAYER_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kerframe-player-layout"),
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
            label: Some("kerframe-player-pipeline-layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kerframe-player-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<PlayerVertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 8,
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
        let background_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kerframe-player-background-shader"),
            source: wgpu::ShaderSource::Wgsl(BACKGROUND_WGSL.into()),
        });
        let background_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kerframe-player-background-layout"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let background_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kerframe-player-background-pipeline"),
            layout: Some(&background_layout),
            vertex: wgpu::VertexState {
                module: &background_shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<BackgroundVertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 8,
                            shader_location: 1,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &background_shader,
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
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-player-vertices"),
            size: (6 * size_of::<PlayerVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let background_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-player-background-vertices"),
            size: (6 * size_of::<BackgroundVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let texture = create_player_texture(device, 1, 1);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kerframe-player-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kerframe-player-bind-group"),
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
        queue.write_buffer(
            &vertex_buffer,
            0,
            bytemuck::cast_slice(&unit_square_vertices()),
        );
        Self {
            pipeline,
            vertex_buffer,
            background_pipeline,
            background_buffer,
            layout,
            sampler,
            bind_group,
            texture,
            frame_key: None,
            active_session: None,
            upload_count: 0,
            sampled_size: (1, 1),
            last_bounds: None,
            last_background: None,
        }
    }
}

fn create_player_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kerframe-player-texture"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn unit_square_vertices() -> [PlayerVertex; 6] {
    let v = |x: f32, y: f32, u: f32, w: f32| PlayerVertex {
        position: [x, y],
        uv: [u, w],
    };
    [
        v(-1.0, 1.0, 0.0, 0.0),
        v(1.0, 1.0, 1.0, 0.0),
        v(1.0, -1.0, 1.0, 1.0),
        v(-1.0, 1.0, 0.0, 0.0),
        v(1.0, -1.0, 1.0, 1.0),
        v(-1.0, -1.0, 0.0, 1.0),
    ]
}

fn background_square_vertices(color: Color) -> [BackgroundVertex; 6] {
    let vertex = |x: f32, y: f32| BackgroundVertex {
        position: [x, y],
        color: [color.r, color.g, color.b, color.a],
    };
    [
        vertex(-1.0, 1.0),
        vertex(1.0, 1.0),
        vertex(1.0, -1.0),
        vertex(-1.0, 1.0),
        vertex(1.0, -1.0),
        vertex(-1.0, -1.0),
    ]
}

fn fit_vertices(frame_width: u32, frame_height: u32, bounds: &Rectangle) -> [PlayerVertex; 6] {
    let frame_aspect = frame_width.max(1) as f32 / frame_height.max(1) as f32;
    let bounds_aspect = (bounds.width / bounds.height.max(1.0)).max(0.001);
    let (half_w, half_h) = if frame_aspect > bounds_aspect {
        (1.0, bounds_aspect / frame_aspect)
    } else {
        (frame_aspect / bounds_aspect, 1.0)
    };
    let v = |x: f32, y: f32, u: f32, w: f32| PlayerVertex {
        position: [x, y],
        uv: [u, w],
    };
    [
        v(-half_w, half_h, 0.0, 0.0),
        v(half_w, half_h, 1.0, 0.0),
        v(half_w, -half_h, 1.0, 1.0),
        v(-half_w, half_h, 0.0, 0.0),
        v(half_w, -half_h, 1.0, 1.0),
        v(-half_w, -half_h, 0.0, 1.0),
    ]
}

/// Presentation state resolved by the live player on each draw.
#[derive(Clone, Debug)]
pub enum PlayerFrameState {
    /// A concrete preview frame is ready.
    Frame(Arc<PreviewFrame>),
    /// No new frame is ready yet (scrub/seek/pause waiting): keep the last uploaded GPU
    /// texture on screen without re-uploading or retaining another `Arc<RgbaFrame>`.
    Waiting,
    /// Explicitly clear the viewport texture (empty project or project switch).
    Clear,
}

/// Custom shader primitive drawing the latest preview frame, fitting it into the viewport
/// over the neutral viewport background.
#[derive(Debug, Clone)]
pub struct PlayerPrimitive {
    state: PlayerFrameState,
    session: u64,
    background: Color,
}

impl PlayerPrimitive {
    #[must_use]
    pub fn new(frame: Option<Arc<PreviewFrame>>, background: Color) -> Self {
        let state = match frame {
            Some(frame) => PlayerFrameState::Frame(frame),
            None => PlayerFrameState::Clear,
        };
        Self {
            state,
            session: 0,
            background,
        }
    }

    #[must_use]
    pub fn from_state(state: PlayerFrameState, background: Color) -> Self {
        Self {
            state,
            session: 0,
            background,
        }
    }

    #[must_use]
    pub fn with_session(mut self, session: u64) -> Self {
        self.session = session;
        self
    }

    #[must_use]
    pub fn state(&self) -> &PlayerFrameState {
        &self.state
    }
}

impl Primitive for PlayerPrimitive {
    type Pipeline = PlayerPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        if pipeline.last_background != Some(self.background) {
            let background = background_square_vertices(self.background);
            queue.write_buffer(
                &pipeline.background_buffer,
                0,
                bytemuck::cast_slice(&background),
            );
            pipeline.last_background = Some(self.background);
        }
        if pipeline.active_session != Some(self.session) {
            pipeline.active_session = Some(self.session);
            pipeline.frame_key = None;
            pipeline.last_bounds = None;
        }
        let bounds_key = (bounds.width.to_bits(), bounds.height.to_bits());
        match &self.state {
            PlayerFrameState::Clear => {
                pipeline.frame_key = None;
            }
            PlayerFrameState::Waiting => {
                if pipeline.frame_key.is_some() && pipeline.last_bounds != Some(bounds_key) {
                    let (width, height) = pipeline.sampled_size;
                    let vertices = fit_vertices(width, height, bounds);
                    queue.write_buffer(&pipeline.vertex_buffer, 0, bytemuck::cast_slice(&vertices));
                    pipeline.last_bounds = Some(bounds_key);
                }
            }
            PlayerFrameState::Frame(frame) => {
                let data = &frame.image;
                let expected = usize::try_from(data.width).ok().and_then(|width| {
                    usize::try_from(data.height)
                        .ok()
                        .map(|height| width * height * 4)
                });
                if data.width == 0 || data.height == 0 || expected != Some(data.data.len()) {
                    pipeline.frame_key = None;
                    return;
                }
                let key = PlayerFrameKey {
                    session: self.session,
                    root_node_hash: frame.root_node_hash,
                    pts_us: frame.pts_us,
                    width: data.width,
                    height: data.height,
                };
                let new_frame = pipeline.frame_key != Some(key);
                if new_frame {
                    pipeline.frame_key = None;
                }
                if new_frame || pipeline.last_bounds != Some(bounds_key) {
                    let vertices = fit_vertices(data.width, data.height, bounds);
                    queue.write_buffer(&pipeline.vertex_buffer, 0, bytemuck::cast_slice(&vertices));
                    pipeline.last_bounds = Some(bounds_key);
                }
                if !new_frame {
                    return;
                }
                if pipeline.sampled_size != (data.width, data.height) {
                    let texture = create_player_texture(device, data.width, data.height);
                    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("kerframe-player-bind-group"),
                        layout: &pipeline.layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(&view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::Sampler(&pipeline.sampler),
                            },
                        ],
                    });
                    pipeline.texture = texture;
                    pipeline.bind_group = bind_group;
                    pipeline.sampled_size = (data.width, data.height);
                }
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &pipeline.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &data.data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(data.width * 4),
                        rows_per_image: Some(data.height),
                    },
                    wgpu::Extent3d {
                        width: data.width,
                        height: data.height,
                        depth_or_array_layers: 1,
                    },
                );
                pipeline.upload_count = pipeline.upload_count.saturating_add(1);
                pipeline.frame_key = Some(key);
            }
        }
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        render_pass.set_pipeline(&pipeline.background_pipeline);
        render_pass.set_vertex_buffer(0, pipeline.background_buffer.slice(..));
        render_pass.draw(0..6, 0..1);
        if matches!(self.state, PlayerFrameState::Clear) || pipeline.frame_key.is_none() {
            return true;
        }
        render_pass.set_pipeline(&pipeline.pipeline);
        render_pass.set_bind_group(0, &pipeline.bind_group, &[]);
        render_pass.set_vertex_buffer(0, pipeline.vertex_buffer.slice(..));
        render_pass.draw(0..6, 0..1);
        true
    }
}

struct LivePlayerSource {
    state: Arc<dyn Fn(kerframe_core::TimeUs) -> PlayerFrameState + Send + Sync>,
    playhead: Arc<dyn Fn() -> kerframe_core::TimeUs + Send + Sync>,
    is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
    needs_redraw: Arc<dyn Fn() -> bool + Send + Sync>,
    session: u64,
}

/// `iced::widget::shader::Program` displaying a `PreviewFrame` through the player pipeline.
/// The live mode resolves the frame from the preview renderer on every draw without rebuilding
/// `App::view`, and requests redraws only while playing or waiting for a paused frame.
#[derive(Clone)]
pub struct PlayerProgram {
    frame: Option<Arc<PreviewFrame>>,
    live: Option<Arc<LivePlayerSource>>,
    background: Color,
}

impl std::fmt::Debug for PlayerProgram {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PlayerProgram")
            .field("live", &self.live.is_some())
            .field("has_frame", &self.frame.is_some())
            .field("background", &self.background)
            .finish()
    }
}

impl PlayerProgram {
    #[must_use]
    pub fn new(frame: Option<Arc<PreviewFrame>>, background: Color) -> Self {
        Self {
            frame,
            live: None,
            background,
        }
    }

    #[must_use]
    pub fn live(
        frame: Arc<dyn Fn(kerframe_core::TimeUs) -> Option<Arc<PreviewFrame>> + Send + Sync>,
        playhead: Arc<dyn Fn() -> kerframe_core::TimeUs + Send + Sync>,
        is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
        needs_redraw: Arc<dyn Fn() -> bool + Send + Sync>,
        background: Color,
    ) -> Self {
        let state = Arc::new(move |playhead_us| match frame(playhead_us) {
            Some(frame) => PlayerFrameState::Frame(frame),
            None => PlayerFrameState::Clear,
        });
        Self::live_state(state, playhead, is_playing, needs_redraw, 0, background)
    }

    #[must_use]
    pub fn live_state(
        state: Arc<dyn Fn(kerframe_core::TimeUs) -> PlayerFrameState + Send + Sync>,
        playhead: Arc<dyn Fn() -> kerframe_core::TimeUs + Send + Sync>,
        is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
        needs_redraw: Arc<dyn Fn() -> bool + Send + Sync>,
        session: u64,
        background: Color,
    ) -> Self {
        Self {
            frame: None,
            live: Some(Arc::new(LivePlayerSource {
                state,
                playhead,
                is_playing,
                needs_redraw,
                session,
            })),
            background,
        }
    }

    pub fn set_frame(&mut self, frame: Option<Arc<PreviewFrame>>) {
        self.frame = frame;
    }

    #[must_use]
    pub fn background(&self) -> Color {
        self.background
    }
}

impl<Message> shader::Program<Message> for PlayerProgram {
    type State = ();
    type Primitive = PlayerPrimitive;

    fn update(
        &self,
        _state: &mut Self::State,
        event: &iced::Event,
        _bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Option<shader::Action<Message>> {
        if let Some(live) = &self.live
            && matches!(
                event,
                iced::Event::Window(iced::window::Event::RedrawRequested(_))
            )
            && ((live.is_playing)() || (live.needs_redraw)())
        {
            return Some(shader::Action::request_redraw_at(
                iced::time::Instant::now() + std::time::Duration::from_millis(8),
            ));
        }
        None
    }

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: iced::mouse::Cursor,
        _bounds: Rectangle,
    ) -> Self::Primitive {
        match &self.live {
            Some(live) => {
                let state = (live.state)((live.playhead)());
                PlayerPrimitive::from_state(state, self.background).with_session(live.session)
            }
            None => {
                let state = match &self.frame {
                    Some(frame) => PlayerFrameState::Frame(Arc::clone(frame)),
                    None => PlayerFrameState::Clear,
                };
                PlayerPrimitive::from_state(state, self.background)
            }
        }
    }
}

/// Draws live VU bars and momentary/short-term/integrated LUFS from a lock-free snapshot.
pub struct MetersProgram {
    tokens: ThemeTokens,
    meters: Arc<dyn Fn() -> Option<PlaybackMeters> + Send + Sync>,
    is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl MetersProgram {
    #[must_use]
    pub fn new(
        tokens: ThemeTokens,
        meters: Arc<dyn Fn() -> Option<PlaybackMeters> + Send + Sync>,
        is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            tokens,
            meters,
            is_playing,
        }
    }

    fn draw_bars(&self, frame: &mut Frame, bounds: Size) {
        let tokens = &self.tokens;
        frame.fill_rectangle(Point::ORIGIN, bounds, tokens.ui.bg_panel.to_iced());
        let meters = (self.meters)().unwrap_or_default();
        let width = bounds.width.max(1.0);
        let height = bounds.height.max(1.0);
        let scale = tokens.metrics.ui_scale;
        let left_zone = width * 0.35;
        let padding = 6.0_f32 * scale;
        let margin = padding.min(left_zone * 0.1);
        let gap = 4.0_f32 * scale;
        let bar_width = ((left_zone - margin * 2.0 - gap) * 0.5).max(1.0);
        let top = padding.min(height * 0.25);
        let bar_height = (height - top * 2.0).max(1.0);
        for (index, level) in [meters.vu_left, meters.vu_right].into_iter().enumerate() {
            let x = margin + index as f32 * (bar_width + gap);
            frame.fill_rectangle(
                Point::new(x, top),
                Size::new(bar_width, bar_height),
                tokens.ui.bg_surface.to_iced(),
            );
            let filled = bar_height * level.clamp(0.0, 1.0);
            frame.fill_rectangle(
                Point::new(x, top + bar_height - filled),
                Size::new(bar_width, filled),
                if level > 0.89 {
                    tokens.ui.danger.to_iced()
                } else {
                    tokens.ui.success.to_iced()
                },
            );
        }
        let text_x = width * 0.40;
        let text_width = (width - text_x - padding).max(1.0);
        let line_height = height / 3.0;
        let readings = [
            ("M", meters.loudness.momentary_lufs),
            ("S", meters.loudness.short_term_lufs),
            ("I", meters.loudness.integrated_lufs),
        ];
        for (index, (prefix, value)) in readings.into_iter().enumerate() {
            let text = match value {
                Some(value) => format!("{prefix} {value:.1} LUFS"),
                None => format!("{prefix} -- LUFS"),
            };
            let mut label = canvas::Text::from(text);
            label.position = Point::new(
                text_x,
                (tokens.metrics.panel_gap * 0.5).max(1.0) + index as f32 * line_height,
            );
            label.color = tokens.ui.text_primary.to_iced();
            label.size = (10.0 * scale).into();
            label.font = fonts::GEIST_MONO;
            label.max_width = text_width;
            frame.fill_text(label);
        }
    }
}

fn same_f32(left: f32, right: f32) -> bool {
    left == right || (left.is_nan() && right.is_nan())
}

fn same_optional_f64(left: Option<f64>, right: Option<f64>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left == right || (left.is_nan() && right.is_nan()),
        (None, None) => true,
        _ => false,
    }
}

fn same_playback_meters(left: &PlaybackMeters, right: &PlaybackMeters) -> bool {
    same_f32(left.vu_left, right.vu_left)
        && same_f32(left.vu_right, right.vu_right)
        && same_optional_f64(left.loudness.momentary_lufs, right.loudness.momentary_lufs)
        && same_optional_f64(
            left.loudness.short_term_lufs,
            right.loudness.short_term_lufs,
        )
        && same_optional_f64(
            left.loudness.integrated_lufs,
            right.loudness.integrated_lufs,
        )
        && same_optional_f64(left.loudness.true_peak_dbtp, right.loudness.true_peak_dbtp)
}

fn meters_changed(previous: Option<PlaybackMeters>, current: Option<PlaybackMeters>) -> bool {
    match (previous, current) {
        (None, None) => false,
        (Some(previous), Some(current)) => !same_playback_meters(&previous, &current),
        _ => true,
    }
}

#[derive(Default)]
pub struct MetersState {
    last: Option<PlaybackMeters>,
}

impl<Message> canvas::Program<Message> for MetersProgram {
    type State = MetersState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        _bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if matches!(
            event,
            canvas::Event::Window(iced::window::Event::RedrawRequested(_))
        ) {
            let current = (self.meters)();
            let changed = meters_changed(state.last, current);
            if changed {
                state.last = current;
            }
            if (self.is_playing)() {
                return Some(canvas::Action::request_redraw_at(
                    iced::time::Instant::now() + std::time::Duration::from_millis(8),
                ));
            }
        }
        None
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        self.draw_bars(&mut frame, bounds.size());
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use iced::Color;
    use kerframe_audio::{LoudnessReading, PlaybackMeters};
    use kerframe_render::PreviewFrame;

    use super::{MetersProgram, PlayerPrimitive, PlayerProgram, fit_vertices, meters_changed};
    use crate::theme::{ThemeOverrides, ThemeRegistry};

    #[test]
    fn player_layout_preserves_aspect_ratio_and_updates_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        let bounds = iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 200.0,
        };
        let vertices = fit_vertices(100, 100, &bounds);
        assert!((vertices[0].position[0].abs() - 0.5).abs() < f32::EPSILON);
        assert!((vertices[0].position[1] - 1.0).abs() < f32::EPSILON);
        let frame = Arc::new(PreviewFrame {
            pts_us: 0,
            root_node_hash: [0; 32],
            slot: 0,
            image: Arc::new(kerframe_render::RgbaFrame {
                width: 2,
                height: 2,
                data: vec![255; 16],
            }),
        });
        let mut program = PlayerProgram::new(None, Color::BLACK);
        program.set_frame(Some(Arc::clone(&frame)));
        let primitive = PlayerPrimitive::new(Some(frame), Color::BLACK);
        let _ = format!("{primitive:?}");
        let registry = ThemeRegistry::builtin();
        let tokens =
            registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
        let meters = Arc::new(|| {
            Some(PlaybackMeters {
                vu_left: 0.5,
                vu_right: 0.25,
                loudness: LoudnessReading {
                    momentary_lufs: Some(-14.0),
                    ..LoudnessReading::default()
                },
            })
        });
        let _meters = MetersProgram::new(tokens, meters, Arc::new(|| false));
        Ok(())
    }

    #[test]
    fn meters_comparison_treats_stable_nan_as_unchanged() {
        let nan_meters = PlaybackMeters {
            vu_left: f32::NAN,
            vu_right: 0.25,
            loudness: LoudnessReading {
                momentary_lufs: Some(f64::NAN),
                short_term_lufs: None,
                integrated_lufs: Some(-14.0),
                true_peak_dbtp: Some(f64::NAN),
            },
        };
        assert!(!meters_changed(Some(nan_meters), Some(nan_meters)));
        assert!(meters_changed(
            Some(nan_meters),
            Some(PlaybackMeters::default())
        ));
        assert!(!meters_changed(None, None));
        assert!(meters_changed(None, Some(nan_meters)));
    }

    #[test]
    fn player_and_peaks_pipelines_compile_on_headless_device()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(gpu) = kerframe_render::GpuContext::new() else {
            return Ok(());
        };
        use iced::widget::shader::Pipeline;
        let _player = super::PlayerPipeline::new(
            gpu.device(),
            gpu.queue(),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        let _peaks = crate::gpu_primitives::PeaksPipeline::new(
            gpu.device(),
            gpu.queue(),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        let _filmstrip = crate::gpu_primitives::FilmstripPipeline::new(
            gpu.device(),
            gpu.queue(),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        Ok(())
    }

    #[test]
    fn player_holds_last_texture_while_waiting_and_clears_for_empty_or_new_session()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(gpu) = kerframe_render::GpuContext::new() else {
            return Ok(());
        };
        use super::{PlayerFrameState, PlayerPipeline, PlayerPrimitive};
        use iced::widget::shader::{Pipeline, Primitive, Viewport};

        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let mut pipeline = PlayerPipeline::new(gpu.device(), gpu.queue(), format);
        let bounds = iced::Rectangle {
            x: 10.0,
            y: 20.0,
            width: 160.0,
            height: 90.0,
        };
        let viewport = Viewport::with_physical_size(iced::Size::new(160, 90), 1.0);
        let frame = Arc::new(PreviewFrame {
            pts_us: 0,
            root_node_hash: [7; 32],
            slot: 0,
            image: Arc::new(kerframe_render::RgbaFrame {
                width: 2,
                height: 2,
                data: vec![255; 16],
            }),
        });
        let show =
            PlayerPrimitive::from_state(PlayerFrameState::Frame(Arc::clone(&frame)), Color::BLACK)
                .with_session(7);
        show.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert!(pipeline.frame_key.is_some());
        assert_eq!(pipeline.upload_count, 1);
        let key_after_first = pipeline.frame_key;
        drop(show);

        // Waiting keeps the uploaded GPU texture without re-uploading.
        let waiting =
            PlayerPrimitive::from_state(PlayerFrameState::Waiting, Color::BLACK).with_session(7);
        for _ in 0..4 {
            waiting.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
            assert_eq!(pipeline.frame_key, key_after_first);
        }
        assert_eq!(pipeline.upload_count, 1);

        let rerendered = Arc::new(PreviewFrame {
            image: Arc::new((*frame.image).clone()),
            ..(*frame).clone()
        });
        let show_again =
            PlayerPrimitive::from_state(PlayerFrameState::Frame(rerendered), Color::BLACK)
                .with_session(7);
        show_again.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert_eq!(pipeline.upload_count, 1);

        // Explicit clear (empty project) drops the texture; waiting afterwards stays cleared.
        let clear =
            PlayerPrimitive::from_state(PlayerFrameState::Clear, Color::BLACK).with_session(7);
        clear.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert!(pipeline.frame_key.is_none());
        waiting.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert!(pipeline.frame_key.is_none());

        // A session switch (project replacement) never shows the previous project's texture,
        // even if the frame hash/points match.
        show_again.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert!(pipeline.frame_key.is_some());
        let waiting_new =
            PlayerPrimitive::from_state(PlayerFrameState::Waiting, Color::BLACK).with_session(8);
        waiting_new.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert!(pipeline.frame_key.is_none());
        let new_session_show =
            PlayerPrimitive::from_state(PlayerFrameState::Frame(Arc::clone(&frame)), Color::BLACK)
                .with_session(8);
        new_session_show.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert!(pipeline.frame_key.is_some());
        assert_eq!(pipeline.upload_count, 3);
        Ok(())
    }

    #[test]
    fn meters_canvas_does_not_self_redraw_when_paused_but_schedules_in_playback()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::MetersProgram;
        use crate::theme::{ThemeOverrides, ThemeRegistry};
        use iced::widget::canvas;
        let registry = ThemeRegistry::builtin();
        let tokens =
            registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
        let playing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&playing);
        let meters = MetersProgram::new(
            tokens,
            Arc::new(|| {
                Some(PlaybackMeters {
                    vu_left: 0.5,
                    vu_right: 0.25,
                    ..PlaybackMeters::default()
                })
            }),
            Arc::new(move || flag.load(std::sync::atomic::Ordering::Acquire)),
        );
        let mut state = Default::default();
        let bounds = iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 48.0,
        };
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        assert!(
            <MetersProgram as canvas::Program<()>>::update(
                &meters,
                &mut state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Unavailable,
            )
            .is_none()
        );
        playing.store(true, std::sync::atomic::Ordering::Release);
        assert!(
            <MetersProgram as canvas::Program<()>>::update(
                &meters,
                &mut state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Unavailable,
            )
            .is_some()
        );
        Ok(())
    }
}
