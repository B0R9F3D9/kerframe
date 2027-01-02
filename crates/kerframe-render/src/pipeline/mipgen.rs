//! Scale-limited mip-chain generation pipeline for downscaled layers.

use super::common::draw_fullscreen_triangle;
use std::sync::Arc;

use crate::error::RenderError;
use crate::pipeline::common::{
    DeviceValidation, KeepAlive, Lazy, device_validation_for, sampler_entry, texture_entry,
};
use crate::pipeline::shaders::MIPGEN_WGSL;

pub(crate) struct MipgenPipeline {
    validation: Arc<DeviceValidation>,
    shader: Lazy<wgpu::ShaderModule>,
    layout: wgpu::BindGroupLayout,
    pipelines: [Lazy<wgpu::RenderPipeline>; 3],
    sampler: wgpu::Sampler,
}

impl MipgenPipeline {
    pub(crate) fn new(device: &wgpu::Device) -> Result<Self, RenderError> {
        let validation = device_validation_for(device)?;
        let layout = validation.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kerframe-mipgen-layout"),
            entries: &[
                texture_entry(0, wgpu::ShaderStages::FRAGMENT, true),
                sampler_entry(1, wgpu::ShaderStages::FRAGMENT),
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kerframe-mipgen-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        Ok(Self {
            validation,
            shader: Lazy::new(),
            layout,
            pipelines: std::array::from_fn(|_| Lazy::new()),
            sampler,
        })
    }

    pub(crate) fn pipeline(
        &self,
        format: wgpu::TextureFormat,
    ) -> Result<Option<&wgpu::RenderPipeline>, RenderError> {
        let (slot, label, target_format) = match format {
            wgpu::TextureFormat::Rgba16Float => (
                0,
                "kerframe-mipgen-pipeline-rgba16f",
                wgpu::TextureFormat::Rgba16Float,
            ),
            wgpu::TextureFormat::Rgba8UnormSrgb => (
                1,
                "kerframe-mipgen-pipeline-rgba8-srgb",
                wgpu::TextureFormat::Rgba8UnormSrgb,
            ),
            wgpu::TextureFormat::Bgra8UnormSrgb => (
                2,
                "kerframe-mipgen-pipeline-bgra8-srgb",
                wgpu::TextureFormat::Bgra8UnormSrgb,
            ),
            _ => return Ok(None),
        };
        if let Some(cached) = self.pipelines[slot].get_cached() {
            return cached.map(Some);
        }
        let shader = self
            .validation
            .lazy_shader(&self.shader, "kerframe-mipgen", MIPGEN_WGSL)?;
        let pipeline = self.pipelines[slot].get(&self.validation, label, || {
            self.validation.build_fullscreen_pipeline(
                label,
                &self.layout,
                shader,
                ("vs_main", "fs_main"),
                target_format,
                None,
                &[],
            )
        })?;
        Ok(Some(pipeline))
    }

    pub(crate) fn generate_mipmaps(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        keep: &mut KeepAlive,
        scene_start: &mut Option<wgpu::QuerySet>,
    ) -> Result<(), RenderError> {
        let Some(pipeline) = self.pipeline(texture.format())? else {
            return Ok(());
        };
        let mip_level_count = texture.mip_level_count();
        for level in 1..mip_level_count {
            let src_view = texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("kerframe-mipgen-src"),
                base_mip_level: level - 1,
                mip_level_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            });
            let dst_view = texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("kerframe-mipgen-dst"),
                base_mip_level: level,
                mip_level_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("kerframe-mipgen-bind-group"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&src_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("kerframe-mipgen-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &dst_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: scene_start.take().as_ref().map(|query_set| {
                        wgpu::RenderPassTimestampWrites {
                            query_set,
                            beginning_of_pass_write_index: Some(0),
                            end_of_pass_write_index: None,
                        }
                    }),
                    occlusion_query_set: None,
                });
                pass.set_pipeline(pipeline);
                draw_fullscreen_triangle(&mut pass, &bind_group);
            }
            keep.store_bind_group(bind_group);
        }
        Ok(())
    }
}
