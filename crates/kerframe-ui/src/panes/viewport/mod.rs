//! Preview player shader widget and lock-free VU/LUFS meter widget.

pub mod overlay;

pub use overlay::{
    CanvasMapping, GizmoEdit, GizmoEditValue, GizmoHandle, OverlayInstance, OverlayState,
    PlayerOverlayPipeline, PlayerOverlayPrimitive, PlayerOverlayProgram, SafeZoneMode,
    ViewportDisplayOptions,
};

use std::mem::size_of;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use iced::widget::canvas::{self, Frame};
use iced::widget::shader::{self, Pipeline, Primitive, Viewport};
use iced::{Color, Point, Rectangle, Size, Theme};
use kerframe_render::PreviewSlotLease;
use kerframe_session::PreviewFrame;
use kerframe_session::audio::PlaybackMeters;

use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::theme::{HexColor, ThemeTokens};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct PlayerVertex {
    position: [f32; 2],
    uv: [f32; 2],
    linear_background: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct BackgroundVertex {
    position: [f32; 2],
    color: [f32; 4],
}

const PLAYER_WGSL: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/player.wgsl"));
const BACKGROUND_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/player_background.wgsl"
));

pub struct PlayerPipeline {
    pipeline: wgpu::RenderPipeline,
    vertex_buffer: wgpu::Buffer,
    background_pipeline: wgpu::RenderPipeline,
    background_buffer: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    bind_group: Option<wgpu::BindGroup>,
    current_lease: Option<PreviewSlotLease>,
    frame_key: Option<PlayerFrameKey>,
    active_session: Option<u64>,
    bind_group_count: u64,
    sampled_size: (u32, u32),
    last_bounds: Option<(u32, u32, Option<(u32, u32, bool)>, u32)>,
    last_background: Option<Color>,
    linear_background: [f32; 4],
    srgb_target: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PlayerFrameKey {
    session: u64,
    root_node_hash: [u8; 32],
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
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let fragment_entry = if format.is_srgb() {
            "fs_main"
        } else {
            "fs_main_encode"
        };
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
        let pipeline = player_render_pipeline(device, format, fragment_entry, &shader, &layout);
        let background_pipeline = player_background_pipeline(device, format);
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kerframe-player-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        Self {
            pipeline,
            vertex_buffer,
            background_pipeline,
            background_buffer,
            layout,
            sampler,
            bind_group: None,
            current_lease: None,
            frame_key: None,
            active_session: None,
            bind_group_count: 0,
            sampled_size: (1, 1),
            last_bounds: None,
            last_background: None,
            linear_background: [0.0; 4],
            srgb_target: format.is_srgb(),
        }
    }
}

fn player_render_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    fragment_entry: &str,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kerframe-player-pipeline-layout"),
        bind_group_layouts: &[layout],
        push_constant_ranges: &[],
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kerframe-player-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<PlayerVertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(fragment_entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // The UNORM entry point already composites over the viewport in linear light.
                    blend: format.is_srgb().then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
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

fn player_background_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let background_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("kerframe-player-background-shader"),
        source: wgpu::ShaderSource::Wgsl(BACKGROUND_WGSL.into()),
    });
    let background_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kerframe-player-background-layout"),
        bind_group_layouts: &[],
        push_constant_ranges: &[],
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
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
    })
}

fn sync_player_background(
    pipeline: &mut PlayerPipeline,
    queue: &wgpu::Queue,
    background_color: Color,
) {
    if pipeline.last_background != Some(background_color) {
        let color = background_color;
        pipeline.linear_background = color.into_linear();
        pipeline.last_bounds = None;
        let background = background_square_vertices(if pipeline.srgb_target {
            pipeline.linear_background
        } else {
            [color.r, color.g, color.b, color.a]
        });
        queue.write_buffer(
            &pipeline.background_buffer,
            0,
            bytemuck::cast_slice(&background),
        );
        pipeline.last_background = Some(background_color);
    }
}

