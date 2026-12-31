//! CPU-side color math shared by the compositor and the export pipeline.
//!
//! The GPU shaders implement the same formulas; this module computes the constants the
//! shaders receive in uniform buffers and converts model colors ([`Rgba`], sRGB display
//! values) into linear-light premultiplied values for the compositor.
//!
//! Color rules:
//! - YUV matrices: BT.709, BT.601 and BT.2020 NCL. `Unknown` picks BT.709 for HD frames (`width >= 1280` or
//!   `height >= 720`) and BT.601 for SD frames.
//! - YUV ranges: explicit `Limited` / `Full`; `Unknown` defaults to `Limited`.
//! - 8-bit limited constants: Y 16..235, UV 16..240; 10-bit: Y 64..940, UV 64..960.
//! - SDR transfer: a single display-referred sRGB pipeline for every input. YUV8, P010,
//!   Gray and RGBA8 are all linearized with the exact sRGB EOTF; BT.709 camera OETF/EOTF is
//!   not used on the SDR path. `TransferFunction::Bt709`, `Srgb` and `Unknown` select sRGB.
//!   All SDR outputs (preview RGBA8 and export RGBA8/NV12/10-bit planar) encode with the
//!   exact sRGB OETF, so display-referred values round-trip (full-range YUV code 0.5/128 ->
//!   sRGB output 128, not the ~139 produced by a BT.709 camera EOTF inverse + sRGB OETF
//!   mismatch).
//! - HDR transfer (10-bit/YUV metadata): `Smpte2084` selects the SMPTE ST.2084 PQ EOTF with
//!   100 cd/m^2 SDR white mapped to linear `1.0` (`L_nits / 100`); `Hlg` selects the BT.2100
//!   HLG inverse OETF plus the luminance-based reference OOTF (`Y_s^(gamma - 1)` gain with
//!   `gamma = 1.2` and BT.2100 luma weights `0.2627, 0.6780, 0.0593`) with the nominal
//!   1000 cd/m^2 peak mapped to linear `10.0` (100 cd/m^2 SDR white = `1.0`). HDR inputs above
//!   100 cd/m^2 are currently clipped to SDR white by the output OETF/clamp (no tone mapper yet).
//! - Chroma upsampling: bilinear with ClampToEdge and the `AVCHROMA_LOC_LEFT` offset of
//!   `(+0.25, 0.0)` chroma texels applied to `(p + 0.5) * 0.5` (documented in the shaders).
//! - P010 hand-off: raw little-endian `u16` words are FFmpeg's MSB-aligned `sample << 6`
//!   storage (low 6 bits padding/0). The `TEXTURE_FORMAT_16BIT_NORM` path samples them as
//!   `word / 65535` and folds `65535 / (1023 * 64)` into the affine matrix; the fallback
//!   `R16Uint` path shifts `>> 6`, masks `& 0x3FF` and divides by `1023`.
//! - Shader input: the whole chain raw -> normalized -> limited/full -> YUV->R'G'B' is
//!   folded on the CPU into three `vec4` rows `(m_y, m_u, m_v, bias)` so each shader channel
//!   is one `dot(row, vec4(raw, 1.0))` (see [`YuvAffine`]).
//!
//! ```
//! use kerframe_core::{ColorMatrix, ColorRange};
//! use kerframe_render::color::{MatrixKind, select_matrix, select_range, EffectiveRange};
//!
//! assert_eq!(select_matrix(ColorMatrix::Unknown, 1920, 1080).ok(), Some(MatrixKind::Bt709));
//! assert_eq!(select_matrix(ColorMatrix::Unknown, 720, 480).ok(), Some(MatrixKind::Bt601));
//! assert_eq!(select_range(ColorRange::Unknown), EffectiveRange::Limited);
//! ```
use crate::RenderError;
use kerframe_core::{ChromaLocation, ColorMatrix, ColorRange, Rgba, TransferFunction};

