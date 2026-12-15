//! Regression tests for adversarial audit findings and strengthened GPU coverage:
//! W3C Multiply, oversized-dimension validation, aspect-rounded `render_frame_rgba8`, screen-pixel
//! SDF anti-aliasing, clip transform/rotation/anchor/contain-fit, display rotation metadata,
//! animation/disabled clips/source-time selection, YUV conversion reference tables, placeholder
//! exact stripes, alpha-over-alpha dark halos and awkward 322x182 RGBA/NV12 row alignment.
//!
//! Every test creates its own headless `wgpu` device and computes expectations analytically.

mod common;

use common::{
    MockProvider, assert_frame_close, assert_pixel_close, bt709_oetf, canvas, color_meta,
    linear_premul, linear_rgb_to_nv12_codes, linear_to_srgb8, linear_to_straight_srgb8,
    media_asset, media_clip, pixel_rgba, quadrant_rgba, reorder_rgba_frame, solid_gray, solid_nv12,
    solid_p010, solid_rgba, solid_yuv420p, solid_yuva420p, srgb_decode, srgb_encode,
    srgb8_to_linear, track,
};
use kerframe_core::{
    Animated, AssetId, AssetKind, BlendMode, Clip, ClipId, ColorMatrix, ColorMetadata, ColorRange,
    Crop, Interpolation, Keyframe, LayerParams, PixelFormat, Project, Rgba, TrackKind, Vec2,
};
use kerframe_media::{DecodedFrame, FrameProvider, FrameRequest, MediaError, Plane};
use kerframe_render::wgpu;
use kerframe_render::{Compositor, RenderDevice, RenderError};

fn setup() -> (RenderDevice, Compositor) {
    let gpu = match RenderDevice::new_headless() {
        Ok(gpu) => gpu,
        Err(error) => panic!("headless wgpu device unavailable: {error}"),
    };
    let compositor = match Compositor::new(&gpu.device) {
        Ok(compositor) => compositor,
        Err(error) => panic!("compositor pipeline creation failed: {error}"),
    };
    (gpu, compositor)
}

fn project_with_tracks(width: u32, height: u32, tracks: Vec<kerframe_core::Track>) -> Project {
    let mut project = Project::new(canvas(width, height));
    project.timeline.tracks = tracks;
    project
}

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn expected_yuv_display(
    y_code: f64,
    u_code: f64,
    v_code: f64,
    matrix_bt709: bool,
    limited: bool,
    bit_depth: u32,
) -> [u8; 3] {
    let scale = if bit_depth == 10 { 1023.0 } else { 255.0 };
    let (y_off, y_scale, uv_center, uv_scale) = if bit_depth == 10 {
        if limited {
            (64.0, 876.0, 512.0, 896.0)
        } else {
            (0.0, 1023.0, 512.0, 1023.0)
        }
    } else if limited {
        (16.0, 219.0, 128.0, 224.0)
    } else {
        (0.0, 255.0, 128.0, 255.0)
    };
    let y = (y_code / scale - y_off / scale) / (y_scale / scale);
    let cb = (u_code / scale - uv_center / scale) / (uv_scale / scale);
    let cr = (v_code / scale - uv_center / scale) / (uv_scale / scale);
    let (kr, kb) = if matrix_bt709 {
        (0.2126_f64, 0.0722_f64)
    } else {
        (0.299_f64, 0.114_f64)
    };
    let kg = 1.0 - kr - kb;
    // Unified SDR input transfer: exact sRGB EOTF; RGBA8 output uses the exact sRGB OETF.
    let r_lin = srgb_decode(y + 2.0 * (1.0 - kr) * cr);
    let g_lin = srgb_decode(y - 2.0 * (1.0 - kb) * kb / kg * cb - 2.0 * (1.0 - kr) * kr / kg * cr);
    let b_lin = srgb_decode(y + 2.0 * (1.0 - kb) * cb);
    [
        (srgb_encode(r_lin) * 255.0).round() as u8,
        (srgb_encode(g_lin) * 255.0).round() as u8,
        (srgb_encode(b_lin) * 255.0).round() as u8,
    ]
}

fn render_single_frame(
    gpu: &RenderDevice,
    compositor: &Compositor,
    width: u32,
    height: u32,
    frame: DecodedFrame,
) -> Vec<u8> {
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    let mut provider = MockProvider::new().with("src", frame);
    match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        width,
        height,
    ) {
        Ok(rendered) => rendered,
        Err(error) => panic!("render failed: {error}"),
    }
}

// ---------------------------------------------------------------------------
// Regression tests for audit findings and strengthened GPU coverage.
// ---------------------------------------------------------------------------

fn w3c_multiply_expected(bg: Option<[u8; 4]>, fg: [u8; 4], opacity: f32) -> [u8; 4] {
    let base = linear_premul(fg);
    let op = f64::from(opacity);
    let s = [base[0] * op, base[1] * op, base[2] * op, base[3] * op];
    let d = match bg {
        Some(color) => linear_premul(color),
        None => [0.0; 4],
    };
    let sa = s[3];
    let da = d[3];
    let mut out = [0.0; 4];
    for channel in 0..3 {
        out[channel] = s[channel] * (1.0 - da) + s[channel] * d[channel] + d[channel] * (1.0 - sa);
    }
    out[3] = sa + da * (1.0 - sa);
    linear_to_straight_srgb8(out)
}

fn render_multiply_frame(
    gpu: &RenderDevice,
    compositor: &Compositor,
    size: u32,
    bg: Option<[u8; 4]>,
    fg: [u8; 4],
    opacity: f32,
) -> Vec<u8> {
    let mut project = Project::new(canvas(size, size));
    let mut provider = MockProvider::new();
    let mut tracks = Vec::new();
    if let Some(bg_color) = bg {
        project.assets.insert(
            AssetId::from("bg"),
            media_asset("bg", AssetKind::Image, size, size, 0),
        );
        provider = provider.with("bg", solid_rgba(size, size, bg_color));
        tracks.push(track(
            "bg",
            TrackKind::Video,
            vec![media_clip("bg-clip", "bg", 0, 1_000_000)],
        ));
    }
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, size, size, 0),
    );
    provider = provider.with("fg", solid_rgba(size, size, fg));
    tracks.push(track(
        "fg",
        TrackKind::Video,
        vec![media_clip("fg-clip", "fg", 0, 1_000_000)],
    ));
    project.timeline.tracks = tracks;
    let fg_clip = &mut project.timeline.tracks[usize::from(bg.is_some())].clips[0];
    fg_clip.transform.blend_mode = BlendMode::Multiply;
    fg_clip.transform.opacity = Animated::Static(opacity);
    match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        size,
        size,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("multiply render failed: {error}"),
    }
}

#[test]
fn multiply_blend_matches_w3c_premultiplied_formula_for_all_alpha_combinations() {
    let (gpu, compositor) = setup();
    let size = 24_u32;

    // Over a fully transparent backdrop, Multiply must preserve the source: white stays white
    // and colored/semi-transparent sources are unchanged (old fixed-function blend turned them
    // black / dropped source color).
    for (fg, opacity) in [
        ([255_u8, 255, 255, 255], 1.0_f32),
        ([200, 100, 50, 255], 1.0),
        ([200, 100, 50, 128], 1.0),
        ([255, 255, 255, 255], 0.5),
    ] {
        let frame = render_multiply_frame(&gpu, &compositor, size, None, fg, opacity);
        let actual = pixel_rgba(&frame, size, 12, 12);
        let expected = w3c_multiply_expected(None, fg, opacity);
        for channel in 0..4 {
            assert!(
                actual[channel].abs_diff(expected[channel]) <= 2,
                "transparent backdrop fg {fg:?} opacity {opacity}: actual {actual:?}, expected {expected:?}"
            );
        }
        if fg == [255, 255, 255, 255] && (opacity - 1.0).abs() < 1e-6 {
            assert_eq!(
                actual,
                [255, 255, 255, 255],
                "white over transparent stays white"
            );
        }
    }

    // Over a 50%-alpha backdrop and a full alpha grid, the result must match the analytic W3C
    // premultiplied Multiply formula with arbitrary backdrop alpha.
    let backdrop_50 = [64_u8, 128, 192, 128];
    let fg_opaque = [200_u8, 100, 50, 255];
    let fifty = render_multiply_frame(&gpu, &compositor, size, Some(backdrop_50), fg_opaque, 1.0);
    let fifty_actual = pixel_rgba(&fifty, size, 12, 12);
    let fifty_expected = w3c_multiply_expected(Some(backdrop_50), fg_opaque, 1.0);
    for channel in 0..4 {
        assert!(
            fifty_actual[channel].abs_diff(fifty_expected[channel]) <= 2,
            "50%-alpha backdrop channel {channel}: actual {fifty_actual:?}, expected {fifty_expected:?}"
        );
    }

    // Two consecutive Multiply layers over a non-opaque backdrop exercise the AABB backdrop
    // scratch path (no ping-pong work targets exist anymore).
    {
        let size = 24_u32;
        let bg = [64_u8, 128, 192, 128];
        let mid = [200_u8, 100, 50, 160];
        let top = [120_u8, 220, 90, 200];
        let mut project = Project::new(canvas(size, size));
        let mut provider = MockProvider::new();
        for (id, color) in [("bg", bg), ("mid", mid), ("top", top)] {
            project.assets.insert(
                AssetId::from(id),
                media_asset(id, AssetKind::Image, size, size, 0),
            );
            project.timeline.tracks.push(track(
                id,
                TrackKind::Video,
                vec![media_clip(id, id, 0, 1_000_000)],
            ));
            provider = provider.with(id, solid_rgba(size, size, color));
        }
        project.timeline.tracks[1].clips[0].transform.blend_mode = BlendMode::Multiply;
        project.timeline.tracks[2].clips[0].transform.blend_mode = BlendMode::Multiply;
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("two multiply layers render failed: {error}"),
        };
        let d0 = linear_premul(bg);
        let s1 = linear_premul(mid);
        let mut c1 = [0.0_f64; 4];
        for channel in 0..3 {
            c1[channel] = s1[channel] * (1.0 - d0[3])
                + s1[channel] * d0[channel]
                + d0[channel] * (1.0 - s1[3]);
        }
        c1[3] = s1[3] + d0[3] * (1.0 - s1[3]);
        let s2 = linear_premul(top);
        let mut c2 = [0.0_f64; 4];
        for channel in 0..3 {
            c2[channel] = s2[channel] * (1.0 - c1[3])
                + s2[channel] * c1[channel]
                + c1[channel] * (1.0 - s2[3]);
        }
        c2[3] = s2[3] + c1[3] * (1.0 - s2[3]);
        let expected = linear_to_straight_srgb8(c2);
        let actual = pixel_rgba(&frame, size, 12, 12);
        for channel in 0..4 {
            assert!(
                actual[channel].abs_diff(expected[channel]) <= 2,
                "two Multiply layers channel {channel}: actual {actual:?}, expected {expected:?}"
            );
        }
    }

    let bg_cases = [
        [64_u8, 128, 192, 0],
        [64, 128, 192, 64],
        [64, 128, 192, 128],
        [64, 128, 192, 200],
        [64, 128, 192, 255],
    ];
    let fg_cases = [
        [255_u8, 255, 255, 255],
        [200, 100, 50, 255],
        [200, 100, 50, 128],
        [50, 200, 100, 64],
        [255, 255, 255, 0],
    ];
    for bg in bg_cases {
        for fg in fg_cases {
            for opacity in [1.0_f32, 0.6] {
                let frame = render_multiply_frame(&gpu, &compositor, size, Some(bg), fg, opacity);
                let actual = pixel_rgba(&frame, size, 12, 12);
                let expected = w3c_multiply_expected(Some(bg), fg, opacity);
                for channel in 0..4 {
                    assert!(
                        actual[channel].abs_diff(expected[channel]) <= 2,
                        "Multiply bg {bg:?} fg {fg:?} opacity {opacity} channel {channel}: actual {actual:?}, expected {expected:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn oversized_dimensions_project_canvas_and_frames_are_handled_without_panicking() {
    let (gpu, compositor) = setup();
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    let width = 16_u32;
    let height = 16_u32;
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    let mut provider =
        MockProvider::new().with("src", solid_rgba(width, height, [200, 50, 50, 255]));

    let oversized = max_dim.saturating_add(1);
    let rgba = compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        oversized,
        height,
    );
    assert!(
        matches!(
            rgba,
            Err(RenderError::InvalidConfig(_) | RenderError::Validation(_))
        ),
        "oversized RGBA8 width must return a typed error, got {rgba:?}"
    );
    let mut oversized_even = max_dim.saturating_add(2);
    if !oversized_even.is_multiple_of(2) {
        oversized_even = oversized_even.saturating_add(1);
    }
    let nv12 = compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        width,
        oversized_even,
    );
    assert!(
        matches!(
            nv12,
            Err(RenderError::InvalidConfig(_) | RenderError::Validation(_))
        ),
        "oversized NV12 height must return a typed error, got {nv12:?}"
    );
    let yuv10 = compositor.render_yuv420p10(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        oversized_even,
        height,
    );
    assert!(
        matches!(
            yuv10,
            Err(RenderError::InvalidConfig(_) | RenderError::Validation(_))
        ),
        "oversized 10-bit width must return a typed error, got {yuv10:?}"
    );

    // Project canvas 100000x2 is over the GPU limit even when max_width would downscale output.
    let mut huge_project = project_with_tracks(
        100_000,
        2,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    huge_project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    let mut empty = MockProvider::new();
    let full = compositor.render_frame_rgba8(&gpu, &huge_project, 0, &mut empty, None);
    assert!(
        matches!(
            full,
            Err(RenderError::InvalidConfig(_) | RenderError::Validation(_))
        ),
        "oversized project canvas (full) must error, got {full:?}"
    );
    let scaled = compositor.render_frame_rgba8(&gpu, &huge_project, 0, &mut empty, Some(160));
    assert!(
        matches!(
            scaled,
            Err(RenderError::InvalidConfig(_) | RenderError::Validation(_))
        ),
        "oversized project canvas (max_width) must error, got {scaled:?}"
    );
    assert!(
        empty.calls.is_empty(),
        "invalid project must fail before decoding"
    );

    // A valid-layout frame wider than device.limits().max_texture_dimension_2d degrades to the
    // deterministic placeholder instead of triggering an uncaptured wgpu validation panic.
    let frame_width = max_dim.saturating_add(1);
    assert!(frame_width > 1);
    let frame_bytes = usize::try_from(frame_width)
        .unwrap_or(usize::MAX)
        .saturating_mul(4);
    let oversized_frame = DecodedFrame::rgba8(
        frame_width,
        1,
        vec![255_u8; frame_bytes],
        ColorMetadata::default(),
        0,
    );
    assert!(
        oversized_frame.validate_layout().is_ok(),
        "test fixture must be a valid RGBA layout"
    );
    let placeholder_project = project_with_tracks(
        320,
        180,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    let mut placeholder_project = placeholder_project;
    placeholder_project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 320, 180, 0),
    );
    let mut oversized_provider = MockProvider::new().with("src", oversized_frame);
    let actual = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &placeholder_project,
        0,
        &mut oversized_provider,
        320,
        180,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("oversized frame must degrade to placeholder, got {error}"),
    };
    let mut repeat_provider = MockProvider::new().with(
        "src",
        DecodedFrame::rgba8(
            frame_width,
            1,
            vec![255_u8; frame_bytes],
            ColorMetadata::default(),
            0,
        ),
    );
    let repeat = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &placeholder_project,
        0,
        &mut repeat_provider,
        320,
        180,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("second oversized frame render failed: {error}"),
    };
    assert_eq!(
        actual, repeat,
        "oversized frame placeholder must be deterministic"
    );
    assert_eq!(actual.len(), 320 * 180 * 4);
}