fn background_square_vertices(color: [f32; 4]) -> [BackgroundVertex; 6] {
    let vertex = |x: f32, y: f32| BackgroundVertex {
        position: [x, y],
        color,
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

fn fit_vertices(
    frame_width: u32,
    frame_height: u32,
    bounds: &Rectangle,
    linear_background: [f32; 4],
) -> [PlayerVertex; 6] {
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
        linear_background,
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
    canvas_size: Option<(u32, u32, bool)>,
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
            canvas_size: None,
            background,
        }
    }

    #[must_use]
    pub fn from_state(state: PlayerFrameState, background: Color) -> Self {
        Self {
            state,
            session: 0,
            canvas_size: None,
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
        sync_player_background(pipeline, queue, self.background);
        if pipeline.active_session != Some(self.session) {
            pipeline.active_session = Some(self.session);
            pipeline.frame_key = None;
            pipeline.bind_group = None;
            pipeline.current_lease = None;
            pipeline.last_bounds = None;
        }
        let dpi = _viewport.scale_factor();
        let bounds_key = (
            bounds.width.to_bits(),
            bounds.height.to_bits(),
            self.canvas_size,
            dpi.to_bits(),
        );
        let vertices_for = |width, height| {
            let (w, h, native) = self.canvas_size.unwrap_or((width, height, false));
            let mut vertices = fit_vertices(w, h, bounds, pipeline.linear_background);
            if native {
                for v in &mut vertices {
                    v.position[0] =
                        v.position[0].signum() * w as f32 / (bounds.width * dpi).max(1.);
                    v.position[1] =
                        v.position[1].signum() * h as f32 / (bounds.height * dpi).max(1.);
                }
            }
            vertices
        };
        match &self.state {
            PlayerFrameState::Clear => {
                pipeline.frame_key = None;
                pipeline.bind_group = None;
                pipeline.current_lease = None;
            }
            PlayerFrameState::Waiting => {
                if pipeline.frame_key.is_some() && pipeline.last_bounds != Some(bounds_key) {
                    let (width, height) = pipeline.sampled_size;
                    let vertices = vertices_for(width, height);
                    queue.write_buffer(&pipeline.vertex_buffer, 0, bytemuck::cast_slice(&vertices));
                    pipeline.last_bounds = Some(bounds_key);
                }
            }
            PlayerFrameState::Frame(frame) => {
                let image = &frame.image;
                if image.width == 0 || image.height == 0 {
                    pipeline.frame_key = None;
                    pipeline.bind_group = None;
                    pipeline.current_lease = None;
                    return;
                }
                let key = PlayerFrameKey {
                    session: self.session,
                    root_node_hash: frame.root_node_hash,
                    width: image.width,
                    height: image.height,
                };
                let new_frame = pipeline.frame_key != Some(key);
                if pipeline.sampled_size != (image.width, image.height)
                    || pipeline.last_bounds != Some(bounds_key)
                {
                    let vertices = vertices_for(image.width, image.height);
                    queue.write_buffer(&pipeline.vertex_buffer, 0, bytemuck::cast_slice(&vertices));
                    pipeline.last_bounds = Some(bounds_key);
                }
                if !new_frame {
                    return;
                }
                // Bind the worker's texture view directly: no CPU upload and no extra texture.
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("kerframe-player-bind-group"),
                    layout: &pipeline.layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&image.texture_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&pipeline.sampler),
                        },
                    ],
                });
                let lease = image.lease();
                let old_bind_group = pipeline.bind_group.replace(bind_group);
                let old_lease = pipeline.current_lease.take();
                pipeline.current_lease = lease;
                pipeline.sampled_size = (image.width, image.height);
                pipeline.frame_key = Some(key);
                pipeline.bind_group_count = pipeline.bind_group_count.saturating_add(1);
                drop(old_bind_group);
                drop(old_lease);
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
        let Some(bind_group) = pipeline.bind_group.as_ref() else {
            return true;
        };
        if let Some(lease) = pipeline.current_lease.as_ref() {
            lease.mark_used_upcoming();
        }
        render_pass.set_pipeline(&pipeline.pipeline);
        render_pass.set_bind_group(0, bind_group, &[]);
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
    canvas_size: Option<(u32, u32, bool)>,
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
    pub(crate) fn with_canvas(mut self, (width, height): (u32, u32), native: bool) -> Self {
        self.canvas_size = Some((width, height, native));
        self
    }

    #[must_use]
    pub fn new(frame: Option<Arc<PreviewFrame>>, background: Color) -> Self {
        Self {
            frame,
            live: None,
            canvas_size: None,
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
            canvas_size: None,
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
        let mut primitive = match &self.live {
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
        };
        primitive.canvas_size = self.canvas_size;
        primitive
    }
}

