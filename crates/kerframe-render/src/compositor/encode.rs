//! Scene encoding: texture acquisition, input conversion and layer draw submission.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use kerframe_core::BlendMode;
use kerframe_core::frames::VideoFrame;

use crate::error::RenderError;
use crate::pipeline::common::{KeepAlive, create_texture};
use crate::pipeline::convert::{InputConvertPipelines, LayerFrameCache};
use crate::pipeline::layer_pass::{
    LayerPassPipelines, build_layer_uniforms, compute_layer_aabb, effect_uniforms,
    encode_clear_work, layer_placeholder, layer_uniforms_buffer, required_mip_levels,
};
use crate::pipeline::mipgen::MipgenPipeline;
use crate::pipeline::output_pass::PreviewOutputCache;
use crate::scene::{LayerContent, LayerFrameKey, PreparedLayer};

use super::{
    Compositor, ReusableScratch, ReusableTexture, layer_makes_backdrop_opaque, lock_layer_cache,
};

#[derive(Clone, Copy)]
pub(super) struct SceneResources<'a> {
    convert: &'a InputConvertPipelines,
    mipgen: &'a MipgenPipeline,
    layer: &'a LayerPassPipelines,
    layer_cache: &'a Mutex<LayerFrameCache>,
    work_texture: &'a Mutex<Option<ReusableTexture>>,
    next_work_generation: &'a AtomicU64,
    preview_output_cache: &'a PreviewOutputCache,
    multiply_scratch: &'a Mutex<Option<ReusableScratch>>,
}

impl SceneResources<'_> {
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
            let cached = lock_layer_cache(self.layer_cache).get(key, mip_levels);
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
            self.mipgen,
            scene_start,
        )?;
        if let Some(key) = cache_key {
            lock_layer_cache(self.layer_cache).insert(key.clone(), mip_levels, view.clone());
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

    /// Reuse a fitting bucket until an animated bound outgrows either axis.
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
            let limit = device.limits().max_texture_dimension_2d;
            let [width, height] = scratch_bucket([width, height], limit);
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
}

impl Compositor {
    pub(super) fn scene_resources(&self) -> SceneResources<'_> {
        SceneResources {
            convert: &self.convert,
            mipgen: &self.mipgen,
            layer: &self.layer,
            layer_cache: &self.layer_cache,
            work_texture: &self.work_texture,
            next_work_generation: &self.next_work_generation,
            preview_output_cache: &self.preview_output_cache,
            multiply_scratch: &self.multiply_scratch,
        }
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
        encode_scene_with(
            self.scene_resources(),
            device,
            queue,
            layers,
            width,
            height,
            encoder,
            queries,
            keep,
        )
    }
}

/// Encodes input conversion + layer draws into `encoder`, returning the single reusable work
/// texture view (no ping-pong or full-resolution Multiply staging exists).
pub(super) fn encode_scene_with(
    resources: SceneResources<'_>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layers: &[PreparedLayer],
    width: u32,
    height: u32,
    encoder: &mut wgpu::CommandEncoder,
    queries: Option<&wgpu::QuerySet>,
    keep: &mut KeepAlive,
) -> Result<(wgpu::TextureView, u64, u32, u64, std::time::Duration), RenderError> {
    let (work_view, work_generation) = resources.acquire_work_texture(device, width, height, keep);
    let work_texture = work_view.texture().clone();
    let mut state = SceneEncodeState {
        resources,
        device,
        queue,
        encoder,
        width,
        height,
        queries,
        keep,
        scene_start: queries.cloned(),
        work_view,
        work_texture,
        work_generation,
        work_initialized: false,
        backdrop_opaque: false,
        // Skip opaque-backdrop certification work (including the RGBA alpha scan) on frames
        // without any Multiply layer.
        track_backdrop_opacity: layers
            .iter()
            .any(|layer| layer.blend_mode == BlendMode::Multiply),
        uploaded_copies: 0,
        upload_time: std::time::Duration::ZERO,
        uploaded_bytes: 0,
    };
    let infos = state.prepare_layers(layers)?;
    let mut uniforms: Vec<_> = layers
        .iter()
        .zip(&infos)
        .map(|(layer, info)| {
            build_layer_uniforms(layer, width, height, info.placeholder, info.scratch_aabb)
        })
        .collect();
    for (index, layer) in layers.iter().enumerate() {
        let first = uniforms.len();
        uniforms[index].row6[2] = first as f32;
        uniforms[index].row6[3] = layer.effects.len() as f32;
        uniforms.extend(layer.effects.iter().map(effect_uniforms));
    }
    let uniform_buffer = layer_uniforms_buffer(device, queue, &uniforms);
    state.keep.store_buffer(uniform_buffer.clone());
    state.record_draws(layers, &infos, &uniform_buffer)?;
    state.clear_if_empty();

    let upload_copies = state.uploaded_copies;
    let upload_bytes = state.uploaded_bytes;
    let upload_time = state.upload_time;
    let work_generation = state.work_generation;
    let work_view = state.work_view;
    Ok((
        work_view,
        work_generation,
        upload_copies,
        upload_bytes,
        upload_time,
    ))
}

