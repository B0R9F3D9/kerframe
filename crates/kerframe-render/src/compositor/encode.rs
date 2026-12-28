//! Scene encoding: texture acquisition, input conversion and layer draw submission.

use std::sync::atomic::Ordering;

use kerframe_core::BlendMode;
use kerframe_media::VideoFrame;

use crate::error::RenderError;
use crate::pipeline::common::{KeepAlive, create_texture};
use crate::pipeline::layer_pass::{
    build_layer_uniforms, compute_layer_aabb, encode_clear_work, layer_placeholder,
    layer_uniforms_buffer, required_mip_levels,
};
use crate::scene::{LayerContent, LayerFrameKey, PreparedLayer};

use super::{
    Compositor, ReusableScratch, ReusableTexture, layer_makes_backdrop_opaque, lock_layer_cache,
};

impl Compositor {
    /// Returns the layer texture view for a decoded frame, reusing the VRAM cache when the same
    /// [`LayerFrameKey`] and mip-chain length were converted before.
    fn acquire_layer_texture(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &VideoFrame,
        cache_key: Option<&LayerFrameKey>,
        mip_levels: u32,
        keep: &mut KeepAlive,
        scene_start: &mut Option<wgpu::QuerySet>,
    ) -> Result<(wgpu::TextureView, Option<u64>), RenderError> {
        if let Some(key) = cache_key {
            let cached = lock_layer_cache(&self.layer_cache).get(key, mip_levels);
            if let Some(view) = cached {
                keep.retain_texture(view.texture().clone());
                return Ok((view, None));
            }
        }
        let (view, upload_bytes) = self.convert.encode_input_convert(
            device,
            queue,
            encoder,
            frame,
            mip_levels,
            keep,
            &self.mipgen,
            scene_start,
        )?;
        if let Some(key) = cache_key {
            lock_layer_cache(&self.layer_cache).insert(key.clone(), mip_levels, view.clone());
        }
        Ok((view, Some(upload_bytes)))
    }