#[test]
fn render_frame_rgba8_aspect_rounding_preserves_logical_geometry() {
    let (gpu, compositor) = setup();
    let canvas_w = 322_u32;
    let canvas_h = 180_u32;
    let mut project = Project::new(canvas(canvas_w, canvas_h));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 100, 100, 0),
    );
    let mut clip = media_clip("clip", "src", 0, 1_000_000);
    clip.transform.position = Animated::Static(Vec2::new(0.35, -0.2));
    clip.transform.scale = Animated::Static(0.6);
    clip.transform.rotation = Animated::Static(0.0);
    clip.transform.anchor = Vec2::new(0.5, 0.5);
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
    let mut provider = MockProvider::new().with("src", solid_rgba(100, 100, [200, 50, 50, 255]));

    let full = match compositor.render_frame_rgba8(&gpu, &project, 0, &mut provider, None) {
        Ok(frame) => frame,
        Err(error) => panic!("full render failed: {error}"),
    };
    assert_eq!((full.width, full.height), (322, 180));

    let bounds = |data: &[u8], w: u32, h: u32| -> (f64, f64, f64, f64) {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for y in 0..h {
            for x in 0..w {
                let alpha = pixel_rgba(data, w, x, y)[3];
                if alpha > 0 {
                    min_x = min_x.min(f64::from(x));
                    min_y = min_y.min(f64::from(y));
                    max_x = max_x.max(f64::from(x) + 1.0);
                    max_y = max_y.max(f64::from(y) + 1.0);
                }
            }
        }
        (min_x, min_y, max_x, max_y)
    };
    let full_bounds = bounds(&full.data, full.width, full.height);
    assert!(
        full_bounds.0.is_finite(),
        "full render must contain layer pixels"
    );

    for max_width in [2_u32, 3, 64] {
        let mut p = MockProvider::new().with("src", solid_rgba(100, 100, [200, 50, 50, 255]));
        let scaled = match compositor.render_frame_rgba8(&gpu, &project, 0, &mut p, Some(max_width))
        {
            Ok(frame) => frame,
            Err(error) => panic!("scaled render max_width={max_width} failed: {error}"),
        };
        assert_eq!(scaled.width, max_width);
        let factor = f64::from(scaled.width) / f64::from(full.width);
        let measured = bounds(&scaled.data, scaled.width, scaled.height);
        let predicted = (
            full_bounds.0 * factor,
            full_bounds.1 * factor,
            full_bounds.2 * factor,
            full_bounds.3 * factor,
        );
        for (name, got, want) in [
            ("min_x", measured.0, predicted.0),
            ("min_y", measured.1, predicted.1),
            ("max_x", measured.2, predicted.2),
            ("max_y", measured.3, predicted.3),
        ] {
            assert!(
                (got - want).abs() <= 1.0,
                "max_width {max_width}: {name} {got} differs from uniformly-scaled full {want} by more than 1px"
            );
        }
    }
}

#[test]
fn layer_sdf_antialiasing_uses_output_pixel_width_and_unclipped_quad() {
    let (gpu, compositor) = setup();
    let size = 256_u32;
    let rotation_deg = 30.0_f64;

    for scale in [0.5_f64, 2.0] {
        // At scale 2 the 512x512 quad is larger than the canvas; offset it so an edge and its
        // anti-aliased footprint remain visible inside the canvas.
        let position = if scale < 1.0 {
            (0.15_f64, -0.1_f64)
        } else {
            (1.2_f64, -0.4_f64)
        };
        let mut project = Project::new(canvas(size, size));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, 100, 100, 0),
        );
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.transform.position = Animated::Static(Vec2::new(position.0 as f32, position.1 as f32));
        clip.transform.scale = Animated::Static(scale as f32);
        clip.transform.rotation = Animated::Static(rotation_deg as f32);
        clip.transform.anchor = Vec2::new(0.5, 0.5);
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider =
            MockProvider::new().with("src", solid_rgba(100, 100, [255, 255, 255, 255]));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("scale {scale} render failed: {error}"),
        };

        // Logical layer is 256x256 (contain fit of 100x100 into 256x256); output scale is 1.
        let canvas_w = f64::from(size);
        let canvas_h = f64::from(size);
        let pos_px = (
            canvas_w * 0.5 + position.0 * canvas_w * 0.5,
            canvas_h * 0.5 + position.1 * canvas_h * 0.5,
        );
        let radians = rotation_deg.to_radians();
        let (sin_r, cos_r) = (radians.sin(), radians.cos());
        let layer_w = 256.0_f64;
        let half = layer_w * 0.5;
        let mut max_diff = 0_u8;
        let mut fractional = 0_usize;
        for py in 0..size {
            for px in 0..size {
                let cx = f64::from(px) + 0.5;
                let cy = f64::from(py) + 0.5;
                let dx = cx - pos_px.0;
                let dy = cy - pos_px.1;
                let inv_x = (cos_r * dx + sin_r * dy) / scale;
                let inv_y = (-sin_r * dx + cos_r * dy) / scale;
                let qx = half + inv_x;
                let qy = half + inv_y;
                let ddx = qx - half;
                let ddy = qy - half;
                let adx = ddx.abs() - half;
                let ady = ddy.abs() - half;
                let dist =
                    (adx.max(0.0).powi(2) + ady.max(0.0).powi(2)).sqrt() + adx.max(ady).min(0.0);
                // Screen-pixel AA: transition width is 1 output pixel at any layer scale.
                let coverage = 1.0 - smoothstep(-0.5, 0.5, dist * scale);
                let expected_alpha = (coverage * 255.0).round() as u8;
                let actual = pixel_rgba(&frame, size, px, py);
                let alpha_diff = actual[3].abs_diff(expected_alpha);
                max_diff = max_diff.max(alpha_diff);
                if actual[3] > 2 && actual[3] < 253 {
                    fractional += 1;
                    for channel in 0..3 {
                        assert!(
                            actual[channel] >= 252,
                            "scale {scale}: edge pixel ({px},{py}) shows dark halo: {actual:?}"
                        );
                    }
                }
            }
        }
        assert!(
            fractional > 50,
            "scale {scale}: expected a visible anti-aliased edge band, got {fractional} fractional pixels"
        );
        assert!(
            max_diff <= 4,
            "scale {scale}: SDF alpha drifted from output-pixel analytic coverage by {max_diff} codes"
        );
    }
}

#[test]
fn gpu_clip_rotation_90_maps_quadrants_clockwise() {
    let (gpu, compositor) = setup();
    let colors = [
        [230_u8, 40, 40, 255],
        [40, 220, 60, 255],
        [50, 70, 230, 255],
        [240, 220, 50, 255],
    ];
    let mut project = Project::new(canvas(200, 200));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 100, 100, 0),
    );
    let mut clip = media_clip("clip", "src", 0, 1_000_000);
    clip.transform.rotation = Animated::Static(90.0);
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
    let mut provider = MockProvider::new().with("src", quadrant_rgba(100, 100, colors));
    let frame = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        200,
        200,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    // Clockwise 90°: source TL -> canvas TR, TR -> BR, BL -> TL, BR -> BL.
    assert_pixel_close(&frame, 200, 50, 50, colors[2], 2, "canvas TL = source BL");
    assert_pixel_close(&frame, 200, 150, 50, colors[0], 2, "canvas TR = source TL");
    assert_pixel_close(&frame, 200, 50, 150, colors[3], 2, "canvas BL = source BR");
    assert_pixel_close(&frame, 200, 150, 150, colors[1], 2, "canvas BR = source TR");
}

#[test]
fn gpu_anchor_non_center_offscreen_and_contain_fit_portrait_work() {
    let (gpu, compositor) = setup();
    let quadrants = [
        [230_u8, 40, 40, 255],
        [40, 220, 60, 255],
        [50, 70, 230, 255],
        [240, 220, 50, 255],
    ];

    // --- anchor (0.2, 0.7) with position (-0.5, 0.5): layer top-left at canvas (10, 5) ---
    {
        let mut project = Project::new(canvas(200, 100));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, 100, 50, 0),
        );
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.transform.position = Animated::Static(Vec2::new(-0.5, 0.5));
        clip.transform.anchor = Vec2::new(0.2, 0.7);
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider = MockProvider::new().with("src", quadrant_rgba(100, 50, quadrants));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            200,
            100,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("anchor render failed: {error}"),
        };
        assert_pixel_close(
            &frame,
            200,
            2,
            50,
            [0, 0, 0, 0],
            0,
            "left transparent margin",
        );
        assert_pixel_close(
            &frame,
            200,
            60,
            1,
            [0, 0, 0, 0],
            0,
            "top transparent margin",
        );
        assert_pixel_close(&frame, 200, 60, 30, quadrants[0], 2, "anchor TL");
        assert_pixel_close(&frame, 200, 160, 30, quadrants[1], 2, "anchor TR");
        assert_pixel_close(&frame, 200, 60, 80, quadrants[2], 2, "anchor BL");
        assert_pixel_close(&frame, 200, 160, 80, quadrants[3], 2, "anchor BR");
    }

    // --- anchor (0,0) at position (0,0): top-left corner at canvas center (100,50) ---
    {
        let mut project = Project::new(canvas(200, 100));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, 100, 50, 0),
        );
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.transform.anchor = Vec2::new(0.0, 0.0);
        clip.transform.position = Animated::Static(Vec2::new(-0.5, -0.5));
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider = MockProvider::new().with("src", quadrant_rgba(100, 50, quadrants));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            200,
            100,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("anchor 0,0 render failed: {error}"),
        };
        // Anchor (0,0) at position (-0.5,-0.5): top-left at canvas (50, 25), clipped right/bottom.
        assert_pixel_close(
            &frame,
            200,
            20,
            10,
            [0, 0, 0, 0],
            0,
            "outside before anchor",
        );
        assert_pixel_close(&frame, 200, 70, 40, quadrants[0], 2, "anchor00 TL");
        assert_pixel_close(&frame, 200, 180, 40, quadrants[1], 2, "anchor00 TR");
        assert_pixel_close(&frame, 200, 70, 90, quadrants[2], 2, "anchor00 BL");
        assert_pixel_close(&frame, 200, 180, 90, quadrants[3], 2, "anchor00 BR");
    }

    // --- position partly offscreen: transparent outside, no edge smear/clamp ---
    {
        let mut project = Project::new(canvas(200, 100));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, 100, 50, 0),
        );
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.transform.position = Animated::Static(Vec2::new(0.8, 0.0));
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider = MockProvider::new().with("src", quadrant_rgba(100, 50, quadrants));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            200,
            100,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("offscreen render failed: {error}"),
        };
        assert_pixel_close(
            &frame,
            200,
            40,
            50,
            [0, 0, 0, 0],
            0,
            "offscreen left transparent",
        );
        assert_pixel_close(&frame, 200, 100, 70, quadrants[2], 2, "visible left-bottom");
        assert_pixel_close(
            &frame,
            200,
            190,
            70,
            quadrants[3],
            2,
            "visible right-bottom",
        );
        // Right side is clipped by the canvas, not stretched to fill it.
        assert_pixel_close(&frame, 200, 195, 20, quadrants[1], 2, "visible top-right");
    }

    // --- contain-fit 9:16 source into 16:9 canvas: pillarbox transparent margins, no stretch ---
    {
        let mut project = Project::new(canvas(320, 180));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, 90, 160, 0),
        );
        let clip = media_clip("clip", "src", 0, 1_000_000);
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider = MockProvider::new().with("src", quadrant_rgba(90, 160, quadrants));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            320,
            180,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("contain-fit render failed: {error}"),
        };
        // Displayed layer 101.25x180 centered -> x 109.375..210.625.
        assert_pixel_close(&frame, 320, 50, 90, [0, 0, 0, 0], 0, "left pillarbox");
        assert_pixel_close(&frame, 320, 270, 90, [0, 0, 0, 0], 0, "right pillarbox");
        assert_pixel_close(&frame, 320, 112, 45, quadrants[0], 2, "9:16 TL");
        assert_pixel_close(&frame, 320, 205, 45, quadrants[1], 2, "9:16 TR");
        assert_pixel_close(&frame, 320, 112, 135, quadrants[2], 2, "9:16 BL");
        assert_pixel_close(&frame, 320, 205, 135, quadrants[3], 2, "9:16 BR");
    }
}

