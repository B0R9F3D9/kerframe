//! Preview player shader widget and lock-free VU/LUFS meter widget.

use std::mem::size_of;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use iced::widget::canvas::{self, Frame};
use iced::widget::shader::{self, Pipeline, Primitive, Viewport};
use iced::{Color, Point, Rectangle, Size, Theme};
use kerframe_audio::PlaybackMeters;
use kerframe_render::{PreviewFrame, PreviewSlotLease};

use crate::fonts;
use crate::style;
use crate::theme::{HexColor, ThemeTokens};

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

const PLAYER_WGSL: &str = include_str!("../../../shaders/player.wgsl");
const BACKGROUND_WGSL: &str = include_str!("../../../shaders/player_background.wgsl");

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
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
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
        if pipeline.last_background != Some(self.background) {
            let color = self.background;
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
            pipeline.last_background = Some(self.background);
        }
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

        for (index, (level, clipped, bar_x)) in [
            (meters.vu_left, state.clipped_left, layout.left_bar_x),
            (meters.vu_right, state.clipped_right, layout.right_bar_x),
        ]
        .into_iter()
        .enumerate()
        {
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
            let _ = index;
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

        let bars_left = layout.left_bar_x;
        let bars_right = layout.right_bar_x + layout.bar_width;
        if layout.bar_height >= METERS_MIN_TICK_HEIGHT * s {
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
mod tests {
    use std::sync::Arc;

    use iced::Color;
    use kerframe_audio::{LoudnessReading, PlaybackMeters};
    use kerframe_render::{GpuContext, GpuPreviewImage, PreviewFrame};

    use super::{MetersProgram, PlayerPrimitive, PlayerProgram, fit_vertices, meters_changed};
    use crate::theme::{ThemeOverrides, ThemeRegistry};

    fn detached_frame(
        gpu: &GpuContext,
        width: u32,
        height: u32,
        root_node_hash: [u8; 32],
        slot: usize,
        frame_id: u64,
    ) -> Arc<PreviewFrame> {
        let texture = gpu.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kerframe-player-test-frame"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Arc::new(PreviewFrame {
            pts_us: 0,
            root_node_hash,
            slot,
            image: GpuPreviewImage::new_detached(view, width, height, slot, frame_id),
        })
    }

    #[test]
    fn square_source_in_widescreen_viewport() {
        let (w, h) = crate::preview_control::fit_viewport((1280, 720), (540, 540));
        assert_eq!((w, h), (720, 720));
        let bounds = iced::Rectangle::with_size(iced::Size::new(1280., 720.));
        let v = fit_vertices(w, h, &bounds, Color::BLACK.into_linear());
        assert_eq!(
            v[0].position[0].abs() * 1280.,
            v[0].position[1].abs() * 720.
        );
    }
    #[test]
    fn player_layout_preserves_aspect_ratio_and_updates_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        let bounds = iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 200.0,
        };
        let vertices = fit_vertices(100, 100, &bounds, Color::BLACK.into_linear());
        assert!((vertices[0].position[0].abs() - 0.5).abs() < f32::EPSILON);
        assert!((vertices[0].position[1] - 1.0).abs() < f32::EPSILON);
        let Ok(gpu) = GpuContext::new() else {
            return Ok(());
        };
        let frame = detached_frame(&gpu, 2, 2, [0; 32], 0, 1);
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
        let Ok(gpu) = GpuContext::new() else {
            return Ok(());
        };
        use iced::widget::shader::Pipeline;
        let _player = super::PlayerPipeline::new(
            gpu.device(),
            gpu.queue(),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        let _player_non_srgb =
            super::PlayerPipeline::new(gpu.device(), gpu.queue(), wgpu::TextureFormat::Rgba8Unorm);
        let _peaks = crate::gpu_primitives::PeaksPipeline::new(
            gpu.device(),
            gpu.queue(),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        let _filmstrip = crate::gpu_primitives::FilmstripPipeline::<0>::new(
            gpu.device(),
            gpu.queue(),
            wgpu::TextureFormat::Rgba8UnormSrgb,
        );
        Ok(())
    }

    #[test]
    fn player_holds_last_texture_while_waiting_and_clears_for_empty_or_new_session()
    -> Result<(), Box<dyn std::error::Error>> {
        let Ok(gpu) = GpuContext::new() else {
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
        let frame = detached_frame(&gpu, 2, 2, [7; 32], 0, 11);
        let show =
            PlayerPrimitive::from_state(PlayerFrameState::Frame(Arc::clone(&frame)), Color::BLACK)
                .with_session(7);
        show.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert!(pipeline.frame_key.is_some());
        assert_eq!(pipeline.bind_group_count, 1);
        let key_after_first = pipeline.frame_key;
        drop(show);

        // Waiting keeps the bound GPU texture without rebuilding the bind group.
        let waiting =
            PlayerPrimitive::from_state(PlayerFrameState::Waiting, Color::BLACK).with_session(7);
        for _ in 0..4 {
            waiting.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
            assert_eq!(pipeline.frame_key, key_after_first);
        }
        assert_eq!(pipeline.bind_group_count, 1);

        let rerendered = Arc::new(PreviewFrame {
            image: frame.image.clone(),
            ..(*frame).clone()
        });
        let show_again =
            PlayerPrimitive::from_state(PlayerFrameState::Frame(rerendered), Color::BLACK)
                .with_session(7);
        show_again.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert_eq!(pipeline.bind_group_count, 1);
        // A new frame object with the same root_node_hash keeps the cached bind group.
        let same_hash_next_frame = detached_frame(&gpu, 2, 2, [7; 32], 1, 12);
        let same_hash_show = PlayerPrimitive::from_state(
            PlayerFrameState::Frame(same_hash_next_frame),
            Color::BLACK,
        )
        .with_session(7);
        same_hash_show.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert_eq!(pipeline.bind_group_count, 1);

        // Explicit clear (empty project) drops the bind group/lease; waiting stays cleared.
        let clear =
            PlayerPrimitive::from_state(PlayerFrameState::Clear, Color::BLACK).with_session(7);
        clear.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert!(pipeline.frame_key.is_none());
        assert!(pipeline.bind_group.is_none());
        assert!(pipeline.current_lease.is_none());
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
        assert_eq!(pipeline.bind_group_count, 3);
        Ok(())
    }

    #[test]
    fn player_program_requests_redraw_only_while_playing_or_waiting()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::widget::shader;
        let state = Arc::new(|_playhead: kerframe_core::TimeUs| super::PlayerFrameState::Clear);
        let playhead: Arc<dyn Fn() -> kerframe_core::TimeUs + Send + Sync> = Arc::new(|| 0);
        let playing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waiting = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let playing_flag = Arc::clone(&playing);
        let waiting_flag = Arc::clone(&waiting);
        let program = PlayerProgram::live_state(
            state,
            playhead,
            Arc::new(move || playing_flag.load(std::sync::atomic::Ordering::Acquire)),
            Arc::new(move || waiting_flag.load(std::sync::atomic::Ordering::Acquire)),
            1,
            Color::BLACK,
        );
        let mut widget_state = ();
        let bounds = iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 50.0,
        };
        let event = iced::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        let paused_update = <PlayerProgram as shader::Program<()>>::update(
            &program,
            &mut widget_state,
            &event,
            bounds,
            iced::mouse::Cursor::Unavailable,
        );
        assert!(
            paused_update.is_none(),
            "paused, up-to-date player must not request redraws (0 FPS idle)"
        );
        waiting.store(true, std::sync::atomic::Ordering::Release);
        let waiting_update = <PlayerProgram as shader::Program<()>>::update(
            &program,
            &mut widget_state,
            &event,
            bounds,
            iced::mouse::Cursor::Unavailable,
        );
        assert!(
            waiting_update.is_some(),
            "a pending paused frame keeps redraws scheduled until ready"
        );
        waiting.store(false, std::sync::atomic::Ordering::Release);
        playing.store(true, std::sync::atomic::Ordering::Release);
        let playing_update = <PlayerProgram as shader::Program<()>>::update(
            &program,
            &mut widget_state,
            &event,
            bounds,
            iced::mouse::Cursor::Unavailable,
        );
        assert!(
            playing_update.is_some(),
            "playback schedules the next redraw on RedrawRequested"
        );
        Ok(())
    }

    #[test]
    fn meters_canvas_does_not_self_redraw_when_paused_but_schedules_in_playback()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{MetersProgram, visible_meters};
        use crate::theme::{ThemeOverrides, ThemeRegistry};
        use iced::widget::canvas;
        use std::sync::{Mutex, PoisonError};
        let registry = ThemeRegistry::builtin();
        let tokens =
            registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
        let playing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&playing);
        let values = Arc::new(Mutex::new(Some(PlaybackMeters {
            vu_left: 0.5,
            vu_right: 0.25,
            loudness: LoudnessReading {
                momentary_lufs: Some(-8.0),
                short_term_lufs: Some(-10.0),
                integrated_lufs: Some(-14.0),
                true_peak_dbtp: Some(-0.5),
            },
        })));
        let source = Arc::clone(&values);
        let meters = MetersProgram::new(
            tokens,
            Arc::new(move || *source.lock().unwrap_or_else(PoisonError::into_inner)),
            Arc::new(move || flag.load(std::sync::atomic::Ordering::Acquire)),
        );
        let mut state = super::MetersState::default();
        let bounds = iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 105.0,
        };
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        let paused = <MetersProgram as canvas::Program<()>>::update(
            &meters,
            &mut state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        );
        assert!(paused.is_none());
        let visible = visible_meters(state.last, false);
        assert_eq!(visible.vu_left, 0.0);
        assert_eq!(visible.vu_right, 0.0);
        assert_eq!(visible.loudness.momentary_lufs, None);
        assert_eq!(visible.loudness.short_term_lufs, None);
        assert_eq!(visible.loudness.integrated_lufs, Some(-14.0));

        playing.store(true, std::sync::atomic::Ordering::Release);
        *values.lock().unwrap_or_else(PoisonError::into_inner) = Some(PlaybackMeters {
            vu_left: 2.0,
            vu_right: 0.25,
            loudness: LoudnessReading {
                momentary_lufs: Some(-8.0),
                short_term_lufs: Some(-10.0),
                integrated_lufs: Some(-14.0),
                true_peak_dbtp: Some(-0.5),
            },
        });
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
        assert!(state.clipped_left);
        assert!(!state.clipped_right);
        let visible = visible_meters(state.last, true);
        assert_eq!(visible.vu_left, 2.0);
        assert_eq!(visible.loudness.momentary_lufs, Some(-8.0));
        assert_eq!(visible.loudness.short_term_lufs, Some(-10.0));
        assert_eq!(visible.loudness.integrated_lufs, Some(-14.0));

        // Stopping asks for exactly one final redraw, then stays idle while the
        // stale audio snapshot still holds the last playing VU levels.
        playing.store(false, std::sync::atomic::Ordering::Release);
        let final_redraw = <MetersProgram as canvas::Program<()>>::update(
            &meters,
            &mut state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        );
        assert!(final_redraw.is_some());
        assert!(state.clipped_left, "clip latch survives pause/EndOfInput");
        assert!(
            <MetersProgram as canvas::Program<()>>::update(
                &meters,
                &mut state,
                &redraw,
                bounds,
                iced::mouse::Cursor::Unavailable,
            )
            .is_none(),
            "paused meters must not keep scheduling redraws"
        );
        let paused_visible = visible_meters(state.last, false);
        assert_eq!(paused_visible.vu_left, 0.0);
        assert_eq!(paused_visible.vu_right, 0.0);
        assert_eq!(paused_visible.loudness.momentary_lufs, None);
        assert_eq!(paused_visible.loudness.short_term_lufs, None);
        assert_eq!(paused_visible.loudness.integrated_lufs, Some(-14.0));

        // Clicking the clip LEDs clears the latch and a stale snapshot must not
        // re-latch it while stopped.
        let layout = meters.layout(bounds, &state);
        let left_led = iced::Point::new(layout.left_bar_x + 1.0, layout.top + 1.0);
        let right_led = iced::Point::new(layout.right_bar_x + 1.0, layout.top + 1.0);
        let pointer = <MetersProgram as canvas::Program<()>>::mouse_interaction(
            &meters,
            &state,
            bounds,
            iced::mouse::Cursor::Available(left_led),
        );
        assert_eq!(pointer, iced::mouse::Interaction::Pointer);
        let pointer = <MetersProgram as canvas::Program<()>>::mouse_interaction(
            &meters,
            &state,
            bounds,
            iced::mouse::Cursor::Available(right_led),
        );
        assert_eq!(pointer, iced::mouse::Interaction::Pointer);
        let pointer = <MetersProgram as canvas::Program<()>>::mouse_interaction(
            &meters,
            &state,
            bounds,
            iced::mouse::Cursor::Available(iced::Point::new(
                layout.left_bar_x + 1.0,
                layout.bars_top + 4.0,
            )),
        );
        assert_eq!(pointer, iced::mouse::Interaction::None);
        let pointer = <MetersProgram as canvas::Program<()>>::mouse_interaction(
            &meters,
            &state,
            bounds,
            iced::mouse::Cursor::Unavailable,
        );
        assert_eq!(pointer, iced::mouse::Interaction::None);

        let click =
            canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
        assert!(
            <MetersProgram as canvas::Program<()>>::update(
                &meters,
                &mut state,
                &click,
                bounds,
                iced::mouse::Cursor::Available(left_led),
            )
            .is_some()
        );
        assert!(!state.clipped_left);
        assert!(!state.clipped_right);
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
        assert!(
            !state.clipped_left,
            "old peak must not re-latch after reset while paused"
        );
        assert_eq!(
            visible_meters(state.last, false).loudness.integrated_lufs,
            Some(-14.0)
        );

        // Playback still latches a fresh over-0 dBFS peak after reset.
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
        assert!(state.clipped_left);
        Ok(())
    }

    #[test]
    fn compact_meter_layout_keeps_tick_divisions_at_small_heights()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{MetersProgram, MetersState};
        use crate::theme::{ThemeOverrides, ThemeRegistry};
        let registry = ThemeRegistry::builtin();
        for (height, scale, expect_compact) in [
            (105.0_f32, 1.0_f32, true),
            (147.0, 1.5, true),
            (240.0, 1.0, false),
        ] {
            let mut tokens =
                registry.resolve(crate::theme::DEFAULT_THEME_ID, &ThemeOverrides::default())?;
            tokens.ui_scale = scale;
            let program = MetersProgram::new(tokens, Arc::new(|| None), Arc::new(|| false));
            let state = MetersState::default();
            let layout = program.layout(
                iced::Rectangle::with_size(iced::Size::new(110.0 * scale, height)),
                &state,
            );
            assert_eq!(
                layout.compact, expect_compact,
                "height={height} scale={scale}"
            );
            assert!(
                layout.bar_height >= 24.0 * scale,
                "height={height} scale={scale} bar_height={}",
                layout.bar_height
            );
            let label_spacing = if layout.compact {
                12.0 * scale
            } else {
                14.0 * scale
            };
            let mut last_tick_y: Option<f32> = None;
            let mut ticks = 0;
            for db in [0.0_f32, -6.0, -12.0, -24.0, -48.0] {
                let y = layout.bars_top + layout.bar_height * ((-db) / 60.0);
                if last_tick_y.is_some_and(|previous| y - previous < label_spacing) {
                    continue;
                }
                last_tick_y = Some(y);
                ticks += 1;
            }
            assert!(
                ticks >= 3,
                "height={height} scale={scale} ticks={ticks} bar_height={}",
                layout.bar_height
            );
        }
        Ok(())
    }

    fn render_player_midpoint(
        source_pixels: [u8; 8],
        background: Color,
        target_format: wgpu::TextureFormat,
    ) -> Result<[u8; 4], Box<dyn std::error::Error>> {
        let gpu = GpuContext::new()?;
        let device = gpu.device();
        let queue = gpu.queue();
        let source = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("player-color-source"),
            size: wgpu::Extent3d {
                width: 2,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            source.as_image_copy(),
            &source_pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(8),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 2,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let frame = Arc::new(PreviewFrame {
            pts_us: 0,
            root_node_hash: [3; 32],
            slot: 0,
            image: GpuPreviewImage::new_detached(source_view, 2, 1, 0, 1),
        });
        let primitive =
            PlayerPrimitive::from_state(super::PlayerFrameState::Frame(frame), background)
                .with_session(3);
        render_primitive_pixel(&gpu, &primitive, target_format)
    }

    fn render_primitive_pixel<P: iced::widget::shader::Primitive>(
        gpu: &GpuContext,
        primitive: &P,
        target_format: wgpu::TextureFormat,
    ) -> Result<[u8; 4], Box<dyn std::error::Error>> {
        use iced::widget::shader::{Pipeline, Viewport};
        let device = gpu.device();
        let queue = gpu.queue();
        let mut pipeline = P::Pipeline::new(device, queue, target_format);
        let bounds = iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        let viewport = Viewport::with_physical_size(iced::Size::new(1, 1), 1.0);
        primitive.prepare(&mut pipeline, device, queue, &bounds, &viewport);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ui-color-target"),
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
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ui-color-encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ui-color-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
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
            label: Some("ui-color-readback"),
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
        let mut pixels = [mapped[0], mapped[1], mapped[2], mapped[3]];
        if matches!(
            target_format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            pixels.swap(0, 2);
        }
        drop(mapped);
        buffer.unmap();
        Ok(pixels)
    }

    #[test]
    fn player_filters_bilinear_midpoint_in_linear_premultiplied_space()
    -> Result<(), Box<dyn std::error::Error>> {
        // Black opaque + white opaque at 0.5: linear filtering yields 0.5 linear white, whose
        // sRGB target code is ~188 (not the ~128 from filtering encoded values).
        let black_white = render_player_midpoint(
            [0, 0, 0, 255, 255, 255, 255, 255],
            Color::TRANSPARENT,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        )?;
        let expected = (kerframe_render::color::linear_to_srgb(0.5) * 255.0).round() as i32;
        assert!(
            (i32::from(black_white[0]) - expected).abs() <= 1,
            "black/white 0.5 midpoint expected ~{expected}, got {black_white:?}"
        );
        assert!(
            black_white[0] >= 185,
            "double gamma/halo regression: {black_white:?}"
        );
        assert_eq!(black_white[3], 255);

        // White opaque + transparent black edge: stored premultiplied sRGB is decoded and
        // filtered linearly to premultiplied white*0.5 with alpha 0.5 (no dark halo).
        let edge = render_player_midpoint(
            [255, 255, 255, 255, 0, 0, 0, 0],
            Color::TRANSPARENT,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        )?;
        assert!(
            (i32::from(edge[0]) - expected).abs() <= 1,
            "white/transparent midpoint expected ~{expected}, got {edge:?}"
        );
        assert!(
            edge[0] >= 185,
            "dark halo from straight/sRGB filtering: {edge:?}"
        );
        assert!(
            (i32::from(edge[3]) - 128).abs() <= 1,
            "premultiplied alpha midpoint expected ~128, got {edge:?}"
        );
        Ok(())
    }

    #[test]
    fn player_non_srgb_target_branch_encodes_once_without_double_gamma()
    -> Result<(), Box<dyn std::error::Error>> {
        let black_white = render_player_midpoint(
            [0, 0, 0, 255, 255, 255, 255, 255],
            Color::TRANSPARENT,
            wgpu::TextureFormat::Rgba8Unorm,
        )?;
        let expected = (kerframe_render::color::linear_to_srgb(0.5) * 255.0).round() as i32;
        assert!(
            (i32::from(black_white[0]) - expected).abs() <= 1,
            "non-sRGB target black/white midpoint expected ~{expected}, got {black_white:?}"
        );
        let edge = render_player_midpoint(
            [255, 255, 255, 255, 0, 0, 0, 0],
            Color::TRANSPARENT,
            wgpu::TextureFormat::Rgba8Unorm,
        )?;
        assert!(
            (i32::from(edge[0]) - expected).abs() <= 1,
            "non-sRGB target white/transparent midpoint expected ~{expected}, got {edge:?}"
        );
        assert!((i32::from(edge[3]) - 128).abs() <= 1);
        Ok(())
    }

    fn assert_pixel(actual: [u8; 4], expected: [u8; 4], format: wgpu::TextureFormat) {
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(&x, y)| x.abs_diff(y) <= 1),
            "{format:?}: expected {expected:?}, got {actual:?}"
        );
    }

    #[test]
    fn player_blends_over_light_theme_before_encoding() -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_render::color::{linear_to_srgb, srgb_to_linear};
        let background = Color::from_rgb8(242, 188, 128);
        let mut expected = background.into_rgba8();
        for (code, front) in expected[..3].iter_mut().zip([188_u8, 128, 64]) {
            let foreground = srgb_to_linear(f32::from(front) / 255.0);
            let behind = srgb_to_linear(f32::from(*code) / 255.0);
            *code = (linear_to_srgb((foreground + behind) * 0.5) * 255.0).round() as u8;
        }
        for format in [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ] {
            let edge = render_player_midpoint([188, 128, 64, 255, 0, 0, 0, 0], background, format)?;
            assert_pixel(edge, expected, format);
            let transparent = render_player_midpoint([0; 8], background, format)?;
            assert_pixel(transparent, background.into_rgba8(), format);
        }
        Ok(())
    }

    #[test]
    fn player_partial_alpha_background_premultiplies_once_on_srgb_and_unorm_targets()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_render::color::{linear_to_srgb, srgb_to_linear};
        let alpha = 0.5_f32;
        let background = Color::from_rgba8(200, 100, 40, alpha);
        let background_linear = background.into_linear();
        let encode_byte =
            |linear: f32| (linear_to_srgb(linear.clamp(0.0, 1.0)) * 255.0).round() as u8;
        let encode_rgb = |rgb: [f32; 3], alpha: f32| {
            [
                encode_byte(rgb[0]),
                encode_byte(rgb[1]),
                encode_byte(rgb[2]),
                (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        };
        for format in [
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Rgba8Unorm,
        ] {
            // Transparent frame: only the partially transparent background remains. The
            // background must be premultiplied exactly once (background.rgb * alpha), not
            // twice through Color::into_linear plus the shader's alpha multiply.
            let transparent = render_player_midpoint([0; 8], background, format)?;
            let expected_bg = encode_rgb(
                [
                    background_linear[0] * alpha,
                    background_linear[1] * alpha,
                    background_linear[2] * alpha,
                ],
                alpha,
            );
            assert_pixel(transparent, expected_bg, format);
            let double_premultiplied = encode_rgb(
                [
                    background_linear[0] * alpha * alpha,
                    background_linear[1] * alpha * alpha,
                    background_linear[2] * alpha * alpha,
                ],
                alpha,
            );
            assert!(
                transparent
                    .iter()
                    .zip(double_premultiplied)
                    .any(|(actual, double)| actual.abs_diff(double) > 2),
                "{format:?}: background appears double-premultiplied: {transparent:?} vs {double_premultiplied:?}"
            );

            // Semi-transparent frame stored as sRGB-encoded premultiplied linear sample over
            // the same partial-alpha background.
            let source = [128_u8, 128, 128, 128];
            let mixed = render_player_midpoint(
                [
                    source[0], source[1], source[2], source[3], source[0], source[1], source[2],
                    source[3],
                ],
                background,
                format,
            )?;
            let sample_linear = srgb_to_linear(f32::from(source[0]) / 255.0);
            let sample_alpha = f32::from(source[3]) / 255.0;
            let background_premultiplied = [
                background_linear[0] * alpha,
                background_linear[1] * alpha,
                background_linear[2] * alpha,
            ];
            let expected_mixed = encode_rgb(
                [
                    (sample_linear + background_premultiplied[0] * (1.0 - sample_alpha))
                        .clamp(0.0, 1.0),
                    (sample_linear + background_premultiplied[1] * (1.0 - sample_alpha))
                        .clamp(0.0, 1.0),
                    (sample_linear + background_premultiplied[2] * (1.0 - sample_alpha))
                        .clamp(0.0, 1.0),
                ],
                sample_alpha + alpha * (1.0 - sample_alpha),
            );
            assert_pixel(mixed, expected_mixed, format);
        }
        Ok(())
    }

    #[test]
    fn timeline_midtones_match_on_srgb_and_unorm_targets() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::gpu_primitives::{
            ATLAS_TILE_BYTES, FilmstripAtlas, FilmstripInstance, FilmstripPrimitive,
            FilmstripTileUpdate, PeakInstance, PeaksPrimitive,
        };
        let gpu = GpuContext::new()?;
        let color = Color::from_rgb8(64, 128, 192);
        let rgba = color.into_rgba8();
        let tile = FilmstripTileUpdate::new(0, 0, 1, rgba.repeat(ATLAS_TILE_BYTES / 4).into());
        let filmstrip = FilmstripPrimitive::new(
            vec![FilmstripInstance::new(
                -1.0,
                1.0,
                1.0,
                -1.0,
                [0.0, 0.0, 0.05, 0.04],
            )],
            Some(FilmstripAtlas::new(1, vec![tile])),
        );
        let peaks = PeaksPrimitive::new(vec![PeakInstance::new(-1.0, 1.0, 1.0, -1.0, color)]);
        for format in [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ] {
            assert_pixel(
                render_primitive_pixel(&gpu, &filmstrip, format)?,
                rgba,
                format,
            );
            assert_pixel(render_primitive_pixel(&gpu, &peaks, format)?, rgba, format);
        }
        Ok(())
    }

    #[test]
    fn ui_wgsl_shaders_parse_and_validate_with_naga() {
        for (name, source) in [
            ("player", super::PLAYER_WGSL),
            ("player_background", super::BACKGROUND_WGSL),
            ("peaks", crate::gpu_primitives::PEAKS_WGSL),
            ("filmstrip", crate::gpu_primitives::FILMSTRIP_WGSL),
        ] {
            let module = wgpu::naga::front::wgsl::parse_str(source)
                .unwrap_or_else(|error| panic!("{name} WGSL did not parse: {error:?}"));
            let mut validator = wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::all(),
            );
            validator
                .validate(&module)
                .unwrap_or_else(|error| panic!("{name} WGSL failed validation: {error:?}"));
        }
        // Both player fragment entry points are present in the standalone file.
        let module = wgpu::naga::front::wgsl::parse_str(super::PLAYER_WGSL)
            .unwrap_or_else(|error| panic!("player WGSL did not parse: {error:?}"));
        let entries: Vec<&str> = module
            .entry_points
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert!(entries.contains(&"fs_main"));
        assert!(entries.contains(&"fs_main_encode"));
        assert!(entries.contains(&"vs_main"));
    }
}
