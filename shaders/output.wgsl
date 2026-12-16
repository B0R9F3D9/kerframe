// Output Compute Pass (aligned fast path: width % 4 == 0 for NV12/P010/Y10, width % 8 == 0 for Yuv420p):
// linear premultiplied Rgba16Float work texture -> delivery formats in a dense storage buffer.
//
// Five entry points on one unaliased `out_words: array<u32>` binding:
//   cs_rgba8      @workgroup_size(32, 4): one invocation per pixel: straight-alpha sRGB RGBA8.
//   cs_nv12       @workgroup_size(16, 4): 4x2 pixels per thread using SoA workgroup halo exchange.
//   cs_yuv420p10  @workgroup_size(16, 4): 4x2 pixels per thread: 10-bit planar YUV420.
//   cs_p010le     @workgroup_size(16, 4): 4x2 pixels per thread: semi-planar P010LE (sample << 6).
//   cs_yuv420p    @workgroup_size(16, 4): 8x2 pixels per thread: 8-bit planar Y/U/V passing
//                 the left half's right chroma column directly to the right half without re-reading `work_tex`.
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
//   The shader accumulates raw differences (Y', B' - Y', R' - Y') without per-pixel divisions
//   and applies the precomputed `chroma_scale` (including the vertical 0.5 box factor) once
//   per chroma block. Range parameters come from `OutputParams`:
//     code = offset + range * signal + dither, clamped to [min, max]. Limited 8-bit is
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
// `params.row2.z/w` carry precomputed [w_prev, w_center]; w_right = 1 - w_prev - w_center.
//
// Dithering: deterministic Interleaved Gradient Noise (IGN) evaluated purely from integer
// pixel/chroma coordinates (no time or seed) gives +-(0.5 * dither_scale) code LSB with
// dither_scale = 0.99. `fract(dot(...))` is applied before adding small offsets so 4K
// coordinates keep full mantissa precision. A 4x2 thread evaluates its eight luma samples
// with two vectorized IGN bases (x offsets 0..3 columns, two rows) and its two chroma blocks
// with one vectorized U/V base; U and V use decorrelated lattice offsets so chroma dithering
// does not beat along the green/magenta axis. Exact limited/full-range endpoints round back
// to the exact codes. RGBA8 is not dithered.
//
// RGBA8 rounding contract: pack4x8unorm uses round-half-up `floor(0.5 + 255 * x)`; all
// CPU references in tests that compare exact half-way RGBA8 values follow the same rule.
//
// Uniform layout (four vec4 rows, 64 bytes — one uniform cache line):
//   row0 (f32): luma_offset, luma_range, luma_max (offset + range), luma_bias
//   row1 (f32): dither_scale, chroma_clamp_min, chroma_clamp_max, chroma_bias
//   row2 (f32): chroma_scale_x, chroma_scale_y, chroma_w_prev, chroma_w_center
//   row3 (u32): width, height, plane1_base_words, plane2_base_words
//
// Layout by format (per-row strides are derived in-shader as `width / 4u`: u32 words for NV12
// Y/chroma rows and vec2<u32> pairs for 10-bit Y rows):
//   NV12:      plane1_base_words = pixels/4 (UV base), plane2_base_words = 0
//   YUV420P10: plane1_base_words = pixels/2 (U base),
//              plane2_base_words = (2*pixels+pixels/2)/4 (V base)
//   RGBA8:     plane1_base_words = plane2_base_words = 0 (row stride = width)

struct OutputParams {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    row3: vec4<u32>,
};

@group(0) @binding(0) var work_tex: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: OutputParams;
@group(0) @binding(2) var<storage, read_write> out_words: array<u32>;