#[test]
fn gpu_display_rotation_metadata_swaps_dimensions_and_rotates_pixels() {
    let (gpu, compositor) = setup();
    let quadrants = [
        [230_u8, 40, 40, 255], // coded TL
        [40, 220, 60, 255],    // coded TR
        [50, 70, 230, 255],    // coded BL
        [240, 220, 50, 255],   // coded BR
    ];
    // FFmpeg display-matrix convention: positive rotation_deg rotates the coded image
    // counter-clockwise for upright display; 90/270 swap displayed logical dimensions.
    let cases = [
        (
            90,
            true,
            quadrants[1],
            quadrants[3],
            quadrants[0],
            quadrants[2],
        ),
        (
            180,
            false,
            quadrants[3],
            quadrants[2],
            quadrants[1],
            quadrants[0],
        ),
        (
            270,
            true,
            quadrants[2],
            quadrants[0],
            quadrants[3],
            quadrants[1],
        ),
    ];
    for (rotation, swapped, expected_tl, expected_tr, expected_bl, expected_br) in cases {
        let mut project = Project::new(canvas(160, 90));
        let mut asset = media_asset("src", AssetKind::Image, 80, 40, 0);
        asset.metadata.rotation_deg = rotation;
        project.assets.insert(AssetId::from("src"), asset);
        let clip = media_clip("clip", "src", 0, 1_000_000);
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider = MockProvider::new().with("src", quadrant_rgba(80, 40, quadrants));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            160,
            90,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("rotation {rotation} render failed: {error}"),
        };
        if swapped {
            // Displayed 40x80 -> contain-fit height 90, width 45 centered at x 57.5..102.5.
            assert_pixel_close(&frame, 160, 25, 45, [0, 0, 0, 0], 0, "rotated pillarbox L");
            assert_pixel_close(&frame, 160, 135, 45, [0, 0, 0, 0], 0, "rotated pillarbox R");
            assert_pixel_close(&frame, 160, 70, 20, expected_tl, 2, "rotated TL");
            assert_pixel_close(&frame, 160, 90, 20, expected_tr, 2, "rotated TR");
            assert_pixel_close(&frame, 160, 70, 70, expected_bl, 2, "rotated BL");
            assert_pixel_close(&frame, 160, 90, 70, expected_br, 2, "rotated BR");
        } else {
            // Displayed 80x40 -> fit width 160, height 80, y offset 5..85.
            assert_pixel_close(&frame, 160, 80, 2, [0, 0, 0, 0], 0, "rot180 letterbox top");
            assert_pixel_close(&frame, 160, 40, 25, expected_tl, 2, "rot180 TL");
            assert_pixel_close(&frame, 160, 120, 25, expected_tr, 2, "rot180 TR");
            assert_pixel_close(&frame, 160, 40, 65, expected_bl, 2, "rot180 BL");
            assert_pixel_close(&frame, 160, 120, 65, expected_br, 2, "rot180 BR");
        }
    }
}

#[test]
fn gpu_animated_transform_opacity_disabled_clip_and_source_time_color() {
    let (gpu, compositor) = setup();
    let size = 200_u32;

    // --- keyframed position + opacity use clip-local time ---
    {
        let mut project = Project::new(canvas(size, size));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, 100, 100, 0),
        );
        let mut clip = media_clip("clip", "src", 1_000_000, 1_000_000);
        clip.transform.scale = Animated::Static(0.4);
        clip.transform.position = Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::new(-0.5, 0.0), Interpolation::Linear),
            Keyframe::new(500_000, Vec2::new(0.5, 0.0), Interpolation::Linear),
        ]);
        clip.transform.opacity = Animated::Keyframed(vec![
            Keyframe::new(0, 1.0, Interpolation::Linear),
            Keyframe::new(500_000, 0.0, Interpolation::Linear),
        ]);
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let color = [200_u8, 50, 50, 255];
        let mut provider_zero = MockProvider::new().with("src", solid_rgba(100, 100, color));
        let at_start = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            1_000_000,
            &mut provider_zero,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("t=0 render failed: {error}"),
        };
        // Layer 80x80 centered at x=50 spans 10..90; pixel 30,100 is inside opaque.
        assert_pixel_close(&at_start, size, 30, 100, color, 2, "keyframe start");
        assert_pixel_close(
            &at_start,
            size,
            130,
            100,
            [0, 0, 0, 0],
            0,
            "keyframe start outside",
        );
        let mut provider_mid = MockProvider::new().with("src", solid_rgba(100, 100, color));
        let at_mid = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            1_250_000,
            &mut provider_mid,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("mid render failed: {error}"),
        };
        // Midpoint local 250ms: x center=100 spans 60..140, opacity=0.5.
        assert_pixel_close(&at_mid, size, 30, 100, [0, 0, 0, 0], 0, "mid moved away");
        assert_pixel_close(
            &at_mid,
            size,
            130,
            100,
            [200, 50, 50, 128],
            2,
            "mid inside half alpha",
        );
        assert_pixel_close(
            &at_mid,
            size,
            80,
            100,
            [200, 50, 50, 128],
            2,
            "mid left inside",
        );
    }

    // --- disabled clip renders a fully transparent RGBA8 / black NV12 frame ---
    {
        let mut project = Project::new(canvas(80, 45));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, 80, 45, 0),
        );
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.enabled = false;
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider =
            MockProvider::new().with("src", solid_rgba(80, 45, [255, 255, 255, 255]));
        let rgba = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            80,
            45,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("disabled RGBA render failed: {error}"),
        };
        assert!(
            rgba.iter().all(|&byte| byte == 0),
            "disabled clip must produce fully zero RGBA8 bytes"
        );
        let nv12 = match compositor.render_nv12(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            80,
            46,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("disabled NV12 render failed: {error}"),
        };
        assert!(nv12.y.iter().all(|&value| value == 16));
        assert!(nv12.uv.iter().all(|&value| value == 128));
        assert!(provider.calls.is_empty());
    }

    // --- speed/source_in selects the provider timestamp rendered into pixels ---
    {
        struct TimeColorProvider {
            width: u32,
            height: u32,
            calls: Vec<i64>,
        }
        impl FrameProvider for TimeColorProvider {
            fn frame(&mut self, request: &FrameRequest<'_>) -> Result<DecodedFrame, MediaError> {
                self.calls.push(request.source_time_us);
                let ms = request.source_time_us.max(0) / 1000;
                let color = [
                    (ms & 0xFF) as u8,
                    ((ms >> 8) & 0xFF) as u8,
                    ((ms % 7) * 30) as u8,
                    255,
                ];
                Ok(solid_rgba(self.width, self.height, color))
            }
        }
        let width = 32_u32;
        let height = 32_u32;
        let mut project = Project::new(canvas(width, height));
        project.assets.insert(
            AssetId::from("vid"),
            media_asset("vid", AssetKind::Video, width, height, 10_000_000),
        );
        let mut clip = media_clip("clip", "vid", 1_000_000, 1_000_000);
        clip.source_in = 100_000;
        clip.speed = 2.0;
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider = TimeColorProvider {
            width,
            height,
            calls: Vec::new(),
        };
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            1_250_000,
            &mut provider,
            width,
            height,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("speed/source_in render failed: {error}"),
        };
        // source_time = 100_000 + round(250_000 * 2.0) = 600_000.
        assert_eq!(provider.calls, vec![600_000]);
        let ms = 600_i64;
        let expected = [
            (ms & 0xFF) as u8,
            ((ms >> 8) & 0xFF) as u8,
            ((ms % 7) * 30) as u8,
            255,
        ];
        assert_pixel_close(&frame, width, 16, 16, expected, 1, "speed/source_in color");
    }
}