    /// Returns the reusable full-frame work texture view for `(width, height)`, recreating the
    /// texture and its stable view only when the canvas size changes, and retains a handle until
    /// submission.
    fn acquire_work_texture(
        &self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        keep: &mut KeepAlive,
    ) -> (wgpu::TextureView, u64) {
        let mut slot = self
            .work_texture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (view, generation) = if let Some(cached) = slot
            .as_ref()
            .filter(|cached| cached.width == width && cached.height == height)
        {
            (cached.view.clone(), cached.generation)
        } else {
            let texture = create_texture(
                device,
                "kerframe-work",
                width,
                height,
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
            );
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let generation = self
                .next_work_generation
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1)
                .max(1);
            self.preview_output_cache.clear();
            *slot = Some(ReusableTexture {
                width,
                height,
                generation,
                view: view.clone(),
            });
            (view, generation)
        };
        keep.retain_texture(view.texture().clone());
        (view, generation)
    }

    /// Returns the reusable Multiply backdrop scratch texture with capacity at least
    /// `width x height`, growing (never shrinking) only when a larger AABB appears.
    fn acquire_multiply_scratch(
        &self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        keep: &mut KeepAlive,
    ) -> wgpu::Texture {
        let mut slot = self
            .multiply_scratch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let texture = if let Some(cached) = slot
            .as_ref()
            .filter(|cached| cached.width >= width && cached.height >= height)
        {
            cached.texture.clone()
        } else {
            let texture = create_texture(
                device,
                "kerframe-multiply-backdrop",
                width,
                height,
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            );
            *slot = Some(ReusableScratch {
                width,
                height,
                texture: texture.clone(),
            });
            texture
        };
        keep.retain_texture(texture.clone());
        texture
    }

    /// Encodes input conversion + layer draws into `encoder`, returning the single reusable work
    /// texture view (no ping-pong or full-resolution Multiply staging exists).
    pub(crate) fn encode_scene(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layers: &[PreparedLayer],
        width: u32,
        height: u32,
        encoder: &mut wgpu::CommandEncoder,
        queries: Option<&wgpu::QuerySet>,
        keep: &mut KeepAlive,
    ) -> Result<(wgpu::TextureView, u64, u32, u64, std::time::Duration), RenderError> {
        let (work_view, work_generation) = self.acquire_work_texture(device, width, height, keep);
        let work_texture = work_view.texture().clone();
        let mut scene_start = queries.cloned();
        let mut uploaded_copies = 0_u32;
        let mut upload_time = std::time::Duration::ZERO;
        let mut uploaded_bytes = 0_u64;

        // Prepare layer textures, uniforms metadata and the Multiply/opaque-backdrop state
        // machine before recording draws so the single per-frame storage buffer can be uploaded
        // once with the correct placeholder flags and backdrop AABB origins.
        struct DrawInfo {
            layer_index: u32,
            layer_view: Option<wgpu::TextureView>,
            placeholder: bool,
            scratch_aabb: Option<crate::pipeline::layer_pass::LayerAabb>,
            backdrop_origin: [u32; 2],
            first_layer: bool,
            backdrop_opaque: bool,
            skipped: bool,
        }

        let mut work_initialized = false;
        let mut backdrop_opaque = false;
        // Skip opaque-backdrop certification work (including the RGBA alpha scan) on frames
        // without any Multiply layer.
        let track_backdrop_opacity = layers
            .iter()
            .any(|layer| layer.blend_mode == BlendMode::Multiply);
        let mut infos: Vec<DrawInfo> = Vec::with_capacity(layers.len());

        for (index, layer) in layers.iter().enumerate() {
            let layer_index = u32::try_from(index).map_err(|_| {
                RenderError::InvalidConfig("layer count exceeds storage instance limit".to_owned())
            })?;
            // Multiply over a non-opaque, already-drawn backdrop: copy only the layer AABB into
            // a scratch texture and evaluate the W3C formula directly in the layer shader.
            let scratch_aabb = if layer.blend_mode == BlendMode::Multiply
                && !backdrop_opaque
                && work_initialized
            {
                match compute_layer_aabb(layer, width, height) {
                    Some(aabb) => Some(aabb),
                    None => {
                        infos.push(DrawInfo {
                            layer_index,
                            layer_view: None,
                            placeholder: layer_placeholder(layer, None),
                            scratch_aabb: None,
                            backdrop_origin: [0, 0],
                            first_layer: false,
                            backdrop_opaque,
                            skipped: true,
                        });
                        continue;
                    }
                }
            } else {
                None
            };
            let start_upload = std::time::Instant::now();
            let (layer_view, uploaded) = match &layer.content {
                LayerContent::Frame(frame) => {
                    let mip_levels = required_mip_levels(layer, frame);
                    let (view, uploaded_bytes) = self.acquire_layer_texture(
                        device,
                        queue,
                        encoder,
                        frame,
                        layer.cache_key.as_ref(),
                        mip_levels,
                        keep,
                        &mut scene_start,
                    )?;
                    (Some(view), uploaded_bytes)
                }
                LayerContent::Placeholder => (None, None),
            };
            if let Some(bytes) = uploaded {
                upload_time += start_upload.elapsed();
                uploaded_copies = uploaded_copies.saturating_add(1);
                uploaded_bytes = uploaded_bytes.saturating_add(bytes);
            }
            let placeholder = layer_placeholder(layer, layer_view.as_ref());
            let backdrop_origin = scratch_aabb.map(|aabb| [aabb.x, aabb.y]).unwrap_or([0, 0]);
            infos.push(DrawInfo {
                layer_index,
                layer_view,
                placeholder,
                scratch_aabb,
                backdrop_origin,
                first_layer: !work_initialized,
                backdrop_opaque,
                skipped: false,
            });
            work_initialized = true;
            if track_backdrop_opacity && layer_makes_backdrop_opaque(layer) {
                backdrop_opaque = true;
            }
        }

        let uniforms: Vec<_> = layers
            .iter()
            .zip(&infos)
            .map(|(layer, info)| {
                build_layer_uniforms(layer, width, height, info.placeholder, info.backdrop_origin)
            })
            .collect();
        let uniform_buffer = layer_uniforms_buffer(device, queue, &uniforms);
        keep.store_buffer(uniform_buffer.clone());

        let last = queries.and_then(|_| infos.iter().rfind(|i| !i.skipped).map(|i| i.layer_index));
        for (layer, info) in layers.iter().zip(&infos) {
            if info.skipped {
                // Offscreen Multiply layer skipped during preparation.
                continue;
            }
            let start = scene_start.take().is_some();
            let timestamps = queries
                .filter(|_| start || last == Some(info.layer_index))
                .map(|query_set| wgpu::RenderPassTimestampWrites {
                    query_set,
                    beginning_of_pass_write_index: start.then_some(0),
                    end_of_pass_write_index: (last == Some(info.layer_index)).then_some(1),
                });
            if let Some(aabb) = info.scratch_aabb {
                let scratch = self.acquire_multiply_scratch(device, aabb.width, aabb.height, keep);
                self.layer.encode_multiply_backdrop(
                    device,
                    encoder,
                    layer,
                    info.layer_index,
                    info.layer_view.as_ref(),
                    &uniform_buffer,
                    &work_texture,
                    &work_view,
                    &scratch,
                    aabb,
                    timestamps,
                    keep,
                )?;
            } else {
                // Fold the transparent clear into the first draw. Over D = 0 every blend mode
                // (including W3C Multiply) equals the premultiplied source S, so the first layer
                // uses the blend-free `replace` pipeline.
                let load_op = if info.first_layer {
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                } else {
                    wgpu::LoadOp::Load
                };
                self.layer.encode_layer_direct(
                    device,
                    encoder,
                    layer,
                    info.layer_index,
                    info.layer_view.as_ref(),
                    &uniform_buffer,
                    &work_view,
                    load_op,
                    info.first_layer,
                    info.backdrop_opaque,
                    timestamps,
                    keep,
                )?;
            }
        }
        if !work_initialized {
            // Empty timeline or every layer skipped: the canvas must still be cleared to
            // transparent black.
            let start = scene_start.take().is_some();
            encode_clear_work(
                encoder,
                &work_view,
                queries.map(|query_set| wgpu::RenderPassTimestampWrites {
                    query_set,
                    beginning_of_pass_write_index: start.then_some(0),
                    end_of_pass_write_index: Some(1),
                }),
            );
        }
        Ok((
            work_view,
            work_generation,
            uploaded_copies,
            uploaded_bytes,
            upload_time,
        ))
    }
}
