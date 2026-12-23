// Player on-canvas overlay: analytic SDF primitives with pixel anti-aliasing (no MSAA).
// Instance buffer holds 64-byte records (geometry, shape, fill, border). The vertex stage
// expands each instance to a tight screen-space AABB; the fragment stage evaluates analytic
// segment/rounded-box/circle SDFs in physical pixels for 1px smoothstep AA.
//
// Instance shape.w encodes the primitive kind:
//   >= 0.0 : Segment (dash period in pixels; 0 = solid)
//   -1.0   : Filled rounded rectangle (geometry = center.xy, half_size.xy; shape = angle_rad,
//            corner_radius_px, border_px, -1)
//   -2.0   : Circle (geometry = center.xy, radius, 0, 0; shape = 0, 0, border_px, -2)
// Fill/border colors are linear-premultiplied RGBA uploaded by the CPU from ThemeTokens.
// On sRGB targets the linear premultiplied color goes straight to hardware blending; on UNORM
// targets RGB receives the safe sRGB OETF (alpha stays linear).

override SRGB_TARGET: bool = false;

struct ViewportUniform {
    // logical widget width, logical widget height, device scale factor, 0
    row0: vec4<f32>,
};

struct OverlayInstance {
    geometry: vec4<f32>,
    shape: vec4<f32>,
    fill: vec4<f32>,
    border: vec4<f32>,
};

@group(0) @binding(0) var<uniform> viewport: ViewportUniform;
@group(0) @binding(1) var<storage, read> instances: array<OverlayInstance>;

struct VsOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) @interpolate(flat) instance_index: u32,
};

fn shape_kind(shape_w: f32) -> u32 {
    if (shape_w < -1.5) {
        return 2u;
    }
    if (shape_w < -0.5) {
        return 1u;
    }
    return 0u;
}

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> VsOutput {
    let inst = instances[instance_index];
    let kind = shape_kind(inst.shape.w);
    let scale = max(viewport.row0.z, 0.01);
    let margin = 2.0 / scale;
    let corner = vec2<f32>(
        select(0.0, 1.0, (vertex_index & 1u) == 1u),
        select(0.0, 1.0, (vertex_index & 2u) == 2u),
    );
    var min_p: vec2<f32>;
    var max_p: vec2<f32>;
    if (kind == 0u) {
        let p0 = inst.geometry.xy;
        let p1 = inst.geometry.zw;
        let half_thick = inst.shape.x * 0.5;
        min_p = min(p0, p1) - vec2<f32>(half_thick + margin, half_thick + margin);
        max_p = max(p0, p1) + vec2<f32>(half_thick + margin, half_thick + margin);
    } else if (kind == 1u) {
        let center = inst.geometry.xy;
        let half = inst.geometry.zw;
        let angle = inst.shape.x;
        let c = abs(cos(angle));
        let s = abs(sin(angle));
        let extent = vec2<f32>(
            c * half.x + s * half.y,
            s * half.x + c * half.y,
        );
        min_p = center - extent - vec2<f32>(margin, margin);
        max_p = center + extent + vec2<f32>(margin, margin);
    } else {
        let center = inst.geometry.xy;
        let radius = inst.geometry.z + margin;
        min_p = center - vec2<f32>(radius, radius);
        max_p = center + vec2<f32>(radius, radius);
    }
    let local = mix(min_p, max_p, corner);
    let size = max(viewport.row0.xy, vec2<f32>(1.0, 1.0));
    let clip = vec2<f32>(
        local.x / size.x * 2.0 - 1.0,
        1.0 - local.y / size.y * 2.0,
    );
    var out: VsOutput;
    out.position = vec4<f32>(clip, 0.0, 1.0);
    out.local = local;
    out.instance_index = instance_index;
    return out;
}

