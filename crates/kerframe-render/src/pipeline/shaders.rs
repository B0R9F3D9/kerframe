//! WGSL shader sources embedded with `include_str!` and the uniform buffer layouts shared
//! with those shaders.
//!
//! Every shader lives in the crate-local `shaders/` directory and is pure WGSL (no WESL).
//! Uniform structs use only `vec4` rows so the Rust `#[repr(C, align(16))]` layout matches WGSL's uniform
//! and storage address space alignment rules exactly; unit tests below pin the byte sizes.
//!
//! `layer.wgsl` reads its per-frame layer parameters from a single read-only storage buffer
//! (`array<LayerUniforms>`) indexed by `@builtin(instance_index)`; each element is eleven
//! 16-byte-aligned `vec4<f32>` rows (176 bytes), matching the natural storage array stride.
//!
//! ```
//! use kerframe_render::shaders::{
//!     LAYER_UNIFORMS_SIZE, LAYER_UNIFORMS_STRIDE, OUTPUT_PARAMS_SIZE, P010_PARAMS_SIZE,
//!     YUV_PARAMS_SIZE,
//! };
//!
//! assert_eq!(YUV_PARAMS_SIZE, 80);
//! assert_eq!(P010_PARAMS_SIZE, 80);
//! assert_eq!(LAYER_UNIFORMS_SIZE, 176);
//! assert_eq!(LAYER_UNIFORMS_STRIDE, 176);
//! assert_eq!(OUTPUT_PARAMS_SIZE, 64);
//! ```

/// Input Convert Pass for 8-bit NV12 / YUV420P / YUVA420P / Gray -> linear `Rgba16Float`.
/// Specialized per format through `override FORMAT_KIND` (0 NV12, 1 YUV420P, 2 YUVA420P, 3 Gray).
pub const INPUT_YUV8_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/input_yuv8.wgsl"
));
/// Input Convert Pass for 10-bit P010 via `R16Unorm`/`Rg16Unorm` (requires
/// `Features::TEXTURE_FORMAT_16BIT_NORM`) -> linear `Rgba16Float`.
pub const INPUT_P010_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/input_p010.wgsl"
));
/// Input Convert Pass for 10-bit P010 fallback via `R16Uint`/`Rg16Uint` (shifts `>> 6`, masks
/// `& 0x3FF`, normalizes `/ 1023`, manual bilinear chroma) -> linear `Rgba16Float`.
pub const INPUT_P010_U32_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/input_p010_u32.wgsl"
));
/// Input Convert Pass for RGBA8/BGRA/ARGB/ABGR straight-alpha sRGB -> linear premultiplied
/// `Rgba16Float`, specialized per channel order through `override CHANNEL_ORDER`. Opaque
/// RGBA/BGRA uploads directly to an sRGB texture and bypasses this shader.
pub const INPUT_RGBA_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/input_rgba.wgsl"
));
/// Layer Uber-Shader: transform, crop, rotation, SDF rounded corners, border, opacity,
/// placeholder, `FAST_PATH`/`IS_PLACEHOLDER` override specializations, storage-buffer layer
/// parameters and the W3C Multiply backdrop path (pipeline override `BACKDROP_MULTIPLY`) over a
/// screen-space AABB scratch copy of the work texture.
pub const LAYER_WGSL: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/layer.wgsl"));
/// Mip-chain downsample pass: fullscreen triangle with linear filtering from mip N-1 to mip N.
pub const MIPGEN_WGSL: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/mipgen.wgsl"));
/// Output Compute Pass (aligned fast path: `width % 4 == 0` for NV12/P010/Y10,
/// `width % 8 == 0` for YUV420P): dense little-endian non-atomic stores, deterministic IGN dithering
/// and exact sRGB OETF without buffer aliasing.
pub const OUTPUT_WGSL: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/output.wgsl"));
/// Output Compute Pass fallback for YUV widths outside the non-atomic stride alignment
/// (`width % 4 == 2` for NV12/P010/Y10 or `!width.is_multiple_of(8)` for YUV420P).
pub const OUTPUT_ATOMIC_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/output_atomic.wgsl"
));
/// Tier-1 direct HW storage-texture output pass for 8-bit `NV12` (`R8Unorm` + `Rg8Unorm`).
pub const OUTPUT_SURFACE_NV12_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/output_surface_nv12.wgsl"
));
/// Tier-1 direct HW storage-texture output pass for 10-bit `P010` (`R16Unorm` + `Rg16Unorm`).
pub const OUTPUT_SURFACE_P010_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/output_surface_p010.wgsl"
));
/// Preview render-pass output into the shared `Rgba8UnormSrgb` slot textures: samples the
/// linear premultiplied `Rgba16Float` work texture and writes linear premultiplied RGBA
/// clamped to `[0, 1]`, which the hardware sRGB target encodes on store.
pub const OUTPUT_PREVIEW_WGSL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/shaders/output_preview.wgsl"
));