pub(crate) const METERS_PANEL_VERTICAL_PADDING: f32 = 4.0;

const METERS_WIDTH: f32 = 64.0;
const METERS_COMPACT_WIDTH: f32 = 56.0;
const METERS_NORMAL_TOP: f32 = 4.0;
const METERS_NORMAL_LED_HEIGHT: f32 = 7.0;
const METERS_NORMAL_LED_GAP: f32 = 8.0;
const METERS_NORMAL_LINE_FACTOR: f32 = 1.25;
const METERS_NORMAL_LUFS_GAP: f32 = 3.0;
const METERS_LUFS_TOP_GAP: f32 = 4.0;
const METERS_NORMAL_INNER_PADDING: f32 = 4.0;
const METERS_NORMAL_TICK_WIDTH: f32 = 26.0;
const METERS_NORMAL_GAP: f32 = 4.0;
const METERS_COMPACT_TOP: f32 = 2.0;
const METERS_COMPACT_LED_HEIGHT: f32 = 5.0;
const METERS_COMPACT_LED_GAP: f32 = 4.0;
const METERS_COMPACT_LINE_FACTOR: f32 = 1.12;
const METERS_COMPACT_LINE_BOTTOM: f32 = 1.0;
const METERS_COMPACT_INNER_PADDING: f32 = 3.0;
const METERS_COMPACT_TICK_WIDTH: f32 = 24.0;
const METERS_COMPACT_GAP: f32 = 3.0;
const METERS_COMPACT_THRESHOLD: f32 = 60.0;
const METERS_MIN_TICK_HEIGHT: f32 = 24.0;

pub(crate) fn meters_compact_for_canvas_height(height: f32, scale: f32) -> bool {
    let normal_bars_top =
        (METERS_NORMAL_TOP + METERS_NORMAL_LED_HEIGHT + METERS_NORMAL_LED_GAP) * scale;
    let normal_lufs_height = (style::FONT_HUD * METERS_NORMAL_LINE_FACTOR * 4.0
        + METERS_NORMAL_LUFS_GAP
        + METERS_LUFS_TOP_GAP)
        * scale;
    height - normal_bars_top - normal_lufs_height < METERS_COMPACT_THRESHOLD * scale
}

pub(crate) fn meters_width_for_timeline_height(timeline_height: f32, scale: f32) -> f32 {
    let canvas_height = (timeline_height - 2.0 * METERS_PANEL_VERTICAL_PADDING * scale).max(1.0);
    let compact = meters_compact_for_canvas_height(canvas_height, scale);
    if compact {
        METERS_COMPACT_WIDTH * scale
    } else {
        METERS_WIDTH * scale
    }
}