const LUMA_709: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);
const IGN_K: vec2<f32> = vec2<f32>(0.06711056, 0.00583715);
const IGN_MULT: f32 = 52.9829189;
// fract(17.0 * 0.06711056 + 31.0 * 0.00583715) with the integer part removed.
const IGN_V_SHIFT: f32 = 0.32183117;
const SRGB_THRESHOLD: f32 = 0.0031308;
const SRGB_INV_GAMMA: f32 = 1.0 / 2.4;

// Workgroup 16x4 threads. Two flat f32 arrays (SoA) keep full precision and avoid 2-way bank
// conflicts that array<vec2<f32>, 64> would create between ly=0 and ly=1 lanes of one warp.
var<workgroup> smem_right_cb: array<f32, 64>;
var<workgroup> smem_right_cr: array<f32, 64>;

struct Dither8 {
    top: vec4<f32>,
    bottom: vec4<f32>,
};

struct ColumnRaw {
    top: vec3<f32>,
    bottom: vec3<f32>,
};

struct Quantized4x2 {
    y_top: vec4<u32>,
    y_bottom: vec4<u32>,
    // (u_left, u_right, v_left, v_right) for the two adjacent chroma blocks.
    uv: vec4<u32>,
};

// Exact vectorized sRGB OETF: linear [0, 1] -> display-referred [0, 1].
// The high branch is lowered explicitly to exp2(log2(x) * c) and fma; max(l, threshold) keeps
// log2 far from subnormals since the high branch is only selected for l > threshold.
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

// Linear RGB -> raw (Y', B'-Y', R'-Y') display-referred values without chroma divisions.
// The grid is bounded to valid pixels before loading (width % 4 == 0 fast path), so no
// coordinate clamp is needed; srgb_oetf_v3 clamps linear RGB exactly once.
fn ycbcr_raw(linear_rgb: vec3<f32>) -> vec3<f32> {
    let display = srgb_oetf_v3(linear_rgb);
    let y = dot(display, LUMA_709);
    return vec3<f32>(y, display.b - y, display.r - y);
}

fn load_linear(p: vec2<i32>) -> vec3<f32> {
    return textureLoad(work_tex, p, 0).rgb;
}

// Loads and converts one vertical pair of source pixels (rows y0 and y0+1).
fn load_column(x: i32, y0: i32) -> ColumnRaw {
    return ColumnRaw(
        ycbcr_raw(load_linear(vec2<i32>(x, y0))),
        ycbcr_raw(load_linear(vec2<i32>(x, y0 + 1))),
    );
}

fn column_sum(column: ColumnRaw) -> vec2<f32> {
    return vec2<f32>(
        column.top.y + column.bottom.y,
        column.top.z + column.bottom.z,
    );
}

