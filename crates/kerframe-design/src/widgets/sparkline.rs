//! GPU frame-time sparkline for telemetry drawers.

use std::sync::Arc;

use iced::{
    Color, Rectangle, mouse,
    widget::shader::{self, Pipeline, Primitive, Viewport},
};

const SPARKLINE_WGSL: &str = include_str!("../../shaders/telemetry_sparkline.wgsl");

/// Flat copyable frame timing sample consumed by the GPU sparkline.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SparklineSample {
    pub decode_us: f32,
    pub upload_us: f32,
    pub composite_us: f32,
    pub output_us: f32,
    pub ui_us: f32,
}

impl SparklineSample {
    #[must_use]
    pub fn stages(self) -> [f32; 5] {
        [
            self.decode_us,
            self.upload_us,
            self.composite_us,
            self.output_us,
            self.ui_us,
        ]
    }

    #[must_use]
    pub fn total(self) -> f32 {
        self.stages().into_iter().sum()
    }
}

/// Copyable 120-frame ring snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SparklineRing {
    pub samples: [SparklineSample; 120],
    pub head: u8,
    pub len: u8,
}

impl Default for SparklineRing {
    fn default() -> Self {
        Self {
            samples: [SparklineSample::default(); 120],
            head: 0,
            len: 0,
        }
    }
}

/// Source of telemetry ring snapshots read by the sparkline program.
pub trait SparklineSource: Send + Sync + 'static {
    fn generation(&self) -> u64;
    fn frame_ring(&self) -> SparklineRing;
}

pub struct Chart {
    pub source: Arc<dyn SparklineSource>,
    pub colors: [Color; 8],
    pub budget: f32,
}

#[derive(Debug)]
pub struct Bars {
    ring: SparklineRing,
    colors: [Color; 8],
    budget: f32,
    generation: u64,
}

impl<Message> shader::Program<Message> for Chart {
    type State = ();
    type Primitive = Bars;

    fn draw(&self, _: &(), _: mouse::Cursor, _: Rectangle) -> Bars {
        Bars {
            generation: self.source.generation(),
            ring: self.source.frame_ring(),
            colors: self.colors,
            budget: self.budget,
        }
    }
}

#[must_use]
pub fn stats(r: &SparklineRing, budget: f32) -> (f32, f32, f32) {
    let mut times = [0.; 120];
    let len = usize::from(r.len);

    for (i, v) in times[..len].iter_mut().enumerate() {
        *v = r.samples[(usize::from(r.head) + 119 - i) % 120].total()
    }
    times[..len].sort_by(f32::total_cmp);
    let p95 = times[(len * 95).div_ceil(100).saturating_sub(1)];
    (
        p95,
        times[len.saturating_sub(1)],
        (p95 * 1.35).clamp(budget * 2.2, budget * 6.),
    )
}

pub struct ChartPipeline {
    pipeline: wgpu::RenderPipeline,
    data: wgpu::Buffer,
    srgb: bool,
    values: Box<[[f32; 8]]>,
    last_values: Option<(u64, [Color; 8], f32)>,
}

impl Pipeline for ChartPipeline {
    fn new(device: &wgpu::Device, _: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("telemetry sparkline"),
            source: wgpu::ShaderSource::Wgsl(SPARKLINE_WGSL.into()),
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("telemetry sparkline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 32,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4],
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
            label: Some("timing bars"),
            size: 723 * 32,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            pipeline,
            data,
            srgb: format.is_srgb(),
            values: vec![[0.; 8]; 723].into_boxed_slice(),
            last_values: None,
        }
    }
}

impl Primitive for Bars {
    type Pipeline = ChartPipeline;

    fn prepare(
        &self,
        p: &mut ChartPipeline,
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

        let key = (self.generation, self.colors, self.budget);

        if p.last_values == Some(key) {
            return;
        }

        let (_, _, max) = stats(&self.ring, self.budget);

        let values = &mut p.values;
        values.fill([0.; 8]);
        let len = self.ring.len as usize;

        for i in 0..len {
            let index = (self.ring.head as usize + 120 - len + i) % 120;
            let x = (120 - len + i) as f32;

            let mut y = 0.;

            for (stage, v) in self.ring.samples[index].stages().into_iter().enumerate() {
                let dst = &mut values[2 + 5 * i + stage];
                dst[..4].copy_from_slice(&rgba(self.colors[stage]));
                dst[4..].copy_from_slice(&[x / 120., (x + 0.88) / 120., y, (y + v / max).min(1.)]);
                y = (y + v / max).min(1.);
            }

            if self.ring.samples[index].total() > max {
                let cap = &mut values[602 + i];
                cap[..4].copy_from_slice(&rgba(self.colors[6]));
                cap[4..].copy_from_slice(&[x / 120., (x + 0.88) / 120., 1., -1.]);
            }
        }

        for (dst, y) in values[..2].iter_mut().zip([0.5, 1.]) {
            dst[..4].copy_from_slice(&rgba(self.colors[7]));
            dst[4..].copy_from_slice(&[0., 1., y, y]);
        }

        values[722][..4].copy_from_slice(&rgba(self.colors[5]));
        values[722][4..].copy_from_slice(&[0., 1., self.budget / max, self.budget / max]);

        queue.write_buffer(&p.data, 0, bytemuck::cast_slice(values));
        p.last_values = Some(key);
    }

    fn draw(&self, p: &ChartPipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        pass.set_pipeline(&p.pipeline);
        pass.set_vertex_buffer(0, p.data.slice(..));
        pass.draw(0..3, 0..723);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_sparkline() -> Result<(), Box<dyn std::error::Error>> {
        use wgpu::naga;
        let module = naga::front::wgsl::parse_str(SPARKLINE_WGSL)?;
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)?;
        Ok(())
    }

    #[test]
    fn cold_spike_does_not_flatten_working_range() {
        let budget = 1e6 / 240.;
        let mut ring = SparklineRing::default();
        assert_eq!(stats(&ring, budget).2, budget * 2.2);

        for (i, sample) in ring.samples.iter_mut().enumerate() {
            *sample = SparklineSample {
                decode_us: if i == 0 { 426_100. } else { 4000. },
                ..Default::default()
            };
        }
        ring.len = 120;
        ring.head = 0;

        let (p95, peak, scale) = stats(&ring, budget);
        assert_eq!(p95, 4000.);
        assert_eq!(peak, 426_100.);
        assert_eq!(scale, budget * 2.2);
        assert!(peak > scale);
    }
}
