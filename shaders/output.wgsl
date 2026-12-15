// Output Compute Pass (aligned fast path: width % 4 == 0 for YUV outputs):
// linear premultiplied Rgba16Float work texture -> delivery formats in a dense storage buffer.
//
// One compute shader module, three entry points (all 8x8 workgroups, no blending):
//   cs_rgba8      one invocation per pixel: straight-alpha sRGB RGBA8. Unpremultiplies only
//                 when alpha > 1/512 (otherwise straight RGB = 0), clamps alpha to [0, 1],
//                 applies the exact vectorized sRGB OETF and writes one non-atomic u32 word.
//   cs_nv12       one invocation per 2x2 luma block: limited/full-range BT.709-matrix Y'CbCr
//                 using the display-referred sRGB OETF. All 8x8 threads participate in the
//                 workgroup barriers: horizontally adjacent blocks exchange their right-column
//                 chroma sum through workgroup memory (removing the per-block halo texture
//                 load/pow for 7 of 8 columns), and even local columns pack pairs of 2-byte
//                 values into coalesced, non-atomic u32 stores.
//   cs_yuv420p10  one invocation per 2x2 luma block: 10-bit planar YUV420 with exact integer
//                 codes; Y pairs are written per block as u32, U/V pairs are packed through
//                 workgroup memory into coalesced non-atomic u32 stores.
//
// The CPU selects `shaders/output_atomic.wgsl` only for the rare even-width `width % 4 == 2`
// fallback, where row byte offsets are not 4-byte aligned; this fast path never calls
// `clear_buffer` and never issues atomics.
//
// Color contract (SDR display-referred):
//   R'G'B' = sRGB_OETF(linear RGB) for every output format (RGBA8, NV12, 10-bit planar).
//   BT.709 luma matrix on display-referred R'G'B':
//     Y' = 0.2126 R' + 0.7152 G' + 0.0722 B'
//     Cb = (B' - Y') / 1.8556; Cr = (R' - Y') / 1.5748
//   Range parameters come from `OutputParams.row1` / `row3`:
//     code = offset + range * signal, clamped to [min, max]. Limited 8-bit is
//     Y = 16 + 219 Y' (16..235), C = 128 + 224 C' (16..240); limited 10-bit is
//     Y = 64 + 876 Y' (64..940), C = 512 + 896 C' (64..960). Full-range values are supplied
//     by the CPU for future explicit full-range export; no hardcoded limited constants remain
//     in the shader math.
//
// Chroma siting (AVCHROMA_LOC_LEFT, matching the input converter's +0.25 chroma-texel sample
// offset): a chroma sample for block (bx, by) sits horizontally on the even luma column
// 2*bx (-0.5 luma px from the 2x2 block center) and vertically centered between rows
// 2*by and 2*by + 1. The downsampling filter is a 2-luma-px box low-pass:
// horizontal weights [1/4, 1/2, 1/4] over columns (2*bx - 1, 2*bx, 2*bx + 1)
// with clamp-to-edge on the left, and equal 1/2 weights over the two rows.
// `params.row2.x` carries the signed horizontal offset in luma pixels relative to the block
// center (-0.5 = left-sited, 0.0 = centered 2x2 box).
//
// Dithering: deterministic Interleaved Gradient Noise (IGN) evaluated purely from integer
// pixel/chroma coordinates (no time or seed) gives +-(0.5 * dither_scale) code LSB with
// dither_scale = 0.99. U and V use decorrelated IGN lattice offsets so chroma dithering does
// not beat along the green/magenta axis. Exact limited/full-range endpoints round back to the
// exact codes. RGBA8 is not dithered (exact straight-alpha bytes).
//
// Uniform layout (four vec4 rows, 64 bytes):
//   row0: width, height, format (0 = RGBA8, 1 = NV12, 2 = YUV420P10), frame_bytes
//   row1: luma_offset, luma_range, chroma_center, chroma_range
//   row2: chroma_offset_x (luma px, -0.5), chroma_offset_y (reserved 0.0), dither_scale (0.99),
//         reserved
//   row3: chroma_clamp_min, chroma_clamp_max, reserved, reserved

struct OutputParams {
    row0: vec4<u32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    row3: vec4<f32>,
};

@group(0) @binding(0) var work_tex: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: OutputParams;
@group(0) @binding(2) var<storage, read_write> out_words: array<u32>;

const LUMA_709: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);
const LUMA_INV: vec3<f32> = vec3<f32>(1.8556, 1.5748, 0.0);

var<workgroup> smem_right_chroma: array<array<vec2<f32>, 8>, 8>;
var<workgroup> smem_pack_0: array<array<u32, 8>, 8>;
var<workgroup> smem_pack_1: array<array<u32, 8>, 8>;
var<workgroup> smem_pack_2: array<array<u32, 8>, 8>;

