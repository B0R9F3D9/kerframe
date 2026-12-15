// Output Compute Pass (rare fallback for YUV widths `width % 4 == 2`):
// linear premultiplied Rgba16Float work texture -> dense NV12 / yuv420p10le storage buffer.
//
// Row byte lengths that are 2 mod 4 (for example 322-pixel wide NV12/10-bit frames) make
// adjacent 2-byte samples share 32-bit words across block/row boundaries, so this variant
// packs through `array<atomic<u32>>` into a pre-cleared buffer. The common `width % 4 == 0`
// path in `shaders/output.wgsl` uses 4x2-pixel threads, a single bank-conflict-free f32 halo
// exchange and plain coalesced stores with no clear.
//
// Parameters, color math, chroma siting and dithering match `shaders/output.wgsl`: the same
// 64-byte OutputParams layout, srgb_oetf_v3 (exp2/log2 + fma), ycbcr_raw with precomputed
// chroma_scale/weights, fract(dot(...)) IGN with the shared IGN_V_SHIFT constant and
// vectorized luma quantization. Only the 2x2-block atomics differ because of row alignment.

struct OutputParams {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    row3: vec4<u32>,
};

@group(0) @binding(0) var work_tex: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: OutputParams;
@group(0) @binding(2) var<storage, read_write> out_words: array<atomic<u32>>;

const LUMA_709: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);
const IGN_K: vec2<f32> = vec2<f32>(0.06711056, 0.00583715);
const IGN_MULT: f32 = 52.9829189;
const IGN_V_SHIFT: f32 = 0.32183117;
const SRGB_THRESHOLD: f32 = 0.0031308;
const SRGB_INV_GAMMA: f32 = 1.0 / 2.4;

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

// All indices are derived from in-range block coordinates (including bx > 0 for the halo), so
// no coordinate clamp is needed on this path.
fn load_linear(p: vec2<i32>) -> vec3<f32> {
    return textureLoad(work_tex, p, 0).rgb;
}