/// Chroma sample-siting offset in chroma texels for `AVCHROMA_LOC_LEFT`.
///
/// The shader computes the chroma coordinate as
/// `(vec2<f32>(p) + 0.5) * 0.5 + chroma_offset`, where `p` is the integer luma pixel
/// coordinate and `1.0` chroma texel spans two luma pixels. Texture texel centers sit at
/// integer `j + 0.5`, so `AVCHROMA_LOC_LEFT` adds `+0.25` chroma texels: even luma pixels
/// `p.x = 2*j` land exactly on chroma texel center `j + 0.5`, and odd pixels
/// `p.x = 2*j + 1` land at the midpoint `j + 1.0` between adjacent texels. Vertical siting
/// stays centered (`0.0`).
pub const AVCHROMA_LOC_LEFT_OFFSET: [f32; 2] = [0.25, 0.0];

/// Chroma texel offsets relative to centered 4:2:0 samples.
pub(crate) fn chroma_offset(location: ChromaLocation) -> [f32; 4] {
    let [x, y] = match location {
        ChromaLocation::Unspecified | ChromaLocation::Left => AVCHROMA_LOC_LEFT_OFFSET,
        ChromaLocation::Center => [0., 0.],
        ChromaLocation::TopLeft => [0.25, 0.25],
        ChromaLocation::Top => [0., 0.25],
        ChromaLocation::BottomLeft => [0.25, -0.25],
        ChromaLocation::Bottom => [0., -0.25],
    };
    [x, y, 0., 0.]
}

/// Scale from a 16-bit unorm P010 texel (`word / 65535`) to normalized 10-bit code space
/// (`code / 1023`), where `word = code << 6`.
pub const P010_UNORM_RAW_SCALE: f32 = 65535.0 / 65472.0;

/// Effective luma/chroma matrix used by the input converter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixKind {
    /// ITU-R BT.709 coefficients (HD fallback).
    Bt709,
    /// ITU-R BT.601 coefficients (SD fallback).
    Bt601,
    /// ITU-R BT.2020 non-constant luminance.
    Bt2020Ncl,
}

/// Effective YUV quantization range used by the input converter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveRange {
    /// Limited (TV) range: 8-bit Y 16..235, UV 16..240; 10-bit Y 64..940, UV 64..960.
    Limited,
    /// Full (PC) range: Y and UV use the full code value range with centered chroma.
    Full,
}

/// Transfer function selected for an input frame.
///
/// The numeric discriminants match the `transfer_kind` uniform row in the YUV/P010 shaders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    /// Display-referred sRGB EOTF (all SDR inputs, including BT.709-tagged streams).
    Srgb,
    /// SMPTE ST.2084 PQ EOTF normalized so 100 cd/m^2 equals linear `1.0`.
    Pq,
    /// BT.2100 HLG inverse OETF + luminance-based reference OOTF normalized so 1000 cd/m^2
    /// equals `10.0`.
    Hlg,
}

impl TransferKind {
    /// Numeric kind written to the shader uniform row.
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Srgb => 0,
            Self::Pq => 1,
            Self::Hlg => 2,
        }
    }
}

/// Resolves the input transfer function from stream/frame metadata.
///
/// SDR metadata (`Bt709`, `Srgb`, `Unknown`) all map to the unified sRGB EOTF path.
/// `Smpte2084` maps to PQ and `Hlg` maps to HLG.
pub fn select_transfer_function(transfer: TransferFunction) -> TransferKind {
    match transfer {
        TransferFunction::Smpte2084 => TransferKind::Pq,
        TransferFunction::Hlg => TransferKind::Hlg,
        TransferFunction::Bt709 | TransferFunction::Srgb | TransferFunction::Unknown => {
            TransferKind::Srgb
        }
    }
}