// Vectorized IGN for a 4x2 luma block. Reducing `base` modulo 1 before adding the small column
// offsets preserves the full 23-bit mantissa even around 4K coordinates.
fn ign_4x2(ux0: u32, uy0: u32) -> Dither8 {
    let base = fract(dot(vec2<f32>(f32(ux0), f32(uy0)), IGN_K));
    let x_offsets = vec4<f32>(0.0, IGN_K.x, 2.0 * IGN_K.x, 3.0 * IGN_K.x);
    let top = fract(IGN_MULT * fract(vec4<f32>(base) + x_offsets));
    let bottom = fract(IGN_MULT * fract(vec4<f32>(base + IGN_K.y) + x_offsets));
    return Dither8(top, bottom);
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

// Quantizes (u_left, u_right, v_left, v_right) with duplicate U/V scales in one vector op.
fn quantize_chroma4(values: vec4<f32>, ign: vec4<f32>) -> vec4<u32> {
    let scales = vec4<f32>(params.row2.x, params.row2.x, params.row2.y, params.row2.y);
    let code = fma(
        scales,
        values,
        fma(vec4<f32>(params.row1.x), ign, vec4<f32>(params.row1.w)),
    );
    return vec4<u32>(clamp(
        round(code),
        vec4<f32>(params.row1.y),
        vec4<f32>(params.row1.z),
    ));
}

fn unpremultiply_srgb8(texel: vec4<f32>) -> u32 {
    let alpha = clamp(texel.a, 0.0, 1.0);
    let threshold = 1.0 / 512.0;
    let above_threshold = alpha > threshold;
    // One scalar reciprocal + three multiplies; the vector select keeps RGB exactly zero below
    // the threshold even if the source texel contains Inf/NaN (Inf * 0.0 would be NaN).
    let inv_alpha = 1.0 / max(alpha, threshold);
    let rgb = select(
        vec3<f32>(0.0),
        texel.rgb * inv_alpha,
        vec3<bool>(above_threshold),
    );
    let display = srgb_oetf_v3(rgb);
    return pack4x8unorm(vec4<f32>(display, alpha));
}

@compute @workgroup_size(32, 4)
fn cs_rgba8(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = params.row3.x;
    let height = params.row3.y;
    if (gid.x >= width || gid.y >= height) {
        return;
    }
    let texel = textureLoad(work_tex, vec2<i32>(i32(gid.x), i32(gid.y)), 0);
    out_words[gid.y * width + gid.x] = unpremultiply_srgb8(texel);
}

// Shared Stage 1 / Stage 2 for NV12 and 10-bit planar YUV420 output.
// Stage 1 (before the single barrier): only the rightmost column of each 4x2 thread and its
// chroma sum are loaded/stored; no IGN, no quantization, no halo load and zero divergence.
// Only 4 f32 values stay live across the barrier (c3_y + col3_sum).
// Stage 2 is a two-wave pipeline: wave 1 loads r0/r1 plus the optional boundary halo and
// immediately converts c0, collapsing the halo to two f32 values; wave 2 issues r2 and converts
// c1 while r2 is in flight, then converts c2. IGN is computed late with a short lifetime and
// Y/U/V are quantized with vector operations.
fn compute_4x2(
    gx: u32,
    gy: u32,
    lx: u32,
    ly: u32,
    valid: bool,
) -> Quantized4x2 {
    let ux0 = gx * 4u;
    let uy0 = gy * 2u;

    var c3_y = vec2<f32>(0.0);
    var col3_sum = vec2<f32>(0.0);
    if (valid) {
        let c3 = load_column(i32(ux0) + 3, i32(uy0));
        c3_y = vec2<f32>(c3.top.x, c3.bottom.x);
        col3_sum = column_sum(c3);
        let slot = ly * 16u + lx;
        smem_right_cb[slot] = col3_sum.x;
        smem_right_cr[slot] = col3_sum.y;
    }

    // Single barrier for the pass; every invocation of the entry point reaches it.
    workgroupBarrier();

    var result = Quantized4x2(vec4<u32>(0u), vec4<u32>(0u), vec4<u32>(0u));
    if (valid) {
        let x0 = i32(ux0);
        let y0 = i32(uy0);
        let w_prev = params.row2.z;
        let w_center = params.row2.w;

        // Wave 1: r0/r1 and the optional boundary halo load first; convert c0 immediately after
        // so its raw vec3s die while r1 and the halo loads are still in flight.
        let r0t = load_linear(vec2<i32>(x0, y0));
        let r0b = load_linear(vec2<i32>(x0, y0 + 1));
        let r1t = load_linear(vec2<i32>(x0 + 1, y0));
        let r1b = load_linear(vec2<i32>(x0 + 1, y0 + 1));
        let need_halo = lx == 0u && gx > 0u && w_prev > 0.0;
        var h_top = vec3<f32>(0.0);
        var h_bottom = vec3<f32>(0.0);
        if (need_halo) {
            h_top = load_linear(vec2<i32>(x0 - 1, y0));
            h_bottom = load_linear(vec2<i32>(x0 - 1, y0 + 1));
        }
        let c0 = ColumnRaw(ycbcr_raw(r0t), ycbcr_raw(r0b));
        let y0v = vec2<f32>(c0.top.x, c0.bottom.x);
        let sum0 = column_sum(c0);

        // Collapse the loaded halo columns to two f32 values right away. The outer branch is
        // uniform for the whole dispatch (centered chroma skips the halo path entirely).
        var halo = vec2<f32>(0.0);
        if (w_prev > 0.0) {
            if (lx > 0u) {
                let prev = ly * 16u + lx - 1u;
                halo = vec2<f32>(smem_right_cb[prev], smem_right_cr[prev]);
            } else if (gx == 0u) {
                halo = sum0;
            } else {
                let ht = ycbcr_raw(h_top);
                let hb = ycbcr_raw(h_bottom);
                halo = vec2<f32>(ht.y + hb.y, ht.z + hb.z);
            }
        }

        // Wave 2: issue r2, convert c1 while r2 is in flight, then finish the left block before
        // converting c2 so halo and sum0 die early.
        let r2t = load_linear(vec2<i32>(x0 + 2, y0));
        let r2b = load_linear(vec2<i32>(x0 + 2, y0 + 1));
        let c1 = ColumnRaw(ycbcr_raw(r1t), ycbcr_raw(r1b));
        let y1v = vec2<f32>(c1.top.x, c1.bottom.x);
        let sum1 = column_sum(c1);

        let w_right = 1.0 - w_prev - w_center;
        let left_raw = fma(
            vec2<f32>(w_prev),
            halo,
            fma(vec2<f32>(w_right), sum1, w_center * sum0),
        );

        let c2 = ColumnRaw(ycbcr_raw(r2t), ycbcr_raw(r2b));
        let y2v = vec2<f32>(c2.top.x, c2.bottom.x);
        let sum2 = column_sum(c2);

        let ign = ign_4x2(ux0, uy0);
        let y_top = quantize_luma4(
            vec4<f32>(y0v.x, y1v.x, y2v.x, c3_y.x),
            ign.top,
        );
        let y_bottom = quantize_luma4(
            vec4<f32>(y0v.y, y1v.y, y2v.y, c3_y.y),
            ign.bottom,
        );

        // The right block's halo is this thread's column x0 + 1 (sum1, already in registers).
        let right_raw = fma(
            vec2<f32>(w_prev),
            sum1,
            fma(vec2<f32>(w_right), col3_sum, w_center * sum2),
        );

        let block_base = fract(dot(vec2<f32>(f32(gx * 2u), f32(gy)), IGN_K));
        let uv_offsets = vec4<f32>(
            0.0,
            IGN_K.x,
            IGN_V_SHIFT,
            IGN_V_SHIFT + IGN_K.x,
        );
        let uv_ign = fract(IGN_MULT * fract(vec4<f32>(block_base) + uv_offsets));
        let uv = quantize_chroma4(
            vec4<f32>(left_raw.x, right_raw.x, left_raw.y, right_raw.y),
            uv_ign,
        );
        result = Quantized4x2(y_top, y_bottom, uv);
    }
    return result;
}

@compute @workgroup_size(16, 4)
fn cs_nv12(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let width = params.row3.x;
    let height = params.row3.y;
    let gx = gid.x;
    let gy = gid.y;
    let valid = gx < width / 4u && gy < height / 2u;
    let q = compute_4x2(gx, gy, lid.x, lid.y, valid);
    if (valid) {
        let uy0 = gy * 2u;
        let row_words = width / 4u;
        let row0_word = uy0 * row_words + gx;
        let row1_word = row0_word + row_words;
        out_words[row0_word] =
            q.y_top.x | (q.y_top.y << 8u) | (q.y_top.z << 16u) | (q.y_top.w << 24u);
        out_words[row1_word] =
            q.y_bottom.x | (q.y_bottom.y << 8u) | (q.y_bottom.z << 16u) | (q.y_bottom.w << 24u);
        out_words[params.row3.z + gy * row_words + gx] =
            q.uv.x | (q.uv.z << 8u) | (q.uv.y << 16u) | (q.uv.w << 24u);
    }
}

@compute @workgroup_size(16, 4)
fn cs_yuv420p10(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let width = params.row3.x;
    let height = params.row3.y;
    let gx = gid.x;
    let gy = gid.y;
    let valid = gx < width / 4u && gy < height / 2u;
    let q = compute_4x2(gx, gy, lid.x, lid.y, valid);
    if (valid) {
        let uy0 = gy * 2u;
        let row_pairs = width / 4u;
        let row0_word = (uy0 * row_pairs + gx) * 2u;
        let row1_word = row0_word + row_pairs * 2u;
        out_words[row0_word] = q.y_top.x | (q.y_top.y << 16u);
        out_words[row0_word + 1u] = q.y_top.z | (q.y_top.w << 16u);
        out_words[row1_word] = q.y_bottom.x | (q.y_bottom.y << 16u);
        out_words[row1_word + 1u] = q.y_bottom.z | (q.y_bottom.w << 16u);
        out_words[params.row3.z + gy * row_pairs + gx] = q.uv.x | (q.uv.y << 16u);
        out_words[params.row3.w + gy * row_pairs + gx] = q.uv.z | (q.uv.w << 16u);
    }
}

@compute @workgroup_size(16, 4)
fn cs_p010le(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let width = params.row3.x;
    let height = params.row3.y;
    let gx = gid.x;
    let gy = gid.y;
    let valid = gx < width / 4u && gy < height / 2u;
    let q = compute_4x2(gx, gy, lid.x, lid.y, valid);
    if (valid) {
        let uy0 = gy * 2u;
        let row_pairs = width / 4u;
        let row0_word = (uy0 * row_pairs + gx) * 2u;
        let row1_word = row0_word + row_pairs * 2u;
        out_words[row0_word] = (q.y_top.x << 6u) | (q.y_top.y << 22u);
        out_words[row0_word + 1u] = (q.y_top.z << 6u) | (q.y_top.w << 22u);
        out_words[row1_word] = (q.y_bottom.x << 6u) | (q.y_bottom.y << 22u);
        out_words[row1_word + 1u] = (q.y_bottom.z << 6u) | (q.y_bottom.w << 22u);
        let uv_word = params.row3.z + (gy * row_pairs + gx) * 2u;
        out_words[uv_word] = (q.uv.x << 6u) | (q.uv.z << 22u);
        out_words[uv_word + 1u] = (q.uv.y << 6u) | (q.uv.w << 22u);
    }
}

struct Direct4x2Result {
    q: Quantized4x2,
    sum3: vec2<f32>,
};

fn compute_4x2_direct(
    gx: u32,
    gy: u32,
    has_halo_override: bool,
    halo_override: vec2<f32>,
) -> Direct4x2Result {
    let ux0 = gx * 4u;
    let uy0 = gy * 2u;
    let x0 = i32(ux0);
    let y0 = i32(uy0);

    let r0 = ColumnRaw(
        ycbcr_raw(load_linear(vec2<i32>(x0, y0))),
        ycbcr_raw(load_linear(vec2<i32>(x0, y0 + 1))),
    );
    let r1 = ColumnRaw(
        ycbcr_raw(load_linear(vec2<i32>(x0 + 1, y0))),
        ycbcr_raw(load_linear(vec2<i32>(x0 + 1, y0 + 1))),
    );
    let r2 = ColumnRaw(
        ycbcr_raw(load_linear(vec2<i32>(x0 + 2, y0))),
        ycbcr_raw(load_linear(vec2<i32>(x0 + 2, y0 + 1))),
    );
    let r3 = ColumnRaw(
        ycbcr_raw(load_linear(vec2<i32>(x0 + 3, y0))),
        ycbcr_raw(load_linear(vec2<i32>(x0 + 3, y0 + 1))),
    );

    let sum0 = column_sum(r0);
    let sum1 = column_sum(r1);
    let sum2 = column_sum(r2);
    let sum3 = column_sum(r3);

    let w_prev = params.row2.z;
    let w_center = params.row2.w;
    let w_right = 1.0 - w_prev - w_center;

    var halo = sum0;
    if (w_prev > 0.0) {
        if (has_halo_override) {
            halo = halo_override;
        } else if (gx > 0u) {
            let hm1 = ColumnRaw(
                ycbcr_raw(load_linear(vec2<i32>(x0 - 1, y0))),
                ycbcr_raw(load_linear(vec2<i32>(x0 - 1, y0 + 1))),
            );
            halo = column_sum(hm1);
        }
    }

    let ign = ign_4x2(ux0, uy0);
    let y_top = quantize_luma4(
        vec4<f32>(r0.top.x, r1.top.x, r2.top.x, r3.top.x),
        ign.top,
    );
    let y_bottom = quantize_luma4(
        vec4<f32>(r0.bottom.x, r1.bottom.x, r2.bottom.x, r3.bottom.x),
        ign.bottom,
    );

    let left_raw = fma(
        vec2<f32>(w_prev),
        halo,
        fma(vec2<f32>(w_right), sum1, w_center * sum0),
    );
    let right_raw = fma(
        vec2<f32>(w_prev),
        sum1,
        fma(vec2<f32>(w_right), sum3, w_center * sum2),
    );

    let block_base = fract(dot(vec2<f32>(f32(gx * 2u), f32(gy)), IGN_K));
    let uv_offsets = vec4<f32>(0.0, IGN_K.x, IGN_V_SHIFT, IGN_V_SHIFT + IGN_K.x);
    let uv_ign = fract(IGN_MULT * fract(vec4<f32>(block_base) + uv_offsets));
    let uv = quantize_chroma4(
        vec4<f32>(left_raw.x, right_raw.x, left_raw.y, right_raw.y),
        uv_ign,
    );
    return Direct4x2Result(Quantized4x2(y_top, y_bottom, uv), sum3);
}

@compute @workgroup_size(16, 4)
fn cs_yuv420p(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = params.row3.x;
    let height = params.row3.y;
    let gx = gid.x;
    let gy = gid.y;
    if (gx >= width / 8u || gy >= height / 2u) {
        return;
    }
    let left_res = compute_4x2_direct(gx * 2u, gy, false, vec2<f32>(0.0));
    let right_res = compute_4x2_direct(gx * 2u + 1u, gy, true, left_res.sum3);
    let left = left_res.q;
    let right = right_res.q;

    let uy0 = gy * 2u;
    let row_words = width / 4u;
    let row0_word = uy0 * row_words + gx * 2u;
    let row1_word = row0_word + row_words;
    out_words[row0_word] =
        left.y_top.x | (left.y_top.y << 8u) | (left.y_top.z << 16u) | (left.y_top.w << 24u);
    out_words[row0_word + 1u] =
        right.y_top.x | (right.y_top.y << 8u) | (right.y_top.z << 16u) | (right.y_top.w << 24u);
    out_words[row1_word] =
        left.y_bottom.x | (left.y_bottom.y << 8u) | (left.y_bottom.z << 16u) | (left.y_bottom.w << 24u);
    out_words[row1_word + 1u] =
        right.y_bottom.x | (right.y_bottom.y << 8u) | (right.y_bottom.z << 16u) | (right.y_bottom.w << 24u);

    let uv_row_words = width / 8u;
    let uv_idx = gy * uv_row_words + gx;
    out_words[params.row3.z + uv_idx] =
        left.uv.x | (left.uv.y << 8u) | (right.uv.x << 16u) | (right.uv.y << 24u);
    out_words[params.row3.w + uv_idx] =
        left.uv.z | (left.uv.w << 8u) | (right.uv.z << 16u) | (right.uv.w << 24u);
}
