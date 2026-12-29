//! GPU frame-time sparkline for telemetry drawers.

use std::collections::BTreeMap;
use std::mem::size_of;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};
use iced::{
    Color, Rectangle, mouse,
    widget::shader::{self, Pipeline, Primitive, Viewport},
};

use crate::widgets::gpu_instances::GpuInstances;

static NEXT_CHART_ID: AtomicU64 = AtomicU64::new(1);

const SPARKLINE_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/telemetry_sparkline.wgsl"
));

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
    id: u64,
    ring: SparklineRing,
    colors: [Color; 8],
    budget: f32,
}

impl<Message> shader::Program<Message> for Chart {
    type State = ();
    type Primitive = Bars;

    fn draw(&self, _: &(), _: mouse::Cursor, _: Rectangle) -> Bars {
        Bars {
            id: NEXT_CHART_ID.fetch_add(1, Ordering::Relaxed),
            ring: self.source.frame_ring(),
            colors: self.colors,
            budget: self.budget,
        }
    }
}

#[must_use]
pub fn stats(r: &SparklineRing, budget: f32) -> (f32, f32, f32) {
    let safe_budget = if budget.is_finite() && budget > 0.0 {
        budget
    } else {
        1.0
    };
    let mut times = [0.; 120];
    let len = usize::from(r.len).min(120);
    let head = usize::from(r.head) % 120;

    for (i, v) in times[..len].iter_mut().enumerate() {
        let total = r.samples[(head + 119 - i) % 120].total();
        *v = if total.is_finite() {
            total.max(0.0)
        } else {
            0.0
        };
    }
    if len > 0 {
        times[..len].sort_by(f32::total_cmp);
    }
    let p95 = if len == 0 {
        0.0
    } else {
        times[(len * 95).div_ceil(100).saturating_sub(1).min(len - 1)]
    };
    let peak = times[len.saturating_sub(1)];
    let low = safe_budget * 2.2;
    let high = safe_budget * 6.0;
    (p95, peak, (p95 * 1.35).clamp(low, high))
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
struct SparklineInstance {
    color: [f32; 4],
    bar: [f32; 4],
    rect: [f32; 4],
}

pub struct ChartPipeline {
    pipeline: wgpu::RenderPipeline,
    srgb: bool,
    instances: GpuInstances<SparklineInstance>,
    ranges: BTreeMap<u64, Range<usize>>,
    next_instance: usize,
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
                    array_stride: size_of::<SparklineInstance>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x4,
                        1 => Float32x4,
                        2 => Float32x4
                    ],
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
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });

        Self {
            pipeline,
            srgb: format.is_srgb(),
            instances: GpuInstances::new("telemetry-sparkline-instances"),
            ranges: BTreeMap::new(),
            next_instance: 0,
        }
    }

    fn trim(&mut self) {
        self.ranges.clear();
        self.next_instance = 0;
        self.instances.trim();
    }
}

impl Primitive for Bars {
    type Pipeline = ChartPipeline;

    fn prepare(
        &self,
        p: &mut ChartPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let rgba = |c: Color| {
            if p.srgb {
                c.into_linear()
            } else {
                [c.r, c.g, c.b, c.a]
            }
        };
        let (_, _, max) = stats(&self.ring, self.budget);
        let max = if max.is_finite() && max > 0.0 {
            max
        } else {
            1.0
        };
        let height = bounds.height.max(1.0);
        let scale = viewport.scale_factor().max(0.1);
        let pixel = (1.0 / (height * scale)).clamp(1e-5, 0.25);
        let margin = 1.5 * pixel;
        let mut instances = Vec::with_capacity(256);

        let mut push = |color: Color, bar: [f32; 4], y0: f32, y1: f32| {
            instances.push(SparklineInstance {
                color: rgba(color),
                bar,
                rect: [bar[0], bar[1], y0.clamp(0.0, 1.0), y1.clamp(0.0, 1.0)],
            });
        };

        for y in [0.5_f32, 1.0] {
            push(self.colors[7], [0.0, 1.0, y, y], y - margin, y + margin);
        }

        let len = usize::from(self.ring.len).min(120);
        let head = usize::from(self.ring.head) % 120;
        for i in 0..len {
            let index = (head + 120 - len + i) % 120;
            let sample = self.ring.samples[index];
            let x = (120 - len + i) as f32;
            let x0 = x / 120.0;
            let x1 = (x + 0.88) / 120.0;
            let mut y = 0.0_f32;
            let mut total = 0.0_f32;
            let mut total_finite = true;

            for (stage, v) in sample.stages().into_iter().enumerate() {
                if !v.is_finite() {
                    total_finite = false;
                }
                let v = if v.is_finite() && v > 0.0 { v } else { 0.0 };
                total += v;
                let ratio = v / max;
                let next_y = (y + ratio).min(1.0);
                if next_y > y + f32::EPSILON {
                    push(
                        self.colors[stage],
                        [x0, x1, y, next_y],
                        y - margin,
                        next_y + margin,
                    );
                }
                y = next_y;
            }

            if total_finite && total > max {
                push(self.colors[6], [x0, x1, 1.0, -1.0], 1.0 - 2.5 * pixel, 1.0);
            }
        }

        let budget_y = if self.budget.is_finite() && self.budget > 0.0 {
            (self.budget / max).clamp(0.0, 1.0)
        } else {
            0.0
        };
        push(
            self.colors[5],
            [0.0, 1.0, budget_y, budget_y],
            budget_y - margin,
            budget_y + margin,
        );

        let base = p.next_instance;
        p.instances.write_range(device, queue, base, &instances);
        p.next_instance += instances.len();
        p.ranges.insert(self.id, base..base + instances.len());
    }

    fn draw(&self, p: &ChartPipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        let Some(range) = p.ranges.get(&self.id) else {
            return true;
        };
        if range.is_empty() {
            return true;
        }
        p.instances.draw(
            pass,
            &p.pipeline,
            0..4,
            range.start as u32..range.end as u32,
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_ring_uses_only_available_samples() {
        let mut ring = SparklineRing {
            len: u8::MAX,
            head: u8::MAX,
            ..Default::default()
        };
        ring.samples[119].decode_us = 12.;

        let (p95, peak, _) = stats(&ring, 1.);

        assert_eq!((p95, peak), (0., 12.));
    }

    #[test]
    fn invalid_budgets_keep_chart_scale_finite_and_positive() {
        let ring = SparklineRing::default();

        for budget in [0., -1., f32::NAN, f32::INFINITY] {
            let (_, _, scale) = stats(&ring, budget);

            assert!(scale.is_finite() && scale > 0.);
        }
    }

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