/// Packs a 4-component `f32` row. Used by all uniform structs to mirror WGSL `vec4<f32>`.
pub type RowF32 = [f32; 4];
/// Packs a 4-component `u32` row. Used to mirror WGSL `vec4<u32>`.
pub type RowU32 = [u32; 4];

/// Uniform parameters for `input_yuv8.wgsl`.
///
/// The affine rows fold raw sample normalization, limited/full range expansion and the
/// YUV->R'G'B' matrix into three `vec4` rows evaluated as `dot(row, vec4(raw, 1.0))`.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct YuvParams {
    /// Affine red row `(m_ry, m_ru, m_rv, bias_r)` in raw yuv8 sample space (`code / 255`).
    pub row0: RowF32,
    /// Affine green row `(m_gy, m_gu, m_gv, bias_g)`.
    pub row1: RowF32,
    /// Affine blue row `(m_by, m_bu, m_bv, bias_b)`.
    pub row2: RowF32,
    /// `chroma_offset.xy` in chroma texels (AVCHROMA_LOC_LEFT = `(+0.25, 0.0)`), padding.
    pub row3: RowF32,
    /// `[transfer_kind, 0, 0, 0]`: 0 sRGB EOTF, 1 SMPTE ST.2084 PQ, 2 BT.2100 HLG.
    pub row4: RowU32,
}

/// Uniform parameters for `input_p010.wgsl` and `input_p010_u32.wgsl`.
///
/// Same affine + chroma-offset + transfer layout; the raw space differs per path
/// (`R16Unorm`: `(code << 6) / 65535` with the `65535 / (1023 * 64)` scale folded into the rows;
/// `R16Uint` fallback: normalized `code / 1023` after `>> 6` and `& 0x3FF`).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct P010Params {
    /// Affine red row `(m_ry, m_ru, m_rv, bias_r)`.
    pub row0: RowF32,
    /// Affine green row `(m_gy, m_gu, m_gv, bias_g)`.
    pub row1: RowF32,
    /// Affine blue row `(m_by, m_bu, m_bv, bias_b)`.
    pub row2: RowF32,
    /// `chroma_offset.xy` in chroma texels, padding.
    pub row3: RowF32,
    /// `[transfer_kind, 0, 0, 0]`: 0 sRGB EOTF, 1 PQ, 2 HLG.
    pub row4: RowU32,
}

/// Legacy RGBA8 parameter layout retained for API compatibility.
///
/// `input_rgba.wgsl` no longer binds or reads a uniform buffer; channel order is a pipeline
/// `override CHANNEL_ORDER` constant.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RgbaParams {
    /// Legacy `[channel_order, 0, 0, 0]`.
    pub row0: RowU32,
}

/// Uniform parameters for `output.wgsl` and `output_atomic.wgsl` compute entry points.
/// Exactly one 64-byte uniform cache line shared by the fast and atomic fallback shaders.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct OutputParams {
    /// `[luma_offset, luma_range, luma_max, luma_bias]`; `luma_max = offset + range` and
    /// `luma_bias = offset - 0.5 * dither_scale` feed the fused quantize path.
    pub row0: RowF32,
    /// `[dither_scale, chroma_clamp_min, chroma_clamp_max, chroma_bias]`; chroma bias folds
    /// `chroma_center - 0.5 * dither_scale`.
    pub row1: RowF32,
    /// `[chroma_scale_x, chroma_scale_y, chroma_w_prev, chroma_w_center]`; scales include the
    /// vertical 0.5 box factor and BT.709 chroma divisors `1.8556`/`1.5748`; `w_right` is
    /// derived in the shader as `1 - w_prev - w_center`.
    pub row2: RowF32,
    /// `[width, height, plane1_base_words, plane2_base_words]`; NV12 plane1 = UV base
    /// `pixels/4`; YUV420P10 plane1 = U base `pixels/2`, plane2 = V base
    /// `(2*pixels+pixels/2)/4`; per-row strides equal `width / 4` in the fast YUV shaders.
    pub row3: RowU32,
}

