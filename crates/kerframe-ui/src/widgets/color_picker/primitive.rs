//! One shared GPU pipeline for SV squares, hue/alpha capsules and color swatches.

use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};
use iced::Rectangle;
use iced::widget::shader::{Pipeline, Primitive, Viewport};
use kerframe_core::Rgba;

use crate::theme::ThemeTokens;

pub(crate) const COLOR_PICKER_WGSL: &str = include_str!("../../../../../shaders/color_picker.wgsl");

static NEXT_PICKER_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_picker_id() -> u64 {
    NEXT_PICKER_ID.fetch_add(1, Ordering::Relaxed)
}

/// Straight-sRGB inputs shared by all color picker primitives.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PickerTheme {
    pub checker_a: [f32; 4],
    pub checker_b: [f32; 4],
    pub ink_light: [f32; 4],
    pub ink_dark: [f32; 4],
    pub border: [f32; 4],
    pub accent: [f32; 4],
    pub scale: f32,
    pub border_width: f32,
    pub radius_sm: f32,
}

impl PickerTheme {
    #[must_use]
    pub(crate) fn from_tokens(tokens: &ThemeTokens) -> Self {
        // The shader consumes raw sRGB channels and converts once for sRGB targets.
        let color = |value: crate::theme::HexColor| {
            let value = value.to_iced();
            [value.r, value.g, value.b, value.a]
        };
        Self {
            checker_a: color(tokens.ui.bg_surface),
            checker_b: color(tokens.ui.bg_hover),
            ink_light: color(tokens.ui.text_primary),
            ink_dark: color(tokens.ui.bg_base),
            border: color(tokens.ui.border_strong),
            accent: color(tokens.nle.selection_ring),
            scale: tokens.ui_scale,
            border_width: tokens.metrics.border_width,
            radius_sm: tokens.metrics.radius_sm * tokens.ui_scale,
        }
    }
}

fn rgba_array(value: Rgba) -> [f32; 4] {
    [value.r, value.g, value.b, value.a]
}

/// Per-instance vertex data. Layout matches the `@location(0..9)` attributes in WGSL.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub(crate) struct PickerData {
    pub color: [f32; 4],
    pub original: [f32; 4],
    pub geom: [f32; 4],
    pub hsva: [f32; 4],
    pub checker_a: [f32; 4],
    pub checker_b: [f32; 4],
    pub ink_light: [f32; 4],
    pub ink_dark: [f32; 4],
    pub border: [f32; 4],
    pub params: [f32; 4],
}

impl PickerData {
    fn base(
        width: f32,
        height: f32,
        radius: f32,
        mode: f32,
        hsva: [f32; 4],
        theme: &PickerTheme,
    ) -> Self {
        Self {
            color: [0.0; 4],
            original: [0.0; 4],
            geom: [width.max(1.0), height.max(1.0), radius.max(0.0), mode],
            hsva,
            checker_a: theme.checker_a,
            checker_b: theme.checker_b,
            ink_light: theme.ink_light,
            ink_dark: theme.ink_dark,
            border: theme.border,
            params: [theme.scale, 0.0, 0.0, 0.0],
        }
    }

    #[must_use]
    pub(crate) fn sv(width: f32, height: f32, hsva: [f32; 4], theme: &PickerTheme) -> Self {
        Self::base(width, height, theme.radius_sm, 0.0, hsva, theme)
    }

    #[must_use]
    pub(crate) fn hue(width: f32, height: f32, hsva: [f32; 4], theme: &PickerTheme) -> Self {
        Self::base(width, height, height.max(1.0) * 0.5, 1.0, hsva, theme)
    }

    #[must_use]
    pub(crate) fn alpha(width: f32, height: f32, hsva: [f32; 4], theme: &PickerTheme) -> Self {
        let mut data = Self::base(width, height, height.max(1.0) * 0.5, 2.0, hsva, theme);
        data.color = rgba_array(
            super::Hsva {
                h: hsva[0],
                s: hsva[1],
                v: hsva[2],
                a: 1.0,
            }
            .to_rgba(),
        );
        data
    }

    #[must_use]
    pub(crate) fn swatch(
        width: f32,
        height: f32,
        radius: f32,
        color: Rgba,
        original: Option<Rgba>,
        border: [f32; 4],
        theme: &PickerTheme,
    ) -> Self {
        let mut data = Self::base(width, height, radius, 3.0, [0.0; 4], theme);
        data.color = rgba_array(color);
        data.original = rgba_array(original.unwrap_or(color));
        data.border = border;
        data.params = [
            theme.scale,
            if original.is_some() { 1.0 } else { 0.0 },
            theme.border_width,
            0.0,
        ];
        data
    }
}

#[derive(Default)]
struct PickerSlots {
    buffers: Vec<wgpu::Buffer>,
    written: Vec<Option<PickerData>>,
    current: BTreeMap<u64, usize>,
    previous: BTreeMap<u64, usize>,
    used: BTreeSet<usize>,
}

