//! GPU Input Convert Pass: decoded frame planes (NV12, YUV420P, YUVA420P, P010, RGBA/BGRA/
//! ARGB/ABGR, Gray) -> linear-light premultiplied layer texture.
//!
//! Each decoded frame is uploaded into tightly packed plane textures (repacking padded rows when
//! the source stride is larger than the visible row). YUV/P010/Gray/semi-transparent RGBA go
//! through one fullscreen fragment pass that converts every texel into `Rgba16Float` with the
//! matrix/range constants computed by [`crate::color`]. No CPU `swscale` conversion is involved.
//!
//! Format handling:
//! - NV12: `R8Unorm` luma + `Rg8Unorm` interleaved U/V planes; chroma is bilinearly upsampled
//!   with a ClampToEdge linear sampler and the `AVCHROMA_LOC_LEFT` offset (`+0.25` chroma
//!   texel on X);
//! - YUV420P / YUVA420P: planar `R8Unorm` Y, U, V (+ full-resolution alpha) textures, same
//!   bilinear chroma path;
//! - Gray: one `R8Unorm` texture linearized with the exact sRGB EOTF;
//! - P010: raw FFmpeg MSB-aligned little-endian words `sample << 6` (low 6 bits padding/0),
//!   no CPU shift. With `Features::TEXTURE_FORMAT_16BIT_NORM` the planes upload directly into
//!   `R16Unorm`/`Rg16Unorm` (hardware bilinear chroma via the linear sampler) and the CPU
//!   affine rows fold `65535 / (1023 * 64)` back to code/1023 space; without the feature the
//!   fallback uploads `R16Uint`/`Rg16Uint` and `input_p010_u32.wgsl` shifts `>> 6`, masks
//!   `& 0x3FF`, normalizes `/ 1023` and performs clamped manual bilinear chroma filtering;
//! - RGBA/BGRA with every visible alpha byte equal to `0xFF`: uploaded directly into
//!   `Rgba8UnormSrgb` / `Bgra8UnormSrgb` and returned without a render pass. The texture unit
//!   performs the sRGB decode (`texture_2d<f32>` sampling yields linear RGB), alpha is 1 and
//!   premultiplication is an identity. Padded row strides are honored by the uploader and the
//!   alpha scan ignores padding bytes;
//! - RGBA/BGRA with any non-opaque alpha byte and ARGB/ABGR: one `Rgba8Unorm` texture, channel
//!   order swizzled in the shader, exact sRGB EOTF on RGB, straight alpha premultiplied once
//!   (`rgb *= a`).
//!
//! SDR input conversion uses the unified display-referred sRGB EOTF for every format; P010 and
//! YUV8 also honour `ColorMetadata::transfer` (`Smpte2084` -> PQ EOTF, `Hlg` -> BT.2100 HLG
//! inverse OETF + luminance-based reference OOTF). Every `textureLoad` clamps to `textureDimensions - 1` so odd frame
//! dimensions (AV1/VP9/crop) never read OOB.
//!
//! Converted layer textures can carry a generated mip chain (for downscaled layers, see
//! [`generate_mipmaps`]) in `Rgba16Float` or directly in `Rgba8UnormSrgb`/`Bgra8UnormSrgb` for
//! opaque frames.
//!
//! This module also holds [`LayerFrameCache`], the bounded LRU of converted layer textures kept
//! in VRAM by the compositor so scrubbing/UI redraws of a static frame skip the upload and
//! convert pass for identical [`crate::scene::LayerFrameKey`] entries.
//!
//! Unsupported formats never reach this module from the compositor (the scene builder replaces
//! them with placeholders), but are still rejected with a typed error if called directly.

use std::borrow::Cow;

use kerframe_core::PixelFormat;
use kerframe_core::frames::{PlaneRef, VideoFrame};

use crate::color::{
    P010_UNORM_RAW_SCALE, select_transfer_function, yuv8_conversion, yuv10_conversion,
};
use crate::error::RenderError;
use crate::scene::LayerFrameKey;
use std::sync::Arc;

use crate::pipeline::common::{
    DeviceValidation, KeepAlive, Lazy, create_texture, create_texture_with_mips,
    device_validation_for, dummy_texture_view, p010_params, sampler_entry, texture_entry,
    uint_texture_entry, uniform_buffer, uniform_entry, yuv_params,
};
use crate::pipeline::mipgen::MipgenPipeline;
use crate::pipeline::shaders::{
    INPUT_P010_U32_WGSL, INPUT_P010_WGSL, INPUT_RGBA_WGSL, INPUT_YUV8_WGSL,
};

/// Maximum number of converted layer textures retained in the VRAM cache.
pub(crate) const LAYER_CACHE_MAX_ENTRIES: usize = 16;
/// Maximum estimated byte footprint of the converted layer texture cache (256 MiB).
pub(crate) const LAYER_CACHE_MAX_BYTES: usize = 256 * 1024 * 1024;