/// Per-layer parameters for `layer.wgsl`.
///
/// Stored as an array element in a read-only storage buffer (one buffer per frame, indexed by
/// `@builtin(instance_index)`). `#[repr(C, align(16))]` with eleven `vec4<f32>` rows gives a 16-byte-aligned
/// 176-byte struct, matching the WGSL storage array stride.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable, Default)]
pub struct LayerUniforms {
    /// `origin.xy` (clip), `x_axis.xy` (clip delta per unit quad u).
    pub row0: RowF32,
    /// `y_axis.xy` (clip delta per unit quad v), `quad_size.xy` (cropped local pixels).
    pub row1: RowF32,
    /// `uv_min.xy` (crop left/top), `uv_size.xy` (visible fraction per axis).
    pub row2: RowF32,
    /// `opacity, corner_radius, border_width, placeholder_flag`.
    pub row3: RowF32,
    /// Border color in linear-light premultiplied RGBA.
    pub row4: RowF32,
    /// `canvas_size.xy` (output pixels), `local_to_output_scale`, `uv_rotation` quarter turns.
    pub row5: RowF32,
    /// `backdrop_aabb_origin.xy` (output pixels, `BACKDROP_MULTIPLY` only), first effect record, effect count.
    pub row6: RowF32,
    /// Draw: mask center and size. Grade: `exposure, contrast, saturation, temperature`.
    pub row7: RowF32,
    /// Draw: mask rotation, feather and kind. Grade: `tint, lift.r, lift.g, lift.b`.
    pub row8: RowF32,
    /// Draw: coded dimensions and gamut. Grade: `gamma.r, gamma.g, gamma.b, gain.r`.
    pub row9: RowF32,
    /// ColorGrade: `gain.g, gain.b, effect_kind, 0`.
    pub row10: RowF32,
}

const fn size_of<T>() -> usize {
    std::mem::size_of::<T>()
}