fn shade_shape(
    dist_px: f32,
    border_px: f32,
    fill: vec4<f32>,
    border: vec4<f32>,
) -> vec4<f32> {
    let outer = 1.0 - smoothstep(-0.5, 0.5, dist_px);
    if (border_px <= 0.0) {
        return fill * outer;
    }
    let inner = 1.0 - smoothstep(-0.5, 0.5, dist_px + border_px);
    let border_cov = max(outer - inner, 0.0);
    return fill * inner + border * border_cov;
}

fn srgb_oetf(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = 12.92 * x;
    let high = fma(
        exp2(log2(max(x, vec3<f32>(0.0031308))) * vec3<f32>(1.0 / 2.4)),
        vec3<f32>(1.055),
        vec3<f32>(-0.055),
    );
    return select(high, low, x <= vec3<f32>(0.0031308));
}

@fragment
fn fs_main(in: VsOutput) -> @location(0) vec4<f32> {
    let inst = instances[in.instance_index];
    let kind = shape_kind(inst.shape.w);
    let scale = max(viewport.row0.z, 0.01);
    let p = in.local * scale;
    var color: vec4<f32>;
    if (kind == 0u) {
        let p0 = inst.geometry.xy * scale;
        let p1 = inst.geometry.zw * scale;
        let ab = p1 - p0;
        let len_sq = max(dot(ab, ab), 1.0e-6);
        let len = sqrt(len_sq);
        let dir = ab / len;
        let t = clamp(dot(p - p0, ab) / len_sq, 0.0, 1.0);
        let closest = p0 + ab * t;
        let thickness = max(inst.shape.x * scale, 0.25);
        let dash = inst.shape.w;
        var dist: f32;
        if (dash > 0.0) {
            let period = max(dash * scale, 1.0);
            let along = dot(p - p0, dir);
            let within = along - floor(along / period) * period;
            let half_dash = period * 0.5;
            let dx = select(
                min(within - half_dash, period - within),
                0.0,
                within <= half_dash,
            );
            let perp = abs(dot(p - p0, vec2<f32>(-dir.y, dir.x)));
            let dash_dist = length(vec2<f32>(dx, perp));
            let end_dist = length(p - closest);
            // Intersect the periodic dash mask with the finite segment: both SDFs use the same
            // capsule half-thickness, so max() keeps dash gaps empty past segment ends.
            dist = max(dash_dist, end_dist);
        } else {
            dist = length(p - closest);
        }
        let cov = 1.0 - smoothstep(thickness * 0.5 - 0.5, thickness * 0.5 + 0.5, dist);
        color = inst.fill * cov;
    } else if (kind == 1u) {
        let center = inst.geometry.xy * scale;
        let half = max(inst.geometry.zw * scale, vec2<f32>(0.0, 0.0));
        let angle = inst.shape.x;
        let cs = cos(angle);
        let sn = sin(angle);
        let rel = p - center;
        let local = vec2<f32>(cs * rel.x + sn * rel.y, -sn * rel.x + cs * rel.y);
        let radius = clamp(inst.shape.y * scale, 0.0, min(half.x, half.y));
        let d = abs(local) - (half - vec2<f32>(radius, radius));
        let dist = length(max(d, vec2<f32>(0.0, 0.0))) + min(max(d.x, d.y), 0.0) - radius;
        color = shade_shape(dist, inst.shape.z * scale, inst.fill, inst.border);
    } else {
        let center = inst.geometry.xy * scale;
        let radius = max(inst.geometry.z * scale, 0.0);
        let dist = length(p - center) - radius;
        color = shade_shape(dist, inst.shape.z * scale, inst.fill, inst.border);
    }
    let alpha = clamp(color.a, 0.0, 1.0);
    if (SRGB_TARGET) {
        return vec4<f32>(color.rgb, alpha);
    }
    if (alpha <= 1.0e-5) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    // color.rgb is linear premultiplied; encode straight colour then re-premultiply so
    // translucent fills and AA edges keep their alpha instead of brightening on UNORM targets.
    let straight = color.rgb / alpha;
    return vec4<f32>(srgb_oetf(straight) * alpha, alpha);
}
