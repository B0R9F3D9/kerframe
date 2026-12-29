struct Vertex {
    @builtin(position) pos: vec4f,
    @location(0) color: vec4f,
    @location(1) uv: vec2f,
    @interpolate(flat)
    @location(2) bar: vec4f,
}

@vertex
fn vs(@builtin(vertex_index) v: u32, @location(0) color: vec4f, @location(1) bar: vec4f) -> Vertex {
    let point = array(vec2f(0, 0), vec2f(2, 0), vec2f(0, 2))[v];
    let uv = vec2f(mix(bar.x, bar.y, point.x), point.y);

    return Vertex(vec4f(uv * 2. - 1., 0., 1.), color, uv, bar);
}

@fragment
fn fs(i: Vertex) -> @location(0) vec4f {
    let pixel = fwidth(i.uv.y);

    if i.bar.w < 0. {
        if i.uv.x > i.bar.y || i.uv.y < 1. - 2. * pixel {
            discard;
        }
        return vec4f(i.color.rgb, 1.) * i.color.a;
    }

    let mid = (i.bar.z + i.bar.w) * 0.5;

    let radius = select((i.bar.w - i.bar.z) * 0.5, pixel * 0.75, i.bar.x == 0. && i.bar.y == 1.);
    let distance = abs(i.uv.y - mid) - radius;
    let coverage = clamp(0.5 - distance / pixel, 0., 1.);
    if i.uv.x > i.bar.y || radius <= 0. {
        discard;
    }

    return vec4f(i.color.rgb, 1.) * (i.color.a * coverage);
}