/// Bounded least-recently-used cache of converted layer textures kept in VRAM.
///
/// Entries are ordered oldest to newest so hits move to the back and eviction drops the front
/// (dropping the last `TextureView` releases the underlying `Texture`; the cache never retains
/// bind groups).
/// The cache is keyed by [`LayerFrameKey`] (asset id, requested source time, frame PTS, size,
/// format, color metadata and a cheap content fingerprint) plus the generated mip-chain length
/// so reusing a texture can never mix different assets, timestamps, frame content or mip
/// layouts.
#[derive(Default)]
pub(crate) struct LayerFrameCache {
    entries: Vec<CachedLayerEntry>,
    total_bytes: usize,
}

struct CachedLayerEntry {
    key: LayerFrameKey,
    mip_levels: u32,
    view: wgpu::TextureView,
    bytes: usize,
}

impl LayerFrameCache {
    /// Looks up `(key, mip_levels)`, promotes a hit to most-recently-used and returns a cloned
    /// texture view.
    pub(crate) fn get(
        &mut self,
        key: &LayerFrameKey,
        mip_levels: u32,
    ) -> Option<wgpu::TextureView> {
        let position = self
            .entries
            .iter()
            .position(|entry| &entry.key == key && entry.mip_levels == mip_levels)?;
        let entry = self.entries.remove(position);
        let view = entry.view.clone();
        self.entries.push(entry);
        Some(view)
    }

    /// Inserts a converted layer texture, evicting least-recently-used entries past the entry or
    /// byte budget (a single entry larger than the byte budget is still kept).
    pub(crate) fn insert(&mut self, key: LayerFrameKey, mip_levels: u32, view: wgpu::TextureView) {
        let bytes = cached_texture_bytes(&view);
        if let Some(position) = self
            .entries
            .iter()
            .position(|entry| entry.key == key && entry.mip_levels == mip_levels)
        {
            let removed = self.entries.remove(position);
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= LAYER_CACHE_MAX_ENTRIES
                || self.total_bytes.saturating_add(bytes) > LAYER_CACHE_MAX_BYTES)
        {
            let removed = self.entries.remove(0);
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.push(CachedLayerEntry {
            key,
            mip_levels,
            view,
            bytes,
        });
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    /// Number of textures currently cached.
    pub(crate) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Estimated byte footprint of the cached textures.
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

fn cached_texture_bytes(view: &wgpu::TextureView) -> usize {
    let texture = view.texture();
    let bytes_per_pixel = match texture.format() {
        wgpu::TextureFormat::Rgba8UnormSrgb | wgpu::TextureFormat::Bgra8UnormSrgb => 4,
        _ => 8,
    };
    u32_len(texture.width())
        .saturating_mul(u32_len(texture.height()))
        .saturating_mul(bytes_per_pixel)
}

/// Description of one source plane to upload into a 2D texture.
#[derive(Clone, Copy)]
struct UploadSpec<'a> {
    label: &'static str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    row_bytes: usize,
    plane: PlaneRef<'a>,
}

/// Uploads a plane into a new sampled texture with `TEXTURE_BINDING | COPY_DST` usage.
fn upload_plane(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    spec: UploadSpec<'_>,
) -> Result<(wgpu::Texture, u64), RenderError> {
    upload_plane_with_usage(
        device,
        queue,
        &spec,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    )
}

/// Uploads a plane into a new sampled texture, repacking padded rows to tight rows.
fn upload_plane_with_usage(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    spec: &UploadSpec<'_>,
    usage: wgpu::TextureUsages,
) -> Result<(wgpu::Texture, u64), RenderError> {
    let rows = usize::try_from(spec.height)
        .map_err(|_| RenderError::InvalidFrame("plane height does not fit usize".to_owned()))?;
    let required = spec
        .plane
        .stride
        .checked_mul(rows)
        .ok_or_else(|| RenderError::InvalidFrame("plane stride overflow".to_owned()))?;
    let tight_len = spec
        .row_bytes
        .checked_mul(rows)
        .ok_or_else(|| RenderError::InvalidFrame("plane row size overflow".to_owned()))?;
    let data: &[u8] = spec.plane.data;
    if spec.plane.stride < spec.row_bytes || data.len() < required {
        return Err(RenderError::InvalidFrame(format!(
            "plane {} requires stride >= {} and at least {} bytes, got stride {} and {} bytes",
            spec.label,
            spec.row_bytes,
            required,
            spec.plane.stride,
            data.len()
        )));
    }

    let tight: Cow<'_, [u8]> = if spec.plane.stride == spec.row_bytes {
        Cow::Borrowed(data.get(..tight_len).unwrap_or(data))
    } else {
        let mut packed = Vec::with_capacity(tight_len);
        for row in 0..rows {
            let start = row * spec.plane.stride;
            let end = start + spec.row_bytes;
            let Some(chunk) = data.get(start..end) else {
                return Err(RenderError::InvalidFrame(format!(
                    "plane {} row {row} is out of bounds",
                    spec.label
                )));
            };
            packed.extend_from_slice(chunk);
        }
        Cow::Owned(packed)
    };

    let texture = create_texture(
        device,
        spec.label,
        spec.width,
        spec.height,
        spec.format,
        usage,
    );
    let row_bytes_u32 = u32::try_from(spec.row_bytes)
        .map_err(|_| RenderError::InvalidFrame("row stride exceeds u32".to_owned()))?;
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &tight,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row_bytes_u32),
            rows_per_image: Some(spec.height),
        },
        wgpu::Extent3d {
            width: spec.width,
            height: spec.height,
            depth_or_array_layers: 1,
        },
    );
    Ok((texture, tight.len() as u64))
}