/// Byte size of [`YuvParams`].
pub const YUV_PARAMS_SIZE: usize = size_of::<YuvParams>();
/// Byte size of [`P010Params`].
pub const P010_PARAMS_SIZE: usize = size_of::<P010Params>();
/// Byte size of [`RgbaParams`].
pub const RGBA_PARAMS_SIZE: usize = size_of::<RgbaParams>();
/// Byte size of [`LayerUniforms`].
pub const LAYER_UNIFORMS_SIZE: usize = size_of::<LayerUniforms>();
/// Storage-buffer array stride of [`LayerUniforms`] (aligned to 16 bytes; equals the size).
pub const LAYER_UNIFORMS_STRIDE: usize = size_of::<LayerUniforms>().next_multiple_of(16);
/// Byte size of [`OutputParams`].
pub const OUTPUT_PARAMS_SIZE: usize = size_of::<OutputParams>();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_sizes_are_multiples_of_sixteen() {
        assert_eq!(YUV_PARAMS_SIZE, 80);
        assert_eq!(P010_PARAMS_SIZE, 80);
        assert_eq!(RGBA_PARAMS_SIZE, 16);
        assert_eq!(LAYER_UNIFORMS_SIZE, 176);
        assert_eq!(LAYER_UNIFORMS_STRIDE, 176);
        assert_eq!(OUTPUT_PARAMS_SIZE, 64);
        for size in [
            YUV_PARAMS_SIZE,
            P010_PARAMS_SIZE,
            RGBA_PARAMS_SIZE,
            LAYER_UNIFORMS_SIZE,
            LAYER_UNIFORMS_STRIDE,
            OUTPUT_PARAMS_SIZE,
        ] {
            assert_eq!(size % 16, 0);
        }
    }

    #[test]
    fn shader_sources_are_embedded() {
        for source in [
            INPUT_YUV8_WGSL,
            INPUT_P010_WGSL,
            INPUT_P010_U32_WGSL,
            INPUT_RGBA_WGSL,
            LAYER_WGSL,
            MIPGEN_WGSL,
        ] {
            assert!(source.contains("@fragment"));
            assert!(source.contains("@vertex"));
        }
    }

    #[test]
    fn output_shader_declares_entry_points_and_sdr_transfer() {
        assert!(OUTPUT_WGSL.contains("@compute"));
        assert!(OUTPUT_WGSL.contains("@workgroup_size(32, 4)"));
        assert!(OUTPUT_WGSL.contains("@workgroup_size(16, 4)"));
        assert!(OUTPUT_WGSL.contains("fn cs_rgba8"));
        assert!(OUTPUT_WGSL.contains("fn cs_nv12"));
        assert!(OUTPUT_WGSL.contains("fn cs_p010le"));
        assert!(OUTPUT_WGSL.contains("fn cs_yuv420p"));
        assert!(OUTPUT_WGSL.contains("fn cs_yuv420p10"));
        assert!(!OUTPUT_WGSL.contains("@fragment"));
        assert!(!OUTPUT_WGSL.contains("@vertex"));
        // SDR output path must not use the BT.709 camera OETF.
        assert!(!OUTPUT_WGSL.contains("bt709_oetf"));
        assert!(OUTPUT_WGSL.contains("srgb_oetf_v3"));
        assert!(OUTPUT_WGSL.contains("quantize_luma4"));
        assert!(OUTPUT_WGSL.contains("quantize_chroma4"));
        assert!(OUTPUT_WGSL.contains("pack4x8unorm"));
        assert!(OUTPUT_WGSL.contains("round-half-up"));
        assert!(OUTPUT_WGSL.contains("IGN_V_SHIFT"));
        assert!(OUTPUT_WGSL.contains("exp2(log2("));
        assert!(!OUTPUT_WGSL.contains("out_pairs"));
    }

    #[test]
    fn output_shader_is_atomic_free_with_single_barrier() {
        // Common aligned path must be atomic-free, use a single workgroup barrier per entry
        // point and parameterized range constants (no hardcoded limited-range code steps).
        assert!(!OUTPUT_WGSL.contains("atomic<u32>"));
        assert!(!OUTPUT_WGSL.contains("atomicOr("));
        assert!(!OUTPUT_WGSL.contains("clear_buffer("));
        assert!(OUTPUT_WGSL.contains("array<u32>"));
        // Count executable barriers only (ignores comments naming the intrinsic).
        let barrier_calls = OUTPUT_WGSL
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| line.contains("workgroupBarrier()"))
            .count();
        assert_eq!(barrier_calls, 1);
        assert_eq!(OUTPUT_WGSL.matches("compute_4x2(").count(), 4);
        assert!(!OUTPUT_WGSL.contains("smem_pack_"));
        assert!(OUTPUT_WGSL.contains("smem_right_cb"));
        assert!(OUTPUT_WGSL.contains("smem_right_cr"));
        assert!(!OUTPUT_WGSL.contains("pack2x16float"));
    }

    #[test]
    fn output_atomic_shader_shares_color_math_and_params_layout() {
        assert!(OUTPUT_ATOMIC_WGSL.contains("fma("));
        assert!(OUTPUT_ATOMIC_WGSL.contains("exp2(log2("));
        assert!(OUTPUT_ATOMIC_WGSL.contains("IGN_V_SHIFT"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("params.row0.y"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("params.row2.z"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("ign_2x2"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("quantize_luma4"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("quantize_chroma2"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("atomicStore("));
        assert!(!OUTPUT_ATOMIC_WGSL.contains("clamp(p,"));
        assert!(!OUTPUT_WGSL.contains("row4"));
        assert!(!OUTPUT_ATOMIC_WGSL.contains("row4"));
        // Fallback module keeps the rare unaligned-width path isolated.
        assert!(OUTPUT_ATOMIC_WGSL.contains("fn cs_nv12"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("fn cs_p010le"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("fn cs_yuv420p"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("fn cs_yuv420p10"));
        assert!(OUTPUT_ATOMIC_WGSL.contains("array<atomic<u32>>"));
    }

    #[test]
    fn surface_shaders_write_planar_storage_textures() {
        for surface_wgsl in [OUTPUT_SURFACE_NV12_WGSL, OUTPUT_SURFACE_P010_WGSL] {
            assert!(surface_wgsl.contains("@workgroup_size(16, 4)"));
            assert!(surface_wgsl.contains("smem_right_cb"));
            assert_eq!(
                surface_wgsl
                    .lines()
                    .filter(|line| !line.trim_start().starts_with("//"))
                    .filter(|line| line.contains("workgroupBarrier()"))
                    .count(),
                1
            );
        }
        // Tier-1 surface shaders write directly to planar storage textures.
        assert!(OUTPUT_SURFACE_NV12_WGSL.contains("fn cs_nv12_storage"));
        assert!(OUTPUT_SURFACE_NV12_WGSL.contains("texture_storage_2d<r8unorm, write>"));
        assert!(OUTPUT_SURFACE_P010_WGSL.contains("fn cs_p010_storage"));
        assert!(OUTPUT_SURFACE_P010_WGSL.contains("texture_storage_2d<r16unorm, write>"));
    }

    #[test]
    fn layer_shader_combines_overrides_and_w3c_multiply_backdrop() {
        // Layer shader combines specialization overrides with the W3C Multiply backdrop path.
        for token in [
            "override FAST_PATH",
            "override IS_PLACEHOLDER",
            "override BACKDROP_MULTIPLY",
            "var<storage, read> layers: array<LayerUniforms>",
            "@binding(3) var backdrop_tex",
            "row6: vec4<f32>",
            "@builtin(instance_index)",
            "textureSampleGrad",
            "rotate_grad",
            "dpdx(in.display_uv)",
            "discard;",
            "local_per_px",
        ] {
            assert!(
                LAYER_WGSL.contains(token),
                "layer.wgsl must contain {token}"
            );
        }
        // Runtime per-layer branch around texture sampling/derivatives is illegal (WGSL
        // uniformity): placeholders are selected only by the compile-time override variant.
        assert!(!LAYER_WGSL.contains("IS_PLACEHOLDER ||"));
        assert!(!LAYER_WGSL.contains("layer.row3.w > 0.5"));
        assert!(!LAYER_WGSL.contains("fwidth(phase)"));
    }

    #[test]
    fn input_shaders_share_hlg_gain_and_rgba_drops_uniform() {
        // HLG OOTF is a scalar luminance gain, not per-channel pow(scene, 1.2).
        for source in [INPUT_YUV8_WGSL, INPUT_P010_WGSL, INPUT_P010_U32_WGSL] {
            assert!(source.contains("dot(scene, vec3<f32>(0.2627, 0.6780, 0.0593))"));
            assert!(source.contains("let gain = select(0.0"));
        }
        // Dead uniform binding was removed from input_rgba.wgsl.
        assert!(!INPUT_RGBA_WGSL.contains("var<uniform>"));
    }

    #[test]
    fn input_shaders_declare_pipeline_overrides_and_srgb_transfer() {
        assert!(INPUT_YUV8_WGSL.contains("override FORMAT_KIND: u32 = 0;"));
        assert!(INPUT_RGBA_WGSL.contains("override CHANNEL_ORDER: u32 = 0;"));
        for source in [INPUT_YUV8_WGSL, INPUT_P010_WGSL, INPUT_P010_U32_WGSL] {
            assert!(source.contains("fn srgb_eotf"));
            assert!(source.contains("fn pq_eotf"));
            assert!(source.contains("fn hlg_eotf"));
        }
        for source in [
            INPUT_YUV8_WGSL,
            INPUT_P010_WGSL,
            INPUT_P010_U32_WGSL,
            INPUT_RGBA_WGSL,
        ] {
            assert!(source.contains("@builtin(vertex_index) i: u32"));
        }
    }
}
