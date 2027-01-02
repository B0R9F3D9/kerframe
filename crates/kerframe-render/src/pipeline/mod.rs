//! Shared GPU pipeline helpers, shader passes, conversion and staging pools.

pub(crate) mod common;
pub(crate) mod convert;
pub(crate) mod layer_pass;
pub(crate) mod mipgen;
pub(crate) mod output_pass;
pub mod shaders;
pub(crate) mod staging;

#[cfg(test)]
mod tests {
    use crate::RenderDevice;
    use std::collections::BTreeSet;

    use kerframe_core::BlendMode;

    use crate::pipeline::common::with_device_validation_scope;
    use crate::pipeline::convert::InputConvertPipelines;
    use crate::pipeline::layer_pass::{
        LAYER_PIPELINE_SLOTS, LayerPassPipelines, LayerVariant, layer_pipeline_slot,
    };
    use crate::pipeline::mipgen::MipgenPipeline;
    use crate::pipeline::output_pass::{OutputPassPipelines, OutputPipelineKind};

    #[test]
    fn headless_backend_validates_every_lazy_pipeline_slot() {
        let device = RenderDevice::new_headless()
            .unwrap_or_else(|error| panic!("headless wgpu backend is required: {error}"));
        let (convert, layer, mipgen, output) =
            with_device_validation_scope(&device.device, |device| {
                Ok((
                    InputConvertPipelines::new(device)?,
                    LayerPassPipelines::new(device)?,
                    MipgenPipeline::new(device)?,
                    OutputPassPipelines::new(device)?,
                ))
            })
            .expect("pipeline helper creation must validate on the real backend");

        for kind in 0..4 {
            convert
                .pipeline_yuv8(kind)
                .unwrap_or_else(|error| panic!("YUV8 input pipeline kind {kind} failed: {error}"));
        }
        convert
            .pipeline_p010_unorm()
            .expect("P010 UNORM input pipeline must compile");
        convert
            .pipeline_p010_u32()
            .expect("P010 U32 input pipeline must compile");
        for order in 0..4 {
            convert.pipeline_rgba(order).unwrap_or_else(|error| {
                panic!("RGBA input pipeline order {order} failed: {error}")
            });
        }

        let mut layer_slots = BTreeSet::new();
        let variants = [
            LayerVariant::Fast,
            LayerVariant::Standard,
            LayerVariant::Placeholder,
        ];
        for variant in variants {
            let slot = layer_pipeline_slot(true, BlendMode::Normal, false, variant);
            layer
                .layer_pipeline(variant, true, BlendMode::Normal, false)
                .unwrap_or_else(|error| panic!("layer first_layer {variant:?} failed: {error}"));
            assert!(layer_slots.insert(slot));
            for (mode, backdrop_opaque) in [
                (BlendMode::Normal, false),
                (BlendMode::Add, false),
                (BlendMode::Screen, false),
                (BlendMode::Multiply, true),
                (BlendMode::Multiply, false),
            ] {
                let slot = layer_pipeline_slot(false, mode, backdrop_opaque, variant);
                layer
                    .layer_pipeline(variant, false, mode, backdrop_opaque)
                    .unwrap_or_else(|error| {
                        panic!(
                            "layer {variant:?} {mode:?} opaque={backdrop_opaque} failed: {error}"
                        )
                    });
                assert!(layer_slots.insert(slot));
            }
        }
        assert_eq!(layer_slots.len(), LAYER_PIPELINE_SLOTS);

        for format in [
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ] {
            let pipeline = mipgen
                .pipeline(format)
                .unwrap_or_else(|error| panic!("mipgen pipeline {format:?} failed: {error}"));
            assert!(pipeline.is_some());
        }

        for kind in [
            OutputPipelineKind::Rgba8,
            OutputPipelineKind::Nv12,
            OutputPipelineKind::P010le,
            OutputPipelineKind::Yuv420p,
            OutputPipelineKind::Planar10,
            OutputPipelineKind::Nv12Atomic,
            OutputPipelineKind::P010leAtomic,
            OutputPipelineKind::Yuv420pAtomic,
            OutputPipelineKind::Planar10Atomic,
            OutputPipelineKind::Yuv422p10le,
        ] {
            output
                .output_pipeline(kind)
                .unwrap_or_else(|error| panic!("output pipeline {kind:?} failed: {error}"));
        }
        output
            .preview_output_pipeline()
            .expect("preview output pipeline must compile");
        let nv12 = output.output_surface_nv12();
        if device.nv12_storage_supported {
            assert!(nv12.is_some());
        }
        let p010 = output.output_surface_p010();
        if device.p010_storage_supported {
            assert!(p010.is_some());
        }
    }
}
