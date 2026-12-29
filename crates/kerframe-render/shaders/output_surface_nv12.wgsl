// Tier-1 direct HW storage-texture output pass for 8-bit NV12:
// writes Y (R8Unorm) and interleaved UV (Rg8Unorm) directly into two 2D storage textures with
// no storage-buffer alignment restrictions (`width % 2 == 0` for any width/height).

struct OutputParams {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    row3: vec4<u32>,
};

@group(0) @binding(0) var work_tex: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: OutputParams;
@group(0) @binding(2) var plane_y: texture_storage_2d<r8unorm, write>;
@group(0) @binding(3) var plane_uv: texture_storage_2d<rg8unorm, write>;

const LUMA_709: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);
const IGN_K: vec2<f32> = vec2<f32>(0.06711056, 0.00583715);
const IGN_MULT: f32 = 52.9829189;
const IGN_V_SHIFT: f32 = 0.32183117;
const SRGB_THRESHOLD: f32 = 0.0031308;
const SRGB_INV_GAMMA: f32 = 1.0 / 2.4;

// Workgroup 16x4 blocks (= 32x8 luma pixels): SoA right-column chroma sum exchange reduces
// halo texture loads and sRGB OETF evaluations by 15/16 while supporting all even widths.
var<workgroup> smem_right_cb: array<f32, 64>;
var<workgroup> smem_right_cr: array<f32, 64>;

