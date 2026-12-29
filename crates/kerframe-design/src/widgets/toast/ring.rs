use super::ToastLifetime;
use iced::{
    Color, Rectangle, mouse,
    widget::shader::{self, Action, Pipeline, Primitive, Viewport},
};
use std::time::{Duration, Instant};

pub(super) const RING_FRAME_STEP: Duration = Duration::from_millis(33);
pub(crate) const TOAST_RING_WGSL: &str = include_str!("../../../shaders/toast_ring.wgsl");

#[derive(Default)]
pub(super) struct RingState {
    dismissed_id: Option<u64>,
    last_now: Option<Instant>,
}

pub(super) struct Ring<M> {
    pub id: u64,
    pub lifetime: ToastLifetime,
    pub color: Color,
    pub track: Color,
    pub on_dismiss: M,
}

#[derive(Debug)]
pub(super) struct ArcPrimitive {
    progress: f32,
    color: Color,
    track: Color,
}

impl<M: Clone> shader::Program<M> for Ring<M> {
    type State = RingState;
    type Primitive = ArcPrimitive;

    fn update(
        &self,
        state: &mut Self::State,
        event: &iced::Event,
        _: Rectangle,
        _: mouse::Cursor,
    ) -> Option<Action<M>> {
        let iced::Event::Window(iced::window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        state.last_now = Some(*now);
        if state.dismissed_id == Some(self.id)
            || !matches!(
                self.lifetime,
                ToastLifetime::Timed {
                    resumed_at: Some(_),
                    ..
                }
            )
        {
            return None;
        }
        let remaining = self.lifetime.remaining(*now)?;
        if !remaining.is_zero() {
            Some(Action::request_redraw_at(
                *now + remaining.min(RING_FRAME_STEP),
            ))
        } else {
            state.dismissed_id = Some(self.id);
            Some(Action::publish(self.on_dismiss.clone()))
        }
    }

    fn draw(&self, state: &Self::State, _: mouse::Cursor, _: Rectangle) -> ArcPrimitive {
        ArcPrimitive {
            progress: self
                .lifetime
                .progress(state.last_now.unwrap_or_else(Instant::now))
                .unwrap_or_default(),
            color: self.color,
            track: self.track,
        }
    }
}

pub(super) struct RingPipeline {
    pipeline: wgpu::RenderPipeline,
    data: wgpu::Buffer,
    srgb: bool,
    last_values: Option<[f32; 9]>,
}

impl Pipeline for RingPipeline {
    fn new(device: &wgpu::Device, _: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("toast ring"),
            source: wgpu::ShaderSource::Wgsl(TOAST_RING_WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("toast ring"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 36,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0=>Float32x4,1=>Float32x4,2=>Float32],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let data = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("toast parameters"),
            size: 36,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            data,
            srgb: format.is_srgb(),
            last_values: None,
        }
    }
}

impl Primitive for ArcPrimitive {
    type Pipeline = RingPipeline;

    fn prepare(
        &self,
        p: &mut RingPipeline,
        _: &wgpu::Device,
        queue: &wgpu::Queue,
        _: &Rectangle,
        _: &Viewport,
    ) {
        let rgba = |c: Color| {
            if p.srgb {
                c.into_linear()
            } else {
                [c.r, c.g, c.b, c.a]
            }
        };
        let mut values = [0.; 9];
        values[..4].copy_from_slice(&rgba(self.color));
        values[4..8].copy_from_slice(&rgba(self.track));
        values[8] = self.progress;
        // The editor mounts one toast, so its vertex slot survives unrelated playback frames.
        if p.last_values != Some(values) {
            queue.write_buffer(&p.data, 0, bytemuck::cast_slice(&values));
            p.last_values = Some(values);
        }
    }

    fn draw(&self, p: &RingPipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        pass.set_pipeline(&p.pipeline);
        pass.set_vertex_buffer(0, p.data.slice(..));
        pass.draw(0..3, 0..1);
        true
    }
}