// Exact vectorized sRGB OETF: linear [0, 1] -> display-referred [0, 1].
// `max(l, 1e-7)` keeps pow() well-defined at zero on SPIR-V/DXIL/Metal; the low branch is
// selected for l <= 0.0031308, including exactly zero.
fn srgb_oetf_v3(linear_rgb: vec3<f32>) -> vec3<f32> {
    let l = clamp(linear_rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = 12.92 * l;
    let high = 1.055 * pow(max(l, vec3<f32>(1.0e-7)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(high, low, l <= vec3<f32>(0.0031308));
}

// Linear RGB -> display-referred (Y', Cb, Cr): sRGB OETF followed by BT.709 luma weights.
fn ycbcr_of(linear_rgb: vec3<f32>) -> vec3<f32> {
    let display = srgb_oetf_v3(linear_rgb);
    let y = dot(display, LUMA_709);
    let cb = (display.b - y) / LUMA_INV.x;
    let cr = (display.r - y) / LUMA_INV.y;
    return vec3<f32>(y, cb, cr);
}

fn load_linear_clamped(p: vec2<i32>) -> vec3<f32> {
    let dims = vec2<i32>(i32(params.row0.x), i32(params.row0.y));
    let q = clamp(p, vec2<i32>(0), dims - vec2<i32>(1));
    return clamp(textureLoad(work_tex, q, 0).rgb, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Interleaved Gradient Noise: pure deterministic function of integer coordinates in [0, 1).
fn interleaved_gradient_noise(p: vec2<u32>) -> f32 {
    let pf = vec2<f32>(f32(p.x), f32(p.y));
    let inner = fract(dot(pf, vec2<f32>(0.06711056, 0.00583715)));
    return fract(52.9829189 * inner);
}

// Signed dither offset in code LSBs, bounded by +-(0.5 * dither_scale) (< 0.5 LSB).
fn dither_offset(p: vec2<u32>) -> f32 {
    return (interleaved_gradient_noise(p) - 0.5) * params.row2.z;
}

fn quantize_luma(value: f32, dither: f32) -> u32 {
    let offset = params.row1.x;
    let range = params.row1.y;
    return u32(clamp(round(offset + range * value + dither), offset, offset + range));
}

fn quantize_chroma(value: f32, dither: f32) -> u32 {
    let center = params.row1.z;
    let range = params.row1.w;
    return u32(clamp(
        round(center + range * value + dither),
        params.row3.x,
        params.row3.y,
    ));
}

fn unpremultiply_srgb(texel: vec4<f32>) -> vec4<f32> {
    let alpha = clamp(texel.a, 0.0, 1.0);
    let threshold = 1.0 / 512.0;
    let above_threshold = alpha > threshold;
    let rgb = select(
        vec3<f32>(0.0),
        texel.rgb / max(alpha, threshold),
        vec3<bool>(above_threshold),
    );
    let encoded = srgb_oetf_v3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)));
    return vec4<f32>(encoded, alpha);
}

// Horizontal left-sited chroma weights for the given offset (luma px relative to block center).
// For offset in [-0.5, 0.0]: prev = -0.5 * offset, center = 0.5, right = 0.5 + 0.5 * offset
// (offset -0.5 -> [0.25, 0.5, 0.25]; offset 0.0 -> [0.0, 0.5, 0.5] = centered 2x2 box).
fn chroma_weights() -> vec3<f32> {
    let offset = clamp(params.row2.x, -0.5, 0.0);
    let prev = -0.5 * offset;
    let center = 0.5;
    let right = 0.5 + 0.5 * offset;
    return vec3<f32>(prev, center, right);
}

// Combines the 2x2 core chroma vectors and the left-halo column sum (row0 + row1 of column
// 2*bx - 1) into the vertically averaged left-sited chroma sample.
fn chroma_sample(
    c00: vec3<f32>,
    c10: vec3<f32>,
    c01: vec3<f32>,
    c11: vec3<f32>,
    halo_column_sum: vec2<f32>,
) -> vec2<f32> {
    let w = chroma_weights();
    let left_column_sum = vec2<f32>(c00.y + c01.y, c00.z + c01.z);
    let right_column_sum = vec2<f32>(c10.y + c11.y, c10.z + c11.z);
    let cb = w.y * left_column_sum.x
        + w.z * right_column_sum.x
        + w.x * halo_column_sum.x;
    let cr = w.y * left_column_sum.y
        + w.z * right_column_sum.y
        + w.x * halo_column_sum.y;
    // Vertical 1/2 * 1/2 box average over the two luma rows.
    return vec2<f32>(0.5 * cb, 0.5 * cr);
}

@compute @workgroup_size(8, 8)
fn cs_rgba8(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = params.row0.x;
    let height = params.row0.y;
    if (gid.x >= width || gid.y >= height) {
        return;
    }
    let texel = textureLoad(work_tex, vec2<i32>(i32(gid.x), i32(gid.y)), 0);
    let encoded = unpremultiply_srgb(texel);
    let r = u32(clamp(round(encoded.r * 255.0), 0.0, 255.0));
    let g = u32(clamp(round(encoded.g * 255.0), 0.0, 255.0));
    let b = u32(clamp(round(encoded.b * 255.0), 0.0, 255.0));
    let a = u32(clamp(round(encoded.a * 255.0), 0.0, 255.0));
    let packed = r | (g << 8u) | (b << 16u) | (a << 24u);
    out_words[gid.y * width + gid.x] = packed;
}

@compute @workgroup_size(8, 8)
fn cs_nv12(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let width = params.row0.x;
    let height = params.row0.y;
    let chroma_w = width / 2u;
    let chroma_h = height / 2u;
    let bx = gid.x;
    let by = gid.y;
    let lx = lid.x;
    let ly = lid.y;
    let valid = bx < chroma_w && by < chroma_h;

    var c00 = vec3<f32>(0.0);
    var c10 = vec3<f32>(0.0);
    var c01 = vec3<f32>(0.0);
    var c11 = vec3<f32>(0.0);
    if (valid) {
        let x0 = i32(bx * 2u);
        let y0 = i32(by * 2u);
        c00 = ycbcr_of(load_linear_clamped(vec2<i32>(x0, y0)));
        c10 = ycbcr_of(load_linear_clamped(vec2<i32>(x0 + 1, y0)));
        c01 = ycbcr_of(load_linear_clamped(vec2<i32>(x0, y0 + 1)));
        c11 = ycbcr_of(load_linear_clamped(vec2<i32>(x0 + 1, y0 + 1)));
    }

    // Share this block's right-column chroma sum with the block to its right in the workgroup.
    smem_right_chroma[ly][lx] = vec2<f32>(c10.y + c11.y, c10.z + c11.z);
    workgroupBarrier();

    var y00 = 0u;
    var y10 = 0u;
    var y01 = 0u;
    var y11 = 0u;
    var u_code = 0u;
    var v_code = 0u;
    if (valid) {
        let ux0 = bx * 2u;
        let uy0 = by * 2u;
        y00 = quantize_luma(c00.x, dither_offset(vec2<u32>(ux0, uy0)));
        y10 = quantize_luma(c10.x, dither_offset(vec2<u32>(ux0 + 1u, uy0)));
        y01 = quantize_luma(c01.x, dither_offset(vec2<u32>(ux0, uy0 + 1u)));
        y11 = quantize_luma(c11.x, dither_offset(vec2<u32>(ux0 + 1u, uy0 + 1u)));

        var halo = vec2<f32>(0.0);
        if (lx > 0u) {
            halo = smem_right_chroma[ly][lx - 1u];
        } else if (bx == 0u) {
            // Clamp-to-edge: the halo column is column 0 (same as this block's left column).
            halo = vec2<f32>(c00.y + c01.y, c00.z + c01.z);
        } else if (params.row2.x < 0.0) {
            // Only the first column of non-zero workgroups reloads the halo column, and only
            // when the left-sited (halo-weighted) filter is active.
            let x0 = i32(bx * 2u);
            let y0 = i32(by * 2u);
            let halo_top = ycbcr_of(load_linear_clamped(vec2<i32>(x0 - 1, y0)));
            let halo_bottom = ycbcr_of(load_linear_clamped(vec2<i32>(x0 - 1, y0 + 1)));
            halo = vec2<f32>(halo_top.y + halo_bottom.y, halo_top.z + halo_bottom.z);
        }
        let chroma = chroma_sample(c00, c10, c01, c11, halo);
        let u_dither = dither_offset(vec2<u32>(bx, by));
        let v_dither = dither_offset(vec2<u32>(bx + 17u, by + 31u));
        u_code = quantize_chroma(chroma.x, u_dither);
        v_code = quantize_chroma(chroma.y, v_dither);
    }

    smem_pack_0[ly][lx] = y00 | (y10 << 8u);
    smem_pack_1[ly][lx] = y01 | (y11 << 8u);
    smem_pack_2[ly][lx] = u_code | (v_code << 8u);
    workgroupBarrier();

    // Pair adjacent 2-pixel blocks into one 4-byte word per row (width % 4 == 0 guarantees
    // even chroma_w and aligned row/byte offsets).
    if (valid && (lx & 1u) == 0u) {
        let right_lx = lx + 1u;
        let x0 = bx * 2u;
        let y0 = by * 2u;
        let y_row0_word = (y0 * width + x0) / 4u;
        let y_row1_word = ((y0 + 1u) * width + x0) / 4u;
        out_words[y_row0_word] =
            smem_pack_0[ly][lx] | (smem_pack_0[ly][right_lx] << 16u);
        out_words[y_row1_word] =
            smem_pack_1[ly][lx] | (smem_pack_1[ly][right_lx] << 16u);
        let uv_word = (width * height + by * width + x0) / 4u;
        out_words[uv_word] =
            smem_pack_2[ly][lx] | (smem_pack_2[ly][right_lx] << 16u);
    }
}

@compute @workgroup_size(8, 8)
fn cs_yuv420p10(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let width = params.row0.x;
    let height = params.row0.y;
    let chroma_w = width / 2u;
    let chroma_h = height / 2u;
    let bx = gid.x;
    let by = gid.y;
    let lx = lid.x;
    let ly = lid.y;
    let valid = bx < chroma_w && by < chroma_h;

    var c00 = vec3<f32>(0.0);
    var c10 = vec3<f32>(0.0);
    var c01 = vec3<f32>(0.0);
    var c11 = vec3<f32>(0.0);
    if (valid) {
        let x0 = i32(bx * 2u);
        let y0 = i32(by * 2u);
        c00 = ycbcr_of(load_linear_clamped(vec2<i32>(x0, y0)));
        c10 = ycbcr_of(load_linear_clamped(vec2<i32>(x0 + 1, y0)));
        c01 = ycbcr_of(load_linear_clamped(vec2<i32>(x0, y0 + 1)));
        c11 = ycbcr_of(load_linear_clamped(vec2<i32>(x0 + 1, y0 + 1)));
    }

    smem_right_chroma[ly][lx] = vec2<f32>(c10.y + c11.y, c10.z + c11.z);
    workgroupBarrier();

    var y00 = 0u;
    var y10 = 0u;
    var y01 = 0u;
    var y11 = 0u;
    var u_code = 0u;
    var v_code = 0u;
    if (valid) {
        let ux0 = bx * 2u;
        let uy0 = by * 2u;
        y00 = quantize_luma(c00.x, dither_offset(vec2<u32>(ux0, uy0)));
        y10 = quantize_luma(c10.x, dither_offset(vec2<u32>(ux0 + 1u, uy0)));
        y01 = quantize_luma(c01.x, dither_offset(vec2<u32>(ux0, uy0 + 1u)));
        y11 = quantize_luma(c11.x, dither_offset(vec2<u32>(ux0 + 1u, uy0 + 1u)));

        var halo = vec2<f32>(0.0);
        if (lx > 0u) {
            halo = smem_right_chroma[ly][lx - 1u];
        } else if (bx == 0u) {
            halo = vec2<f32>(c00.y + c01.y, c00.z + c01.z);
        } else if (params.row2.x < 0.0) {
            let x0 = i32(bx * 2u);
            let y0 = i32(by * 2u);
            let halo_top = ycbcr_of(load_linear_clamped(vec2<i32>(x0 - 1, y0)));
            let halo_bottom = ycbcr_of(load_linear_clamped(vec2<i32>(x0 - 1, y0 + 1)));
            halo = vec2<f32>(halo_top.y + halo_bottom.y, halo_top.z + halo_bottom.z);
        }
        let chroma = chroma_sample(c00, c10, c01, c11, halo);
        let u_dither = dither_offset(vec2<u32>(bx, by));
        let v_dither = dither_offset(vec2<u32>(bx + 17u, by + 31u));
        u_code = quantize_chroma(chroma.x, u_dither);
        v_code = quantize_chroma(chroma.y, v_dither);

        // Y plane: two horizontally adjacent u16 samples form one 4-byte aligned word per row.
        let y_row0_word = by * width + bx;
        let y_row1_word = by * width + width / 2u + bx;
        out_words[y_row0_word] = y00 | (y10 << 16u);
        out_words[y_row1_word] = y01 | (y11 << 16u);
    }

    smem_pack_0[ly][lx] = u_code;
    smem_pack_1[ly][lx] = v_code;
    workgroupBarrier();

    if (valid && (lx & 1u) == 0u) {
        let right_lx = lx + 1u;
        let pixels = width * height;
        let x0 = bx * 2u;
        let u_word = (2u * pixels + by * width + x0) / 4u;
        let v_word = (2u * pixels + pixels / 2u + by * width + x0) / 4u;
        out_words[u_word] =
            smem_pack_0[ly][lx] | (smem_pack_0[ly][right_lx] << 16u);
        out_words[v_word] =
            smem_pack_1[ly][lx] | (smem_pack_1[ly][right_lx] << 16u);
    }
}