#[test]
fn gpu_yuv_conversion_table_matches_f64_reference_for_matrices_ranges_and_formats() {
    let (gpu, compositor) = setup();
    let size = 8_u32;
    let colors: [[u8; 3]; 6] = [
        [0, 0, 0],
        [255, 255, 255],
        [255, 0, 0],
        [0, 255, 0],
        [0, 0, 255],
        [128, 96, 160],
    ];
    let matrices = [(ColorMatrix::Bt709, true), (ColorMatrix::Bt601, false)];
    let ranges = [(ColorRange::Limited, true), (ColorRange::Full, false)];
    let formats = ["nv12", "yuv420p", "p010"];
    for (matrix, matrix_bt709) in matrices {
        for (range, limited) in ranges {
            for format in formats {
                let bit_depth = if format == "p010" { 10_u32 } else { 8 };
                let scale = if bit_depth == 10 { 1023.0 } else { 255.0 };
                let (y_off, y_scale, uv_center, uv_scale) = if bit_depth == 10 {
                    if limited {
                        (64.0, 876.0, 512.0, 896.0)
                    } else {
                        (0.0, 1023.0, 512.0, 1023.0)
                    }
                } else if limited {
                    (16.0, 219.0, 128.0, 224.0)
                } else {
                    (0.0, 255.0, 128.0, 255.0)
                };
                let (kr, kb) = if matrix_bt709 {
                    (0.2126_f64, 0.0722_f64)
                } else {
                    (0.299_f64, 0.114_f64)
                };
                let kg = 1.0 - kr - kb;
                for rgb in colors {
                    let linear = [
                        srgb8_to_linear(rgb[0]),
                        srgb8_to_linear(rgb[1]),
                        srgb8_to_linear(rgb[2]),
                    ];
                    // SDR YUV codes carry display-referred sRGB values (unified input EOTF).
                    let r = srgb_encode(linear[0]);
                    let g = srgb_encode(linear[1]);
                    let b = srgb_encode(linear[2]);
                    let y = kr * r + kg * g + kb * b;
                    let cb = (b - y) / (2.0 * (1.0 - kb));
                    let cr = (r - y) / (2.0 * (1.0 - kr));
                    let y_code = (y_off + y_scale * y).round().clamp(0.0, scale) as u32;
                    let u_code = (uv_center + uv_scale * cb).round().clamp(0.0, scale) as u32;
                    let v_code = (uv_center + uv_scale * cr).round().clamp(0.0, scale) as u32;
                    let frame = match format {
                        "nv12" => solid_nv12(
                            size,
                            size,
                            y_code as u8,
                            u_code as u8,
                            v_code as u8,
                            color_meta(matrix, range),
                        ),
                        "yuv420p" => solid_yuv420p(
                            size,
                            size,
                            y_code as u8,
                            u_code as u8,
                            v_code as u8,
                            color_meta(matrix, range),
                        ),
                        _ => solid_p010(
                            size,
                            size,
                            y_code as u16,
                            u_code as u16,
                            v_code as u16,
                            color_meta(matrix, range),
                        ),
                    };
                    let rendered = render_single_frame(&gpu, &compositor, size, size, frame);
                    let expected = expected_yuv_display(
                        f64::from(y_code),
                        f64::from(u_code),
                        f64::from(v_code),
                        matrix_bt709,
                        limited,
                        bit_depth,
                    );
                    let actual = pixel_rgba(&rendered, size, 4, 4);
                    for channel in 0..3 {
                        assert!(
                            actual[channel].abs_diff(expected[channel]) <= 2,
                            "{format} matrix={matrix:?} range={range:?} rgb={rgb:?}: channel {channel} actual {actual:?} expected {expected:?} (codes {y_code},{u_code},{v_code})"
                        );
                    }
                    assert_eq!(actual[3], 255);
                }
            }
        }
    }

    // Exact black/white codes for every format, matrix, and range.
    // P010 fixtures use the raw MSB-aligned u16 LE hand-off contract (`code << 6`); the
    // helper accepts 10-bit code values (0..=1023) and shifts them.
    for matrix in [ColorMatrix::Bt709, ColorMatrix::Bt601] {
        for (range, limited) in [(ColorRange::Limited, true), (ColorRange::Full, false)] {
            for format in ["nv12", "yuv420p", "p010"] {
                let is_10 = format == "p010";
                let (black_codes, white_codes, scale) = if is_10 {
                    if limited {
                        ((64_u32, 512, 512), (940_u32, 512, 512), 1023.0)
                    } else {
                        ((0_u32, 512, 512), (1023_u32, 512, 512), 1023.0)
                    }
                } else if limited {
                    ((16_u32, 128, 128), (235_u32, 128, 128), 255.0)
                } else {
                    ((0_u32, 128, 128), (255_u32, 128, 128), 255.0)
                };
                let _ = scale;
                for (codes, expected_rgba, label) in [
                    (black_codes, [0_u8, 0, 0, 255], "black"),
                    (white_codes, [255_u8, 255, 255, 255], "white"),
                ] {
                    let frame = match format {
                        "nv12" => solid_nv12(
                            size,
                            size,
                            codes.0 as u8,
                            codes.1 as u8,
                            codes.2 as u8,
                            color_meta(matrix, range),
                        ),
                        "yuv420p" => solid_yuv420p(
                            size,
                            size,
                            codes.0 as u8,
                            codes.1 as u8,
                            codes.2 as u8,
                            color_meta(matrix, range),
                        ),
                        _ => solid_p010(
                            size,
                            size,
                            codes.0 as u16,
                            codes.1 as u16,
                            codes.2 as u16,
                            color_meta(matrix, range),
                        ),
                    };
                    let rendered = render_single_frame(&gpu, &compositor, size, size, frame);
                    let actual = pixel_rgba(&rendered, size, 4, 4);
                    assert_eq!(
                        actual, expected_rgba,
                        "{format} {matrix:?} {range:?} {label} must use exact codes {codes:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn gpu_unknown_hd_matrix_and_gray_srgb_transfer() {
    let (gpu, compositor) = setup();

    // Unknown matrix on an HD frame (1280x720) selects BT.709, not BT.601.
    let width = 1280_u32;
    let height = 720_u32;
    let frame = solid_nv12(
        width,
        height,
        126,
        150,
        195,
        color_meta(ColorMatrix::Unknown, ColorRange::Limited),
    );
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    let mut provider = MockProvider::new().with("src", frame);
    let rendered = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("unknown HD render failed: {error}"),
    };
    let actual = pixel_rgba(&rendered, width, 640, 360);
    let expected_709 = expected_yuv_display(126.0, 150.0, 195.0, true, true, 8);
    let expected_601 = expected_yuv_display(126.0, 150.0, 195.0, false, true, 8);
    for channel in 0..3 {
        assert!(
            actual[channel].abs_diff(expected_709[channel]) <= 2,
            "Unknown HD must decode with BT.709: actual {actual:?}, expected {expected_709:?}"
        );
    }
    assert!(
        actual
            .iter()
            .zip(expected_601.iter())
            .any(|(a, b)| a.abs_diff(*b) > 4),
        "BT.601 fallback would be visibly different from BT.709 here"
    );

    // Gray8 is treated as sRGB-encoded: export NV12 Y follows the display-referred sRGB
    // decode -> sRGB OETF path, distinguishing it from the removed BT.709 camera OETF branch.
    let gray_project = project_with_tracks(
        16,
        16,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    let mut gray_project = gray_project;
    gray_project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 16, 16, 0),
    );
    let mut gray_provider = MockProvider::new().with("src", solid_gray(16, 16, 77));
    let rgba = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &gray_project,
        0,
        &mut gray_provider,
        16,
        16,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("gray RGBA render failed: {error}"),
    };
    assert_pixel_close(&rgba, 16, 8, 8, [77, 77, 77, 255], 1, "gray sRGB roundtrip");
    let mut gray_provider_nv12 = MockProvider::new().with("src", solid_gray(16, 16, 77));
    let nv12 = match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &gray_project,
        0,
        &mut gray_provider_nv12,
        16,
        16,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("gray NV12 render failed: {error}"),
    };
    let linear_srgb = srgb_decode(77.0 / 255.0);
    // SDR output is display-referred sRGB: sRGB decode -> sRGB OETF round-trips code 77 to
    // Y = 16 + 219 * (77/255) ~= 82. The removed BT.709 camera OETF branch encoded the linear
    // light differently and landed near Y ~= 69.
    let expected_y = (16.0 + 219.0 * srgb_encode(linear_srgb)).round() as u8;
    let bt709_branch_y = (16.0 + 219.0 * bt709_oetf(linear_srgb)).round() as u8;
    assert!(expected_y.abs_diff(bt709_branch_y) > 5);
    for &value in &nv12.y {
        assert!(
            value.abs_diff(expected_y) <= 2,
            "Gray8 export Y {value} != sRGB-path expected {expected_y} (BT.709 camera OETF branch would be {bt709_branch_y})"
        );
    }
    assert!(nv12.uv.iter().all(|&value| value == 128));
}

fn placeholder_expected(height: u32, x: u32, y: u32) -> [u8; 4] {
    let period = (f64::from(height) / 32.0).max(1.0);
    let px = f64::from(x) + 0.5;
    let py = f64::from(y) + 0.5;
    let phase = (px + py) / period;
    let f = phase - phase.floor();
    // `fwidth(phase)` = |dpdx(phase)| + |dpdy(phase)| = 2 / period for the 45-degree pattern.
    let fw = (2.0 / period).max(1.0e-4);
    let edge_width = (fw * 0.25).clamp(1.0e-4, 0.25);
    let edge_distance = (f - 0.5).abs().min(f.min(1.0 - f));
    let light = if f >= 0.5 { 1.0 } else { 0.0 };
    let t = (edge_distance / edge_width).clamp(0.0, 1.0);
    let smooth = t * t * (3.0 - 2.0 * t);
    let stripe = 0.5 + (light - 0.5) * smooth;
    let linear = [
        0.055 + (0.14 - 0.055) * stripe,
        0.055 + (0.14 - 0.055) * stripe,
        0.065 + (0.17 - 0.065) * stripe,
    ];
    [
        linear_to_srgb8(linear[0]),
        linear_to_srgb8(linear[1]),
        linear_to_srgb8(linear[2]),
        255,
    ]
}

#[test]
fn placeholder_exact_stripe_pattern_and_colors() {
    let (gpu, compositor) = setup();
    let width = 160_u32;
    let height = 90_u32;
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    // Text clip placeholder fills the canvas with deterministic 45-degree stripes.
    project.timeline.tracks[0].clips = vec![Clip::new_text(
        ClipId::from("t"),
        kerframe_core::TextClipData::plain("placeholder"),
        0,
        1_000_000,
    )];
    let mut provider = MockProvider::new();
    let frame = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("placeholder render failed: {error}"),
    };
    let dark = placeholder_expected(height, 0, 0);
    let mut saw_dark = false;
    let mut saw_light = false;
    for y in 0..height {
        for x in 0..width {
            let expected = placeholder_expected(height, x, y);
            let actual = pixel_rgba(&frame, width, x, y);
            // Colors are the exact sRGB encodings of the shader's anti-aliased stripe formula;
            // allow at most two codes of f32/f64 rounding difference.
            for channel in 0..3 {
                assert!(
                    actual[channel].abs_diff(expected[channel]) <= 2,
                    "placeholder pixel ({x},{y}) channel {channel}: actual {actual:?}, expected {expected:?}"
                );
            }
            assert_eq!(actual[3], 255, "placeholder must be opaque");
            if actual == expected {
                if expected == dark {
                    saw_dark = true;
                } else {
                    saw_light = true;
                }
            }
        }
    }
    assert!(
        saw_dark && saw_light,
        "both placeholder stripe colors must appear"
    );
}

#[test]
fn gpu_alpha_over_alpha_premultiplied_overlap_has_no_dark_halo() {
    let (gpu, compositor) = setup();
    let size = 64_u32;

    // Two semi-transparent layers overlapping over a transparent canvas (W3C source-over).
    {
        let bg = [40_u8, 80, 160, 128];
        let fg = [220_u8, 180, 60, 128];
        let mut project = Project::new(canvas(size, size));
        project.assets.insert(
            AssetId::from("bg"),
            media_asset("bg", AssetKind::Image, size, size, 0),
        );
        project.assets.insert(
            AssetId::from("fg"),
            media_asset("fg", AssetKind::Image, size, size, 0),
        );
        project.timeline.tracks = vec![
            track(
                "bg",
                TrackKind::Video,
                vec![media_clip("bg-clip", "bg", 0, 1_000_000)],
            ),
            track(
                "fg",
                TrackKind::Video,
                vec![media_clip("fg-clip", "fg", 0, 1_000_000)],
            ),
        ];
        let mut provider = MockProvider::new()
            .with("bg", solid_rgba(size, size, bg))
            .with("fg", solid_rgba(size, size, fg));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("alpha overlap render failed: {error}"),
        };
        let d = linear_premul(bg);
        let s = linear_premul(fg);
        let mut expected = [0.0_f64; 4];
        let sa = s[3];
        let da = d[3];
        for channel in 0..3 {
            expected[channel] = s[channel] + d[channel] * (1.0 - sa);
        }
        expected[3] = sa + da * (1.0 - sa);
        let expected_rgba = linear_to_straight_srgb8(expected);
        assert_pixel_close(&frame, size, 32, 32, expected_rgba, 2, "alpha-over-alpha");
    }

    // Semi-transparent white layer with rounded corners: partial SDF coverage must keep straight
    // RGB white (unpremultiplied output) with no dark fringe at the anti-aliased edge.
    {
        let mut project = single_layer_project(size);
        project.timeline.tracks[0].clips[0]
            .layer_params
            .corner_radius = Animated::Static(0.25);
        let mut provider =
            MockProvider::new().with("src", solid_rgba(size, size, [255, 255, 255, 128]));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("rounded translucent render failed: {error}"),
        };
        let mut partial_edge = 0_usize;
        for y in 0..size {
            for x in 0..size {
                let pixel = pixel_rgba(&frame, size, x, y);
                if pixel[3] > 0 {
                    for channel in 0..3 {
                        assert!(
                            pixel[channel] >= 250,
                            "translucent white pixel ({x},{y}) has dark fringe RGB: {pixel:?}"
                        );
                    }
                    if pixel[3] < 120 {
                        partial_edge += 1;
                    }
                }
            }
        }
        assert!(
            partial_edge > 0,
            "rounded translucent layer must have partial-coverage edge pixels"
        );
        assert_pixel_close(
            &frame,
            size,
            32,
            32,
            [255, 255, 255, 128],
            2,
            "translucent interior",
        );
    }
}

fn single_layer_project(size: u32) -> Project {
    let mut project = Project::new(canvas(size, size));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, size, size, 0),
    );
    project.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "src", 0, 1_000_000)],
    )];
    project
}

