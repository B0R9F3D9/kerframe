// Oriented quads bound rasterization to each primitive plus its AA margin.
// Local physical pixels keep the linear coverage ramp one pixel wide at any UI scale.
// shape.w encodes a segment's logical dash period (0 = solid), -1 for a rounded
// rectangle or -2 for a circle. Both colors are linear premultiplied RGBA.

override SRGB_TARGET: bool = false;

struct ViewportUniform {
    // logical widget width, logical widget height, device scale factor, 0
    row0: vec4<f32>,
}

struct OverlayInstance {
    geometry: vec4<f32>,
    shape: vec4<f32>,
    fill: vec4<f32>,
    border: vec4<f32>,
}

@group(0) @binding(0)
var<uniform> viewport: ViewportUniform;
@group(0) @binding(1)
var<storage, read> instances: array<OverlayInstance>;

struct VsOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) local_px: vec2<f32>,
    // Rounded-box core half-extents, rounding radius and inset border width.
    @interpolate(flat)
    @location(1) sdf_params: vec4<f32>,
    @interpolate(flat)
    @location(2) dash_params: vec2<f32>,
    @interpolate(flat)
    @location(3) fill: vec4<f32>,
    @interpolate(flat)
    @location(4) border: vec4<f32>,
}

fn culled_vertex() -> VsOutput {
    var out: VsOutput;
    out.position = vec4<f32>(2.0, 2.0, 0.0, 1.0);
    return out;
}

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> VsOutput {
    let inst = instances[instance_index];
    let shape_w = inst.shape.w;
    let scale = max(viewport.row0.z, 0.01);
    var center_px: vec2<f32>;
    var dir = vec2<f32>(1.0, 0.0);
    var box_half_px: vec2<f32>;
    var sdf_params: vec4<f32>;
    var dash_params = vec2<f32>(0.0);

    if shape_w < -0.5 {
        let border_px = max(inst.shape.z * scale, 0.0);
        if inst.fill.a <= 1.0e-5 && (border_px <= 0.0 || inst.border.a <= 1.0e-5) {
            return culled_vertex();
        }
        center_px = inst.geometry.xy * scale;
        if shape_w < -1.5 {
            let radius = inst.geometry.z * scale;
            if radius <= 0.0 {
                return culled_vertex();
            }
            box_half_px = vec2<f32>(radius + 2.0);
            sdf_params = vec4<f32>(0.0, 0.0, radius, border_px);
        } else {
            let half = inst.geometry.zw * scale;
            if half.x <= 0.0 || half.y <= 0.0 {
                return culled_vertex();
            }
            let angle = inst.shape.x;
            dir = vec2<f32>(cos(angle), sin(angle));
            let radius = clamp(inst.shape.y * scale, 0.0, min(half.x, half.y));
            box_half_px = half + vec2<f32>(2.0);
            sdf_params = vec4<f32>(half - vec2<f32>(radius), radius, border_px);
        }
    } else {
        if inst.fill.a <= 1.0e-5 {
            return culled_vertex();
        }
        let p0 = inst.geometry.xy * scale;
        let p1 = inst.geometry.zw * scale;
        let ab = p1 - p0;
        let len_sq = dot(ab, ab);
        let is_dashed = shape_w > 0.0;
        var half_len = 0.0;
        if len_sq > 1.0e-6 {
            let inv_len = inverseSqrt(len_sq);
            dir = ab * inv_len;
            half_len = 0.5 * (len_sq * inv_len);
        } else if is_dashed {
            return culled_vertex();
        }
        let half_thick = max(inst.shape.x * scale, 0.25) * 0.5;
        center_px = (p0 + p1) * 0.5;
        let x_pad = select(half_thick, 0.0, is_dashed);
        box_half_px = vec2<f32>(half_len + x_pad + 2.0, half_thick + 2.0);
        sdf_params = vec4<f32>(half_len, 0.0, half_thick, 0.0);
        if is_dashed {
            let period = max(shape_w * scale, 1.0);
            dash_params = vec2<f32>(period, 1.0 / period);
        }
    }

    let corner = vec2<f32>(
            select(-1.0, 1.0, (vertex_index & 1u) == 1u),
            select(-1.0, 1.0, (vertex_index & 2u) == 2u),
        );
    let local_px = corner * box_half_px;
    let perp = vec2<f32>(-dir.y, dir.x);
    let world_px = center_px + dir * local_px.x + perp * local_px.y;
    let size_px = max(viewport.row0.xy, vec2<f32>(1.0)) * scale;
    var out: VsOutput;
    out.position = vec4<f32>(
            world_px.x / size_px.x * 2.0 - 1.0,
            1.0 - world_px.y / size_px.y * 2.0,
            0.0,
            1.0,
        );
    out.local_px = local_px;
    out.sdf_params = sdf_params;
    out.dash_params = dash_params;
    out.fill = inst.fill;
    out.border = inst.border;
    return out;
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
    let d = abs(in.local_px) - in.sdf_params.xy;
    var dist = length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0) - in.sdf_params.z;
    if in.dash_params.x > 0.0 {
        let along = in.local_px.x + in.sdf_params.x;
        let u = (abs(fract(along * in.dash_params.y + 0.25) - 0.5) - 0.25) * in.dash_params.x;
        // Intersect the periodic half-duty mask with the finite interval for flat end caps.
        dist = max(dist, max(u, d.x));
    }

    let outer = clamp(0.5 - dist, 0.0, 1.0);
    let border_px = in.sdf_params.w;
    var color: vec4<f32>;
    if border_px <= 0.0 {
        color = in.fill * outer;
    } else {
        let inner = clamp(0.5 - (dist + border_px), 0.0, 1.0);
        color = in.fill * inner + in.border * (outer - inner);
    }

    let alpha = clamp(color.a, 0.0, 1.0);
    if SRGB_TARGET {
        return vec4<f32>(color.rgb, alpha);
    }
    if alpha <= 1.0e-5 {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    // color.rgb is linear premultiplied; encode straight colour then re-premultiply so
    // translucent fills and AA edges keep their alpha instead of brightening on UNORM targets.
    let straight = color.rgb / alpha;
    return vec4<f32>(srgb_oetf(straight) * alpha, alpha);
}