fn plane_at(frame: &VideoFrame, index: usize) -> Result<PlaneRef<'_>, RenderError> {
    frame.plane(index).ok_or_else(|| {
        RenderError::InvalidFrame(format!(
            "frame format {} is missing plane {index}",
            frame.meta.format
        ))
    })
}

fn u32_len(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// Returns true when every visible pixel of `frame` is guaranteed to have alpha `1.0`.
///
/// YUV420P / NV12 / P010 / Gray carry no alpha plane; RGBA/BGRA frames are scanned for all
/// visible alpha bytes equal to `0xFF` (row padding bytes are ignored, early-exit on the first
/// non-opaque pixel). YUVA420P and ARGB/ABGR are treated conservatively as non-opaque.
pub(crate) fn frame_alpha_is_opaque(frame: &VideoFrame) -> bool {
    match frame.meta.format {
        PixelFormat::Nv12 | PixelFormat::Yuv420p | PixelFormat::P010 | PixelFormat::Gray => true,
        PixelFormat::Rgba | PixelFormat::Bgra => frame.plane(0).is_some_and(|plane| {
            rgba_plane_alpha_is_opaque(plane, frame.meta.width, frame.meta.height)
        }),
        _ => false,
    }
}

fn rgba_plane_alpha_is_opaque(plane: PlaneRef<'_>, width: u32, height: u32) -> bool {
    // Alpha is byte 3 of every RGBA/BGRA pixel. Scan four pixels per 16-byte chunk with a
    // u128 mask (SIMD-friendly, early exit on the first non-opaque pixel) instead of visiting
    // every byte individually on streaming 4K RGBA frames.
    const ALPHA_MASK: u128 =
        u128::from_le_bytes([0, 0, 0, 0xFF, 0, 0, 0, 0xFF, 0, 0, 0, 0xFF, 0, 0, 0, 0xFF]);

    let Some(row_bytes) = u32_len(width).checked_mul(4) else {
        return false;
    };
    let rows = u32_len(height);
    if plane.stride < row_bytes {
        return false;
    }
    let Some(required) = plane.stride.checked_mul(rows) else {
        return false;
    };
    if plane.data.len() < required {
        return false;
    }
    for row in 0..rows {
        let Some(start) = row.checked_mul(plane.stride) else {
            return false;
        };
        let Some(end) = start.checked_add(row_bytes) else {
            return false;
        };
        let Some(row_data) = plane.data.get(start..end) else {
            return false;
        };
        let (chunks, remainder) = row_data.as_chunks::<16>();
        for chunk in chunks {
            let word = u128::from_le_bytes(*chunk);
            if word & ALPHA_MASK != ALPHA_MASK {
                return false;
            }
        }
        let (tail_pixels, tail_bytes) = remainder.as_chunks::<4>();
        if !tail_bytes.is_empty() || !tail_pixels.iter().all(|pixel| pixel[3] == 0xFF) {
            return false;
        }
    }
    true
}

/// Uploads an opaque RGBA/BGRA frame straight into an sRGB texture without a convert pass.
///
/// Hardware sRGB decoding in the texture unit yields linear RGB; all alpha bytes are `0xFF`, so
/// straight and premultiplied alpha are identical. When `mip_levels > 1` the texture is created
/// with that mip chain and mipmaps fill the levels using the matching sRGB-format pipeline.
pub(crate) fn upload_opaque_rgba_srgb(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    frame: &VideoFrame,
    mip_levels: u32,
    keep: &mut KeepAlive,
    mipgen: &MipgenPipeline,
    scene_start: &mut Option<wgpu::QuerySet>,
) -> Result<(wgpu::TextureView, u64), RenderError> {
    let plane = plane_at(frame, 0)?;
    let format = match &frame.meta.format {
        PixelFormat::Rgba => wgpu::TextureFormat::Rgba8UnormSrgb,
        PixelFormat::Bgra => wgpu::TextureFormat::Bgra8UnormSrgb,
        other => {
            return Err(RenderError::UnsupportedPixelFormat {
                format: other.as_str().to_owned(),
                context: "opaque rgba direct upload",
            });
        }
    };
    let width_usize = u32_len(frame.meta.width);
    let row_bytes = width_usize
        .checked_mul(4)
        .ok_or_else(|| RenderError::InvalidFrame("rgba row size overflow".to_owned()))?;
    let rows = u32_len(frame.meta.height);
    let required = plane
        .stride
        .checked_mul(rows)
        .ok_or_else(|| RenderError::InvalidFrame("plane stride overflow".to_owned()))?;
    let tight_len = row_bytes
        .checked_mul(rows)
        .ok_or_else(|| RenderError::InvalidFrame("plane row size overflow".to_owned()))?;
    let data: &[u8] = plane.data;
    if plane.stride < row_bytes || data.len() < required {
        return Err(RenderError::InvalidFrame(format!(
            "plane layer-rgba-srgb requires stride >= {row_bytes} and at least {required} bytes, got stride {} and {} bytes",
            plane.stride,
            data.len()
        )));
    }
    let tight: Cow<'_, [u8]> = if plane.stride == row_bytes {
        Cow::Borrowed(data.get(..tight_len).unwrap_or(data))
    } else {
        let mut packed = Vec::with_capacity(tight_len);
        for row in 0..rows {
            let start = row * plane.stride;
            let end = start + row_bytes;
            let Some(chunk) = data.get(start..end) else {
                return Err(RenderError::InvalidFrame(format!(
                    "plane layer-rgba-srgb row {row} is out of bounds"
                )));
            };
            packed.extend_from_slice(chunk);
        }
        Cow::Owned(packed)
    };
    let texture = create_texture_with_mips(
        device,
        "layer-rgba-srgb",
        frame.meta.width,
        frame.meta.height,
        format,
        wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        mip_levels,
    );
    let row_bytes_u32 = u32::try_from(row_bytes)
        .map_err(|_| RenderError::InvalidFrame("row stride exceeds u32".to_owned()))?;
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &tight,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row_bytes_u32),
            rows_per_image: Some(frame.meta.height),
        },
        wgpu::Extent3d {
            width: frame.meta.width,
            height: frame.meta.height,
            depth_or_array_layers: 1,
        },
    );
    if texture.mip_level_count() > 1 {
        mipgen.generate_mipmaps(device, encoder, &texture, keep, scene_start)?;
    }
    Ok((keep.store_texture(texture), tight_len as u64))
}