/// Resolves the frame color matrix from metadata and frame dimensions.
///
/// Constant luminance cannot be expressed as an affine matrix.
/// `Unknown` selects BT.709 for HD frames (`width >= 1280` or `height >= 720`), otherwise
/// BT.601.
pub fn select_matrix(
    matrix: ColorMatrix,
    width: u32,
    height: u32,
) -> Result<MatrixKind, RenderError> {
    Ok(match matrix {
        ColorMatrix::Bt709 => MatrixKind::Bt709,
        ColorMatrix::Bt601 => MatrixKind::Bt601,
        ColorMatrix::Bt2020Ncl => MatrixKind::Bt2020Ncl,
        ColorMatrix::Bt2020Cl => return Err(RenderError::UnsupportedConstantLuminance),
        ColorMatrix::Unknown => {
            if width >= 1280 || height >= 720 {
                MatrixKind::Bt709
            } else {
                MatrixKind::Bt601
            }
        }
    })
}

/// Resolves the YUV range from metadata; `Unknown` defaults to limited (TV) range.
pub fn select_range(range: ColorRange) -> EffectiveRange {
    match range {
        ColorRange::Full => EffectiveRange::Full,
        ColorRange::Limited | ColorRange::Unknown => EffectiveRange::Limited,
    }
}

/// Normalization constants and matrix coefficients for normalized YUV samples.
///
/// This is the readable reference form of the conversion:
/// `Y = (y_sample - y_offset) / y_scale`,
/// `Cb = (u_sample - uv_center) / uv_scale`, `Cr = (v_sample - uv_center) / uv_scale`,
/// `R' = Y + r_cr * Cr`, `G' = Y + g_cr * Cr + g_cb * Cb`, `B' = Y + b_cb * Cb`.
///
/// The shaders consume the equivalent folded [`YuvAffine`] built by [`YuvConversion::affine`]
/// so the per-pixel math is three `dot`/FMA operations with no uniform divisions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YuvConversion {
    /// Sample offset subtracted from normalized luma.
    pub y_offset: f32,
    /// Divisor applied to normalized luma after offset.
    pub y_scale: f32,
    /// Chroma neutral point (0.5 for normalized samples).
    pub uv_center: f32,
    /// Divisor applied to normalized chroma after centering.
    pub uv_scale: f32,
    /// Cr -> R' coefficient.
    pub r_cr: f32,
    /// Cr -> G' coefficient (negative).
    pub g_cr: f32,
    /// Cb -> G' coefficient (negative).
    pub g_cb: f32,
    /// Cb -> B' coefficient.
    pub b_cb: f32,
}

/// Folded affine raw-sample -> display-referred R'G'B' transform.
///
/// Each row is packed as `(m_y, m_u, m_v, bias)` and evaluated in the shader as
/// `dot(row, vec4(raw_y, raw_u, raw_v, 1.0))`. `raw_*` are the raw texture values in the
/// shader's sampling space (yuv8: `code / 255`; P010 unorm: `(code << 6) / 65535`; P010
/// fallback uint shader: already normalized `code / 1023`; Gray bypasses the affine).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YuvAffine {
    /// Red display-referred row `(m_ry, m_ru, m_rv, bias_r)`.
    pub row_r: [f32; 4],
    /// Green display-referred row `(m_gy, m_gu, m_gv, bias_g)`.
    pub row_g: [f32; 4],
    /// Blue display-referred row `(m_by, m_bu, m_bv, bias_b)`.
    pub row_b: [f32; 4],
}

impl YuvAffine {
    /// Returns the three packed rows in shader uniform order.
    pub fn rows(self) -> [[f32; 4]; 3] {
        [self.row_r, self.row_g, self.row_b]
    }

    /// Evaluates the affine transform for a raw `[y, u, v]` sample triple.
    pub fn apply(self, raw: [f32; 3]) -> [f32; 3] {
        let eval = |row: [f32; 4]| row[0] * raw[0] + row[1] * raw[1] + row[2] * raw[2] + row[3];
        [eval(self.row_r), eval(self.row_g), eval(self.row_b)]
    }
}

