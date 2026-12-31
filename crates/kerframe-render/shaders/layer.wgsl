// Layer Uber-Shader: one draw call per layer into the linear Rgba16Float work texture.
//
// Geometry: the vertex stage expands a unit quad into clip space with the affine transform
// computed on the CPU. The quad is a 4-vertex triangle strip (`(0,0), (1,0), (0,1), (1,1)`).
// The CPU applies (in order): contain-fit logical layer bounds in logical canvas pixels, crop
// sub-rectangle, anchor pivot, uniform scale (about the anchor), clockwise rotation in degrees
// (canvas +y is down) and normalized position (canvas center = (0,0), +x right, +y down,
// unclamped). Geometry is always computed from the project canvas logical dimensions; the
// output-resolution mapping is applied by the viewport plus the `local_to_output_scale` uniform
// used for anti-aliasing and the geometric quad margin.
//
// Crop / texture sampling: the vertex stage passes `display_uv` (displayed crop orientation,
// before the display-rotation remap) to the fragment stage. Screen-space UV derivatives are
// computed from the unclamped `display_uv` before any branch/clamp, rotated into coded-texture
// space and passed to `textureSampleGrad`, so clamping at the crop edge cannot collapse the
// derivatives to zero and cause a mip-level jump. The fragment stage clamps `display_uv` to
// the visible crop rectangle inset by half a displayed-orientation texel so bilinear/mip
// filtering never bleeds pixels outside the crop across the layer edge. For 90/270-degree
// display rotations the displayed texture dimensions are swapped before computing the
// half-texel inset, then the clamped UV is remapped to the coded-orientation texture by
// `rotate_display_uv`.
//
// Anti-aliasing: the quad is expanded by ~2 output pixels beyond the cropped rectangle so the
// full SDF footprint rasterizes. The fragment SDF distance is converted from pre-scale local
// pixels to output pixels using the analytic SDF gradient combined with the screen-space
// derivatives of the interpolated local position (`dpdx`/`dpdy`); this is equivalent to
// `length(vec2(dpdx(dist_local), dpdy(dist_local)))` without 2x2 finite-difference artifacts at
// SDF corners, so the coverage transition stays ~1 output pixel wide under rotation and
// non-uniform scale/par. The border thickness uses the same local-to-output derivative scale.
//
// Border compositing: the border is composited *over* the layer source using premultiplied
// source-over (`border_over + source * (1 - border_over.a)`) and then multiplied by the outer
// coverage. A semi-transparent border therefore reveals the layer content underneath instead of
// punching a hole through the video, while an opaque border matches the previous ring coverage.
// `border_weight = clamp(border_px, 0, 1)` fades the border smoothly to zero as its width
// approaches zero.
//
// Opacity: `opacity` (row3.x) is clamped to `[0, 1]` before premultiplied output so overshooting
// animation curves (e.g. Bezier keyframes) cannot break premultiplied blending.
//
// Placeholder: placeholder layers use the compile-time `IS_PLACEHOLDER` pipeline variant to
// render deterministic 45-degree anti-aliased stripes tied to canvas height instead of sampling
// the dummy texture. No runtime per-layer branch is used around texture sampling/derivatives
// (WGSL uniformity), and canvas coordinates come from `@builtin(position).xy` (no extra
// interpolator). The stripe phase derivative is constant (`2 / period`), so no `fwidth()` is
// needed.
//
// Pipeline specialization (`override` constants; defaults compile the general variant):
//   FAST_PATH        true only when radius == 0, border_width == 0 and !placeholder: skips the
//                    placeholder branch, rounded-corner/border SDF terms and the second smoothstep;
//                    it evaluates the radius-free box distance with a single coverage smoothstep.
//   IS_PLACEHOLDER   true for placeholder layers: selects the stripe branch at pipeline compile
//                    time so placeholder draws never sample the texture (the runtime row3.w
//                    placeholder check is intentionally not used in the branch because
//                    inter-stage/flat storage inputs are non-uniform in WGSL).
//   BACKDROP_MULTIPLY true for W3C Multiply over a non-opaque backdrop (`Da < 1`): the CPU copies
//                    just the layer's screen-space AABB from the work texture into a small scratch
//                    texture bound at `@binding(3)` and draws this layer into the work texture with
//                    blending disabled (REPLACE), scissored exactly to that AABB. Each fragment
//                    reads the backdrop pixel D from the scratch copy (`position.xy - aabb_origin`)
//                    and writes the W3C premultiplied formula
//                    `Co = S*(1-Da) + S*D + D*(1-Sa)`, `Ao = Sa + Da*(1-Sa)`. Fragments with zero
//                    premultiplied layer color are discarded early so empty AA corners never
//                    overwrite the backdrop with a clamped scratch edge. When false, Normal / Add /
//                    Screen and the opaque-backdrop Multiply fast path rely on fixed-function
//                    blending into the work texture and return the premultiplied layer color `S`.
//
// Blend paths:
// - Normal / Add / Screen (and the opaque-backdrop Multiply fast path) use fixed-function
//   blending into the work texture with `BACKDROP_MULTIPLY == false`.
// - Multiply over a non-opaque backdrop (`Da < 1`) uses `BACKDROP_MULTIPLY == true` with blending
//   disabled.
//
// Uniform layout (shared by every layer in one storage buffer, indexed by `instance_index`;
// each element is eleven vec4 rows = 176 bytes, 16-byte aligned):
//   row0: origin.xy (clip), x_axis.xy (clip delta for one unit of quad u)
//   row1: y_axis.xy (clip delta for one unit of quad v), quad_size.xy (cropped logical pixels)
//   row2: uv_min.xy (displayed crop left/top), uv_size.xy (visible displayed fraction per axis)
//   row3: opacity, corner_radius fraction, border_width fraction, placeholder flag (0/1)
//   row4: border_color linear premultiplied RGBA
//   row5: canvas_size.xy (output pixels), local_to_output_scale, uv_rotation (0/1/2/3)
//   row6: backdrop_aabb_origin.xy (output pixels; only used when BACKDROP_MULTIPLY), effect start/count
//   row7/8: canvas mask bounds and rotation/feather/signed kind
//   row9: coded source dimensions and primaries selector
//   row10.xy: active backdrop extent, excluding unused bucket capacity
// Effect records follow draw records. Their row0/1 hold the source mask.
//   row7: exposure, contrast, saturation, temperature
//   row8: tint, lift.rgb
//   row9: gamma.rgb, gain.r
//   row10: gain.gb, effect type, 0

