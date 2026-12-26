override SRGB_TARGET: bool = false;
override RECTIFIED: bool = false;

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
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
) -> VsOutput {
    let corner = CORNERS[vertex_index];
    let x = rect.x + (rect.z - rect.x) * corner.x;
    let top = select(rect.y, max(rect.y, rect.w), RECTIFIED);
    let bottom = select(rect.w, min(rect.y, rect.w), RECTIFIED);
    let y = top + (bottom - top) * corner.y;
    var out: VsOutput;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    out.color = color;
    if (SRGB_TARGET) {
        let c = clamp(color.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        let low = c / 12.92;
        let high = exp2(log2((max(c, vec3<f32>(0.04045)) + 0.055) / 1.055) * 2.4);
        out.color = vec4<f32>(select(high, low, c <= vec3<f32>(0.04045)), color.a);
    }
    return out;
}

@fragment
fn fs_main(in: VsOutput) -> @location(0) vec4<f32> {
    return vec4<f32>(in.color.rgb * in.color.a, in.color.a);
}