impl YuvConversion {
    /// Packs `(y_offset, y_scale, uv_center, uv_scale)` for the reference range formula.
    pub fn range_row(self) -> [f32; 4] {
        [self.y_offset, self.y_scale, self.uv_center, self.uv_scale]
    }

    /// Packs `(r_cr, g_cr, g_cb, b_cb)` for the reference matrix formula.
    pub fn matrix_row(self) -> [f32; 4] {
        [self.r_cr, self.g_cr, self.g_cb, self.b_cb]
    }

    /// Folds normalization, range expansion and YUV->R'G'B' into one affine transform.
    ///
    /// `raw_scale` maps the shader's raw texture sample to the normalized sample space this
    /// conversion expects (`1.0` for 8-bit unorm and the P010 `>> 6 / 1023` fallback;
    /// [`P010_UNORM_RAW_SCALE`] for the P010 `R16Unorm` hardware-filtered path).
    pub fn affine(self, raw_scale: f32) -> YuvAffine {
        let y_offset = f64::from(self.y_offset);
        let y_scale = f64::from(self.y_scale);
        let uv_center = f64::from(self.uv_center);
        let uv_scale = f64::from(self.uv_scale);
        let r_cr = f64::from(self.r_cr);
        let g_cr = f64::from(self.g_cr);
        let g_cb = f64::from(self.g_cb);
        let b_cb = f64::from(self.b_cb);
        let raw_scale = f64::from(raw_scale);
        let inv_y = 1.0 / y_scale;
        let inv_uv = 1.0 / uv_scale;
        let y_coeff = raw_scale * inv_y;
        let bias_y = -y_offset * inv_y;
        let row_r = [
            y_coeff as f32,
            0.0,
            (raw_scale * r_cr * inv_uv) as f32,
            (bias_y - r_cr * uv_center * inv_uv) as f32,
        ];
        let row_g = [
            y_coeff as f32,
            (raw_scale * g_cb * inv_uv) as f32,
            (raw_scale * g_cr * inv_uv) as f32,
            (bias_y - (g_cb + g_cr) * uv_center * inv_uv) as f32,
        ];
        let row_b = [
            y_coeff as f32,
            (raw_scale * b_cb * inv_uv) as f32,
            0.0,
            (bias_y - b_cb * uv_center * inv_uv) as f32,
        ];
        YuvAffine {
            row_r,
            row_g,
            row_b,
        }
    }
}

/// Computes 8-bit normalization constants and matrix coefficients for a decoded frame.
pub fn yuv8_conversion(
    matrix: ColorMatrix,
    range: ColorRange,
    width: u32,
    height: u32,
) -> Result<YuvConversion, RenderError> {
    let (y_offset, y_scale, uv_center, uv_scale) = match select_range(range) {
        EffectiveRange::Limited => (16.0 / 255.0, 219.0 / 255.0, 128.0 / 255.0, 224.0 / 255.0),
        EffectiveRange::Full => (0.0, 1.0, 128.0 / 255.0, 1.0),
    };
    Ok(finish_conversion(
        select_matrix(matrix, width, height)?,
        y_offset,
        y_scale,
        uv_center,
        uv_scale,
    ))
}

/// Computes 10-bit normalization constants and matrix coefficients for P010 / 10-bit input.
///
/// Samples are normalized by `1023` before the affine fold: limited Y
/// `64/1023 .. 940/1023`, UV `64/1023 .. 960/1023`, full range `0 .. 1` with chroma centered
/// at `512/1023`. The `R16Unorm` shader path folds the additional
/// [`P010_UNORM_RAW_SCALE`] factor for raw `word / 65535` samples.
pub fn yuv10_conversion(
    matrix: ColorMatrix,
    range: ColorRange,
    width: u32,
    height: u32,
) -> Result<YuvConversion, RenderError> {
    let (y_offset, y_scale, uv_center, uv_scale) = match select_range(range) {
        EffectiveRange::Limited => (
            64.0 / 1023.0,
            876.0 / 1023.0,
            512.0 / 1023.0,
            896.0 / 1023.0,
        ),
        EffectiveRange::Full => (0.0, 1.0, 512.0 / 1023.0, 1.0),
    };
    Ok(finish_conversion(
        select_matrix(matrix, width, height)?,
        y_offset,
        y_scale,
        uv_center,
        uv_scale,
    ))
}