override FAST_PATH: bool = false;
override IS_PLACEHOLDER: bool = false;
override BACKDROP_MULTIPLY: bool = false;

struct LayerUniforms {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    row3: vec4<f32>,
    row4: vec4<f32>,
    row5: vec4<f32>,
    row6: vec4<f32>,
    row7: vec4<f32>,
    row8: vec4<f32>,
    row9: vec4<f32>,
    row10: vec4<f32>,
};

@group(0) @binding(0) var<storage, read> layers: array<LayerUniforms>;
@group(0) @binding(1) var layer_tex: texture_2d<f32>;
@group(0) @binding(2) var layer_sampler: sampler;
@group(0) @binding(3) var backdrop_tex: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
    @location(1) display_uv: vec2<f32>,
    @location(2) @interpolate(flat) instance_index: u32,
};

fn rotate_display_uv(uv: vec2<f32>, quarter_turns: f32) -> vec2<f32> {
    let q = i32(quarter_turns + 0.5);
    if (q == 1) {
        // 90° counter-clockwise display rotation: displayed (u, v) came from coded (1 - v, u).
        return vec2<f32>(1.0 - uv.y, uv.x);
    } else if (q == 2) {
        return vec2<f32>(1.0 - uv.x, 1.0 - uv.y);
    } else if (q == 3) {
        return vec2<f32>(uv.y, 1.0 - uv.x);
    }
    return uv;
}

// Forward Jacobian of rotate_display_uv applied to screen-space UV derivatives.
fn rotate_grad(g: vec2<f32>, q: i32) -> vec2<f32> {
    if (q == 1) {
        return vec2<f32>(-g.y, g.x);
    } else if (q == 2) {
        return -g;
    } else if (q == 3) {
        return vec2<f32>(g.y, -g.x);
    }
    return g;
}