/// Draws segmented stereo Peak/VU bars, per-channel clip LEDs and compact LUFS readings.
pub struct MetersProgram {
    tokens: ThemeTokens,
    meters: Arc<dyn Fn() -> Option<PlaybackMeters> + Send + Sync>,
    is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
    generation: Arc<dyn Fn() -> u64 + Send + Sync>,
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
            generation: Arc::new(|| 0),
        }
    }

    #[must_use]
    pub fn with_generation(mut self, generation: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        self.generation = generation;
        self
    }

    fn layout(&self, bounds: Rectangle, state: &MetersState) -> MetersLayout {
        let tokens = &self.tokens;
        let scale = tokens.ui_scale;
        let width = bounds.width.max(1.0);
        let height = bounds.height.max(1.0);
        let compact = meters_compact_for_canvas_height(height, scale);
        let (padding, top, led_height, led_gap, line_height, lufs_height, tick_width, gap) =
            if compact {
                let line_height = style::FONT_HUD * METERS_COMPACT_LINE_FACTOR * scale;
                (
                    METERS_COMPACT_INNER_PADDING * scale,
                    METERS_COMPACT_TOP * scale,
                    METERS_COMPACT_LED_HEIGHT * scale,
                    METERS_COMPACT_LED_GAP * scale,
                    line_height,
                    line_height * 3.0
                        + (style::FONT_HUD + METERS_COMPACT_LINE_BOTTOM + METERS_LUFS_TOP_GAP)
                            * scale,
                    METERS_COMPACT_TICK_WIDTH * scale,
                    METERS_COMPACT_GAP * scale,
                )
            } else {
                (
                    METERS_NORMAL_INNER_PADDING * scale,
                    METERS_NORMAL_TOP * scale,
                    METERS_NORMAL_LED_HEIGHT * scale,
                    METERS_NORMAL_LED_GAP * scale,
                    style::FONT_HUD * METERS_NORMAL_LINE_FACTOR * scale,
                    (style::FONT_HUD * METERS_NORMAL_LINE_FACTOR * 4.0
                        + METERS_NORMAL_LUFS_GAP
                        + METERS_LUFS_TOP_GAP)
                        * scale,
                    METERS_NORMAL_TICK_WIDTH * scale,
                    METERS_NORMAL_GAP * scale,
                )
            };
        let bars_top = top + led_height + led_gap;
        let bars_bottom = (height - lufs_height).max(bars_top + 1.0);
        let bar_height = (bars_bottom - bars_top).max(1.0);
        let bars_left = padding + tick_width + gap;
        let bar_width = ((width - bars_left - padding - gap) * 0.5).max(1.0);
        let left_bar_x = bars_left;
        let right_bar_x = bars_left + bar_width + gap;
        let _ = state;
        MetersLayout {
            scale,
            compact,
            padding,
            top,
            led_height,
            bars_top,
            bar_height,
            line_height,
            lufs_top: bars_bottom,
            left_bar_x,
            right_bar_x,
            bar_width,
        }
    }

    fn draw_bars(&self, frame: &mut Frame, bounds: Size, state: &MetersState) {
        let tokens = &self.tokens;
        frame.fill_rectangle(Point::ORIGIN, bounds, tokens.ui.bg_panel.to_iced());
        let playing = (self.is_playing)();
        let meters = visible_meters(state.last, playing);
        let layout = self.layout(Rectangle::with_size(bounds), state);
        let s = layout.scale;
        self.draw_meter_column(
            frame,
            &layout,
            meters.vu_left,
            state.clipped_left,
            layout.left_bar_x,
        );
        self.draw_meter_column(
            frame,
            &layout,
            meters.vu_right,
            state.clipped_right,
            layout.right_bar_x,
        );
        self.draw_meter_ticks(
            frame,
            &layout,
            layout.left_bar_x,
            layout.right_bar_x + layout.bar_width,
            s,
        );
        self.draw_lufs_readings(frame, bounds, &layout, &meters, s);
    }

    fn draw_meter_column(
        &self,
        frame: &mut Frame,
        layout: &MetersLayout,
        level: f32,
        clipped: bool,
        bar_x: f32,
    ) {
        let tokens = &self.tokens;
        let led_color = if clipped {
            tokens.nle.meter_clip
        } else {
            tokens.ui.bg_hover
        };
        frame.fill_rectangle(
            Point::new(bar_x, layout.top),
            Size::new(layout.bar_width, layout.led_height),
            led_color.to_iced(),
        );
        frame.fill_rectangle(
            Point::new(bar_x, layout.bars_top),
            Size::new(layout.bar_width, layout.bar_height),
            tokens.ui.bg_surface.to_iced(),
        );
        let db = if level.is_finite() && level > 0.0 {
            20.0 * level.log10()
        } else {
            -60.0
        };
        let top_db = db.clamp(-60.0, 0.0);
        let y_of = |value: f32| {
            layout.bars_top + layout.bar_height * ((0.0 - value.clamp(-60.0, 0.0)) / 60.0)
        };
        let draw_segment = |frame: &mut Frame, from_db: f32, to_db: f32, color: HexColor| {
            let low = from_db.max(-60.0);
            let high = top_db.min(to_db);
            if high > low {
                let y_top = y_of(high);
                let y_bottom = y_of(low);
                frame.fill_rectangle(
                    Point::new(bar_x, y_top),
                    Size::new(layout.bar_width, (y_bottom - y_top).max(0.0)),
                    color.to_iced(),
                );
            }
        };
        draw_segment(frame, -60.0, -6.0, tokens.nle.meter_green);
        draw_segment(frame, -6.0, -1.0, tokens.nle.meter_yellow);
        draw_segment(frame, -1.0, 0.0, tokens.nle.meter_red);
    }

    fn draw_meter_ticks(
        &self,
        frame: &mut Frame,
        layout: &MetersLayout,
        bars_left: f32,
        bars_right: f32,
        s: f32,
    ) {
        let tokens = &self.tokens;
        if layout.bar_height < METERS_MIN_TICK_HEIGHT * s {
            return;
        }
        let label_spacing = if layout.compact { 12.0 * s } else { 14.0 * s };
        let mut last_tick_y: Option<f32> = None;
        for db in [0.0_f32, -6.0, -12.0, -24.0, -48.0] {
            let y = layout.bars_top + layout.bar_height * ((-db) / 60.0);
            if last_tick_y.is_some_and(|previous| y - previous < label_spacing) {
                continue;
            }
            last_tick_y = Some(y);
            frame.fill_rectangle(
                Point::new(bars_left, y),
                Size::new((bars_right - bars_left).max(0.0), 1.0),
                tokens.nle.ruler_tick.to_iced(),
            );
            let label_text = if db == 0.0 {
                "0".to_owned()
            } else {
                format!("{db:.0}")
            };
            let mut label = canvas::Text::from(label_text);
            label.position = Point::new(bars_left - 4. * s, (y - 6.0 * s).max(0.0));
            label.align_x = iced::alignment::Horizontal::Right.into();
            label.size = (10. * s).into();
            label.font = fonts::GEIST_MONO;
            label.color = tokens.nle.ruler_text.to_iced();
            frame.fill_text(label);
        }
    }

    fn draw_lufs_readings(
        &self,
        frame: &mut Frame,
        bounds: Size,
        layout: &MetersLayout,
        meters: &PlaybackMeters,
        s: f32,
    ) {
        let tokens = &self.tokens;
        frame.fill_rectangle(
            Point::new(0., layout.lufs_top),
            Size::new(bounds.width, tokens.metrics.border_width),
            tokens.ui.border_subtle.to_iced(),
        );
        let lufs_content_top = layout.lufs_top + 3.0 * s;
        let mut title = canvas::Text::from("LUFS");
        title.position = Point::new(layout.padding, lufs_content_top);
        title.size = (style::FONT_HUD * s).into();
        title.font = fonts::GEIST_MONO;
        title.color = tokens.ui.text_muted.to_iced();
        frame.fill_text(title);
        let readings = [
            ("M", meters.loudness.momentary_lufs),
            ("S", meters.loudness.short_term_lufs),
            ("I", meters.loudness.integrated_lufs),
        ];
        for (index, (prefix, value)) in readings.into_iter().enumerate() {
            let text = match value {
                Some(value) if value.is_finite() => format!("{prefix} {value:.1}"),
                _ => format!("{prefix} --"),
            };
            let mut label = canvas::Text::from(text);
            label.position = Point::new(
                layout.padding,
                lufs_content_top + layout.line_height * (index as f32 + 1.0),
            );
            label.color = tokens.ui.text_primary.to_iced();
            label.size = (10. * s).into();
            label.font = fonts::GEIST_MONO;
            label.max_width = (bounds.width - layout.padding * 2.0).max(1.0);
            frame.fill_text(label);
        }
    }
}