#[test]
fn awkward_322x182_rgba_and_nv12_rows_have_no_skew_or_padding_bug() {
    let (gpu, compositor) = setup();
    let width = 322_u32;
    let height = 182_u32;

    fn color_at(x: u32, y: u32) -> [u8; 4] {
        let quad = usize::from(x >= 161) + 2 * usize::from(y >= 91);
        let bases = [
            [200_i32, 40, 60],
            [40, 190, 80],
            [60, 80, 220],
            [220, 190, 40],
        ];
        let base = bases[quad];
        let row = ((y % 17) * 7) as i32;
        let col = ((x % 13) * 5) as i32;
        [
            (base[0] - row / 3).clamp(7, 255) as u8,
            (base[1] + col / 2 - row / 4).clamp(7, 255) as u8,
            (base[2] + row / 5).clamp(7, 255) as u8,
            255,
        ]
    }

    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&color_at(x, y));
        }
    }
    let source = DecodedFrame::rgba8(width, height, data, ColorMetadata::default(), 0);
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("clip", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );

    let mut provider = MockProvider::new().with("src", source.clone());
    let rgba = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("322x182 RGBA render failed: {error}"),
    };
    assert_eq!(rgba.len(), (width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let actual = pixel_rgba(&rgba, width, x, y);
            let expected = color_at(x, y);
            for channel in 0..4 {
                assert!(
                    actual[channel].abs_diff(expected[channel]) <= 1,
                    "322x182 RGBA ({x},{y}) channel {channel}: actual {actual:?}, expected {expected:?}"
                );
            }
        }
    }

    let mut provider_nv12 = MockProvider::new().with("src", source.clone());
    let nv12 = match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider_nv12,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("322x182 NV12 render failed: {error}"),
    };
    assert_eq!(nv12.y.len(), (width * height) as usize);
    assert_eq!(nv12.uv.len(), (width * height / 2) as usize);
    assert_eq!(nv12.y.len(), 322 * 182);
    assert_eq!(nv12.uv.len(), 161 * 91 * 2);

    // Independent f64 reference: display-referred sRGB OETF + BT.709 luma matrix, limited
    // range. Chroma is left-sited (AVCHROMA_LOC_LEFT): a 2-luma-px box low-pass centered on
    // luma column 2*bx gives horizontal weights [1/4, 1/2, 1/4] over columns (2*bx-1, 2*bx,
    // 2*bx+1) with clamp-to-edge, averaged equally over the two luma rows.
    let srgb_linear: Vec<f64> = (0..=255)
        .map(|value| srgb8_to_linear(value as u8))
        .collect();
    let mut expected_y = vec![0_u8; (width * height) as usize];
    let mut expected_y10 = vec![0_i32; (width * height) as usize];
    let mut expected_uv = vec![0_u8; (width * height / 2) as usize];
    let mut expected_uv10 = vec![0_i32; (width / 2 * height / 2 * 2) as usize];
    for y in 0..height {
        for x in 0..width {
            let c = color_at(x, y);
            let ycc = linear_rgb_to_nv12_codes([
                srgb_linear[usize::from(c[0])],
                srgb_linear[usize::from(c[1])],
                srgb_linear[usize::from(c[2])],
            ]);
            let y_prime = (ycc.0 - 16.0) / 219.0;
            expected_y[(y * width + x) as usize] = ycc.0.round().clamp(0.0, 255.0) as u8;
            expected_y10[(y * width + x) as usize] = (64.0 + 876.0 * y_prime).round() as i32;
        }
    }
    for by in 0..height / 2 {
        for bx in 0..width / 2 {
            let mut cb_sum = 0.0_f64;
            let mut cr_sum = 0.0_f64;
            for dy in 0..2 {
                let y = by * 2 + dy;
                for (dx, weight) in [(-1_i32, 0.25_f64), (0, 0.5), (1, 0.25)] {
                    let x =
                        (i64::from(bx) * 2 + i64::from(dx)).clamp(0, i64::from(width) - 1) as u32;
                    let c = color_at(x, y);
                    let ycc = linear_rgb_to_nv12_codes([
                        srgb_linear[usize::from(c[0])],
                        srgb_linear[usize::from(c[1])],
                        srgb_linear[usize::from(c[2])],
                    ]);
                    cb_sum += weight * (ycc.1 - 128.0) / 224.0;
                    cr_sum += weight * (ycc.2 - 128.0) / 224.0;
                }
            }
            let cb = cb_sum / 2.0;
            let cr = cr_sum / 2.0;
            let u = (128.0 + 224.0 * cb).round().clamp(0.0, 255.0) as u8;
            let v = (128.0 + 224.0 * cr).round().clamp(0.0, 255.0) as u8;
            let index = ((by * (width / 2) + bx) * 2) as usize;
            expected_uv[index] = u;
            expected_uv[index + 1] = v;
            expected_uv10[index] = (512.0 + 896.0 * cb).round() as i32;
            expected_uv10[index + 1] = (512.0 + 896.0 * cr).round() as i32;
        }
    }
    let mut max_y_diff = 0_u8;
    for (index, (&actual, &expected)) in nv12.y.iter().zip(expected_y.iter()).enumerate() {
        max_y_diff = max_y_diff.max(actual.abs_diff(expected));
        if actual.abs_diff(expected) > 2 {
            let x = (index as u32) % width;
            let y = (index as u32) / width;
            panic!("322x182 NV12 luma skew at ({x},{y}): actual {actual}, expected {expected}");
        }
    }
    let mut max_uv_diff = 0_u8;
    for (index, (&actual, &expected)) in nv12.uv.iter().zip(expected_uv.iter()).enumerate() {
        max_uv_diff = max_uv_diff.max(actual.abs_diff(expected));
        assert!(
            actual.abs_diff(expected) <= 2,
            "322x182 NV12 chroma skew at uv index {index}: actual {actual}, expected {expected}"
        );
    }
    assert!(
        max_y_diff <= 2 && max_uv_diff <= 2,
        "322x182 NV12 tolerance exceeded: Y max {max_y_diff}, UV max {max_uv_diff}"
    );

    // 10-bit planar output at 322x182 has an odd chroma row stride (W/2 = 161): dense u16
    // packing via atomicOr must stay aligned without row padding or sample drift.
    let mut provider_10 = MockProvider::new().with("src", source);
    let frame10 = match compositor.render_yuv420p10(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider_10,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("322x182 10-bit render failed: {error}"),
    };
    assert_eq!(frame10.y.len(), 322 * 182);
    assert_eq!(frame10.u.len(), 161 * 91);
    assert_eq!(frame10.v.len(), 161 * 91);
    assert_eq!(
        frame10.to_le_bytes().len(),
        (322 * 182 * 3) as usize,
        "yuv420p10le dense frame size"
    );
    for (index, (&actual, &expected)) in frame10.y.iter().zip(expected_y10.iter()).enumerate() {
        assert!(
            (i32::from(actual) - expected).abs() <= 2,
            "322x182 Y10 skew at index {index}: actual {actual}, expected {expected}"
        );
    }
    for (index, (&u, &v)) in frame10.u.iter().zip(frame10.v.iter()).enumerate() {
        let expected_u = expected_uv10[index * 2];
        let expected_v = expected_uv10[index * 2 + 1];
        assert!(
            (i32::from(u) - expected_u).abs() <= 2 && (i32::from(v) - expected_v).abs() <= 2,
            "322x182 UV10 skew at sample {index}: actual ({u}, {v}), expected ({expected_u}, {expected_v})"
        );
    }
}

fn render_frame_on(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    compositor: &Compositor,
    width: u32,
    height: u32,
    frame: DecodedFrame,
) -> Vec<u8> {
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    let mut provider = MockProvider::new().with("src", frame);
    match compositor.render_rgba8(device, queue, &project, 0, &mut provider, width, height) {
        Ok(rendered) => rendered,
        Err(error) => panic!("render failed: {error}"),
    }
}

fn headless_device_without_features() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let mut last_error = String::new();
    let attempts = [
        (wgpu::PowerPreference::HighPerformance, false),
        (wgpu::PowerPreference::None, false),
        (wgpu::PowerPreference::None, true),
    ];
    for (power_preference, force_fallback_adapter) in attempts {
        let options = wgpu::RequestAdapterOptions {
            power_preference,
            force_fallback_adapter,
            compatible_surface: None,
        };
        match pollster::block_on(instance.request_adapter(&options)) {
            Ok(adapter) => {
                let required_limits =
                    wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
                let (device, queue) =
                    match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                        label: Some("kerframe-render-no-features-test"),
                        required_features: wgpu::Features::empty(),
                        required_limits,
                        memory_hints: wgpu::MemoryHints::Performance,
                        ..wgpu::DeviceDescriptor::default()
                    })) {
                        Ok(pair) => pair,
                        Err(error) => panic!("no-feature device request failed: {error}"),
                    };
                assert!(
                    !device
                        .features()
                        .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
                    "fallback test device must not enable TEXTURE_FORMAT_16BIT_NORM"
                );
                return (device, queue);
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    panic!("headless adapter unavailable for fallback test: {last_error}");
}

