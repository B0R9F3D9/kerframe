struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) point: vec2f,
    @location(1) ink: vec4f,
    @location(2) track: vec4f,
    @location(3) progress: f32,
}

@vertex
fn vs(
    @builtin(vertex_index) i: u32,
    @location(0) ink: vec4f,
    @location(1) track: vec4f,
    @location(2) progress: f32,
) -> Vertex {
    let v = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3))[i];
    return Vertex(vec4f(v, 0, 1), v * 12., ink, track, progress);
}

@fragment
fn fs(v: Vertex) -> @location(0) vec4f {
    let radius = 9.25;
    let tau = 6.28318530718;
    let distance = abs(length(v.point) - radius);
    let aa = max(max(fwidth(v.point.x), fwidth(v.point.y)), 0.001) * 0.5;
    let stroke = max(0.75, aa);
    let p = clamp(v.progress, 0., 1.);
    let fade = smoothstep(0., 0.02, p);
    let rail = (1. - smoothstep(stroke - aa, stroke + aa, distance)) * v.track.a * fade;
    var arc = 0.;
    if p > 0. {
        let raw = atan2(v.point.x, v.point.y);
        let angle = select(raw + tau, raw, raw >= 0.);
        let start = (1. - p) * tau;
        let cap = min(
                length(v.point - vec2f(0., radius)),
                length(v.point - radius * vec2f(sin(start), cos(start))),
            );
        let d = select(cap, distance, angle >= start);
        arc = (1. - smoothstep(stroke - aa, stroke + aa, d)) * v.ink.a * fade;
    }
    let behind = rail * (1. - arc);
    return vec4f(v.ink.rgb * arc + v.track.rgb * behind, arc + behind);
}
