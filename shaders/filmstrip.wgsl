const CORNERS = array<vec2<f32>, 6>(
    vec2<f32>(0.0, 0.0),
    vec2<f32>(1.0, 0.0),
    vec2<f32>(1.0, 1.0),
    vec2<f32>(0.0, 0.0),
    vec2<f32>(1.0, 1.0),
    vec2<f32>(0.0, 1.0),
);

struct VsOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @location(0) rect: vec4<f32>,
    @location(1) uv_rect: vec4<f32>,
) -> VsOutput {
    let corner = CORNERS[vertex_index];
    let x = rect.x + (rect.z - rect.x) * corner.x;
    let y = rect.y + (rect.w - rect.y) * corner.y;
    var out: VsOutput;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(
        mix(uv_rect.x, uv_rect.z, corner.x),
        mix(uv_rect.y, uv_rect.w, corner.y),
    );
    return out;
}

@group(0) @binding(0) var atlas_texture: texture_2d<f32>;
@group(0) @binding(1) var atlas_sampler: sampler;

@fragment
fn fs_main(in: VsOutput) -> @location(0) vec4<f32> {
    let sample = textureSample(atlas_texture, atlas_sampler, in.uv);
    return vec4<f32>(sample.rgb * sample.a, sample.a);
}

@fragment
fn fs_main_encode(in: VsOutput) -> @location(0) vec4<f32> {
    let sample = textureSample(atlas_texture, atlas_sampler, in.uv);
    let c = clamp(sample.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = 12.92 * c;
    let high = fma(
        exp2(log2(max(c, vec3<f32>(0.0031308))) * vec3<f32>(1.0 / 2.4)),
        vec3<f32>(1.055),
        vec3<f32>(-0.055),
    );
    let encoded = select(high, low, c <= vec3<f32>(0.0031308));
    return vec4<f32>(encoded * sample.a, sample.a);
}