struct DrawInfo {
    layer_index: u32,
    layer_view: Option<wgpu::TextureView>,
    placeholder: bool,
    scratch_aabb: Option<crate::pipeline::layer_pass::LayerAabb>,
    first_layer: bool,
    backdrop_opaque: bool,
    skipped: bool,
}

struct SceneEncodeState<'a> {
    resources: SceneResources<'a>,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    encoder: &'a mut wgpu::CommandEncoder,
    width: u32,
    height: u32,
    queries: Option<&'a wgpu::QuerySet>,
    keep: &'a mut KeepAlive,
    scene_start: Option<wgpu::QuerySet>,
    work_view: wgpu::TextureView,
    work_texture: wgpu::Texture,
    work_generation: u64,
    work_initialized: bool,
    backdrop_opaque: bool,
    track_backdrop_opacity: bool,
    uploaded_copies: u32,
    upload_time: std::time::Duration,
    uploaded_bytes: u64,
}

impl SceneEncodeState<'_> {
    fn prepare_layers(&mut self, layers: &[PreparedLayer]) -> Result<Vec<DrawInfo>, RenderError> {
        let mut infos: Vec<DrawInfo> = Vec::with_capacity(layers.len());
        for (index, layer) in layers.iter().enumerate() {
            let layer_index = u32::try_from(index).map_err(|_| {
                RenderError::InvalidConfig("layer count exceeds storage instance limit".to_owned())
            })?;
            self.prepare_layer(layer_index, layer, &mut infos)?;
        }
        Ok(infos)
    }

    fn prepare_layer(
        &mut self,
        layer_index: u32,
        layer: &PreparedLayer,
        infos: &mut Vec<DrawInfo>,
    ) -> Result<(), RenderError> {
        // Multiply over a non-opaque, already-drawn backdrop: copy only the layer AABB into
        // a scratch texture and evaluate the W3C formula directly in the layer shader.
        let scratch_aabb = if layer.blend_mode == BlendMode::Multiply
            && !self.backdrop_opaque
            && self.work_initialized
        {
            match compute_layer_aabb(layer, self.width, self.height) {
                Some(aabb) => Some(aabb),
                None => {
                    infos.push(DrawInfo {
                        layer_index,
                        layer_view: None,
                        placeholder: layer_placeholder(layer, None),
                        scratch_aabb: None,
                        first_layer: false,
                        backdrop_opaque: self.backdrop_opaque,
                        skipped: true,
                    });
                    return Ok(());
                }
            }
        } else {
            None
        };
        let start_upload = std::time::Instant::now();
        let (layer_view, uploaded) = match &layer.content {
            LayerContent::Frame(frame) => {
                let mip_levels = required_mip_levels(layer, frame);
                let (view, uploaded_bytes) = self.resources.acquire_layer_texture(
                    self.device,
                    self.queue,
                    &mut *self.encoder,
                    frame,
                    layer.cache_key.as_ref(),
                    mip_levels,
                    self.keep,
                    &mut self.scene_start,
                )?;
                (Some(view), uploaded_bytes)
            }
            LayerContent::UnsupportedConstantLuminance => {
                return Err(RenderError::UnsupportedConstantLuminance);
            }
            LayerContent::Placeholder => (None, None),
        };
        if let Some(bytes) = uploaded {
            self.upload_time += start_upload.elapsed();
            self.uploaded_copies = self.uploaded_copies.saturating_add(1);
            self.uploaded_bytes = self.uploaded_bytes.saturating_add(bytes);
        }
        let placeholder = layer_placeholder(layer, layer_view.as_ref());
        infos.push(DrawInfo {
            layer_index,
            layer_view,
            placeholder,
            scratch_aabb,
            first_layer: !self.work_initialized,
            backdrop_opaque: self.backdrop_opaque,
            skipped: false,
        });
        self.work_initialized = true;
        if self.track_backdrop_opacity && layer_makes_backdrop_opaque(layer) {
            self.backdrop_opaque = true;
        }
        Ok(())
    }

    fn record_draws(
        &mut self,
        layers: &[PreparedLayer],
        infos: &[DrawInfo],
        uniform_buffer: &wgpu::Buffer,
    ) -> Result<(), RenderError> {
        let last = self
            .queries
            .and_then(|_| infos.iter().rfind(|i| !i.skipped).map(|i| i.layer_index));
        for (layer, info) in layers.iter().zip(infos) {
            if info.skipped {
                // Offscreen Multiply layer skipped during preparation.
                continue;
            }
            let start = self.scene_start.take().is_some();
            let timestamps = self
                .queries
                .filter(|_| start || last == Some(info.layer_index))
                .map(|query_set| wgpu::RenderPassTimestampWrites {
                    query_set,
                    beginning_of_pass_write_index: start.then_some(0),
                    end_of_pass_write_index: (last == Some(info.layer_index)).then_some(1),
                });
            if let Some(aabb) = info.scratch_aabb {
                let scratch = self.resources.acquire_multiply_scratch(
                    self.device,
                    aabb.width,
                    aabb.height,
                    self.keep,
                );
                self.resources.layer.encode_multiply_backdrop(
                    self.device,
                    &mut *self.encoder,
                    layer,
                    info.layer_index,
                    info.layer_view.as_ref(),
                    uniform_buffer,
                    &self.work_texture,
                    &self.work_view,
                    &scratch,
                    aabb,
                    timestamps,
                    self.keep,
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
                self.resources.layer.encode_layer_direct(
                    self.device,
                    &mut *self.encoder,
                    layer,
                    info.layer_index,
                    info.layer_view.as_ref(),
                    uniform_buffer,
                    &self.work_view,
                    load_op,
                    info.first_layer,
                    info.backdrop_opaque,
                    timestamps,
                    self.keep,
                )?;
            }
        }
        Ok(())
    }

    fn clear_if_empty(&mut self) {
        if self.work_initialized {
            return;
        }
        // Empty timeline or every layer skipped: the canvas must still be cleared to
        // transparent black.
        let start = self.scene_start.take().is_some();
        encode_clear_work(
            &mut *self.encoder,
            &self.work_view,
            self.queries
                .map(|query_set| wgpu::RenderPassTimestampWrites {
                    query_set,
                    beginning_of_pass_write_index: start.then_some(0),
                    end_of_pass_write_index: Some(1),
                }),
        );
    }
}

fn scratch_bucket(active: [u32; 2], limit: u32) -> [u32; 2] {
    active.map(|axis| axis.div_ceil(64).saturating_mul(64).min(limit))
}

#[cfg(test)]
mod tests {
    use super::scratch_bucket;

    #[test]
    fn animated_scratch_bounds_share_capacity_up_to_the_device_limit() {
        assert_eq!(scratch_bucket([1, 65], 4096), [64, 128]);
        assert_eq!(scratch_bucket([64, 128], 4096), [64, 128]);
        assert_eq!(scratch_bucket([65, 129], 4096), [128, 192]);
        assert_eq!(scratch_bucket([1, 4010], 4020), [64, 4020]);
    }
}
