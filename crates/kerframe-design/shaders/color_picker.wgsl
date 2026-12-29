struct PickerVertex {
    @builtin(position) position: vec4f,
    @location(0) p: vec2f,
    @interpolate(flat)
    @location(1) color: vec4f,
    @interpolate(flat)
    @location(2) original: vec4f,
    @interpolate(flat)
    @location(3) geom: vec4f,
    @interpolate(flat)
    @location(4) hsva: vec4f,
    @interpolate(flat)
    @location(5) checker_a: vec4f,
    @interpolate(flat)
    @location(6) checker_b: vec4f,
    @interpolate(flat)
    @location(7) ink_light: vec4f,
    @interpolate(flat)
    @location(8) ink_dark: vec4f,
    @interpolate(flat)
    @location(9) border: vec4f,
    @interpolate(flat)
    @location(10) params: vec4f,
}

@vertex
fn vs_main(
    @builtin(vertex_index) index: u32,
    @location(0) color: vec4f,
    @location(1) original: vec4f,
    @location(2) geom: vec4f,
    @location(3) hsva: vec4f,
    @location(4) checker_a: vec4f,
    @location(5) checker_b: vec4f,
    @location(6) ink_light: vec4f,
    @location(7) ink_dark: vec4f,
    @location(8) border: vec4f,
    @location(9) params: vec4f,
) -> PickerVertex {
    let corner = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0))[index];
    let size = geom.xy;
    let p = vec2f((corner.x * 0.5 + 0.5) * size.x, (0.5 - corner.y * 0.5) * size.y);
    return PickerVertex(
            vec4f(corner, 0.0, 1.0),
            p,
            color,
            original,
            geom,
            hsva,
            checker_a,
            checker_b,
            ink_light,
            ink_dark,
            border,
            params,
        );
}

fn srgb_to_linear(color: vec3f) -> vec3f {
    let c = clamp(color, vec3f(0.0), vec3f(1.0));
    let low = c / 12.92;
    let high = pow(max((c + vec3f(0.055)) / 1.055, vec3f(0.0)), vec3f(2.4));
    return select(high, low, c <= vec3f(0.04045));
}

fn work_color(color: vec3f, linear_target: bool) -> vec3f {
    if linear_target {
        return srgb_to_linear(color);
    }
    return clamp(color, vec3f(0.0), vec3f(1.0));
}

fn work_color4(color: vec4f, linear_target: bool) -> vec4f {
    return vec4f(work_color(color.rgb, linear_target), color.a);
}

fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> vec3f {
    let h = fract(hue / 360.0) * 6.0;
    let s = clamp(saturation, 0.0, 1.0);
    let v = clamp(value, 0.0, 1.0);
    let k = clamp(abs((vec3f(h) + vec3f(0.0, 4.0, 2.0)) % 6.0 - 3.0) - 1.0, vec3f(0.0), vec3f(1.0));
    return v * mix(vec3f(1.0), k, s);
}

fn interleaved_gradient_noise(p: vec2f) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2f(0.06711056, 0.00583715))));
}

