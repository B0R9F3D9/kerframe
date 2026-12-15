// Output Compute Pass (rare fallback for YUV widths `width % 4 == 2`):
// linear premultiplied Rgba16Float work texture -> dense NV12 / yuv420p10le storage buffer.
//
// Row byte lengths that are 2 mod 4 (for example 322-pixel wide NV12/10-bit frames) make
// adjacent 2-byte samples share 32-bit words across block/row boundaries, so this variant
// packs through `array<atomic<u32>>` into a pre-cleared buffer. The common `width % 4 == 0`
// path in `shaders/output.wgsl` uses workgroup-memory packing, plain stores and no clear.
// RGBA8 never uses this fallback. Parameters, color math, chroma siting and dithering match
// `shaders/output.wgsl`.

struct OutputParams {
    row0: vec4<u32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    row3: vec4<f32>,
};

@group(0) @binding(0) var work_tex: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: OutputParams;
@group(0) @binding(2) var<storage, read_write> out_words: array<atomic<u32>>;

const LUMA_709: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);
const LUMA_INV: vec3<f32> = vec3<f32>(1.8556, 1.5748, 0.0);

fn srgb_oetf_v3(linear_rgb: vec3<f32>) -> vec3<f32> {
    let l = clamp(linear_rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = 12.92 * l;
    let high = 1.055 * pow(max(l, vec3<f32>(1.0e-7)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(high, low, l <= vec3<f32>(0.0031308));
}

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

fn interleaved_gradient_noise(p: vec2<u32>) -> f32 {
    let pf = vec2<f32>(f32(p.x), f32(p.y));
    let inner = fract(dot(pf, vec2<f32>(0.06711056, 0.00583715)));
    return fract(52.9829189 * inner);
}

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

fn write_u16_code_at(byte_offset: u32, code: u32) {
    let word_index = byte_offset / 4u;
    let shift = (byte_offset % 4u) * 8u;
    atomicOr(&out_words[word_index], (code & 0xFFFFu) << shift);
}

fn write_u16_pair_at(byte_offset: u32, lo: u32, hi: u32) {
    let pair = (lo & 0xFFu) | ((hi & 0xFFu) << 8u);
    write_u16_code_at(byte_offset, pair);
}

fn chroma_weights() -> vec3<f32> {
    let offset = clamp(params.row2.x, -0.5, 0.0);
    let prev = -0.5 * offset;
    let center = 0.5;
    let right = 0.5 + 0.5 * offset;
    return vec3<f32>(prev, center, right);
}

// Left-sited chroma from the core 2x2 block plus the left halo column (clamped at edge).
fn chroma_of_block(
    bx: u32,
    by: u32,
    c00: vec3<f32>,
    c10: vec3<f32>,
    c01: vec3<f32>,
    c11: vec3<f32>,
) -> vec2<f32> {
    let w = chroma_weights();
    let width = i32(params.row0.x);
    let x0 = i32(bx * 2u);
    let y0 = i32(by * 2u);
    let prev_x = max(x0 - 1, 0);
    var cb = w.y * (c00.y + c01.y) + w.z * (c10.y + c11.y);
    var cr = w.y * (c00.z + c01.z) + w.z * (c10.z + c11.z);
    if (w.x > 0.0) {
        let halo_top =
            ycbcr_of(load_linear_clamped(vec2<i32>(clamp(prev_x, 0, width - 1), y0)));
        let halo_bottom =
            ycbcr_of(load_linear_clamped(vec2<i32>(clamp(prev_x, 0, width - 1), y0 + 1)));
        cb += w.x * (halo_top.y + halo_bottom.y);
        cr += w.x * (halo_top.z + halo_bottom.z);
    }
    return vec2<f32>(0.5 * cb, 0.5 * cr);
}

@compute @workgroup_size(8, 8)
fn cs_nv12(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = params.row0.x;
    let height = params.row0.y;
    let chroma_w = width / 2u;
    let chroma_h = height / 2u;
    let bx = gid.x;
    let by = gid.y;
    if (bx >= chroma_w || by >= chroma_h) {
        return;
    }
    let x0 = i32(bx * 2u);
    let y0 = i32(by * 2u);
    let c00 = ycbcr_of(load_linear_clamped(vec2<i32>(x0, y0)));
    let c10 = ycbcr_of(load_linear_clamped(vec2<i32>(x0 + 1, y0)));
    let c01 = ycbcr_of(load_linear_clamped(vec2<i32>(x0, y0 + 1)));
    let c11 = ycbcr_of(load_linear_clamped(vec2<i32>(x0 + 1, y0 + 1)));

    let ux0 = bx * 2u;
    let uy0 = by * 2u;
    let y00 = quantize_luma(c00.x, dither_offset(vec2<u32>(ux0, uy0)));
    let y10 = quantize_luma(c10.x, dither_offset(vec2<u32>(ux0 + 1u, uy0)));
    let y01 = quantize_luma(c01.x, dither_offset(vec2<u32>(ux0, uy0 + 1u)));
    let y11 = quantize_luma(c11.x, dither_offset(vec2<u32>(ux0 + 1u, uy0 + 1u)));

    let chroma = chroma_of_block(bx, by, c00, c10, c01, c11);
    let u_code = quantize_chroma(chroma.x, dither_offset(vec2<u32>(bx, by)));
    let v_code = quantize_chroma(chroma.y, dither_offset(vec2<u32>(bx + 17u, by + 31u)));

    let y_row0 = uy0 * width + ux0;
    let y_row1 = (uy0 + 1u) * width + ux0;
    write_u16_pair_at(y_row0, y00, y10);
    write_u16_pair_at(y_row1, y01, y11);
    let uv_offset = width * height + by * width + 2u * bx;
    write_u16_pair_at(uv_offset, u_code, v_code);
}

@compute @workgroup_size(8, 8)
fn cs_yuv420p10(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = params.row0.x;
    let height = params.row0.y;
    let chroma_w = width / 2u;
    let chroma_h = height / 2u;
    let bx = gid.x;
    let by = gid.y;
    if (bx >= chroma_w || by >= chroma_h) {
        return;
    }
    let x0 = i32(bx * 2u);
    let y0 = i32(by * 2u);
    let c00 = ycbcr_of(load_linear_clamped(vec2<i32>(x0, y0)));
    let c10 = ycbcr_of(load_linear_clamped(vec2<i32>(x0 + 1, y0)));
    let c01 = ycbcr_of(load_linear_clamped(vec2<i32>(x0, y0 + 1)));
    let c11 = ycbcr_of(load_linear_clamped(vec2<i32>(x0 + 1, y0 + 1)));

    let ux0 = bx * 2u;
    let uy0 = by * 2u;
    let y00 = quantize_luma(c00.x, dither_offset(vec2<u32>(ux0, uy0)));
    let y10 = quantize_luma(c10.x, dither_offset(vec2<u32>(ux0 + 1u, uy0)));
    let y01 = quantize_luma(c01.x, dither_offset(vec2<u32>(ux0, uy0 + 1u)));
    let y11 = quantize_luma(c11.x, dither_offset(vec2<u32>(ux0 + 1u, uy0 + 1u)));

    let chroma = chroma_of_block(bx, by, c00, c10, c01, c11);
    let u_code = quantize_chroma(chroma.x, dither_offset(vec2<u32>(bx, by)));
    let v_code = quantize_chroma(chroma.y, dither_offset(vec2<u32>(bx + 17u, by + 31u)));

    let pixels = width * height;
    let y_row0_word = by * width + bx;
    let y_row1_word = by * width + width / 2u + bx;
    atomicOr(&out_words[y_row0_word], y00 | (y10 << 16u));
    atomicOr(&out_words[y_row1_word], y01 | (y11 << 16u));

    let u_base_bytes = 2u * pixels;
    let v_base_bytes = u_base_bytes + pixels / 2u;
    let chroma_sample_offset = by * width + 2u * bx;
    write_u16_code_at(u_base_bytes + chroma_sample_offset, u_code);
    write_u16_code_at(v_base_bytes + chroma_sample_offset, v_code);
}