fn cubic_weights(t: f32) -> vec4<f32> {
    let t2 = t * t;
    let t3 = t2 * t;
    return 0.5 * vec4<f32>(-t + 2.0*t2 - t3, 2.0 - 5.0*t2 + 3.0*t3,
                           t + 4.0*t2 - 3.0*t3, t3 - t2);
}

// Each signed tap stays within the displayed crop, including rotated and mirrored layers.
fn catmull_rom(uv: vec2<f32>, dims: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> vec4<f32> {
    let p = uv * dims - 0.5;
    let base = vec2<i32>(floor(p)) - 1;
    let lo = vec2<i32>(floor(min(a, b) * dims));
    let hi = vec2<i32>(floor(max(a, b) * dims));
    let wx = cubic_weights(fract(p.x));
    let wy = cubic_weights(fract(p.y));
    var total = vec4<f32>(0.0);
    var lower = vec4<f32>(65504.0);
    var upper = vec4<f32>(-65504.0);
    for (var y = 0; y < 4; y++) {
        var line = vec4<f32>(0.0);
        for (var x = 0; x < 4; x++) {
            let at = clamp(base + vec2<i32>(x, y), lo, hi);
            let tap = textureLoad(layer_tex, at, 0);
            line += tap * wx[x];
            if (x >= 1 && x <= 2 && y >= 1 && y <= 2) {
                lower = min(lower, tap);
                upper = max(upper, tap);
            }
        }
        total += line * wy[y];
    }
    // Bound negative-lobe ringing to the central footprint in premultiplied linear space.
    total = clamp(total, lower, upper);
    let alpha = clamp(total.a, 0.0, 1.0);
    if (alpha <= 0.0) { return vec4<f32>(0.0); }
    return vec4<f32>(max(total.rgb, vec3<f32>(0.0)), alpha);
}

fn sample_layer(
    layer: LayerUniforms,
    display_uv: vec2<f32>,
    d_uv_dx: vec2<f32>,
    d_uv_dy: vec2<f32>,
) -> vec4<f32> {
    let tex_dims = layer.row9.xy;
    let q = i32(layer.row5.w + 0.5);
    // Displayed UVs are in the upright layer orientation; 90/270-degree display rotation swaps
    // the coded texture dimensions for the half-texel inset.
    let disp_dims = select(tex_dims, tex_dims.yx, (q & 1) == 1);
    let half_texel = 0.5 / disp_dims;
    // Flips reverse the displayed UV direction by carrying a negative uv_size; inset each
    // endpoint toward the interior along that direction before clamping.
    let direction = vec2<f32>(
        select(-1.0, 1.0, layer.row2.z >= 0.0),
        select(-1.0, 1.0, layer.row2.w >= 0.0),
    );
    let lo = layer.row2.xy + half_texel * direction;
    let hi = layer.row2.xy + layer.row2.zw - half_texel * direction;
    let clamped_uv = clamp(display_uv, min(lo, hi), max(lo, hi));
    let uv = rotate_display_uv(clamped_uv, layer.row5.w);
    let grad_x = rotate_grad(d_uv_dx, q);
    let grad_y = rotate_grad(d_uv_dy, q);
    let footprint = max(length(grad_x * tex_dims), length(grad_y * tex_dims));
    if (footprint < 0.99999) {
        return catmull_rom(uv, tex_dims, rotate_display_uv(lo, layer.row5.w),
                           rotate_display_uv(hi, layer.row5.w));
    }
    return textureSampleGrad(layer_tex, layer_sampler, uv, grad_x, grad_y);
}

// Analytic unit gradient of the rounded-rectangle / box SDF with respect to local position.
fn sdf_gradient(p: vec2<f32>, d: vec2<f32>) -> vec2<f32> {
    let s = vec2<f32>(
        select(-1.0, 1.0, p.x >= 0.0),
        select(-1.0, 1.0, p.y >= 0.0),
    );
    let q = max(d, vec2<f32>(0.0, 0.0));
    let q_len = length(q);
    if (q_len > 0.0) {
        return (q / q_len) * s;
    }
    if (d.x > d.y) {
        return vec2<f32>(s.x, 0.0);
    }
    return vec2<f32>(0.0, s.y);
}

fn placeholder_color(canvas_px: vec2<f32>, canvas_size: vec2<f32>) -> vec4<f32> {
    // Deterministic MissingMedia placeholder: 45-degree gray diagonal stripes whose period is
    // tied to the canvas height so the pattern is resolution independent. Both stripe edges are
    // smoothly anti-aliased using the screen-space width of the phase derivative.
    let period = max(canvas_size.y / 32.0, 1.0);
    let phase = (canvas_px.x + canvas_px.y) / period;
    let f = fract(phase);
    // position.xy is in output pixels (derivative 1 per axis), so fwidth((x+y)/period) is
    // exactly 2/period; using the closed form keeps this branch free of derivative ops.
    let fw = max(2.0 / period, 1.0e-4);
    let edge_width = clamp(fw * 0.25, 1.0e-4, 0.25);
    let edge_distance = min(abs(f - 0.5), min(f, 1.0 - f));
    let light = select(0.0, 1.0, f >= 0.5);
    let t = smoothstep(0.0, 1.0, clamp(edge_distance / edge_width, 0.0, 1.0));
    let stripe = mix(0.5, light, t);
    let dark_color = vec3<f32>(0.055, 0.055, 0.065);
    let light_color = vec3<f32>(0.14, 0.14, 0.17);
    return vec4<f32>(mix(dark_color, light_color, stripe), 1.0);
}

fn color_grade_srgb_oetf(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = 12.92 * x;
    let high = fma(
        exp2(log2(max(x, vec3<f32>(0.0031308))) * vec3<f32>(1.0 / 2.4)),
        vec3<f32>(1.055),
        vec3<f32>(-0.055),
    );
    return select(high, low, x <= vec3<f32>(0.0031308));
}

fn color_grade_srgb_eotf(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = x / 12.92;
    let high = exp2(log2((max(x, vec3<f32>(0.04045)) + 0.055) / 1.055) * 2.4);
    return select(high, low, x <= vec3<f32>(0.04045));
}

fn apply_color_grade(layer: LayerUniforms, source: vec4<f32>) -> vec4<f32> {
    if (layer.row10.z < 0.5) {
        return source;
    }
    let a = clamp(source.a, 0.0, 1.0);
    var rgb = select(
        vec3<f32>(0.0, 0.0, 0.0),
        source.rgb / max(a, 1.0e-5),
        a > 1.0e-5,
    );
    // Exposure and white balance operate in linear light.
    rgb = rgb * exp2(clamp(layer.row7.x, -10.0, 10.0));
    let temperature = clamp(layer.row7.w, -1.0, 1.0);
    let tint = clamp(layer.row8.x, -1.0, 1.0);
    let wb = vec3<f32>(
        1.0 + 0.20 * temperature + 0.10 * tint,
        1.0 - 0.20 * tint,
        1.0 - 0.20 * temperature + 0.10 * tint,
    );
    rgb = clamp(max(rgb * wb, vec3<f32>(0.0)), vec3<f32>(0.0), vec3<f32>(65000.0));
    // Contrast, LGG and saturation operate in display-referred working gamma.
    var g = color_grade_srgb_oetf(rgb);
    g = (g - vec3<f32>(0.5)) * clamp(layer.row7.y, 0.0, 4.0) + vec3<f32>(0.5);
    let lift = vec3<f32>(layer.row8.y, layer.row8.z, layer.row8.w);
    let gamma = max(vec3<f32>(layer.row9.x, layer.row9.y, layer.row9.z), vec3<f32>(0.1));
    let gain = vec3<f32>(layer.row9.w, layer.row10.x, layer.row10.y);
    g = pow(max(g * gain + lift, vec3<f32>(0.0)), vec3<f32>(1.0) / gamma);
    let luma = dot(g, vec3<f32>(0.2126, 0.7152, 0.0722));
    g = mix(vec3<f32>(luma), g, clamp(layer.row7.z, 0.0, 4.0));
    let linear = color_grade_srgb_eotf(g);
    return vec4<f32>(linear * a, a);
}

@vertex
fn vs_main(
    @builtin(vertex_index) index: u32,
    @builtin(instance_index) instance_index: u32,
) -> VertexOutput {
    let layer = layers[instance_index];
    // Triangle-strip corners: (0,0), (1,0), (0,1), (1,1).
    let corner = vec2<f32>(f32(index & 1u), f32((index >> 1u) & 1u));
    let origin = layer.row0.xy;
    let x_axis = layer.row0.zw;
    let y_axis = layer.row1.xy;
    let quad_size = max(layer.row1.zw, vec2<f32>(1.0e-6, 1.0e-6));
    let uv_min = layer.row2.xy;
    let uv_size = layer.row2.zw;
    let local_scale = max(layer.row5.z, 1.0e-6);

    // Expand the rasterized quad by 2 output pixels on every side so the 1-pixel SDF
    // anti-aliasing transition is never clipped by the geometric triangle edge.
    let margin_local = 2.0 / local_scale;
    let local_pos = vec2<f32>(-margin_local, -margin_local)
        + corner * (quad_size + vec2<f32>(margin_local * 2.0, margin_local * 2.0));
    let clip_pos = origin
        + x_axis * (local_pos.x / quad_size.x)
        + y_axis * (local_pos.y / quad_size.y);
    let display_uv = uv_min + (local_pos / quad_size) * uv_size;

    var out: VertexOutput;
    out.position = vec4<f32>(clip_pos, 0.0, 1.0);
    out.local_pos = local_pos;
    out.display_uv = display_uv;
    out.instance_index = instance_index;
    return out;
}

fn mask_alpha(bounds: vec4<f32>, shape: vec4<f32>, px: vec2<f32>, dims: vec2<f32>,
              dx: vec2<f32>, dy: vec2<f32>) -> f32 {
    if shape.w == 0.0 { return 1.0; }
    let inverse = mat2x2<f32>(vec2<f32>(shape.x, -shape.y), shape.yx);
    let p = inverse * (px - bounds.xy * dims);
    let radius = max(bounds.zw * dims * 0.5, vec2<f32>(1e-5));
    let d = abs(p) - radius;
    var grad = sdf_gradient(p, d);
    var dist = length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0);
    if abs(shape.w) > 1.5 {
        // Normalize the ellipse implicit function by its gradient at the contour.
        let q = p / radius;
        let len = length(q);
        let normal = q / radius;
        let norm = max(length(normal), 1e-8);
        grad = normal / norm;
        dist = select(-min(radius.x, radius.y), (len - 1.0) * len / norm, len > 1e-6);
    }
    let per_pixel = length(vec2<f32>(dot(grad, inverse * dx), dot(grad, inverse * dy)));
    let half_width = 0.5 * max(max(per_pixel, 1e-6), shape.z * min(dims.x, dims.y));
    let outside = smoothstep(-half_width, half_width, dist);
    return select(1.0 - outside, outside, shape.w < 0.0);
}

