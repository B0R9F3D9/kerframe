// Mip-chain downsample pass: copies mip level N-1 into mip level N with a fullscreen triangle
// and a linear sampler (the GPU bilinearly averages the 2x2 source footprint at each destination
// texel center). The CPU binds a single-level view of mip N-1 as source and a single-level view
// of mip N as the render attachment for every level `1..mip_level_count`.
//
// Vertex positions are generated from the vertex index with bit operations (no constant array):
//   i = 0 -> (-1, -1), i = 1 -> (3, -1), i = 2 -> (-1, 3)
// covering the full viewport with a single oversized triangle.
//
// Bindings:
//   @binding(0): source texture view (mip N-1, single level)
//   @binding(1): filtering sampler

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    let x = f32((index << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(index & 2u) * 2.0 - 1.0;
    var out: VertexOutput;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    // Clip-space +y is the top of the render target (texture v = 0).
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Explicit level 0 of the source view (which is already the single mip N-1 slice).
    return textureSampleLevel(src_tex, src_sampler, in.uv, 0.0);
}