// Vectorized 2x2 IGN in one vec4: (top-left, top-right, bottom-left, bottom-right).
fn ign_2x2(ux0: u32, uy0: u32) -> vec4<f32> {
    let base = fract(dot(vec2<f32>(f32(ux0), f32(uy0)), IGN_K));
    let offsets = vec4<f32>(0.0, IGN_K.x, IGN_K.y, IGN_K.x + IGN_K.y);
    return fract(IGN_MULT * fract(vec4<f32>(base) + offsets));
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

fn write_u16_code_at(byte_offset: u32, code: u32) {
    let word_index = byte_offset / 4u;
    let shift = (byte_offset % 4u) * 8u;
    atomicOr(&out_words[word_index], (code & 0xFFFFu) << shift);
}

fn write_u16_pair_at(byte_offset: u32, lo: u32, hi: u32) {
    let pair = (lo & 0xFFu) | ((hi & 0xFFu) << 8u);
    write_u16_code_at(byte_offset, pair);
}

struct AtomicBlock {
    // (y00, y10, y01, y11) quantized luma codes.
    y: vec4<u32>,
    // Quantized (U, V) chroma codes for this 2x2 block.
    uv: vec2<u32>,
}

fn compute_atomic_block(bx: u32, by: u32) -> AtomicBlock {
    let ux0 = bx * 2u;
    let uy0 = by * 2u;
    let x0 = i32(ux0);
    let y0 = i32(uy0);
    let c00 = ycbcr_raw(load_linear(vec2<i32>(x0, y0)));
    let c10 = ycbcr_raw(load_linear(vec2<i32>(x0 + 1, y0)));
    let c01 = ycbcr_raw(load_linear(vec2<i32>(x0, y0 + 1)));
    let c11 = ycbcr_raw(load_linear(vec2<i32>(x0 + 1, y0 + 1)));

    let ign = ign_2x2(ux0, uy0);
    let y = quantize_luma4(
        vec4<f32>(c00.x, c10.x, c01.x, c11.x),
        ign,
    );

    let sum_left = vec2<f32>(c00.y + c01.y, c00.z + c01.z);
    let sum_right = vec2<f32>(c10.y + c11.y, c10.z + c11.z);
    let w_prev = params.row2.z;
    let w_center = params.row2.w;
    let w_right = 1.0 - w_prev - w_center;
    var halo = sum_left;
    if (bx > 0u && w_prev > 0.0) {
        let top = ycbcr_raw(load_linear(vec2<i32>(x0 - 1, y0)));
        let bottom = ycbcr_raw(load_linear(vec2<i32>(x0 - 1, y0 + 1)));
        halo = vec2<f32>(top.y + bottom.y, top.z + bottom.z);
    }
    let chroma_raw = fma(
        vec2<f32>(w_prev),
        halo,
        fma(vec2<f32>(w_right), sum_right, w_center * sum_left),
    );

    // Note: for odd blocks (bx = 2*gx + 1) a direct fract(dot(2*bx, by)) base can differ by
    // 1-2 ULP from the fast path's fract(dot(4*gx, by)) + 2*IGN_K.x. Near a whole-unit fract
    // boundary the dither can jump by ~0.99 LSB; statistically identical and endpoints stay
    // exact, but bitwise 320-vs-322 comparisons should account for this.
    let block_base = fract(dot(vec2<f32>(f32(bx), f32(by)), IGN_K));
    let uv_ign = fract(
        IGN_MULT * fract(vec2<f32>(block_base) + vec2<f32>(0.0, IGN_V_SHIFT))
    );
    let uv = quantize_chroma2(
        chroma_raw,
        uv_ign,
        vec2<f32>(params.row2.x, params.row2.y),
    );
    return AtomicBlock(y, uv);
}

@compute @workgroup_size(8, 8)
fn cs_nv12(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = params.row3.x;
    let height = params.row3.y;
    let chroma_w = width / 2u;
    let chroma_h = height / 2u;
    let bx = gid.x;
    let by = gid.y;
    if (bx >= chroma_w || by >= chroma_h) {
        return;
    }
    let block = compute_atomic_block(bx, by);

    let ux0 = bx * 2u;
    let uy0 = by * 2u;
    let y_row0 = uy0 * width + ux0;
    let y_row1 = (uy0 + 1u) * width + ux0;
    write_u16_pair_at(y_row0, block.y.x, block.y.y);
    write_u16_pair_at(y_row1, block.y.z, block.y.w);
    let uv_offset = width * height + by * width + 2u * bx;
    write_u16_pair_at(uv_offset, block.uv.x, block.uv.y);
}

@compute @workgroup_size(8, 8)
fn cs_yuv420p10(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = params.row3.x;
    let height = params.row3.y;
    let chroma_w = width / 2u;
    let chroma_h = height / 2u;
    let bx = gid.x;
    let by = gid.y;
    if (bx >= chroma_w || by >= chroma_h) {
        return;
    }
    let block = compute_atomic_block(bx, by);

    let pixels = width * height;
    let y_row0_word = by * width + bx;
    let y_row1_word = by * width + width / 2u + bx;
    // Each even-width luma row is an exact whole number of u32 words; no other invocation
    // writes these words, so a plain atomicStore avoids RMW traffic on the Y plane.
    atomicStore(&out_words[y_row0_word], block.y.x | (block.y.y << 16u));
    atomicStore(&out_words[y_row1_word], block.y.z | (block.y.w << 16u));

    let u_base_bytes = 2u * pixels;
    let v_base_bytes = u_base_bytes + pixels / 2u;
    let chroma_sample_offset = by * width + 2u * bx;
    write_u16_code_at(u_base_bytes + chroma_sample_offset, block.uv.x);
    write_u16_code_at(v_base_bytes + chroma_sample_offset, block.uv.y);
}