#[test]
fn odd_dimension_inputs_clamp_loads_for_all_formats() {
    let (gpu, compositor) = setup();
    let width = 5_u32;
    let height = 3_u32;

    let nv12 = render_single_frame(
        &gpu,
        &compositor,
        width,
        height,
        solid_nv12(
            width,
            height,
            126,
            150,
            195,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected = expected_yuv_display(126.0, 150.0, 195.0, true, true, 8);
    for y in 0..height {
        for x in 0..width {
            assert_pixel_close(
                &nv12,
                width,
                x,
                y,
                [expected[0], expected[1], expected[2], 255],
                3,
                "odd NV12 clamp",
            );
        }
    }

    let yuv420p = render_single_frame(
        &gpu,
        &compositor,
        width,
        height,
        solid_yuv420p(
            width,
            height,
            126,
            150,
            195,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    for y in 0..height {
        for x in 0..width {
            assert_pixel_close(
                &yuv420p,
                width,
                x,
                y,
                [expected[0], expected[1], expected[2], 255],
                3,
                "odd YUV420P clamp",
            );
        }
    }

    let yuva = render_single_frame(
        &gpu,
        &compositor,
        width,
        height,
        solid_yuva420p(
            width,
            height,
            180,
            120,
            150,
            128,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected_yuva = expected_yuv_display(180.0, 120.0, 150.0, true, true, 8);
    for y in 0..height {
        for x in 0..width {
            assert_pixel_close(
                &yuva,
                width,
                x,
                y,
                [expected_yuva[0], expected_yuva[1], expected_yuva[2], 128],
                3,
                "odd YUVA420P clamp",
            );
        }
    }

    let p010 = render_single_frame(
        &gpu,
        &compositor,
        width,
        height,
        solid_p010(
            width,
            height,
            512,
            600,
            700,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected_p010 = expected_yuv_display(512.0, 600.0, 700.0, true, true, 10);
    for y in 0..height {
        for x in 0..width {
            assert_pixel_close(
                &p010,
                width,
                x,
                y,
                [expected_p010[0], expected_p010[1], expected_p010[2], 255],
                3,
                "odd P010 clamp",
            );
        }
    }

    let gray = render_single_frame(
        &gpu,
        &compositor,
        width,
        height,
        solid_gray(width, height, 77),
    );
    for y in 0..height {
        for x in 0..width {
            assert_pixel_close(&gray, width, x, y, [77, 77, 77, 255], 1, "odd Gray clamp");
        }
    }

    let rgba = render_single_frame(
        &gpu,
        &compositor,
        width,
        height,
        solid_rgba(width, height, [200, 100, 50, 255]),
    );
    for y in 0..height {
        for x in 0..width {
            assert_pixel_close(&rgba, width, x, y, [200, 100, 50, 255], 1, "odd RGBA clamp");
        }
    }
}

#[test]
fn bilinear_chroma_upsampling_uses_left_sited_offset() {
    let (gpu, compositor) = setup();
    let meta = color_meta(ColorMatrix::Bt709, ColorRange::Limited);

    // NV12 4x2: luma constant 126, one chroma row with U codes 128 and 200.
    let nv12 = DecodedFrame::new(
        4,
        2,
        PixelFormat::Nv12,
        vec![
            Plane::new(vec![126; 8], 4),
            Plane::new(vec![128, 128, 200, 128], 4),
        ],
        meta,
        0,
    );
    let rendered = render_single_frame(&gpu, &compositor, 4, 2, nv12);
    // AVCHROMA_LOC_LEFT offset +0.25: texel center j sits at j+0.5, so even luma pixels
    // p=2*j co-site with texel center j (u=128 / u=200), odd p=1 lies halfway (u=164), and
    // the right edge p=3 clamps to the last texel (u=200).
    for (x, effective_u) in [(0_u32, 128.0), (1, 164.0), (2, 200.0), (3, 200.0)] {
        let expected = expected_yuv_display(126.0, effective_u, 128.0, true, true, 8);
        assert_pixel_close(
            &rendered,
            4,
            x,
            0,
            [expected[0], expected[1], expected[2], 255],
            3,
            "NV12 bilinear chroma",
        );
    }
    let blend = pixel_rgba(&rendered, 4, 1, 0);
    let left = pixel_rgba(&rendered, 4, 0, 0);
    let right = pixel_rgba(&rendered, 4, 2, 0);
    assert!(
        blend[2].abs_diff(left[2]) > 10 && blend[2].abs_diff(right[2]) > 10,
        "pixel x=1 must be a bilinear blend between the two chroma texels: left {left:?}, blend {blend:?}, right {right:?}"
    );

    // P010 4x2 uses the same bilinear siting (hardware unorm or manual u32 fallback).
    let y_word = (512_u16 << 6).to_le_bytes();
    let mut y_bytes = Vec::new();
    for _ in 0..8 {
        y_bytes.extend_from_slice(&y_word);
    }
    let mut uv_bytes = Vec::new();
    for (u_code, v_code) in [(512_u16, 512_u16), (800, 512)] {
        uv_bytes.extend_from_slice(&(u_code << 6).to_le_bytes());
        uv_bytes.extend_from_slice(&(v_code << 6).to_le_bytes());
    }
    let p010 = DecodedFrame::new(
        4,
        2,
        PixelFormat::P010,
        vec![Plane::new(y_bytes, 8), Plane::new(uv_bytes, 8)],
        meta,
        0,
    );
    let rendered_p010 = render_single_frame(&gpu, &compositor, 4, 2, p010);
    for (x, effective_u) in [(0_u32, 512.0), (1, 656.0), (2, 800.0), (3, 800.0)] {
        let expected = expected_yuv_display(512.0, effective_u, 512.0, true, true, 10);
        assert_pixel_close(
            &rendered_p010,
            4,
            x,
            0,
            [expected[0], expected[1], expected[2], 255],
            3,
            "P010 bilinear chroma",
        );
    }
}

#[test]
fn p010_unorm_and_u32_fallback_render_consistently() {
    let (gpu, compositor) = setup();
    let (fallback_device, fallback_queue) = headless_device_without_features();
    let fallback_compositor = match Compositor::new(&fallback_device) {
        Ok(compositor) => compositor,
        Err(error) => panic!("fallback compositor pipeline creation failed: {error}"),
    };
    let meta = color_meta(ColorMatrix::Bt709, ColorRange::Limited);

    // Solid frame: both the hardware unorm path (when available) and the u32 fallback must
    // decode the raw MSB-aligned words `code << 6` to the same expected display color.
    let solid = solid_p010(8, 8, 512, 600, 700, meta);
    let expected = expected_yuv_display(512.0, 600.0, 700.0, true, true, 10);
    let expected_pixel = [expected[0], expected[1], expected[2], 255];
    let normal_solid = render_single_frame(&gpu, &compositor, 8, 8, solid.clone());
    assert_pixel_close(
        &normal_solid,
        8,
        4,
        4,
        expected_pixel,
        3,
        "P010 normal device solid",
    );
    let fallback_solid = render_frame_on(
        &fallback_device,
        &fallback_queue,
        &fallback_compositor,
        8,
        8,
        solid,
    );
    assert_pixel_close(
        &fallback_solid,
        8,
        4,
        4,
        expected_pixel,
        3,
        "P010 u32 fallback solid",
    );
    assert_frame_close(
        &normal_solid,
        &fallback_solid,
        1,
        45.0,
        "P010 unorm vs fallback solid",
    );

    // Non-uniform 6x4 frame with odd chroma row and varying luma/chroma: bilinear chroma and
    // clamping must agree between the two paths.
    let width = 6_u32;
    let height = 4_u32;
    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    let mut y_bytes = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let code = 64_u16 + ((x * 53 + y * 97) % 800) as u16;
            y_bytes.extend_from_slice(&((code & 0x03ff) << 6).to_le_bytes());
        }
    }
    let mut uv_bytes = Vec::new();
    for cy in 0..chroma_h {
        for cx in 0..chroma_w {
            let u_code = 100_u16 + ((cx * 90 + cy * 40) % 800) as u16;
            let v_code = 100_u16 + ((cy * 120 + cx * 55 + 300) % 800) as u16;
            uv_bytes.extend_from_slice(&((u_code & 0x03ff) << 6).to_le_bytes());
            uv_bytes.extend_from_slice(&((v_code & 0x03ff) << 6).to_le_bytes());
        }
    }
    let varied = DecodedFrame::new(
        width,
        height,
        PixelFormat::P010,
        vec![
            Plane::new(y_bytes, (width * 2) as usize),
            Plane::new(uv_bytes, (chroma_w * 4) as usize),
        ],
        meta,
        0,
    );
    let normal_varied = render_single_frame(&gpu, &compositor, width, height, varied.clone());
    let fallback_varied = render_frame_on(
        &fallback_device,
        &fallback_queue,
        &fallback_compositor,
        width,
        height,
        varied,
    );
    assert_frame_close(
        &normal_varied,
        &fallback_varied,
        2,
        40.0,
        "P010 unorm vs fallback varying frame",
    );
}

fn crop_pattern_frame(width: u32, height: u32, inside: (u32, u32, u32, u32)) -> DecodedFrame {
    let inside_color = [20_u8, 60, 255, 200];
    let outside_color = [255_u8, 0, 255, 255];
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            if x >= inside.0 && x < inside.1 && y >= inside.2 && y < inside.3 {
                data.extend_from_slice(&inside_color);
            } else {
                data.extend_from_slice(&outside_color);
            }
        }
    }
    DecodedFrame::rgba8(width, height, data, ColorMetadata::default(), 0)
}

#[test]
fn crop_edge_half_texel_clamp_prevents_bleed_from_outside_crop() {
    let (gpu, compositor) = setup();

    // --- no display rotation: half-pixel shifted crop edges land between output pixels ---
    {
        let size = 64_u32;
        let mut project = Project::new(canvas(size, size));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, size, size, 0),
        );
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.crop = Crop {
            left: 0.25,
            right: 0.25,
            top: 0.25,
            bottom: 0.25,
        };
        // Shift the layer by half an output pixel so crop edges sit on pixel centres and get
        // 50% anti-aliased coverage, which exposes bilinear bleed without the half-texel clamp.
        clip.transform.position = Animated::Static(Vec2::new(1.0 / 64.0, 1.0 / 64.0));
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider =
            MockProvider::new().with("src", crop_pattern_frame(size, size, (16, 48, 16, 48)));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("crop bleed render failed: {error}"),
        };
        // Boundary pixels have partial coverage; they must carry the inside color only, never
        // magenta bleed from outside the crop.
        for (x, y, label) in [
            (16_u32, 32_u32, "left edge"),
            (32, 16, "top edge"),
            (48, 32, "right edge"),
            (32, 48, "bottom edge"),
        ] {
            assert_pixel_close(&frame, size, x, y, [20, 60, 255, 100], 3, label);
        }
        assert_pixel_close(&frame, size, 32, 32, [20, 60, 255, 200], 2, "interior");
        assert_pixel_close(&frame, size, 4, 4, [0, 0, 0, 0], 0, "trimmed transparent");
        // Every visible pixel inside the cropped quad keeps the inside hue (no red/magenta cast).
        for y in 0..size {
            for x in 0..size {
                let px = pixel_rgba(&frame, size, x, y);
                if px[3] > 8 {
                    assert!(
                        px[0] < 80,
                        "crop edge pixel ({x},{y}) has magenta bleed: {px:?}"
                    );
                }
            }
        }
    }

    // --- 90-degree display rotation: displayed/coded texture dimensions are swapped ---
    {
        let canvas_size = 80_u32;
        let mut project = Project::new(canvas(canvas_size, canvas_size));
        let mut asset = media_asset("src", AssetKind::Image, 80, 40, 0);
        asset.metadata.rotation_deg = 90;
        project.assets.insert(AssetId::from("src"), asset);
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.crop = Crop {
            left: 0.25,
            right: 0.25,
            top: 0.25,
            bottom: 0.25,
        };
        clip.transform.position = Animated::Static(Vec2::new(1.0 / 80.0, 1.0 / 80.0));
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider =
            MockProvider::new().with("src", crop_pattern_frame(80, 40, (20, 60, 10, 30)));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            canvas_size,
            canvas_size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("rotated crop bleed render failed: {error}"),
        };
        for (x, y, label) in [
            (30_u32, 40_u32, "rotated left edge"),
            (40, 20, "rotated top edge"),
            (50, 40, "rotated right edge"),
            (40, 60, "rotated bottom edge"),
        ] {
            assert_pixel_close(&frame, canvas_size, x, y, [20, 60, 255, 100], 3, label);
        }
        assert_pixel_close(
            &frame,
            canvas_size,
            40,
            40,
            [20, 60, 255, 200],
            2,
            "rotated interior",
        );
        assert_pixel_close(
            &frame,
            canvas_size,
            4,
            4,
            [0, 0, 0, 0],
            0,
            "rotated trimmed transparent",
        );
        for y in 0..canvas_size {
            for x in 0..canvas_size {
                let px = pixel_rgba(&frame, canvas_size, x, y);
                if px[3] > 8 {
                    assert!(
                        px[0] < 80,
                        "rotated crop edge pixel ({x},{y}) has magenta bleed: {px:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn semi_transparent_border_reveals_source_instead_of_punching_a_hole() {
    let (gpu, compositor) = setup();
    let size = 96_u32;
    let bg_srgb = [40_u8, 80, 160, 255];
    let fg_srgb = [220_u8, 60, 40, 255];
    let border_srgb = [30_u8, 200, 80];
    let border_alpha = 0.5_f32;

    let render = |border_width: f32| -> Vec<u8> {
        let mut project = Project::new(canvas(size, size));
        project.assets.insert(
            AssetId::from("bg"),
            media_asset("bg", AssetKind::Image, size, size, 0),
        );
        project.assets.insert(
            AssetId::from("fg"),
            media_asset("fg", AssetKind::Image, size, size, 0),
        );
        project.timeline.tracks = vec![
            track(
                "bg",
                TrackKind::Video,
                vec![media_clip("bg-clip", "bg", 0, 1_000_000)],
            ),
            track(
                "fg",
                TrackKind::Video,
                vec![media_clip("fg-clip", "fg", 0, 1_000_000)],
            ),
        ];
        let fg_clip = &mut project.timeline.tracks[1].clips[0];
        fg_clip.transform.scale = Animated::Static(0.5);
        fg_clip.layer_params = LayerParams {
            corner_radius: Animated::Static(0.0),
            border_width: Animated::Static(border_width),
            border_color: Rgba::new(
                f32::from(border_srgb[0]) / 255.0,
                f32::from(border_srgb[1]) / 255.0,
                f32::from(border_srgb[2]) / 255.0,
                border_alpha,
            ),
        };
        let mut provider = MockProvider::new()
            .with("bg", solid_rgba(size, size, bg_srgb))
            .with("fg", solid_rgba(size, size, fg_srgb));
        match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("border render failed: {error}"),
        }
    };

    let frame = render(0.15);
    let bg = linear_premul(bg_srgb);
    let fg = linear_premul(fg_srgb);
    let a = f64::from(border_alpha);
    let border = [
        srgb8_to_linear(border_srgb[0]) * a,
        srgb8_to_linear(border_srgb[1]) * a,
        srgb8_to_linear(border_srgb[2]) * a,
        a,
    ];
    // Border-over: semi-transparent border composited over the opaque source, then over the
    // opaque background (source contributes (1 - border_alpha), alpha stays 1).
    let mut expected = [0_u8; 4];
    let mut old_hole = [0_u8; 4];
    for channel in 0..3 {
        let over_source = border[channel] + fg[channel] * (1.0 - border[3]);
        expected[channel] = linear_to_srgb8(over_source);
        let over_bg = border[channel] + bg[channel] * (1.0 - border[3]);
        old_hole[channel] = linear_to_srgb8(over_bg);
    }
    expected[3] = 255;
    old_hole[3] = 255;
    assert!(
        expected
            .iter()
            .zip(old_hole.iter())
            .any(|(new, old)| new.abs_diff(*old) > 20),
        "test fixture must distinguish border-over from the old hole-punching formula"
    );

    // Layer scaled 0.5 to 48x48 centered at 48: pixel (25,48) lies in the opaque source area
    // (alpha = 1) inside the border ring, pixel (48,48) is the uncovered interior, and (10,10)
    // is outside the layer.
    assert_pixel_close(
        &frame,
        size,
        25,
        48,
        expected,
        2,
        "semi-transparent border ring",
    );
    assert_pixel_close(
        &frame,
        size,
        48,
        48,
        [fg_srgb[0], fg_srgb[1], fg_srgb[2], 255],
        2,
        "interior fill",
    );
    assert_pixel_close(
        &frame,
        size,
        10,
        10,
        [bg_srgb[0], bg_srgb[1], bg_srgb[2], 255],
        2,
        "outside layer shows background",
    );

    // As border_width -> 0 the border must fade continuously into the borderless fast path.
    let tiny = render(0.0001);
    let none = render(0.0);
    let max_diff = common::max_channel_diff(&tiny, &none);
    assert!(
        max_diff <= 1,
        "border_px -> 0 must be continuous with border=0 (max diff {max_diff})"
    );
}

#[test]
fn downscaled_high_frequency_source_uses_mipmaps_without_aliasing() {
    let (gpu, compositor) = setup();
    let expected_gray = linear_to_srgb8(0.5);

    fn striped_frame(width: u32, height: u32) -> DecodedFrame {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for _y in 0..height {
            for x in 0..width {
                let color = if x % 2 == 0 {
                    [255_u8, 255, 255, 255]
                } else {
                    [0_u8, 0, 0, 255]
                };
                data.extend_from_slice(&color);
            }
        }
        DecodedFrame::rgba8(width, height, data, ColorMetadata::default(), 0)
    }

    // Full-canvas 3x minification (192px source -> 64px output): without mipmaps the 1px stripes
    // alias into alternating black/white output pixels; the mip chain averages them to mid-gray.
    {
        let src = 192_u32;
        let out = 64_u32;
        let mut project = Project::new(canvas(out, out));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, src, src, 0),
        );
        project.timeline.tracks = vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("clip", "src", 0, 1_000_000)],
        )];
        let mut provider = MockProvider::new().with("src", striped_frame(src, src));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            out,
            out,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("downscale render failed: {error}"),
        };
        let mut min = 255_u8;
        let mut max = 0_u8;
        for y in 0..out {
            for x in 0..out {
                let px = pixel_rgba(&frame, out, x, y);
                assert_eq!(px[3], 255, "opaque source must stay opaque");
                for channel in 0..3 {
                    assert!(
                        px[channel].abs_diff(expected_gray) <= 3,
                        "downscaled pixel ({x},{y}) channel {channel}: {px:?} != gray {expected_gray}"
                    );
                }
                min = min.min(px[0]);
                max = max.max(px[0]);
            }
        }
        assert!(
            max - min <= 6,
            "mipmapped downscale must not alias (range {min}..={max})"
        );
    }

    // Picture-in-picture downscale: 250px source at 25% transform scale inside a 128px canvas.
    {
        let src = 250_u32;
        let out = 128_u32;
        let mut project = Project::new(canvas(out, out));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, src, src, 0),
        );
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.transform.scale = Animated::Static(0.25);
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        let mut provider = MockProvider::new().with("src", striped_frame(src, src));
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            out,
            out,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("PiP downscale render failed: {error}"),
        };
        assert_pixel_close(
            &frame,
            out,
            10,
            10,
            [0, 0, 0, 0],
            0,
            "PiP outside transparent",
        );
        for y in 52..76 {
            for x in 52..76 {
                let px = pixel_rgba(&frame, out, x, y);
                assert_eq!(px[3], 255, "PiP interior must be opaque");
                for channel in 0..3 {
                    assert!(
                        px[channel].abs_diff(expected_gray) <= 3,
                        "PiP downscaled pixel ({x},{y}) channel {channel}: {px:?} != gray {expected_gray}"
                    );
                }
            }
        }
    }
}