fn cbcr(rgb: vec3<f32>) -> vec2<f32> {
    let y = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    return (rgb.br - vec2<f32>(y)) / vec2<f32>(1.8556, 1.5748);
}

fn chroma_key(fx: LayerUniforms, source: vec4<f32>) -> vec4<f32> {
    if source.a <= 1e-5 { return vec4<f32>(0.0); }
    let key = fx.row7.xyz;
    var rgb = color_grade_srgb_oetf(source.rgb / source.a);
    let distance = length(cbcr(rgb) - cbcr(key));
    let threshold = fx.row7.w;
    var keep = select(0.0, 1.0, distance > threshold);
    if fx.row8.x > 0.0 {
        keep = smoothstep(threshold, threshold + fx.row8.x, distance);
    }
    var channel = select(0u, 1u, key.g > key.r);
    channel = select(channel, 2u, key.b > key[channel]);
    let average = (rgb[(channel + 1u) % 3u] + rgb[(channel + 2u) % 3u]) * 0.5;
    rgb[channel] = mix(rgb[channel], min(rgb[channel], average), fx.row8.y);
    let alpha = source.a * keep;
    return vec4<f32>(color_grade_srgb_eotf(rgb) * alpha, alpha);
}

// Linear primary transforms commute with premultiplication and filtered sampling.
// Keep out-of-gamut channels until the effect or output defines its own domain.
fn working_gamut(color: vec4<f32>, primaries: f32) -> vec4<f32> {
    let rgb = color.rgb;
    if primaries == 1.0 {
        return vec4<f32>(
            dot(rgb, vec3<f32>(1.660491, -0.587641, -0.072850)),
            dot(rgb, vec3<f32>(-0.124550, 1.132900, -0.008350)),
            dot(rgb, vec3<f32>(-0.018151, -0.100579, 1.118730)), color.a);
    }
    if primaries == 2.0 {
        return vec4<f32>(
            dot(rgb, vec3<f32>(1.224940, -0.224940, 0.0)),
            dot(rgb, vec3<f32>(-0.042057, 1.042057, 0.0)),
            dot(rgb, vec3<f32>(-0.019638, -0.078636, 1.098274)), color.a);
    }
    return color;
}