fn srgb_oetf_v3(linear_rgb: vec3<f32>) -> vec3<f32> {
    let l = clamp(linear_rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = 12.92 * l;
    let high = fma(
        exp2(log2(max(l, vec3<f32>(SRGB_THRESHOLD))) * vec3<f32>(SRGB_INV_GAMMA)),
        vec3<f32>(1.055),
        vec3<f32>(-0.055),
    );
    return select(high, low, l <= vec3<f32>(SRGB_THRESHOLD));
}

fn ycbcr_raw(linear_rgb: vec3<f32>) -> vec3<f32> {
    let display = srgb_oetf_v3(linear_rgb);
    let y = dot(display, LUMA_709);
    return vec3<f32>(y, display.b - y, display.r - y);
}

fn load_linear(p: vec2<i32>) -> vec3<f32> {
    return textureLoad(work_tex, p, 0).rgb;
}

fn quantize_luma4(values: vec4<f32>, ign: vec4<f32>) -> vec4<u32> {
    let code = fma(
        vec4<f32>(params.row0.y),
        values,
        fma(vec4<f32>(params.row1.x), ign, vec4<f32>(params.row0.w)),
    );
    return vec4<u32>(clamp(
        round(code),
        vec4<f32>(params.row0.x),
        vec4<f32>(params.row0.z),
    ));
}

fn quantize_chroma2(values: vec2<f32>, ign: vec2<f32>, scales: vec2<f32>) -> vec2<u32> {
    let code = fma(
        scales,
        values,
        fma(vec2<f32>(params.row1.x), ign, vec2<f32>(params.row1.w)),
    );
    return vec2<u32>(clamp(
        round(code),
        vec2<f32>(params.row1.y),
        vec2<f32>(params.row1.z),
    ));
}

@compute @workgroup_size(16, 4)
fn cs_nv12_storage(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let width = params.row3.x;
    let height = params.row3.y;
    let bx = gid.x;
    let by = gid.y;
    let lx = lid.x;
    let ly = lid.y;
    let valid = bx < width / 2u && by < height / 2u;

    let ux0 = bx * 2u;
    let uy0 = by * 2u;
    let x0 = i32(ux0);
    let y0 = i32(uy0);

    var c10_y = 0.0;
    var c11_y = 0.0;
    var sum_right = vec2<f32>(0.0);
    if (valid) {
        let c10 = ycbcr_raw(load_linear(vec2<i32>(x0 + 1, y0)));
        let c11 = ycbcr_raw(load_linear(vec2<i32>(x0 + 1, y0 + 1)));
        c10_y = c10.x;
        c11_y = c11.x;
        sum_right = vec2<f32>(c10.y + c11.y, c10.z + c11.z);
        let slot = ly * 16u + lx;
        smem_right_cb[slot] = sum_right.x;
        smem_right_cr[slot] = sum_right.y;
    }

    workgroupBarrier();

    if (!valid) {
        return;
    }

    let c00 = ycbcr_raw(load_linear(vec2<i32>(x0, y0)));
    let c01 = ycbcr_raw(load_linear(vec2<i32>(x0, y0 + 1)));
    let sum_left = vec2<f32>(c00.y + c01.y, c00.z + c01.z);

    let w_prev = params.row2.z;
    let w_center = params.row2.w;
    let w_right = 1.0 - w_prev - w_center;
    var halo = sum_left;
    if (bx > 0u && w_prev > 0.0) {
        if (lx > 0u) {
            let prev = ly * 16u + lx - 1u;
            halo = vec2<f32>(smem_right_cb[prev], smem_right_cr[prev]);
        } else {
            let top = ycbcr_raw(load_linear(vec2<i32>(x0 - 1, y0)));
            let bottom = ycbcr_raw(load_linear(vec2<i32>(x0 - 1, y0 + 1)));
            halo = vec2<f32>(top.y + bottom.y, top.z + bottom.z);
        }
    }
    let chroma_raw = fma(
        vec2<f32>(w_prev),
        halo,
        fma(vec2<f32>(w_right), sum_right, w_center * sum_left),
    );

    // Match Tier-3 exact float IGN evaluation order: aligned 4-wide fast path uses 2-block
    // pairs (`even_bx = bx & ~1u`), while unaligned widths match the atomic block path.
    let is_aligned4 = (width & 3u) == 0u;
    let is_odd_block = is_aligned4 && ((bx & 1u) != 0u);
    let even_bx = select(bx, bx & ~1u, is_aligned4);

    let luma_base = fract(dot(vec2<f32>(f32(even_bx * 2u), f32(uy0)), IGN_K));
    let lx0 = select(0.0, 2.0 * IGN_K.x, is_odd_block);
    let lx1 = select(IGN_K.x, 3.0 * IGN_K.x, is_odd_block);
    let bot_base = luma_base + IGN_K.y;
    let ign = fract(IGN_MULT * fract(vec4<f32>(
        luma_base + lx0,
        luma_base + lx1,
        select(luma_base + IGN_K.y, bot_base + lx0, is_aligned4),
        select(luma_base + (IGN_K.x + IGN_K.y), bot_base + lx1, is_aligned4),
    )));
    let y = quantize_luma4(vec4<f32>(c00.x, c10_y, c01.x, c11_y), ign);

    let block_base = fract(dot(vec2<f32>(f32(even_bx), f32(by)), IGN_K));
    let uv_x_shift = select(0.0, IGN_K.x, is_odd_block);
    let uv_y_shift = select(IGN_V_SHIFT, IGN_V_SHIFT + IGN_K.x, is_odd_block);
    let uv_ign = fract(
        IGN_MULT * fract(vec2<f32>(block_base) + vec2<f32>(uv_x_shift, uv_y_shift))
    );
    let uv = quantize_chroma2(
        chroma_raw,
        uv_ign,
        vec2<f32>(params.row2.x, params.row2.y),
    );

    let inv_255 = 1.0 / 255.0;
    textureStore(plane_y, vec2<u32>(ux0, uy0), vec4<f32>(f32(y.x) * inv_255, 0.0, 0.0, 1.0));
    textureStore(plane_y, vec2<u32>(ux0 + 1u, uy0), vec4<f32>(f32(y.y) * inv_255, 0.0, 0.0, 1.0));
    textureStore(plane_y, vec2<u32>(ux0, uy0 + 1u), vec4<f32>(f32(y.z) * inv_255, 0.0, 0.0, 1.0));
    textureStore(plane_y, vec2<u32>(ux0 + 1u, uy0 + 1u), vec4<f32>(f32(y.w) * inv_255, 0.0, 0.0, 1.0));
    textureStore(
        plane_uv,
        vec2<u32>(bx, by),
        vec4<f32>(f32(uv.x) * inv_255, f32(uv.y) * inv_255, 0.0, 1.0),
    );
}
