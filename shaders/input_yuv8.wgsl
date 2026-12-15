// Input Convert Pass (8-bit YUV family): NV12 / YUV420P / YUVA420P / Gray -> Rgba16Float.
//
// Pipeline position: first GPU pass for every decoded layer. It maps raw 8-bit planes through
// the CPU-folded affine transform (raw sample -> normalized limited/full range -> YUV->R'G'B'
// in display-referred space), then linearizes with the selected transfer function:
//   - SDR (default for Bt709/Srgb/Unknown metadata): exact sRGB EOTF for every input format
//     (YUV8, P010, Gray and RGBA8 share the same display-referred sRGB pipeline; RGBA8
//     preview and SDR export re-encode with the exact sRGB OETF, so display values
//     round-trip);
//   - Smpte2084: SMPTE ST.2084 PQ EOTF, normalized so 100 cd/m^2 SDR white = linear 1.0;
//   - Hlg: BT.2100 HLG inverse OETF + luminance-based reference OOTF (gamma 1.2, luma
//     weights 0.2627/0.6780/0.0593), normalized so the nominal 1000 cd/m^2 peak = linear 10.0
//     (100 cd/m^2 SDR white = 1.0). HDR values above SDR white are clipped on SDR output.
// Gray is always treated as sRGB-encoded luma. Chroma planes are bilinearly upsampled with a
// ClampToEdge linear sampler using the AVCHROMA_LOC_LEFT sample-siting offset; every
// textureLoad clamps to textureDimensions - 1 so odd frame dimensions never read OOB
// (0,0,0,0). Straight alpha (YUVA420P) is premultiplied once. Output is linear-light,
// premultiplied alpha in the compositor's working space.
//
// Specialization: `override FORMAT_KIND` (0 = NV12, 1 = YUV420P, 2 = YUVA420P, 3 = Gray) is
// bound per pipeline via PipelineCompilationOptions so unused branches/bindings fold out.
//
// Uniform layout (all vec4 rows, 16-byte aligned):
//   row0: affine R row `(m_ry, m_ru, m_rv, bias_r)` for raw `(y, u, v)` samples
//   row1: affine G row `(m_gy, m_gu, m_gv, bias_g)`
//   row2: affine B row `(m_by, m_bu, m_bv, bias_b)`
//   row3: chroma_offset.xy in chroma texels (AVCHROMA_LOC_LEFT = (+0.25, 0.0)), 0, 0
//   row4.x: transfer kind (0 = sRGB EOTF, 1 = PQ, 2 = HLG)
//
// Chroma convention: luma pixel p (integer coordinates) has center `p + 0.5`. Its chroma
// position in chroma texels is `(vec2<f32>(p) + 0.5) * 0.5 + chroma_offset`, normalized by
// `vec2<f32>(textureDimensions(chroma_tex))`. Texel centers sit at `j + 0.5`, so
// `AVCHROMA_LOC_LEFT` adds +0.25 chroma texel: even luma pixels `p.x = 2*j` sample texel
// center `j + 0.5`, odd pixels land halfway between adjacent texels. Y stays centered. UVs
// are clamped to [0, 1] on top of the ClampToEdge sampler.
override FORMAT_KIND: u32 = 0;

struct Params {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    row3: vec4<f32>,
    row4: vec4<u32>,
};

@group(0) @binding(0) var tex_y: texture_2d<f32>;
@group(0) @binding(1) var tex_u: texture_2d<f32>;
@group(0) @binding(2) var tex_v: texture_2d<f32>;
@group(0) @binding(3) var tex_a: texture_2d<f32>;
@group(0) @binding(4) var<uniform> params: Params;
@group(0) @binding(5) var chroma_sampler: sampler;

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

// Vectorized exact sRGB EOTF (display-referred -> linear light); no scalar branching.
fn srgb_eotf(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = c / 12.92;
    let high = pow(max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-7)), vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

// SMPTE ST.2084 PQ EOTF. Output linear = L_cd_m2 / 100 (100 cd/m^2 SDR white = 1.0).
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
    // ratio^(1/m1) = L_nits / 10000; multiplying by 100 gives L_nits / 100 (SDR white = 1).
    let luminance = pow(ratio, vec3<f32>(1.0 / m1)) * 100.0;
    return clamp(luminance, vec3<f32>(0.0), vec3<f32>(100.0));
}

// BT.2100 HLG inverse OETF + luminance-based reference OOTF (gamma 1.2):
//   Y_S = dot(scene, (0.2627, 0.6780, 0.0593))
//   R'G'B'_display-linear = scene * Y_S^(gamma - 1) * peak_scale
// The OOTF gain is scalar (not per-channel), so saturated colors keep their hue/ratio and
// exact black stays 0. Nominal 1000 cd/m^2 peak maps to linear 10.0 (100 cd/m^2 = 1.0).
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

    if (FORMAT_KIND == 3u) {
        // Gray: one full-resolution plane, always treated as sRGB-encoded luma.
        let linear = srgb_eotf(vec3<f32>(y_raw));
        return vec4<f32>(linear.r, linear.r, linear.r, 1.0);
    }

    let uv_dims = vec2<f32>(textureDimensions(tex_u));
    let chroma_coord = (vec2<f32>(p) + vec2<f32>(0.5)) * 0.5 + params.row3.xy;
    let chroma_uv = clamp(chroma_coord / uv_dims, vec2<f32>(0.0), vec2<f32>(1.0));

    var u_raw = 0.0;
    var v_raw = 0.0;
    var alpha = 1.0;

    if (FORMAT_KIND == 0u) {
        // NV12: interleaved U/V in tex_u, bilinearly upsampled.
        let uv = textureSampleLevel(tex_u, chroma_sampler, chroma_uv, 0.0);
        u_raw = uv.r;
        v_raw = uv.g;
    } else {
        // Planar YUV420P / YUVA420P.
        u_raw = textureSampleLevel(tex_u, chroma_sampler, chroma_uv, 0.0).r;
        v_raw = textureSampleLevel(tex_v, chroma_sampler, chroma_uv, 0.0).r;
        if (FORMAT_KIND == 2u) {
            alpha = textureLoad(tex_a, clamp_coord(p, textureDimensions(tex_a)), 0).r;
        }
    }

    let raw4 = vec4<f32>(y_raw, u_raw, v_raw, 1.0);
    let display = vec3<f32>(
        dot(params.row0, raw4),
        dot(params.row1, raw4),
        dot(params.row2, raw4),
    );
    let linear = transfer_eotf(display, params.row4.x);
    let a = clamp(alpha, 0.0, 1.0);
    return vec4<f32>(linear * a, a);
}