fn rounded_sdf(p: vec2f, size: vec2f, radius: f32) -> f32 {
    let half = max(size, vec2f(1.0)) * 0.5;
    let r = clamp(radius, 0.0, min(half.x, half.y));
    let q = abs(p - half) - half + vec2f(r);
    return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn rounded_mask(p: vec2f, size: vec2f, radius: f32, aa: f32) -> f32 {
    let d = rounded_sdf(p, size, radius);
    return 1.0 - smoothstep(-aa, aa, d);
}

fn filled_circle(center: vec2f, p: vec2f, radius: f32, aa: f32) -> f32 {
    let d = length(p - center) - max(radius, 0.0);
    return 1.0 - smoothstep(-aa, aa, d);
}

fn stroke_ring(center: vec2f, p: vec2f, radius: f32, half_width: f32, aa: f32) -> f32 {
    let d = abs(length(p - center) - max(radius, 0.0)) - max(half_width, 0.0);
    return 1.0 - smoothstep(-aa, aa, d);
}

fn checker(p: vec2f, cell: f32, a: vec4f, b: vec4f) -> vec3f {
    let c = floor(p / max(cell, 1.0));
    let parity = (c.x + c.y) % 2.0;
    return select(b.rgb, a.rgb, parity < 0.5);
}

fn apply_handle_ring(
    base: vec3f,
    center: vec2f,
    p: vec2f,
    radius: f32,
    scale: f32,
    aa: f32,
    light: vec4f,
    dark: vec4f,
) -> vec3f {
    let outer = filled_circle(center, p, radius, aa);
    let dark_radius = max(radius - 1.1 * scale, 0.0);
    let dark_inner = filled_circle(center, p, dark_radius, aa);
    let white_width = max(1.35 * scale, aa * 2.0);
    let white_inner = filled_circle(center, p, max(dark_radius - white_width, 0.0), aa);
    let dark_mask = clamp(outer - dark_inner, 0.0, 1.0) * dark.a;
    var out = mix(base, dark.rgb, dark_mask);
    let white_mask = clamp(dark_inner - white_inner, 0.0, 1.0) * light.a;
    out = mix(out, light.rgb, white_mask);
    return out;
}

fn finish(rgb_work: vec3f, alpha: f32) -> vec4f {
    let a = clamp(alpha, 0.0, 1.0);
    return vec4f(clamp(rgb_work, vec3f(0.0), vec3f(1.0)) * a, a);
}

fn shade(v: PickerVertex, frag: vec2f, linear_target: bool) -> vec4f {
    let size = max(v.geom.xy, vec2f(1.0));
    let p = v.p;
    let mode = i32(v.geom.w + 0.5);
    let radius = v.geom.z;
    let scale = v.params.x;
    let split = v.params.y > 0.5;
    let border_width = v.params.z;
    let aa = max(max(fwidth(p.x), fwidth(p.y)) * 0.5, 0.0001);
    let ink_light = work_color4(v.ink_light, linear_target);
    let ink_dark = work_color4(v.ink_dark, linear_target);

    if mode == 0 {
        // Saturation (x) / value (y) square, hue supplied by hsva.x.
        let mask = rounded_mask(p, size, radius, aa);
        let s = clamp(p.x / size.x, 0.0, 1.0);
        let val = 1.0 - clamp(p.y / size.y, 0.0, 1.0);
        let dither = (interleaved_gradient_noise(frag) - 0.5) / 255.0;
        let rgb = clamp(hsv_to_rgb(v.hsva.x, s, val) + vec3f(dither), vec3f(0.0), vec3f(1.0));
        var out_rgb = work_color(rgb, linear_target);
        let marker_r = 6.0 * scale;
        let center = vec2f(v.hsva.y * size.x, (1.0 - v.hsva.z) * size.y);
        let dark = stroke_ring(center, p, marker_r, 1.5 * scale, aa) * ink_dark.a;
        let light = stroke_ring(center, p, marker_r, 0.75 * scale, aa) * ink_light.a;
        out_rgb = mix(out_rgb, ink_dark.rgb, dark);
        out_rgb = mix(out_rgb, ink_light.rgb, light);
        return finish(out_rgb, mask);
    }

    if mode == 1 {
        // Hue capsule; the handle center tracks the same padded span as the Rust hit-test.
        let mask = rounded_mask(p, size, radius, aa);
        let pad = size.y * 0.5;
        let span = max(size.x - 2.0 * pad, 1.0);
        let u = clamp((p.x - pad) / span, 0.0, 1.0);
        let rgb = work_color(hsv_to_rgb(u * 360.0, 1.0, 1.0), linear_target);
        let handle_r = max(pad - 1.5 * scale, 1.0);
        let center = vec2f(pad + clamp(v.hsva.x / 360.0, 0.0, 1.0) * span, size.y * 0.5);
        let out_rgb = apply_handle_ring(rgb, center, p, handle_r, scale, aa, ink_light, ink_dark);
        return finish(out_rgb, mask);
    }

    if mode == 2 {
        // Alpha capsule: checkerboard under a color-to-transparent gradient.
        let mask = rounded_mask(p, size, radius, aa);
        let check = work_color(checker(p, 4.0 * scale, v.checker_a, v.checker_b), linear_target);
        let pad = size.y * 0.5;
        let span = max(size.x - 2.0 * pad, 1.0);
        let u = clamp((p.x - pad) / span, 0.0, 1.0);
        let rgb = mix(check, work_color(v.color.rgb, linear_target), u);
        let handle_r = max(pad - 1.5 * scale, 1.0);
        let center = vec2f(pad + clamp(v.hsva.w, 0.0, 1.0) * span, size.y * 0.5);
        let out_rgb = apply_handle_ring(rgb, center, p, handle_r, scale, aa, ink_light, ink_dark);
        return finish(out_rgb, mask);
    }

    // Swatch: checkerboard, optional original/current split, and a token border.
    let mask = rounded_mask(p, size, radius, aa);
    let check = work_color(checker(p, 4.0 * scale, v.checker_a, v.checker_b), linear_target);
    let curr = mix(check, work_color(v.color.rgb, linear_target), v.color.a);
    var out_rgb = curr;
    if split {
        let orig = mix(check, work_color(v.original.rgb, linear_target), v.original.a);
        let side = smoothstep(size.x * 0.5 - aa, size.x * 0.5 + aa, p.x);
        out_rgb = mix(orig, curr, side);
    }
    if border_width > 0.0 && v.border.a > 0.0 {
        let inner_size = max(size - vec2f(2.0 * border_width), vec2f(0.0));
        let has_inner = inner_size.x > 0.0 && inner_size.y > 0.0;
        let inner = select(
                0.0,
                rounded_mask(
                    p - vec2f(border_width),
                    max(inner_size, vec2f(1.0)),
                    max(radius - border_width, 0.0),
                    aa,
                ),
                has_inner,
            );
        let border_work = work_color(v.border.rgb, linear_target);
        out_rgb = mix(out_rgb, border_work, (1.0 - inner) * v.border.a);
    }
    return finish(out_rgb, mask);
}

@fragment
fn fs_main(v: PickerVertex) -> @location(0) vec4f {
    return shade(v, v.position.xy, true);
}

@fragment
fn fs_main_unorm(v: PickerVertex) -> @location(0) vec4f {
    return shade(v, v.position.xy, false);
}