#[test]
fn nv12_chroma_is_left_sited_for_horizontal_gradient() {
    let (gpu, compositor) = setup();
    let width = 16_u32;
    let height = 4_u32;
    fn color_at(x: u32) -> [u8; 4] {
        let r = (x * 17).min(255) as u8;
        let b = (255 - x * 17).min(255) as u8;
        [r, 100, b, 255]
    }
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for _y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&color_at(x));
        }
    }
    let source = DecodedFrame::rgba8(width, height, data, ColorMetadata::default(), 0);
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    let mut provider = MockProvider::new().with("src", source);
    let nv12 = match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("gradient NV12 render failed: {error}"),
    };
    let srgb_linear: Vec<f64> = (0..=255)
        .map(|value| srgb8_to_linear(value as u8))
        .collect();
    let chroma_of = |x: u32| -> (f64, f64) {
        let c = color_at(x);
        let ycc = linear_rgb_to_nv12_codes([
            srgb_linear[usize::from(c[0])],
            srgb_linear[usize::from(c[1])],
            srgb_linear[usize::from(c[2])],
        ]);
        ((ycc.1 - 128.0) / 224.0, (ycc.2 - 128.0) / 224.0)
    };
    let mut saw_centered_shift = false;
    for by in 0..height / 2 {
        for bx in 0..width / 2 {
            let prev_x = if bx == 0 { 0 } else { 2 * bx - 1 };
            let (prev_cb, prev_cr) = chroma_of(prev_x);
            let (left_cb, left_cr) = chroma_of(2 * bx);
            let (right_cb, right_cr) = chroma_of(2 * bx + 1);
            let cb = 0.25 * prev_cb + 0.5 * left_cb + 0.25 * right_cb;
            let cr = 0.25 * prev_cr + 0.5 * left_cr + 0.25 * right_cr;
            let expected_u = (128.0 + 224.0 * cb).round() as i32;
            let expected_v = (128.0 + 224.0 * cr).round() as i32;
            let uv_index = ((by * (width / 2) + bx) * 2) as usize;
            let actual_u = i32::from(nv12.uv[uv_index]);
            let actual_v = i32::from(nv12.uv[uv_index + 1]);
            assert!(
                (actual_u - expected_u).abs() <= 2 && (actual_v - expected_v).abs() <= 2,
                "left-sited chroma block ({bx},{by}): actual ({actual_u}, {actual_v}), expected ({expected_u}, {expected_v})"
            );
            if bx > 0 {
                let centered_u = (128.0 + 224.0 * 0.5 * (left_cb + right_cb)).round() as i32;
                if (centered_u - expected_u).abs() >= 3 {
                    saw_centered_shift = true;
                }
            }
        }
    }
    assert!(
        saw_centered_shift,
        "strong horizontal ramp must distinguish left-sited chroma from centered 2x2 box"
    );
    // The gradient is constant vertically, so both chroma rows match within dither (±1 code).
    let row_bytes = width as usize;
    for (top, bottom) in nv12.uv[..row_bytes]
        .iter()
        .zip(nv12.uv[row_bytes..row_bytes * 2].iter())
    {
        assert!(
            top.abs_diff(*bottom) <= 1,
            "vertical chroma rows must match for a vertically constant gradient: {top} vs {bottom}"
        );
    }
}

#[test]
fn output_dithering_is_deterministic_and_preserves_limited_endpoints() {
    let (gpu, compositor) = setup();
    let size = 32_u32;
    let color = [120_u8, 170, 90, 255];
    let mut project = project_with_tracks(
        size,
        size,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, size, size, 0),
    );
    let render_pair = |compositor: &Compositor,
                       gpu: &RenderDevice|
     -> (kerframe_render::Nv12Frame, kerframe_render::Yuv420p10Frame) {
        let mut provider_nv12 = MockProvider::new().with("src", solid_rgba(size, size, color));
        let nv12 = match compositor.render_nv12(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider_nv12,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("NV12 render failed: {error}"),
        };
        let mut provider10 = MockProvider::new().with("src", solid_rgba(size, size, color));
        let frame10 = match compositor.render_yuv420p10(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider10,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("10-bit render failed: {error}"),
        };
        (nv12, frame10)
    };
    let (nv12_a, ten_a) = render_pair(&compositor, &gpu);
    let (nv12_b, ten_b) = render_pair(&compositor, &gpu);
    assert_eq!(nv12_a, nv12_b, "NV12 dithering must be deterministic");
    assert_eq!(ten_a, ten_b, "10-bit dithering must be deterministic");

    let linear = [
        srgb8_to_linear(color[0]),
        srgb8_to_linear(color[1]),
        srgb8_to_linear(color[2]),
    ];
    let (ey, eu, ev) = linear_rgb_to_nv12_codes(linear);
    let expected_y = ey.round() as i32;
    let expected_u = eu.round() as i32;
    let expected_v = ev.round() as i32;
    let mut y_values = std::collections::BTreeSet::new();
    for &value in &nv12_a.y {
        let value = i32::from(value);
        assert!(
            (value - expected_y).abs() <= 1,
            "dithered NV12 Y {value} must stay within 1 code of {expected_y}"
        );
        y_values.insert(value);
    }
    assert!(
        y_values.len() > 1,
        "mid-tone NV12 luma must be visibly dithered across pixels: {y_values:?}"
    );
    let (uv_pairs, _remainder) = nv12_a.uv.as_chunks::<2>();
    for pair in uv_pairs {
        assert!(
            (i32::from(pair[0]) - expected_u).abs() <= 1
                && (i32::from(pair[1]) - expected_v).abs() <= 1,
            "dithered NV12 UV {pair:?} must stay within 1 code of ({expected_u}, {expected_v})"
        );
    }
    let y_prime = (ey - 16.0) / 219.0;
    let cb = (eu - 128.0) / 224.0;
    let cr = (ev - 128.0) / 224.0;
    let expected_y10 = (64.0 + 876.0 * y_prime).round() as i32;
    let expected_u10 = (512.0 + 896.0 * cb).round() as i32;
    let expected_v10 = (512.0 + 896.0 * cr).round() as i32;
    let mut y10_values = std::collections::BTreeSet::new();
    for &value in &ten_a.y {
        let value = i32::from(value);
        assert!(
            (value - expected_y10).abs() <= 1,
            "dithered Y10 {value} must stay within 1 code of {expected_y10}"
        );
        y10_values.insert(value);
    }
    assert!(
        y10_values.len() > 1,
        "mid-tone 10-bit luma must be visibly dithered across pixels: {y10_values:?}"
    );
    for (&u, &v) in ten_a.u.iter().zip(ten_a.v.iter()) {
        assert!(
            (i32::from(u) - expected_u10).abs() <= 1 && (i32::from(v) - expected_v10).abs() <= 1,
            "dithered UV10 ({u}, {v}) must stay within 1 code of ({expected_u10}, {expected_v10})"
        );
    }
}

#[test]
fn rgba8_unpremultiply_threshold_zeroes_negligible_alpha_rgb() {
    let (gpu, compositor) = setup();
    let size = 16_u32;
    let mut project = single_layer_project(size);
    // Opacity 0.001 gives premultiplied alpha 0.001 <= 1/512; straight RGB must become 0
    // instead of amplifying the tiny premultiplied signal to white.
    project.timeline.tracks[0].clips[0].transform.opacity = Animated::Static(0.001);
    let mut provider =
        MockProvider::new().with("src", solid_rgba(size, size, [255, 255, 255, 255]));
    let frame = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        size,
        size,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("threshold render failed: {error}"),
    };
    assert_pixel_close(&frame, size, 8, 8, [0, 0, 0, 0], 0, "sub-threshold alpha");
}

#[test]
fn multiply_opaque_backdrop_uses_fixed_function_fast_path_and_matches_w3c() {
    let (gpu, compositor) = setup();
    let size = 32_u32;
    let bg = [64_u8, 128, 192, 255];
    let fg = [200_u8, 100, 50, 160];
    let mut project = Project::new(canvas(size, size));
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, size, size, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, size, size, 0),
    );
    let bg_clip = media_clip("bg-clip", "bg", 0, 1_000_000);
    let mut fg_clip = media_clip("fg-clip", "fg", 0, 1_000_000);
    fg_clip.transform.blend_mode = BlendMode::Multiply;
    fg_clip.transform.opacity = Animated::Static(0.75);
    // Cover only the left half so the opaque backdrop stays visible on the right.
    fg_clip.crop = Crop {
        left: 0.0,
        right: 0.5,
        top: 0.0,
        bottom: 0.0,
    };
    project.timeline.tracks = vec![
        track("bg", TrackKind::Video, vec![bg_clip]),
        track("fg", TrackKind::Video, vec![fg_clip]),
    ];
    let mut provider = MockProvider::new()
        .with("bg", solid_rgba(size, size, bg))
        .with("fg", solid_rgba(size, size, fg));
    let frame = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        size,
        size,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("opaque Multiply render failed: {error}"),
    };

    // Da == 1 fast path must equal the W3C formula specialized to an opaque backdrop.
    let inside = pixel_rgba(&frame, size, 8, 16);
    let expected = w3c_multiply_expected(Some(bg), fg, 0.75);
    for channel in 0..4 {
        assert!(
            inside[channel].abs_diff(expected[channel]) <= 2,
            "opaque backdrop Multiply channel {channel}: actual {inside:?}, expected {expected:?}"
        );
    }
    assert_eq!(inside[3], 255, "Multiply over opaque backdrop stays opaque");
    assert_pixel_close(
        &frame,
        size,
        24,
        16,
        bg,
        1,
        "background outside the Multiply quad is untouched",
    );
}

#[test]
fn multiply_non_opaque_backdrop_uses_aabb_scratch_and_skips_offscreen_layers() {
    let (gpu, compositor) = setup();
    let size = 32_u32;
    let bg = [64_u8, 128, 192, 128];
    let fg = [200_u8, 100, 50, 255];
    let mut project = Project::new(canvas(size, size));
    for (id, kind) in [
        ("bg", AssetKind::Image),
        ("fg", AssetKind::Image),
        ("off", AssetKind::Image),
    ] {
        project
            .assets
            .insert(AssetId::from(id), media_asset(id, kind, size, size, 0));
    }
    let bg_clip = media_clip("bg-clip", "bg", 0, 1_000_000);
    let mut fg_clip = media_clip("fg-clip", "fg", 0, 1_000_000);
    fg_clip.transform.blend_mode = BlendMode::Multiply;
    fg_clip.transform.rotation = Animated::Static(25.0);
    fg_clip.transform.scale = Animated::Static(0.8);
    fg_clip.crop = Crop {
        left: 0.25,
        right: 0.25,
        top: 0.25,
        bottom: 0.25,
    };
    let mut off_clip = media_clip("off-clip", "off", 0, 1_000_000);
    off_clip.transform.blend_mode = BlendMode::Multiply;
    // Entirely offscreen: its AABB is empty and the layer must be skipped.
    off_clip.transform.position = Animated::Static(Vec2::new(3.0, 0.0));
    project.timeline.tracks = vec![
        track("bg", TrackKind::Video, vec![bg_clip]),
        track("fg", TrackKind::Video, vec![fg_clip]),
        track("off", TrackKind::Video, vec![off_clip]),
    ];
    let mut provider = MockProvider::new()
        .with("bg", solid_rgba(size, size, bg))
        .with("fg", solid_rgba(size, size, fg))
        .with("off", solid_rgba(size, size, [0, 220, 0, 255]));
    let frame = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        size,
        size,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("non-opaque Multiply render failed: {error}"),
    };

    let center = pixel_rgba(&frame, size, 16, 16);
    let expected = w3c_multiply_expected(Some(bg), fg, 1.0);
    for channel in 0..4 {
        assert!(
            center[channel].abs_diff(expected[channel]) <= 2,
            "AABB Multiply channel {channel}: actual {center:?}, expected {expected:?}"
        );
    }
    // Outside the small rotated quad the semi-transparent backdrop is preserved, including in
    // the AA margin inside the copied AABB (S == 0 -> formula returns D).
    for (x, y) in [(2_u32, 2_u32), (29, 29), (16, 2), (2, 16)] {
        assert_pixel_close(
            &frame,
            size,
            x,
            y,
            bg,
            1,
            "backdrop preserved outside the Multiply quad",
        );
    }
}