fn pre_effects(layer: LayerUniforms, color: vec4<f32>, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    var result = working_gamut(color, layer.row9.z);
    let size = layer.row9.xy;
    let dims = select(size, size.yx, (u32(layer.row5.w) & 1u) == 1u);
    for (var i = 0u; i < u32(layer.row6.w); i++) {
        let fx = layers[u32(layer.row6.z) + i];
        if fx.row10.z == 3.0 { continue; }
        let weight = mask_alpha(fx.row0, fx.row1, uv * dims, dims, dx * dims, dy * dims);
        var processed: vec4<f32>;
        if fx.row10.z == 2.0 {
            processed = chroma_key(fx, result);
        } else {
            processed = apply_color_grade(fx, result);
        }
        result = mix(result, processed, weight);
    }
    return result;
}

// Full transformed bounds keep the falloff stationary as the layer crosses canvas edges.
fn spatial_effects(layer: LayerUniforms, color: vec4<f32>, pixel: vec2<f32>) -> vec4<f32> {
    let center = layer.row0.xy + 0.5 * (layer.row0.zw + layer.row1.xy);
    let extent = max(abs(layer.row0.zw) + abs(layer.row1.xy), vec2<f32>(1e-6));
    let ndc = (pixel / layer.row5.xy - 0.5) * vec2<f32>(2.0, -2.0);
    let distance = length(2.0 * (ndc - center) / extent);
    var rgb = color.rgb;
    for (var i = 0u; i < u32(layer.row6.w); i++) {
        let fx = layers[u32(layer.row6.z) + i];
        if fx.row10.z != 3.0 || fx.row7.x <= 0.0 { continue; }
        let midpoint = fx.row7.y;
        let half_width = fx.row7.z * 0.5;
        var falloff = select(0.0, 1.0, distance > midpoint);
        if midpoint + half_width > midpoint - half_width {
            falloff = smoothstep(midpoint - half_width, midpoint + half_width, distance);
        }
        let weight = mask_alpha(fx.row0, fx.row1, pixel, layer.row5.xy,
                                vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0));
        rgb *= 1.0 - weight * fx.row7.x * falloff;
    }
    return vec4<f32>(rgb, color.a);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let layer = layers[in.instance_index];
    let quad_size = max(layer.row1.zw, vec2<f32>(1.0e-6, 1.0e-6));
    let half_size = quad_size * 0.5;
    let p = in.local_pos - half_size;

    // Derivatives are evaluated unconditionally from the unclamped displayed UV before any
    // clamp/branch and rotated into coded-texture space for textureSampleGrad. This avoids a
    // mip-level jump at crop edges (where clamped UV derivatives collapse to zero) and needs
    // no uniform control flow around texture sampling.
    let d_uv_dx = dpdx(in.display_uv);
    let d_uv_dy = dpdy(in.display_uv);

    var source: vec4<f32>;
    if (FAST_PATH) {
        // Fast variants are only selected for non-placeholder layers.
        source = sample_layer(layer, in.display_uv, d_uv_dx, d_uv_dy);
        source = pre_effects(layer, source, in.display_uv, d_uv_dx, d_uv_dy);
    } else if (IS_PLACEHOLDER) {
        source = placeholder_color(in.position.xy, layer.row5.xy);
    } else {
        source = sample_layer(layer, in.display_uv, d_uv_dx, d_uv_dy);
        source = pre_effects(layer, source, in.display_uv, d_uv_dx, d_uv_dy);
    }

    // Screen-space local-position derivatives are exact for the affine quad transform. Combined
    // with the analytic SDF gradient they give the same local->output scale as
    // `length(vec2(dpdx(dist_local), dpdy(dist_local)))` without 2x2 finite-difference artifacts
    // at SDF corners, while staying correct under rotation and non-uniform scale/par.
    let e_x = dpdx(in.local_pos);
    let e_y = dpdy(in.local_pos);

    var combined: vec4<f32>;
    if (FAST_PATH) {
        // Radius == 0 && border == 0: radius-free box distance with a single coverage smoothstep.
        let d = abs(p) - half_size;
        let dist_local = length(max(d, vec2<f32>(0.0, 0.0))) + min(max(d.x, d.y), 0.0);
        let grad = sdf_gradient(p, d);
        let local_per_px = max(
            length(vec2<f32>(dot(grad, e_x), dot(grad, e_y))),
            1.0e-6,
        );
        let dist_px = dist_local / local_per_px;
        let coverage = 1.0 - smoothstep(-0.5, 0.5, dist_px);
        combined = source * coverage;
    } else {
        // Rounded-rectangle SDF in cropped local logical pixel space.
        let min_dim = min(quad_size.x, quad_size.y);
        let radius = clamp(layer.row3.y, 0.0, 0.5) * min_dim;
        let border_px_local = clamp(layer.row3.z, 0.0, 0.5) * min_dim;

        let d = abs(p) - (half_size - vec2<f32>(radius, radius));
        let dist_local =
            length(max(d, vec2<f32>(0.0, 0.0))) + min(max(d.x, d.y), 0.0) - radius;

        // Evaluate coverage in output-pixel units from the screen-space SDF derivative scale,
        // which stays correct under rotation and non-uniform scale/aspect.
        let grad = sdf_gradient(p, d);
        let local_per_px = max(
            length(vec2<f32>(dot(grad, e_x), dot(grad, e_y))),
            1.0e-6,
        );
        let dist_px = dist_local / local_per_px;
        let border_px = border_px_local / local_per_px;

        let coverage = 1.0 - smoothstep(-0.5, 0.5, dist_px);
        let border_weight = clamp(border_px, 0.0, 1.0);
        let border_mask = smoothstep(-0.5, 0.5, dist_px + border_px) * border_weight;
        let border_over = layer.row4 * border_mask;
        let unmasked = border_over + source * (1.0 - border_over.a);
        combined = unmasked * coverage;
    }
    let coverage_mask = mask_alpha(layer.row7, layer.row8, in.position.xy, layer.row5.xy,
                                   vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0));
    let masked = combined * (coverage_mask * clamp(layer.row3.x, 0.0, 1.0));
    let layer_color = spatial_effects(layer, masked, in.position.xy);

    if BACKDROP_MULTIPLY {
        // Zero premultiplied coverage (empty AA corners / opacity 0) must not touch the work
        // texture: with REPLACE blending and a clamped scratch edge it would smear the backdrop.
        if (layer_color.a <= 0.0 && all(layer_color.rgb == vec3<f32>(0.0))) {
            discard;
        }
        // Read the backdrop pixel from the screen-space AABB scratch copy of the work texture.
        let origin = vec2<i32>(i32(layer.row6.x), i32(layer.row6.y));
        let scratch_size = vec2<i32>(layer.row10.xy);
        let max_coord = max(scratch_size - vec2<i32>(1, 1), vec2<i32>(0, 0));
        let scratch_px = clamp(
            vec2<i32>(in.position.xy) - origin,
            vec2<i32>(0, 0),
            max_coord,
        );
        let backdrop = textureLoad(backdrop_tex, scratch_px, 0);
        let sa = clamp(layer_color.a, 0.0, 1.0);
        let da = clamp(backdrop.a, 0.0, 1.0);
        // W3C premultiplied Multiply: Co = S*(1-Da) + S*D + D*(1-Sa), Ao = Sa + Da*(1-Sa).
        let rgb = layer_color.rgb * (1.0 - da)
            + layer_color.rgb * backdrop.rgb
            + backdrop.rgb * (1.0 - sa);
        let a = sa + da * (1.0 - sa);
        return vec4<f32>(rgb, a);
    }

    return layer_color;
}