impl PickerSlots {
    fn create_buffer(device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kerframe-color-picker-instance"),
            size: size_of::<PickerData>() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn write(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, id: u64, data: &PickerData) {
        let slot = if let Some(slot) = self.current.get(&id).copied() {
            slot
        } else if let Some(slot) = self
            .previous
            .get(&id)
            .copied()
            .filter(|slot| !self.used.contains(slot))
        {
            slot
        } else if let Some(slot) = (0..self.buffers.len()).find(|slot| !self.used.contains(slot)) {
            slot
        } else {
            let slot = self.buffers.len();
            self.buffers.push(Self::create_buffer(device));
            self.written.push(None);
            slot
        };
        self.used.insert(slot);
        if self.written.get(slot).copied().flatten().as_ref() != Some(data) {
            queue.write_buffer(&self.buffers[slot], 0, bytemuck::bytes_of(data));
            if let Some(written) = self.written.get_mut(slot) {
                *written = Some(*data);
            }
        }
        self.current.insert(id, slot);
    }

    fn buffer(&self, id: u64) -> Option<&wgpu::Buffer> {
        let slot = *self.current.get(&id)?;
        self.buffers.get(slot)
    }

    fn trim(&mut self) {
        self.previous = std::mem::take(&mut self.current);
        self.used.clear();
    }

    fn buffer_count(&self) -> usize {
        self.buffers.len()
    }
}

pub(crate) struct ColorPickerPipeline {
    pipeline: wgpu::RenderPipeline,
    slots: PickerSlots,
}

impl std::fmt::Debug for ColorPickerPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ColorPickerPipeline")
            .field("buffers", &self.slots.buffer_count())
            .finish()
    }
}

impl Pipeline for ColorPickerPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kerframe-color-picker-shader"),
            source: wgpu::ShaderSource::Wgsl(COLOR_PICKER_WGSL.into()),
        });
        let attributes = wgpu::vertex_attr_array![
            0 => Float32x4,
            1 => Float32x4,
            2 => Float32x4,
            3 => Float32x4,
            4 => Float32x4,
            5 => Float32x4,
            6 => Float32x4,
            7 => Float32x4,
            8 => Float32x4,
            9 => Float32x4
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kerframe-color-picker-pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<PickerData>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attributes,
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(if format.is_srgb() {
                    "fs_main"
                } else {
                    "fs_main_unorm"
                }),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        Self {
            pipeline,
            slots: PickerSlots::default(),
        }
    }

    fn trim(&mut self) {
        self.slots.trim();
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PickerPrimitive {
    id: u64,
    data: PickerData,
}

impl PickerPrimitive {
    #[must_use]
    pub(crate) fn new(id: u64, data: PickerData) -> Self {
        Self { id, data }
    }
}

impl Primitive for PickerPrimitive {
    type Pipeline = ColorPickerPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        pipeline.slots.write(device, queue, self.id, &self.data);
    }

    fn draw(&self, pipeline: &Self::Pipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        let Some(buffer) = pipeline.slots.buffer(self.id) else {
            return true;
        };
        pass.set_pipeline(&pipeline.pipeline);
        pass.set_vertex_buffer(0, buffer.slice(..));
        pass.draw(0..3, 0..1);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::mem::align_of;

    use super::*;

    #[test]
    fn shader_validates_without_a_device() -> Result<(), Box<dyn std::error::Error>> {
        use wgpu::naga::{
            front::wgsl,
            valid::{Capabilities, ValidationFlags, Validator},
        };
        let module = wgsl::parse_str(COLOR_PICKER_WGSL)?;
        Validator::new(ValidationFlags::all(), Capabilities::empty()).validate(&module)?;
        Ok(())
    }

    #[test]
    fn instance_layout_is_stable() {
        assert_eq!(size_of::<PickerData>(), 160);
        assert_eq!(size_of::<PickerData>(), 10 * 16);
        assert_eq!(align_of::<PickerData>(), 4);
    }

    #[test]
    fn constructors_encode_mode_split_and_color() {
        let theme = PickerTheme::from_tokens(&crate::theme::fallback_shadcn_zinc());
        let sv = PickerData::sv(200.0, 132.0, [40.0, 0.5, 0.75, 1.0], &theme);
        assert_eq!(sv.geom, [200.0, 132.0, theme.radius_sm, 0.0]);
        assert_eq!(sv.hsva, [40.0, 0.5, 0.75, 1.0]);
        let hue = PickerData::hue(200.0, 12.0, [40.0, 0.5, 0.75, 1.0], &theme);
        assert_eq!(hue.geom[2], 6.0);
        assert_eq!(hue.geom[3], 1.0);
        let alpha = PickerData::alpha(200.0, 12.0, [40.0, 0.5, 0.75, 0.4], &theme);
        assert_eq!(alpha.geom[3], 2.0);
        assert!(alpha.color[3] > 0.99);
        let original = Rgba::new(1.0, 0.0, 0.0, 1.0);
        let current = Rgba::new(0.0, 0.0, 1.0, 0.5);
        let swatch = PickerData::swatch(
            40.0,
            22.0,
            4.0,
            current,
            Some(original),
            theme.border,
            &theme,
        );
        assert_eq!(swatch.geom[3], 3.0);
        assert_eq!(swatch.params[1], 1.0);
        assert_eq!(swatch.original, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(swatch.color, [0.0, 0.0, 1.0, 0.5]);
    }
}
