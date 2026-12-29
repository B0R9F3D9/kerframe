// Input Convert Pass (RGBA8 family): straight-alpha sRGB bytes -> linear premultiplied Rgba16Float.
//
// The CPU uploads the decoded bytes into an `Rgba8Unorm` texture without any hardware color
// conversion. This shader swizzles the physical channel order via the compile-time
// `override CHANNEL_ORDER` (0 = RGBA, 1 = BGRA, 2 = ARGB, 3 = ABGR; one pipeline per order),
// applies the exact sRGB EOTF vectorized to RGB only (alpha is linear coverage), then
// premultiplies `rgb *= a` exactly once. No double premultiplication occurs because the input
// is straight. This matches the unified SDR display-referred sRGB pipeline used by YUV8,
// P010 and Gray inputs (sRGB EOTF input -> linear compositing -> sRGB OETF output).
//
// Opaque RGBA/BGRA frames (all alpha bytes == 0xFF) bypass this pass entirely: the CPU uploads
// the plane directly into an sRGB texture (`Rgba8UnormSrgb` / `Bgra8UnormSrgb`) so the texture
// unit performs the sRGB decode and premultiplication is an identity. This shader remains the
// path for ARGB/ABGR swizzles and for RGBA/BGRA frames with any non-opaque alpha byte.
//
// Channel order is supplied solely through the PipelineCompilationOptions constant
// `CHANNEL_ORDER`; no uniform buffer is bound or uploaded for this pass.

override CHANNEL_ORDER: u32 = 0;

@group(0) @binding(0) var tex: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32((i << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(i & 2u) * 2.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

// Vectorized exact sRGB EOTF (display-referred -> linear light); no scalar branching.
fn srgb_eotf(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = c / 12.92;
    let high = pow(max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-7)), vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(tex));
    let p = clamp(vec2<i32>(position.xy), vec2<i32>(0), dims - vec2<i32>(1));
    let raw = textureLoad(tex, p, 0);
    var channels = raw;
    if (CHANNEL_ORDER == 1u) {
        // Memory order B, G, R, A -> R = z, G = y, B = x, A = w.
        channels = vec4<f32>(raw.z, raw.y, raw.x, raw.w);
    } else if (CHANNEL_ORDER == 2u) {
        // Memory order A, R, G, B -> R = y, G = z, B = w, A = x.
        channels = vec4<f32>(raw.y, raw.z, raw.w, raw.x);
    } else if (CHANNEL_ORDER == 3u) {
        // Memory order A, B, G, R -> R = w, G = z, B = y, A = x.
        channels = vec4<f32>(raw.w, raw.z, raw.y, raw.x);
    }
    let linear = srgb_eotf(vec3<f32>(channels.r, channels.g, channels.b));
    let a = clamp(channels.a, 0.0, 1.0);
    return vec4<f32>(linear * a, a);
}