struct MetersLayout {
    scale: f32,
    compact: bool,
    padding: f32,
    top: f32,
    led_height: f32,
    bars_top: f32,
    bar_height: f32,
    line_height: f32,
    lufs_top: f32,
    left_bar_x: f32,
    right_bar_x: f32,
    bar_width: f32,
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

fn visible_meters(meters: Option<PlaybackMeters>, playing: bool) -> PlaybackMeters {
    let mut visible = meters.unwrap_or_default();
    if !playing {
        visible.vu_left = 0.0;
        visible.vu_right = 0.0;
        visible.loudness.momentary_lufs = None;
        visible.loudness.short_term_lufs = None;
    }
    visible
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipLedSide {
    Left,
    Right,
}

impl MetersLayout {
    fn clip_led_at(&self, position: Point) -> Option<ClipLedSide> {
        if position.y < self.top || position.y > self.top + self.led_height {
            return None;
        }
        let in_left =
            position.x >= self.left_bar_x && position.x <= self.left_bar_x + self.bar_width;
        let in_right =
            position.x >= self.right_bar_x && position.x <= self.right_bar_x + self.bar_width;
        if in_right {
            Some(ClipLedSide::Right)
        } else if in_left {
            Some(ClipLedSide::Left)
        } else {
            None
        }
    }
}

#[derive(Default)]
pub struct MetersState {
    clipped_left: bool,
    clipped_right: bool,
    generation: u64,
    last: Option<PlaybackMeters>,
    was_playing: bool,
}

impl<Message> canvas::Program<Message> for MetersProgram {
    type State = MetersState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if matches!(
            event,
            canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left))
        ) && let Some(position) = cursor.position_in(bounds)
        {
            let layout = self.layout(bounds, state);
            if let Some(side) = layout.clip_led_at(position) {
                match side {
                    ClipLedSide::Left => state.clipped_left = false,
                    ClipLedSide::Right => state.clipped_right = false,
                }
                return Some(canvas::Action::request_redraw().and_capture());
            }
        }
        if matches!(
            event,
            canvas::Event::Window(iced::window::Event::RedrawRequested(_))
        ) {
            let generation = (self.generation)();
            if generation != state.generation {
                state.generation = generation;
                state.clipped_left = false;
                state.clipped_right = false;
                state.last = None;
                state.was_playing = false;
            }
            let playing = (self.is_playing)();
            let was_playing = state.was_playing;
            let current = (self.meters)();
            if playing || was_playing {
                state.clipped_left |=
                    current.is_some_and(|m| m.vu_left.is_finite() && m.vu_left > 1.0);
                state.clipped_right |=
                    current.is_some_and(|m| m.vu_right.is_finite() && m.vu_right > 1.0);
            }
            if (playing || current.is_some() || state.last.is_none())
                && meters_changed(state.last, current)
            {
                state.last = current;
            }
            state.was_playing = playing;
            if playing {
                return Some(canvas::Action::request_redraw_at(
                    iced::time::Instant::now() + std::time::Duration::from_millis(8),
                ));
            }
            if was_playing {
                return Some(canvas::Action::request_redraw());
            }
        }
        None
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> iced::mouse::Interaction {
        let Some(position) = cursor.position_in(bounds) else {
            return iced::mouse::Interaction::None;
        };
        let layout = self.layout(bounds, state);
        if layout.clip_led_at(position).is_some() {
            iced::mouse::Interaction::Pointer
        } else {
            iced::mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        self.draw_bars(&mut frame, bounds.size(), state);
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests;