pub(crate) struct InputConvertPipelines {
    validation: Arc<DeviceValidation>,
    input_yuv8_layout: wgpu::BindGroupLayout,
    input_yuv8_shader: Lazy<wgpu::ShaderModule>,
    input_yuv8_pipelines: [Lazy<wgpu::RenderPipeline>; 4],
    input_p010_shader: Lazy<wgpu::ShaderModule>,
    input_p010_u32_shader: Lazy<wgpu::ShaderModule>,
    input_p010_unorm_layout: wgpu::BindGroupLayout,
    input_p010_unorm_pipeline: Lazy<wgpu::RenderPipeline>,
    input_p010_u32_layout: wgpu::BindGroupLayout,
    input_p010_u32_pipeline: Lazy<wgpu::RenderPipeline>,
    input_rgba_shader: Lazy<wgpu::ShaderModule>,
    input_rgba_layout: wgpu::BindGroupLayout,
    input_rgba_pipelines: [Lazy<wgpu::RenderPipeline>; 4],
    linear_sampler: wgpu::Sampler,
    dummy_r8_view: wgpu::TextureView,
}

struct Yuv8Planes {
    y_view: wgpu::TextureView,
    u_view: Option<wgpu::TextureView>,
    v_view: Option<wgpu::TextureView>,
    a_view: Option<wgpu::TextureView>,
    upload_bytes: u64,
    format_kind: usize,
}

struct Yuv8Chroma {
    u_view: Option<wgpu::TextureView>,
    v_view: Option<wgpu::TextureView>,
    a_view: Option<wgpu::TextureView>,
    upload_bytes: u64,
}

struct P010Planes {
    y_view: wgpu::TextureView,
    uv_view: wgpu::TextureView,
    upload_bytes: u64,
    use_unorm: bool,
}

