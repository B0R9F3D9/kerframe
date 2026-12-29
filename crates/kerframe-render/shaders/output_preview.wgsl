// Preview output pass: linear premultiplied Rgba16Float -> Rgba8UnormSrgb.
// The fragment returns linear premultiplied RGBA clamped to the SDR [0, 1] range: the render
// target applies the sRGB transfer in hardware and the player samples the sRGB view (inverse
// transfer before filtering), preserving additive RGB when alpha == 0 or rgb > alpha.

@group(0) @binding(0) var work_tex: texture_2d<f32>;

struct VsOutput {
    @builtin(position) position: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VsOutput {
    var out: VsOutput;
    let x = f32((vertex_index << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vertex_index & 2u) * 2.0 - 1.0;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    return out;
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let texel = textureLoad(work_tex, vec2<i32>(position.xy), 0);
    return clamp(texel, vec4<f32>(0.0), vec4<f32>(1.0));
}
