// Input Convert Pass (P010, 16-bit unorm path): MSB-aligned 10-bit semi-planar YUV ->
// linear premultiplied Rgba16Float.
//
// Used when the device exposes TEXTURE_FORMAT_16BIT_NORM. P010 planes upload directly as
// R16Unorm (Y) and Rg16Unorm (interleaved U/V) without any CPU shift/normalization; FFmpeg's
// P010 contract is raw little-endian u16 words `sample << 6` (low 6 bits padding/0), so the
// unorm texel value is `(code << 6) / 65535`. The CPU affine rows fold the
// `65535 / (1023 * 64)` raw scale into the folded raw -> normalized -> limited/full ->
// YUV->R'G'B' matrix, yielding the same display-referred values as the 8-bit converter.
//
// Chroma uses hardware bilinear filtering through a ClampToEdge linear sampler (with the
// AVCHROMA_LOC_LEFT offset of (+0.25, 0.0) chroma texels and explicit UV clamp); Y loads are
// clamped to textureDimensions - 1 so odd dimensions never read OOB (0,0,0,0).
// Transfer function: 0 = exact sRGB EOTF (all SDR metadata; unified with YUV8/Gray/RGBA8;
// preview and SDR export re-encode with the exact sRGB OETF),
// 1 = SMPTE ST.2084 PQ EOTF (100 cd/m^2 SDR white = 1.0), 2 = BT.2100 HLG inverse OETF +
// luminance-based reference OOTF gamma 1.2 (nominal 1000 cd/m^2 peak = 10.0, 100 cd/m^2 = 1.0).
//
// Uniform layout (all vec4 rows, 16-byte aligned):
//   row0: affine R row `(m_ry, m_ru, m_rv, bias_r)` for raw `(y, u, v)` unorm samples
//   row1: affine G row `(m_gy, m_gu, m_gv, bias_g)`
//   row2: affine B row `(m_by, m_bu, m_bv, bias_b)`
//   row3: chroma_offset.xy in chroma texels (AVCHROMA_LOC_LEFT = (+0.25, 0.0)), 0, 0
//   row4.x: transfer kind (0 sRGB, 1 PQ, 2 HLG)

struct Params {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    row3: vec4<f32>,
    row4: vec4<u32>,
};

@group(0) @binding(0) var tex_y: texture_2d<f32>;
@group(0) @binding(1) var tex_uv: texture_2d<f32>;
@group(0) @binding(2) var<uniform> params: Params;
@group(0) @binding(3) var chroma_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32((i << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(i & 2u) * 2.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn clamp_coord(p: vec2<i32>, dims_u: vec2<u32>) -> vec2<i32> {
    let max_coord = vec2<i32>(dims_u) - vec2<i32>(1);
    return clamp(p, vec2<i32>(0), max_coord);
}

fn srgb_eotf(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = c / 12.92;
    let high = pow(max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-7)), vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

fn pq_eotf(v: vec3<f32>) -> vec3<f32> {
    let m1 = 0.1593017578125; // 2610 / 16384
    let m2 = 78.84375; // 2523 / 4096 * 128
    let c1 = 0.8359375; // 3424 / 4096
    let c2 = 18.8515625; // 2413 / 4096 * 32
    let c3 = 18.6875; // 2392 / 4096 * 32
    let n = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let n_pow = pow(max(n, vec3<f32>(1e-7)), vec3<f32>(1.0 / m2));
    let num = max(n_pow - vec3<f32>(c1), vec3<f32>(0.0));
    let den = max(vec3<f32>(c2) - vec3<f32>(c3) * n_pow, vec3<f32>(1e-7));
    let ratio = max(num / den, vec3<f32>(1e-7));
    let luminance = pow(ratio, vec3<f32>(1.0 / m1)) * 100.0;
    return clamp(luminance, vec3<f32>(0.0), vec3<f32>(100.0));
}

fn hlg_eotf(v: vec3<f32>) -> vec3<f32> {
    let a = 0.17883277;
    let b = 0.28466892; // 1 - 4a
    let c = 0.55991073; // 0.5 - a * ln(4a)
    let e = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = (e * e) / 3.0;
    let high = (exp((e - vec3<f32>(c)) / a) + vec3<f32>(b)) / 12.0;
    let scene = clamp(select(high, low, e <= vec3<f32>(0.5)), vec3<f32>(0.0), vec3<f32>(1.0));
    let ys = dot(scene, vec3<f32>(0.2627, 0.6780, 0.0593));
    let gain = select(0.0, pow(max(ys, 1.0e-7), 0.2), ys > 0.0);
    return clamp(scene * gain * 10.0, vec3<f32>(0.0), vec3<f32>(10.0));
}

fn transfer_eotf(display: vec3<f32>, kind: u32) -> vec3<f32> {
    if (kind == 1u) {
        return pq_eotf(display);
    }
    if (kind == 2u) {
        return hlg_eotf(display);
    }
    return srgb_eotf(display);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(position.xy);
    let y_raw = textureLoad(tex_y, clamp_coord(p, textureDimensions(tex_y)), 0).r;

    let uv_dims = vec2<f32>(textureDimensions(tex_uv));
    let chroma_coord = (vec2<f32>(p) + vec2<f32>(0.5)) * 0.5 + params.row3.xy;
    let chroma_uv = clamp(chroma_coord / uv_dims, vec2<f32>(0.0), vec2<f32>(1.0));
    let uv_raw = textureSampleLevel(tex_uv, chroma_sampler, chroma_uv, 0.0);

    let raw4 = vec4<f32>(y_raw, uv_raw.r, uv_raw.g, 1.0);
    let display = vec3<f32>(
        dot(params.row0, raw4),
        dot(params.row1, raw4),
        dot(params.row2, raw4),
    );
    let linear = transfer_eotf(display, params.row4.x);
    return vec4<f32>(linear, 1.0);
}
