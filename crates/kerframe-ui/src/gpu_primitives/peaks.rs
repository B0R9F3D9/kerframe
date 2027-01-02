//! Waveform peak pipeline, primitive and CPU encoding helpers.

use std::mem::size_of;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use iced::widget::shader::{Pipeline, Primitive, Viewport};
use iced::{Color, Rectangle};
use kerframe_core::frames::AudioPeak;
use kerframe_core::settings::WaveformStyle;
use kerframe_core::{Clip, TimeRemap, TimeUs};
use kerframe_session::media::PeakBlock;

use super::slot_buffers::{SlotBuffers, next_primitive_id};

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

pub(crate) const PEAKS_WGSL: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/peaks.wgsl"));

pub struct PeaksPipeline {
    pipeline: wgpu::RenderPipeline,
    rectified: wgpu::RenderPipeline,
    pub(crate) slots: SlotBuffers,
}

fn create_peaks_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    rectified: bool,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(if rectified {
            "kerframe-peaks-rectified-pipeline"
        } else {
            "kerframe-peaks-pipeline"
        }),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &[
                    ("SRGB_TARGET", f64::from(format.is_srgb())),
                    ("RECTIFIED", f64::from(rectified)),
                ],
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
            module: shader,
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

impl std::fmt::Debug for PeaksPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PeaksPipeline")
            .field("slots", &self.slots.buffer_count())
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
        Self {
            pipeline: create_peaks_pipeline(device, &shader, &layout, format, false),
            rectified: create_peaks_pipeline(device, &shader, &layout, format, true),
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
    pub(crate) id: u64,
    style: WaveformStyle,
}

impl Clone for PeaksPrimitive {
    fn clone(&self) -> Self {
        Self {
            bars: Arc::clone(&self.bars),
            count: self.count,
            id: self.id,
            style: self.style,
        }
    }
}

impl PeaksPrimitive {
    #[must_use]
    pub fn new(bars: Vec<PeakInstance>) -> Self {
        Self::new_with_style(bars, WaveformStyle::Bipolar)
    }

    #[must_use]
    pub fn new_with_style(bars: Vec<PeakInstance>, style: WaveformStyle) -> Self {
        let count = u32::try_from(bars.len()).unwrap_or(u32::MAX);
        Self {
            bars: bars.into(),
            count,
            id: next_primitive_id(),
            style,
        }
    }

    #[must_use]
    pub fn style(&self) -> WaveformStyle {
        self.style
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
        let render_pipeline = if self.style == WaveformStyle::Rectified {
            &pipeline.rectified
        } else {
            &pipeline.pipeline
        };
        render_pass.set_pipeline(render_pipeline);
        render_pass.set_vertex_buffer(0, buffer.slice(..));
        render_pass.draw(0..6, 0..count);
        true
    }
}

struct WaveformGeometry {
    y_origin: f64,
    height: f64,
    center_y: f64,
    half_height: f64,
    min_height: f64,
}

impl WaveformGeometry {
    fn new(y_origin: f64, height: f64) -> Self {
        Self {
            y_origin,
            height,
            center_y: y_origin + height * 0.5,
            half_height: height * 0.46,
            min_height: 1.0_f64.min(height),
        }
    }

    fn y_range(&self, style: WaveformStyle, min: f64, max: f64) -> (f64, f64) {
        let min = min.clamp(-1.0, 1.0);
        let max = max.clamp(-1.0, 1.0);
        let (mut y_top, mut y_bottom) = match style {
            WaveformStyle::Bipolar => (
                self.center_y - max * self.half_height,
                self.center_y - min * self.half_height,
            ),
            WaveformStyle::Rectified => {
                let amplitude = max.abs().max(min.abs());
                let bottom = self.y_origin + self.height;
                (bottom - amplitude * self.height, bottom)
            }
        };
        if y_bottom - y_top < self.min_height {
            let middle = (y_top + y_bottom) * 0.5;
            y_top = middle - self.min_height * 0.5;
            y_bottom = middle + self.min_height * 0.5;
        }
        (
            y_top.clamp(self.y_origin, self.y_origin + self.height),
            y_bottom.clamp(self.y_origin, self.y_origin + self.height),
        )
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
    encode_peak_bars_with_style(
        peaks,
        step_us,
        clip,
        viewport_start_us,
        viewport_end_us,
        viewport_x,
        color,
        WaveformStyle::Bipolar,
    )
}

/// Style-aware variant of [`encode_peak_bars`].
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the canonical waveform encoder geometry arguments"
)]
pub fn encode_peak_bars_with_style(
    peaks: &[AudioPeak],
    step_us: TimeUs,
    clip: &Clip,
    viewport_start_us: TimeUs,
    viewport_end_us: TimeUs,
    viewport_x: Rectangle,
    color: Color,
    style: WaveformStyle,
) -> Vec<PeakInstance> {
    if peaks.is_empty()
        || !peaks_visible(clip, step_us, viewport_start_us, viewport_end_us)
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
    let geometry = WaveformGeometry::new(viewport_y0, height);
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
        let (y_top, y_bottom) = geometry.y_range(style, f64::from(peak.min), f64::from(peak.max));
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
    encode_peak_bars_i16_with_style(
        blocks,
        block_span_us,
        clip,
        viewport_start_us,
        viewport_end_us,
        canvas_width,
        canvas_height,
        content_rect,
        color,
        WaveformStyle::Bipolar,
    )
}

/// Style-aware variant of [`encode_peak_bars_i16`].
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the canonical waveform encoder geometry arguments"
)]
pub fn encode_peak_bars_i16_with_style(
    blocks: &[PeakBlock],
    block_span_us: TimeUs,
    clip: &Clip,
    viewport_start_us: TimeUs,
    viewport_end_us: TimeUs,
    canvas_width: f32,
    canvas_height: f32,
    content_rect: Rectangle,
    color: Color,
    style: WaveformStyle,
) -> Vec<PeakInstance> {
    if blocks.is_empty()
        || !peaks_visible(clip, block_span_us, viewport_start_us, viewport_end_us)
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
    let geometry = WaveformGeometry::new(y_origin, height);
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
        let min_value = f64::from(block.min) / 32767.0;
        let max_value = f64::from(block.max) / 32767.0;
        let (y_top, y_bottom) = geometry.y_range(style, min_value, max_value);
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

fn peaks_visible(clip: &Clip, step: i64, start: i64, end: i64) -> bool {
    !matches!(clip.time_remap, TimeRemap::FreezeFrame { .. })
        && step > 0
        && clip.duration > 0
        && end > start
}