fn finish_conversion(
    matrix: MatrixKind,
    y_offset: f32,
    y_scale: f32,
    uv_center: f32,
    uv_scale: f32,
) -> YuvConversion {
    let (kr, kb) = match matrix {
        MatrixKind::Bt709 => (0.2126_f64, 0.0722_f64),
        MatrixKind::Bt2020Ncl => (0.2627, 0.0593),
        MatrixKind::Bt601 => (0.299_f64, 0.114_f64),
    };
    let kg = 1.0 - kr - kb;
    let r_cr = 2.0 * (1.0 - kr);
    let b_cb = 2.0 * (1.0 - kb);
    let g_cr = -r_cr * kr / kg;
    let g_cb = -b_cb * kb / kg;
    YuvConversion {
        y_offset,
        y_scale,
        uv_center,
        uv_scale,
        r_cr: r_cr as f32,
        g_cr: g_cr as f32,
        g_cb: g_cb as f32,
        b_cb: b_cb as f32,
    }
}

/// Exact sRGB electro-optical transfer function (encoded value -> linear light).
///
/// ```
/// let linear = kerframe_render::color::srgb_to_linear(0.5);
/// assert!((linear - 0.214_041_14).abs() < 1e-5);
/// ```
pub fn srgb_to_linear(encoded: f32) -> f32 {
    let v = encoded.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact sRGB opto-electronic transfer function (linear light -> encoded value).
pub fn linear_to_srgb(linear: f32) -> f32 {
    let v = linear.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// Converts a straight-alpha model color (sRGB RGB, linear alpha) into linear-light
/// premultiplied RGBA used by the compositor and layer shader uniforms.
///
/// ```
/// use kerframe_core::Rgba;
/// use kerframe_render::color::linear_premultiplied;
///
/// let premul = linear_premultiplied(Rgba::new(1.0, 1.0, 1.0, 0.5));
/// assert!((premul[0] - 0.5).abs() < 1e-6);
/// assert!((premul[3] - 0.5).abs() < 1e-6);
/// ```
pub fn linear_premultiplied(color: Rgba) -> [f32; 4] {
    let a = color.a.clamp(0.0, 1.0);
    [
        srgb_to_linear(color.r) * a,
        srgb_to_linear(color.g) * a,
        srgb_to_linear(color.b) * a,
        a,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_and_range_fallbacks() {
        assert!(matches!(
            select_matrix(ColorMatrix::Bt2020Cl, 1920, 1080),
            Err(RenderError::UnsupportedConstantLuminance)
        ));
        assert_eq!(
            select_matrix(ColorMatrix::Bt709, 640, 360).ok(),
            Some(MatrixKind::Bt709)
        );
        assert_eq!(
            select_matrix(ColorMatrix::Bt601, 1920, 1080).ok(),
            Some(MatrixKind::Bt601)
        );
        assert_eq!(
            select_matrix(ColorMatrix::Bt2020Ncl, 1920, 1080).ok(),
            Some(MatrixKind::Bt2020Ncl)
        );
        assert_eq!(
            select_matrix(ColorMatrix::Unknown, 1280, 720).ok(),
            Some(MatrixKind::Bt709)
        );
        assert_eq!(
            select_matrix(ColorMatrix::Unknown, 720, 1280).ok(),
            Some(MatrixKind::Bt709)
        );
        assert_eq!(
            select_matrix(ColorMatrix::Unknown, 720, 480).ok(),
            Some(MatrixKind::Bt601)
        );
        assert_eq!(
            select_matrix(ColorMatrix::Unknown, 960, 540).ok(),
            Some(MatrixKind::Bt601)
        );
        assert_eq!(select_range(ColorRange::Unknown), EffectiveRange::Limited);
        assert_eq!(select_range(ColorRange::Full), EffectiveRange::Full);
        assert_eq!(select_range(ColorRange::Limited), EffectiveRange::Limited);
    }

    #[test]
    fn transfer_selection_maps_sdr_to_srgb_and_hdr_to_pq_hlg() {
        assert_eq!(
            select_transfer_function(TransferFunction::Bt709),
            TransferKind::Srgb
        );
        assert_eq!(
            select_transfer_function(TransferFunction::Srgb),
            TransferKind::Srgb
        );
        assert_eq!(
            select_transfer_function(TransferFunction::Unknown),
            TransferKind::Srgb
        );
        assert_eq!(
            select_transfer_function(TransferFunction::Smpte2084),
            TransferKind::Pq
        );
        assert_eq!(
            select_transfer_function(TransferFunction::Hlg),
            TransferKind::Hlg
        );
        assert_eq!(TransferKind::Srgb.as_u32(), 0);
        assert_eq!(TransferKind::Pq.as_u32(), 1);
        assert_eq!(TransferKind::Hlg.as_u32(), 2);
    }

    #[test]
    fn shared_constants_match_documented_conventions() {
        assert_eq!(AVCHROMA_LOC_LEFT_OFFSET, [0.25, 0.0]);
        let expected_scale = 65535.0_f32 / (1023.0 * 64.0);
        assert!((P010_UNORM_RAW_SCALE - expected_scale).abs() < 1e-7);
        // A raw P010 word `code << 6` divided by 65535, scaled back, equals code / 1023.
        for code in [0_u16, 1, 64, 512, 940, 1023] {
            let raw = f32::from(code << 6) / 65535.0;
            let normalized = raw * P010_UNORM_RAW_SCALE;
            assert!((normalized - f32::from(code) / 1023.0).abs() < 1e-6);
        }
    }

    #[test]
    fn conversion_constants_match_reference_matrices() -> Result<(), RenderError> {
        let bt709 = yuv8_conversion(ColorMatrix::Bt709, ColorRange::Limited, 1920, 1080)?;
        assert!((bt709.y_offset - 16.0 / 255.0).abs() < 1e-7);
        assert!((bt709.y_scale - 219.0 / 255.0).abs() < 1e-7);
        assert!((bt709.uv_center - 128.0 / 255.0).abs() < 1e-7);
        assert!((bt709.uv_scale - 224.0 / 255.0).abs() < 1e-7);
        assert!((bt709.r_cr - 1.5748).abs() < 1e-4);
        assert!((bt709.b_cb - 1.8556).abs() < 1e-4);
        assert!((bt709.g_cr + 0.468_124).abs() < 1e-4);
        assert!((bt709.g_cb + 0.187_324).abs() < 1e-4);

        let bt601 = yuv8_conversion(ColorMatrix::Bt601, ColorRange::Full, 640, 480)?;
        assert!((bt601.r_cr - 1.402).abs() < 1e-4);
        assert!((bt601.b_cb - 1.772).abs() < 1e-4);
        assert!((bt601.g_cr + 0.714_136).abs() < 1e-4);
        assert!((bt601.g_cb + 0.344_136).abs() < 1e-4);
        assert!((bt601.uv_scale - 1.0).abs() < 1e-7);

        let p010 = yuv10_conversion(ColorMatrix::Bt709, ColorRange::Limited, 1920, 1080)?;
        assert!((p010.y_offset - 64.0 / 1023.0).abs() < 1e-7);
        assert!((p010.y_scale - 876.0 / 1023.0).abs() < 1e-7);
        assert!((p010.uv_scale - 896.0 / 1023.0).abs() < 1e-7);
        Ok(())
    }

    fn reference_display(conversion: YuvConversion, sample: [f32; 3]) -> [f32; 3] {
        let y = (sample[0] - conversion.y_offset) / conversion.y_scale;
        let cb = (sample[1] - conversion.uv_center) / conversion.uv_scale;
        let cr = (sample[2] - conversion.uv_center) / conversion.uv_scale;
        [
            y + conversion.r_cr * cr,
            y + conversion.g_cr * cr + conversion.g_cb * cb,
            y + conversion.b_cb * cb,
        ]
    }

    #[test]
    fn affine_fold_matches_normalized_formula_for_all_color_modes() -> Result<(), RenderError> {
        for matrix in [
            ColorMatrix::Bt709,
            ColorMatrix::Bt601,
            ColorMatrix::Bt2020Ncl,
        ] {
            for range in [ColorRange::Limited, ColorRange::Full] {
                let conversion = yuv8_conversion(matrix, range, 640, 480)?;
                let affine = conversion.affine(1.0);
                // Raw yuv8 unorm samples are already code / 255.
                for codes in [
                    [16.0_f32, 128.0, 128.0],
                    [100.0, 160.0, 90.0],
                    [235.0, 128.0, 128.0],
                ] {
                    let raw = [codes[0] / 255.0, codes[1] / 255.0, codes[2] / 255.0];
                    let expected = reference_display(conversion, raw);
                    let actual = affine.apply(raw);
                    for channel in 0..3 {
                        assert!(
                            (actual[channel] - expected[channel]).abs() < 1e-5,
                            "affine mismatch matrix={matrix:?} range={range:?}: {actual:?} vs {expected:?}"
                        );
                    }
                }

                let conversion10 = yuv10_conversion(matrix, range, 1920, 1080)?;
                // Fallback uint shader normalizes by 1023 before the affine (raw_scale = 1).
                let fallback_affine = conversion10.affine(1.0);
                // Unorm shader gets raw `word / 65535` where word = code << 6.
                let unorm_affine = conversion10.affine(P010_UNORM_RAW_SCALE);
                for codes in [
                    [64.0_f32, 512.0, 512.0],
                    [400.0, 600.0, 450.0],
                    [940.0, 512.0, 512.0],
                ] {
                    let normalized = [codes[0] / 1023.0, codes[1] / 1023.0, codes[2] / 1023.0];
                    let raw_unorm = [
                        f32::from((codes[0] as u16) << 6) / 65535.0,
                        f32::from((codes[1] as u16) << 6) / 65535.0,
                        f32::from((codes[2] as u16) << 6) / 65535.0,
                    ];
                    let expected = reference_display(conversion10, normalized);
                    for (label, affine, raw) in [
                        ("fallback", fallback_affine, normalized),
                        ("unorm", unorm_affine, raw_unorm),
                    ] {
                        let actual = affine.apply(raw);
                        for channel in 0..3 {
                            assert!(
                                (actual[channel] - expected[channel]).abs() < 1e-4,
                                "{label} affine mismatch matrix={matrix:?} range={range:?}: {actual:?} vs {expected:?}"
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn srgb_round_trip_and_premultiplication() {
        for step in 0_u16..=255 {
            let encoded = f32::from(step) / 255.0;
            let linear = srgb_to_linear(encoded);
            let back = linear_to_srgb(linear);
            assert!((back - encoded).abs() < 1e-5);
        }
        // Mid display code stays 128 after the sRGB EOTF -> sRGB OETF round trip (the old
        // mixed BT.709 EOTF path shifted a full-range 128 code to ~139).
        let mid = srgb_to_linear(128.0 / 255.0);
        assert!(((linear_to_srgb(mid) * 255.0).round() - 128.0).abs() < 0.5);
        let premul = linear_premultiplied(Rgba::new(0.5, 0.25, 1.0, 0.4));
        assert!((premul[0] - srgb_to_linear(0.5) * 0.4).abs() < 1e-6);
        assert!((premul[2] - 0.4).abs() < 1e-6);
        assert!((premul[3] - 0.4).abs() < 1e-6);
    }
}