impl InputConvertPipelines {
    pub(crate) fn new(device: &wgpu::Device) -> Result<Self, RenderError> {
        let validation = device_validation_for(device)?;
        let input_yuv8_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kerframe-input-yuv8-layout"),
            entries: &[
                texture_entry(0, wgpu::ShaderStages::FRAGMENT, true),
                texture_entry(1, wgpu::ShaderStages::FRAGMENT, true),
                texture_entry(2, wgpu::ShaderStages::FRAGMENT, true),
                texture_entry(3, wgpu::ShaderStages::FRAGMENT, true),
                uniform_entry(4, wgpu::ShaderStages::FRAGMENT),
                sampler_entry(5, wgpu::ShaderStages::FRAGMENT),
            ],
        });
        let input_p010_unorm_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("kerframe-input-p010-unorm-layout"),
                entries: &[
                    texture_entry(0, wgpu::ShaderStages::FRAGMENT, true),
                    texture_entry(1, wgpu::ShaderStages::FRAGMENT, true),
                    uniform_entry(2, wgpu::ShaderStages::FRAGMENT),
                    sampler_entry(3, wgpu::ShaderStages::FRAGMENT),
                ],
            });
        let input_p010_u32_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("kerframe-input-p010-u32-layout"),
                entries: &[
                    uint_texture_entry(0, wgpu::ShaderStages::FRAGMENT),
                    uint_texture_entry(1, wgpu::ShaderStages::FRAGMENT),
                    uniform_entry(2, wgpu::ShaderStages::FRAGMENT),
                ],
            });
        let input_rgba_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kerframe-input-rgba-layout"),
            entries: &[texture_entry(0, wgpu::ShaderStages::FRAGMENT, true)],
        });
        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kerframe-layer-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            anisotropy_clamp: 8,
            ..wgpu::SamplerDescriptor::default()
        });
        let dummy_r8_view = dummy_texture_view(
            device,
            "kerframe-dummy-r8",
            wgpu::TextureFormat::R8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING,
        );
        Ok(Self {
            validation,
            input_yuv8_layout,
            input_yuv8_shader: Lazy::new(),
            input_yuv8_pipelines: std::array::from_fn(|_| Lazy::new()),
            input_p010_shader: Lazy::new(),
            input_p010_u32_shader: Lazy::new(),
            input_p010_unorm_layout,
            input_p010_unorm_pipeline: Lazy::new(),
            input_p010_u32_layout,
            input_p010_u32_pipeline: Lazy::new(),
            input_rgba_shader: Lazy::new(),
            input_rgba_layout,
            input_rgba_pipelines: std::array::from_fn(|_| Lazy::new()),
            linear_sampler,
            dummy_r8_view,
        })
    }

    pub(crate) fn pipeline_yuv8(&self, kind: usize) -> Result<&wgpu::RenderPipeline, RenderError> {
        let slot = self.input_yuv8_pipelines.get(kind).ok_or_else(|| {
            RenderError::InvalidConfig(format!("unknown YUV8 input format kind {kind}"))
        })?;
        if let Some(cached) = slot.get_cached() {
            return cached;
        }
        let label = format!("kerframe-input-yuv8-pipeline-{kind}");
        let shader = self.validation.lazy_shader(
            &self.input_yuv8_shader,
            "kerframe-input-yuv8",
            INPUT_YUV8_WGSL,
        )?;
        slot.get(&self.validation, &label, || {
            let constants = [("FORMAT_KIND", kind as f64)];
            self.validation.build_fullscreen_pipeline(
                &label,
                &self.input_yuv8_layout,
                shader,
                ("vs_main", "fs_main"),
                wgpu::TextureFormat::Rgba16Float,
                None,
                &constants,
            )
        })
    }

    pub(crate) fn pipeline_p010_unorm(&self) -> Result<&wgpu::RenderPipeline, RenderError> {
        if let Some(cached) = self.input_p010_unorm_pipeline.get_cached() {
            return cached;
        }
        let label = "kerframe-input-p010-unorm-pipeline";
        let shader = self.validation.lazy_shader(
            &self.input_p010_shader,
            "kerframe-input-p010",
            INPUT_P010_WGSL,
        )?;
        self.input_p010_unorm_pipeline
            .get(&self.validation, label, || {
                self.validation.build_fullscreen_pipeline(
                    label,
                    &self.input_p010_unorm_layout,
                    shader,
                    ("vs_main", "fs_main"),
                    wgpu::TextureFormat::Rgba16Float,
                    None,
                    &[],
                )
            })
    }

    pub(crate) fn pipeline_p010_u32(&self) -> Result<&wgpu::RenderPipeline, RenderError> {
        if let Some(cached) = self.input_p010_u32_pipeline.get_cached() {
            return cached;
        }
        let label = "kerframe-input-p010-u32-pipeline";
        let shader = self.validation.lazy_shader(
            &self.input_p010_u32_shader,
            "kerframe-input-p010-u32",
            INPUT_P010_U32_WGSL,
        )?;
        self.input_p010_u32_pipeline
            .get(&self.validation, label, || {
                self.validation.build_fullscreen_pipeline(
                    label,
                    &self.input_p010_u32_layout,
                    shader,
                    ("vs_main", "fs_main"),
                    wgpu::TextureFormat::Rgba16Float,
                    None,
                    &[],
                )
            })
    }

    pub(crate) fn pipeline_rgba(&self, order: usize) -> Result<&wgpu::RenderPipeline, RenderError> {
        let slot = self.input_rgba_pipelines.get(order).ok_or_else(|| {
            RenderError::InvalidConfig(format!("unknown RGBA channel order {order}"))
        })?;
        if let Some(cached) = slot.get_cached() {
            return cached;
        }
        let label = format!("kerframe-input-rgba-pipeline-{order}");
        let shader = self.validation.lazy_shader(
            &self.input_rgba_shader,
            "kerframe-input-rgba",
            INPUT_RGBA_WGSL,
        )?;
        slot.get(&self.validation, &label, || {
            let constants = [("CHANNEL_ORDER", order as f64)];
            self.validation.build_fullscreen_pipeline(
                &label,
                &self.input_rgba_layout,
                shader,
                ("vs_main", "fs_main"),
                wgpu::TextureFormat::Rgba16Float,
                None,
                &constants,
            )
        })
    }

    /// Encodes the Input Convert Pass for `frame` into the current command encoder.
    pub(crate) fn encode_input_convert(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &VideoFrame,
        mip_levels: u32,
        keep: &mut KeepAlive,
        mipgen: &MipgenPipeline,
        scene_start: &mut Option<wgpu::QuerySet>,
    ) -> Result<(wgpu::TextureView, u64), RenderError> {
        if frame.meta.color.matrix == kerframe_core::ColorMatrix::Bt2020Cl {
            return Err(RenderError::UnsupportedConstantLuminance);
        }

        frame
            .validate_layout()
            .map_err(|error| RenderError::InvalidFrame(error.to_string()))?;
        if frame.cpu_planes().is_none() {
            return Err(RenderError::InvalidFrame(
                "GPU-resident ExternalSurface frames are not yet supported by CPU upload path"
                    .to_owned(),
            ));
        }

        if matches!(frame.meta.format, PixelFormat::Rgba | PixelFormat::Bgra)
            && frame_alpha_is_opaque(frame)
        {
            return upload_opaque_rgba_srgb(
                device,
                queue,
                encoder,
                frame,
                mip_levels,
                keep,
                mipgen,
                scene_start,
            );
        }

        let target = create_texture_with_mips(
            device,
            "kerframe-layer-converted",
            frame.meta.width,
            frame.meta.height,
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST,
            mip_levels,
        );
        let target_mip0_view = target.create_view(&wgpu::TextureViewDescriptor {
            label: Some("kerframe-layer-converted-mip0"),
            base_mip_level: 0,
            mip_level_count: Some(1),
            ..wgpu::TextureViewDescriptor::default()
        });

        let (pipeline, bind_group, label, upload_bytes) = match &frame.meta.format {
            PixelFormat::Nv12
            | PixelFormat::Yuv420p
            | PixelFormat::Yuva420p
            | PixelFormat::Gray => self.convert_yuv8(device, queue, frame, keep)?,
            PixelFormat::P010 => self.convert_p010(device, queue, frame, keep)?,
            PixelFormat::Rgba | PixelFormat::Bgra | PixelFormat::Argb | PixelFormat::Abgr => {
                self.convert_rgba8(device, queue, frame, keep)?
            }
            other => {
                return Err(RenderError::UnsupportedPixelFormat {
                    format: other.as_str().to_owned(),
                    context: "input convert",
                });
            }
        };

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_mip0_view,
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
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        keep.store_bind_group(bind_group);
        if target.mip_level_count() > 1 {
            mipgen.generate_mipmaps(device, encoder, &target, keep, scene_start)?;
        }
        let target_view = keep.store_texture(target);
        Ok((target_view, upload_bytes))
    }

    fn upload_yuv8_planes(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
        keep: &mut KeepAlive,
    ) -> Result<Yuv8Planes, RenderError> {
        let width = frame.meta.width;
        let height = frame.meta.height;
        let width_usize = u32_len(width);

        let y_plane = plane_at(frame, 0)?;
        let (y_tex, y_bytes) = upload_plane(
            device,
            queue,
            UploadSpec {
                label: "convert-y",
                width,
                height,
                format: wgpu::TextureFormat::R8Unorm,
                row_bytes: width_usize,
                plane: y_plane,
            },
        )?;
        let y_view = keep.store_texture(y_tex);

        let format_kind = match &frame.meta.format {
            PixelFormat::Nv12 => 0_usize,
            PixelFormat::Yuv420p => 1,
            PixelFormat::Yuva420p => 2,
            PixelFormat::Gray => 3,
            other => {
                return Err(RenderError::UnsupportedPixelFormat {
                    format: other.as_str().to_owned(),
                    context: "yuv8 convert",
                });
            }
        };

        let chroma = Self::upload_yuv8_chroma(device, queue, frame, keep)?;
        Ok(Yuv8Planes {
            y_view,
            u_view: chroma.u_view,
            v_view: chroma.v_view,
            a_view: chroma.a_view,
            upload_bytes: y_bytes.saturating_add(chroma.upload_bytes),
            format_kind,
        })
    }

    fn upload_yuv8_chroma(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
        keep: &mut KeepAlive,
    ) -> Result<Yuv8Chroma, RenderError> {
        let width = frame.meta.width;
        let height = frame.meta.height;
        let chroma_w = width.div_ceil(2);
        let chroma_h = height.div_ceil(2);
        let width_usize = u32_len(width);
        let mut upload_bytes = 0_u64;
        let mut u_view = None;
        let mut v_view = None;
        let mut a_view = None;

        // Chroma/alpha textures are created only for the formats that need them; missing planes
        // bind the compositor's 1x1 dummy view (ignored by the shader for that format kind).
        if frame.meta.format == PixelFormat::Nv12 {
            let uv_plane = plane_at(frame, 1)?;
            let uv_row_bytes = u32_len(chroma_w) * 2;
            let (uv_tex, uv_bytes) = upload_plane(
                device,
                queue,
                UploadSpec {
                    label: "convert-uv",
                    width: chroma_w,
                    height: chroma_h,
                    format: wgpu::TextureFormat::Rg8Unorm,
                    row_bytes: uv_row_bytes,
                    plane: uv_plane,
                },
            )?;
            upload_bytes = upload_bytes.saturating_add(uv_bytes);
            u_view = Some(keep.store_texture(uv_tex));
        } else if frame.meta.format != PixelFormat::Gray {
            let u_plane = plane_at(frame, 1)?;
            let v_plane = plane_at(frame, 2)?;
            let chroma_row_bytes = u32_len(chroma_w);
            let (u_tex, u_bytes) = upload_plane(
                device,
                queue,
                UploadSpec {
                    label: "convert-u",
                    width: chroma_w,
                    height: chroma_h,
                    format: wgpu::TextureFormat::R8Unorm,
                    row_bytes: chroma_row_bytes,
                    plane: u_plane,
                },
            )?;
            upload_bytes = upload_bytes.saturating_add(u_bytes);
            u_view = Some(keep.store_texture(u_tex));
            let (v_tex, v_bytes) = upload_plane(
                device,
                queue,
                UploadSpec {
                    label: "convert-v",
                    width: chroma_w,
                    height: chroma_h,
                    format: wgpu::TextureFormat::R8Unorm,
                    row_bytes: chroma_row_bytes,
                    plane: v_plane,
                },
            )?;
            upload_bytes = upload_bytes.saturating_add(v_bytes);
            v_view = Some(keep.store_texture(v_tex));
            if frame.meta.format == PixelFormat::Yuva420p {
                let a_plane = plane_at(frame, 3)?;
                let (a_tex, a_bytes) = upload_plane(
                    device,
                    queue,
                    UploadSpec {
                        label: "convert-a",
                        width,
                        height,
                        format: wgpu::TextureFormat::R8Unorm,
                        row_bytes: width_usize,
                        plane: a_plane,
                    },
                )?;
                upload_bytes = upload_bytes.saturating_add(a_bytes);
                a_view = Some(keep.store_texture(a_tex));
            }
        }
        Ok(Yuv8Chroma {
            u_view,
            v_view,
            a_view,
            upload_bytes,
        })
    }

    fn convert_yuv8<'a>(
        &'a self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
        keep: &mut KeepAlive,
    ) -> Result<(&'a wgpu::RenderPipeline, wgpu::BindGroup, &'static str, u64), RenderError> {
        let planes = Self::upload_yuv8_planes(device, queue, frame, keep)?;
        let u_view = planes.u_view.as_ref().unwrap_or(&self.dummy_r8_view);
        let v_view = planes.v_view.as_ref().unwrap_or(&self.dummy_r8_view);
        let a_view = planes.a_view.as_ref().unwrap_or(&self.dummy_r8_view);

        let conversion = yuv8_conversion(
            frame.meta.color.matrix,
            frame.meta.color.range,
            frame.meta.width,
            frame.meta.height,
        )?;
        let transfer = select_transfer_function(frame.meta.color.transfer);
        let params = yuv_params(conversion, transfer, frame.meta.color.chroma_location);
        let uniform = uniform_buffer(device, queue, "convert-yuv8-params", &params);
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("convert-yuv8-bind-group"),
            layout: &self.input_yuv8_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&planes.y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(u_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(v_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(a_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });
        keep.store_buffer(uniform);
        Ok((
            self.pipeline_yuv8(planes.format_kind)?,
            bind_group,
            "kerframe-convert-yuv8",
            planes.upload_bytes,
        ))
    }

    fn upload_p010_planes(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
        keep: &mut KeepAlive,
    ) -> Result<P010Planes, RenderError> {
        let width = frame.meta.width;
        let height = frame.meta.height;
        let chroma_w = width.div_ceil(2);
        let chroma_h = height.div_ceil(2);
        let y_plane = plane_at(frame, 0)?;
        let uv_plane = plane_at(frame, 1)?;

        let y_row_bytes = u32_len(width) * 2;
        let uv_row_bytes = u32_len(chroma_w) * 4;
        // Raw P010 words stay MSB-aligned (`sample << 6`): no CPU shift/normalization on either
        // path. When the device supports 16-bit normalized textures the planes upload straight
        // into R16Unorm/Rg16Unorm and hardware bilinear filters chroma; otherwise R16Uint/Rg16Uint
        // + the u32 shader fallback extracts `(word >> 6) & 0x3FF`.
        let use_unorm = device
            .features()
            .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
        let (y_format, uv_format) = if use_unorm {
            (
                wgpu::TextureFormat::R16Unorm,
                wgpu::TextureFormat::Rg16Unorm,
            )
        } else {
            (wgpu::TextureFormat::R16Uint, wgpu::TextureFormat::Rg16Uint)
        };
        let (y_tex, y_bytes) = upload_plane(
            device,
            queue,
            UploadSpec {
                label: "convert-p010-y",
                width,
                height,
                format: y_format,
                row_bytes: y_row_bytes,
                plane: y_plane,
            },
        )?;
        let (uv_tex, uv_bytes) = upload_plane(
            device,
            queue,
            UploadSpec {
                label: "convert-p010-uv",
                width: chroma_w,
                height: chroma_h,
                format: uv_format,
                row_bytes: uv_row_bytes,
                plane: uv_plane,
            },
        )?;
        let upload_bytes = y_bytes.saturating_add(uv_bytes);
        let y_view = keep.store_texture(y_tex);
        let uv_view = keep.store_texture(uv_tex);
        Ok(P010Planes {
            y_view,
            uv_view,
            upload_bytes,
            use_unorm,
        })
    }

    fn p010_unorm_bind_group(
        &self,
        device: &wgpu::Device,
        planes: &P010Planes,
        uniform: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("convert-p010-unorm-bind-group"),
            layout: &self.input_p010_unorm_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&planes.y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&planes.uv_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        })
    }

    fn p010_u32_bind_group(
        &self,
        device: &wgpu::Device,
        planes: &P010Planes,
        uniform: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("convert-p010-u32-bind-group"),
            layout: &self.input_p010_u32_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&planes.y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&planes.uv_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
            ],
        })
    }

    fn convert_p010<'a>(
        &'a self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
        keep: &mut KeepAlive,
    ) -> Result<(&'a wgpu::RenderPipeline, wgpu::BindGroup, &'static str, u64), RenderError> {
        let planes = Self::upload_p010_planes(device, queue, frame, keep)?;
        let conversion = yuv10_conversion(
            frame.meta.color.matrix,
            frame.meta.color.range,
            frame.meta.width,
            frame.meta.height,
        )?;
        let transfer = select_transfer_function(frame.meta.color.transfer);
        let raw_scale = if planes.use_unorm {
            P010_UNORM_RAW_SCALE
        } else {
            1.0
        };
        let params = p010_params(
            conversion,
            raw_scale,
            transfer,
            frame.meta.color.chroma_location,
        );
        let uniform = uniform_buffer(device, queue, "convert-p010-params", &params);
        if planes.use_unorm {
            let bind_group = self.p010_unorm_bind_group(device, &planes, &uniform);
            keep.store_buffer(uniform);
            Ok((
                self.pipeline_p010_unorm()?,
                bind_group,
                "kerframe-convert-p010-unorm",
                planes.upload_bytes,
            ))
        } else {
            let bind_group = self.p010_u32_bind_group(device, &planes, &uniform);
            keep.store_buffer(uniform);
            Ok((
                self.pipeline_p010_u32()?,
                bind_group,
                "kerframe-convert-p010-u32",
                planes.upload_bytes,
            ))
        }
    }

    fn convert_rgba8<'a>(
        &'a self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
        keep: &mut KeepAlive,
    ) -> Result<(&'a wgpu::RenderPipeline, wgpu::BindGroup, &'static str, u64), RenderError> {
        let plane = plane_at(frame, 0)?;
        let row_bytes = u32_len(frame.meta.width) * 4;
        let (texture, upload_bytes) = upload_plane(
            device,
            queue,
            UploadSpec {
                label: "convert-rgba",
                width: frame.meta.width,
                height: frame.meta.height,
                format: wgpu::TextureFormat::Rgba8Unorm,
                row_bytes,
                plane,
            },
        )?;
        let view = keep.store_texture(texture);
        let order = match &frame.meta.format {
            PixelFormat::Rgba => 0_u32,
            PixelFormat::Bgra => 1,
            PixelFormat::Argb => 2,
            PixelFormat::Abgr => 3,
            other => {
                return Err(RenderError::UnsupportedPixelFormat {
                    format: other.as_str().to_owned(),
                    context: "rgba convert",
                });
            }
        };
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("convert-rgba-bind-group"),
            layout: &self.input_rgba_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        Ok((
            self.pipeline_rgba(order as usize)?,
            bind_group,
            "kerframe-convert-rgba",
            upload_bytes,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_core::ColorMetadata;
    use kerframe_core::frames::Plane;

    #[test]
    fn rgba_alpha_scan_honors_stride_and_ignores_row_padding() {
        let width = 2_u32;
        let height = 2_u32;
        let row_bytes = 8_usize;
        let stride = 12_usize;
        let mut data = Vec::new();
        for _ in 0..height {
            // Two opaque pixels followed by 4 padding bytes whose alpha byte is zero.
            data.extend_from_slice(&[10, 20, 30, 255, 40, 50, 60, 255]);
            data.extend_from_slice(&[0, 0, 0, 0]);
        }
        let plane = PlaneRef {
            data: &data,
            stride,
        };
        assert!(rgba_plane_alpha_is_opaque(plane, width, height));
        assert!(row_bytes < stride);

        // One semi-transparent visible pixel flips the result to false.
        let mut translucent = data;
        translucent[7] = 254;
        let plane = PlaneRef {
            data: &translucent,
            stride,
        };
        assert!(!rgba_plane_alpha_is_opaque(plane, width, height));
    }

    #[test]
    fn frame_alpha_is_opaque_matches_format_contract() {
        let frame = |format: PixelFormat, planes: Vec<Plane>| {
            VideoFrame::new(2, 1, format, planes, ColorMetadata::default(), 0)
        };
        let opaque_plane = || Plane::new(vec![255_u8; 8], 8);
        assert!(frame_alpha_is_opaque(&frame(
            PixelFormat::Rgba,
            vec![opaque_plane()]
        )));
        assert!(frame_alpha_is_opaque(&frame(
            PixelFormat::Bgra,
            vec![opaque_plane()]
        )));
        assert!(!frame_alpha_is_opaque(&frame(
            PixelFormat::Argb,
            vec![opaque_plane()]
        )));
        assert!(!frame_alpha_is_opaque(&frame(
            PixelFormat::Yuva420p,
            Vec::new()
        )));
        assert!(frame_alpha_is_opaque(&frame(PixelFormat::Nv12, Vec::new())));
    }
}