#[test]
fn opaque_rgba_bgra_direct_srgb_matches_convert_path_and_semi_transparent_premultiplies() {
    let (gpu, compositor) = setup();
    let width = 16_u32;
    let height = 16_u32;
    let colors = [
        [230_u8, 40, 40, 255],
        [40, 220, 60, 255],
        [50, 70, 230, 255],
        [240, 220, 50, 255],
    ];
    let rgba = quadrant_rgba(width, height, colors);
    let rgba_bytes = match rgba.planes.first() {
        Some(plane) => plane.data.clone(),
        None => panic!("RGBA fixture has no plane"),
    };
    let mut reference: Option<Vec<u8>> = None;
    for format in [
        PixelFormat::Rgba,
        PixelFormat::Bgra,
        PixelFormat::Argb,
        PixelFormat::Abgr,
    ] {
        let mut project = Project::new(canvas(width, height));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, width, height, 0),
        );
        project.timeline.tracks = vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("clip", "src", 0, 1_000_000)],
        )];
        let frame = reorder_rgba_frame(&rgba_bytes, width, height, format.clone());
        let mut provider = MockProvider::new().with("src", frame);
        let rendered = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            width,
            height,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("opaque {format} render failed: {error}"),
        };
        for (index, color) in colors.iter().enumerate() {
            let (x, y) = match index {
                0 => (4, 4),
                1 => (12, 4),
                2 => (4, 12),
                _ => (12, 12),
            };
            assert_pixel_close(
                &rendered,
                width,
                x,
                y,
                *color,
                2,
                &format!("opaque {format} quadrant {index}"),
            );
        }
        match &reference {
            None => reference = Some(rendered),
            Some(first) => {
                let max_diff = first
                    .iter()
                    .zip(rendered.iter())
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap_or(0);
                assert!(
                    max_diff <= 1,
                    "{format} direct/convert path mismatch: max channel diff {max_diff}"
                );
            }
        }
    }

    // Observability: opaque RGBA/BGRA uploads as an sRGB 4-bytes-per-pixel texture, while
    // semi-transparent RGBA goes through convert into Rgba16Float (8 bytes per pixel).
    let observe = match Compositor::new(&gpu.device) {
        Ok(compositor) => compositor,
        Err(error) => panic!("second compositor creation failed: {error}"),
    };
    let mut opaque_project = Project::new(canvas(width, height));
    opaque_project.assets.insert(
        AssetId::from("opaque"),
        media_asset("opaque", AssetKind::Image, width, height, 0),
    );
    opaque_project.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "opaque", 0, 1_000_000)],
    )];
    let mut opaque_provider =
        MockProvider::new().with("opaque", solid_rgba(width, height, [20, 40, 60, 255]));
    let _ = match observe.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &opaque_project,
        0,
        &mut opaque_provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("opaque cache observation render failed: {error}"),
    };
    assert_eq!(observe.cached_layer_texture_count(), 1);
    assert_eq!(
        observe.cached_layer_texture_bytes(),
        (width * height * 4) as usize,
        "opaque RGBA/BGRA must use the direct sRGB texture path"
    );

    let mut semi_project = Project::new(canvas(width, height));
    semi_project.assets.insert(
        AssetId::from("semi"),
        media_asset("semi", AssetKind::Image, width, height, 0),
    );
    semi_project.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "semi", 0, 1_000_000)],
    )];
    let semi = [220_u8, 180, 60, 128];
    let mut semi_provider = MockProvider::new().with("semi", solid_rgba(width, height, semi));
    let rendered_semi = match observe.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &semi_project,
        0,
        &mut semi_provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("semi-transparent render failed: {error}"),
    };
    assert_pixel_close(
        &rendered_semi,
        width,
        8,
        8,
        semi,
        2,
        "semi-transparent RGBA premultiplied without dark halo",
    );
    assert_eq!(observe.cached_layer_texture_count(), 2);
    assert_eq!(
        observe.cached_layer_texture_bytes(),
        (width * height * (4 + 8)) as usize,
        "semi-transparent RGBA must use the Rgba16Float convert path"
    );
}

#[test]
fn vram_layer_cache_hits_same_frame_and_separates_asset_and_time_keys() {
    let (gpu, compositor) = setup();
    let size = 16_u32;

    struct KeyedProvider {
        width: u32,
        height: u32,
        calls: Vec<(String, i64)>,
    }

    impl FrameProvider for KeyedProvider {
        fn frame(&mut self, request: &FrameRequest<'_>) -> Result<DecodedFrame, MediaError> {
            self.calls
                .push((request.asset.id.as_str().to_owned(), request.source_time_us));
            let (r, g, b) = match request.asset.id.as_str() {
                "a" => (200_u8, 20_u8, 20_u8),
                "b" => (20, 200, 20),
                "v" if request.source_time_us == 0 => (30, 60, 200),
                "v" => (200, 60, 30),
                _ => (128, 128, 128),
            };
            Ok(solid_rgba(self.width, self.height, [r, g, b, 255]))
        }
    }

    let render = |project: &Project, provider: &mut KeyedProvider, time_us: i64| -> Vec<u8> {
        match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("cache test render failed: {error}"),
        }
    };

    let mut project_a = Project::new(canvas(size, size));
    project_a.assets.insert(
        AssetId::from("a"),
        media_asset("a", AssetKind::Image, size, size, 0),
    );
    project_a.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "a", 0, 1_000_000)],
    )];
    let mut provider = KeyedProvider {
        width: size,
        height: size,
        calls: Vec::new(),
    };
    let first_a = render(&project_a, &mut provider, 0);
    assert_pixel_close(&first_a, size, 8, 8, [200, 20, 20, 255], 1, "asset a");
    assert_eq!(compositor.cached_layer_texture_count(), 1);
    assert_eq!(
        compositor.cached_layer_texture_bytes(),
        (size * size * 4) as usize
    );
    let second_a = render(&project_a, &mut provider, 0);
    assert_eq!(
        first_a, second_a,
        "cached repeat render must be bit-identical"
    );
    assert_eq!(
        compositor.cached_layer_texture_count(),
        1,
        "same asset/time/content must hit the existing cache entry"
    );

    let mut project_b = Project::new(canvas(size, size));
    project_b.assets.insert(
        AssetId::from("b"),
        media_asset("b", AssetKind::Image, size, size, 0),
    );
    project_b.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "b", 0, 1_000_000)],
    )];
    let first_b = render(&project_b, &mut provider, 0);
    assert_pixel_close(&first_b, size, 8, 8, [20, 200, 20, 255], 1, "asset b");
    assert_eq!(
        compositor.cached_layer_texture_count(),
        2,
        "different asset ids must not share a cache entry"
    );
    let repeat_a = render(&project_a, &mut provider, 0);
    assert_eq!(first_a, repeat_a, "asset a entry must still be intact");
    assert_eq!(compositor.cached_layer_texture_count(), 2);

    let mut project_video = Project::new(canvas(size, size));
    project_video.assets.insert(
        AssetId::from("v"),
        media_asset("v", AssetKind::Video, size, size, 10_000_000),
    );
    project_video.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "v", 0, 10_000_000)],
    )];
    let video_zero = render(&project_video, &mut provider, 0);
    assert_pixel_close(
        &video_zero,
        size,
        8,
        8,
        [30, 60, 200, 255],
        1,
        "video source time 0",
    );
    assert_eq!(compositor.cached_layer_texture_count(), 3);
    let video_later = render(&project_video, &mut provider, 500_000);
    assert_pixel_close(
        &video_later,
        size,
        8,
        8,
        [200, 60, 30, 255],
        1,
        "video source time 500ms",
    );
    assert_ne!(video_zero, video_later);
    assert_eq!(
        compositor.cached_layer_texture_count(),
        4,
        "different source times must not mix cache entries"
    );
    let video_zero_again = render(&project_video, &mut provider, 0);
    assert_eq!(video_zero, video_zero_again);
    assert_eq!(compositor.cached_layer_texture_count(), 4);

    // Cache capacity is bounded (16 entries): rendering more distinct timestamps evicts LRU
    // entries instead of growing without limit.
    for step in 1..=24_i64 {
        let _ = render(&project_video, &mut provider, step * 100_000);
    }
    assert_eq!(compositor.cached_layer_texture_count(), 16);
    assert!(compositor.cached_layer_texture_bytes() <= 256 * 1024 * 1024);
}

#[test]
fn empty_project_and_first_multiply_use_cleared_transparent_backdrop() {
    let (gpu, compositor) = setup();
    let size = 8_u32;
    let project = Project::new(canvas(size, size));
    let mut provider = MockProvider::new();
    let rgba = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        size,
        size,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("empty RGBA render failed: {error}"),
    };
    assert!(
        rgba.iter().all(|&byte| byte == 0),
        "empty canvas is transparent"
    );
    assert!(provider.calls.is_empty());

    let mut provider = MockProvider::new();
    let nv12 = match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        size,
        size,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("empty NV12 render failed: {error}"),
    };
    assert!(nv12.y.iter().all(|&value| value == 16));
    assert!(nv12.uv.iter().all(|&value| value == 128));

    // First layer Multiply over the cleared transparent backdrop (D = 0) equals the premultiplied
    // source S, including semi-transparent straight-alpha output.
    let mut multiply_project = Project::new(canvas(size, size));
    multiply_project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, size, size, 0),
    );
    let mut clip = media_clip("clip", "fg", 0, 1_000_000);
    clip.transform.blend_mode = BlendMode::Multiply;
    multiply_project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
    let mut provider = MockProvider::new().with("fg", solid_rgba(size, size, [200, 100, 50, 128]));
    let frame = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &multiply_project,
        0,
        &mut provider,
        size,
        size,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("first-layer Multiply render failed: {error}"),
    };
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [200, 100, 50, 128],
        2,
        "Multiply over transparent cleared backdrop preserves source",
    );
}

#[test]
fn cache_key_separates_mip_levels_for_same_frame() {
    let (gpu, compositor) = setup();
    let canvas_size = 32_u32;
    let asset_size = 64_u32;

    let project_with_scale = |scale: f32| -> Project {
        let mut project = Project::new(canvas(canvas_size, canvas_size));
        project.assets.insert(
            AssetId::from("src"),
            media_asset("src", AssetKind::Image, asset_size, asset_size, 0),
        );
        let mut clip = media_clip("clip", "src", 0, 1_000_000);
        clip.transform.scale = Animated::Static(scale);
        project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
        project
    };
    let mut provider = MockProvider::new().with(
        "src",
        solid_rgba(asset_size, asset_size, [200, 100, 50, 255]),
    );

    let full = project_with_scale(1.0);
    let downscaled = project_with_scale(0.5);
    for project in [&full, &downscaled] {
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            project,
            0,
            &mut provider,
            canvas_size,
            canvas_size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("mip cache render failed: {error}"),
        };
        assert!(frame.iter().any(|&byte| byte != 0));
    }
    assert_eq!(
        compositor.cached_layer_texture_count(),
        2,
        "same frame with different generated mip-chain lengths must not share a cache entry"
    );

    // Re-rendering both must hit their existing entries without growing the cache.
    for project in [&full, &downscaled] {
        let _ = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            project,
            0,
            &mut provider,
            canvas_size,
            canvas_size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("mip cache repeat render failed: {error}"),
        };
    }
    assert_eq!(compositor.cached_layer_texture_count(), 2);
}

#[test]
fn reusable_work_and_multiply_scratch_textures_survive_canvas_resize() {
    let (gpu, compositor) = setup();
    let logical = 16_u32;

    let mut project = Project::new(canvas(logical, logical));
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, logical, logical, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, logical, logical, 0),
    );
    let bg_clip = media_clip("bg-clip", "bg", 0, 1_000_000);
    let mut fg_clip = media_clip("fg-clip", "fg", 0, 1_000_000);
    fg_clip.transform.scale = Animated::Static(0.5);
    fg_clip.transform.blend_mode = BlendMode::Multiply;
    project.timeline.tracks = vec![
        track("bg", TrackKind::Video, vec![bg_clip]),
        track("fg", TrackKind::Video, vec![fg_clip]),
    ];
    let mut provider = MockProvider::new()
        .with("bg", solid_rgba(logical, logical, [64, 128, 192, 128]))
        .with("fg", solid_rgba(logical, logical, [200, 100, 50, 255]));

    let mut center_pixels = Vec::new();
    for size in [16_u32, 32, 16] {
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("resize render {size}x{size} failed: {error}"),
        };
        center_pixels.push(pixel_rgba(&frame, size, size / 2, size / 2));
    }
    for channel in 0..4 {
        assert!(
            center_pixels[0][channel].abs_diff(center_pixels[1][channel]) <= 1
                && center_pixels[0][channel].abs_diff(center_pixels[2][channel]) <= 1,
            "reused work/scratch textures must stay consistent across resize: {center_pixels:?}"
        );
    }
}
