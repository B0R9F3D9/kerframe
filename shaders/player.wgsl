// Player preview shader: samples the shared Rgba8UnormSrgb preview slot texture.
// The slot stores hardware sRGB-encoded premultiplied linear color, so textureSample returns
// linear premultiplied color and hardware filtering interpolates in linear premultiplied space.
// `fs_main` targets sRGB swapchains (hardware OETF on store); `fs_main_encode` targets
// non-sRGB render targets and applies the sRGB OETF once explicitly.

struct VsOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) background: vec4<f32>,
};

@vertex
fn vs_main(
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) background: vec4<f32>,
) -> VsOutput {
    var out: VsOutput;
    out.position = vec4<f32>(position, 0.0, 1.0);
    out.uv = uv;
    out.background = vec4<f32>(background.rgb * background.a, background.a);
    return out;
}

@group(0) @binding(0) var frame_texture: texture_2d<f32>;
@group(0) @binding(1) var frame_sampler: sampler;

@fragment
fn fs_main(in: VsOutput) -> @location(0) vec4<f32> {
    return textureSample(frame_texture, frame_sampler, in.uv);
}

@fragment
fn fs_main_encode(in: VsOutput) -> @location(0) vec4<f32> {
    let sample = textureSample(frame_texture, frame_sampler, in.uv);
    // UNORM blending would add the background after the transfer curve.
    let composite = sample + in.background * (1.0 - sample.a);
    let c = clamp(composite.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = 12.92 * c;
    let high = fma(
        exp2(log2(max(c, vec3<f32>(0.0031308))) * vec3<f32>(1.0 / 2.4)),
        vec3<f32>(1.055),
        vec3<f32>(-0.055),
    );
    return vec4<f32>(select(high, low, c <= vec3<f32>(0.0031308)), composite.a);
}
