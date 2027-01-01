//! Regression tests for adversarial audit findings and strengthened GPU coverage:
//! W3C Multiply, oversized-dimension validation, aspect-rounded `render_frame_rgba8`, screen-pixel
//! SDF anti-aliasing, clip transform/rotation/anchor/contain-fit, display rotation metadata,
//! animation/disabled clips/source-time selection, YUV conversion reference tables, placeholder
//! exact stripes and alpha-over-alpha dark halos.
//!
//! Every test creates its own headless `wgpu` device and computes expectations analytically.

#![expect(
    clippy::panic,
    reason = "integration test helpers report setup failures directly"
)]

mod common;

use std::sync::Arc;

use common::{
    MockProvider, assert_pixel_close, bt709_oetf, canvas, clip_mut, color_meta,
    expected_yuv_display, linear_premul, linear_to_srgb8, linear_to_straight_srgb8, media_asset,
    media_clip, pixel_rgba, project_with_tracks, quadrant_rgba, render_single_frame, setup,
    single_layer_project, solid_gray, solid_nv12, solid_p010, solid_rgba, solid_yuv420p,
    srgb_decode, srgb_encode, srgb8_to_linear, track, w3c_multiply_expected,
};
use kerframe_core::frames::{FrameError, FrameProvider, FrameRequest, FrameSet, VideoFrame};
use kerframe_core::{
    Animated, AssetId, AssetKind, BlendMode, Clip, ClipId, ColorMatrix, ColorMetadata,
    ColorPrimaries, ColorRange, Effect, EffectId, EffectKind, Interpolation, Keyframe, Mask,
    MaskKind, Project, Rgba, TimeRemap, TrackKind, Vec2,
};
use kerframe_render::{Compositor, RenderDevice, RenderError};

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------------------------------------------------------------------------
// Regression tests for audit findings and strengthened GPU coverage.
// ---------------------------------------------------------------------------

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
    {
        let fg_clip = clip_mut(&mut project, usize::from(bg.is_some()), 0);
        fg_clip.transform.blend_mode = BlendMode::Multiply;
        fg_clip.transform.opacity = Animated::Static(opacity);
    }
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

const QUADRANTS: [[u8; 4]; 4] = [
    [230, 40, 40, 255],
    [40, 220, 60, 255],
    [50, 70, 230, 255],
    [240, 220, 50, 255],
];

#[test]
fn multiply_over_transparent_backdrop_preserves_source() {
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
}

#[test]
fn multiply_over_semi_transparent_backdrop_matches_w3c() {
    let (gpu, compositor) = setup();
    let size = 24_u32;

    // Over a 50%-alpha backdrop, the result must match the analytic W3C premultiplied Multiply
    // formula with arbitrary backdrop alpha.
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
}

#[test]
fn two_consecutive_multiply_layers_match_w3c_composition() {
    let (gpu, compositor) = setup();
    let size = 24_u32;
    let bg = [64_u8, 128, 192, 128];
    let mid = [200_u8, 100, 50, 160];
    let top = [120_u8, 220, 90, 200];

    // Two consecutive Multiply layers over a non-opaque backdrop exercise the AABB backdrop
    // scratch path (no ping-pong work targets exist anymore).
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
    clip_mut(&mut project, 1, 0).transform.blend_mode = BlendMode::Multiply;
    clip_mut(&mut project, 2, 0).transform.blend_mode = BlendMode::Multiply;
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
        c1[channel] =
            s1[channel] * (1.0 - d0[3]) + s1[channel] * d0[channel] + d0[channel] * (1.0 - s1[3]);
    }
    c1[3] = s1[3] + d0[3] * (1.0 - s1[3]);
    let s2 = linear_premul(top);
    let mut c2 = [0.0_f64; 4];
    for channel in 0..3 {
        c2[channel] =
            s2[channel] * (1.0 - c1[3]) + s2[channel] * c1[channel] + c1[channel] * (1.0 - s2[3]);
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

#[test]
fn multiply_matches_w3c_for_all_alpha_combinations() {
    let (gpu, compositor) = setup();
    let size = 24_u32;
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
fn oversized_output_dimensions_return_typed_errors() {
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
}

#[test]
fn oversized_project_canvas_fails_before_decoding() {
    let (gpu, compositor) = setup();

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
        media_asset("src", AssetKind::Image, 16, 16, 0),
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
}

#[test]
fn oversized_source_frame_degrades_to_deterministic_placeholder() {
    let (gpu, compositor) = setup();
    let max_dim = gpu.device.limits().max_texture_dimension_2d;

    // A valid-layout frame wider than device.limits().max_texture_dimension_2d degrades to the
    // deterministic placeholder instead of triggering an uncaptured wgpu validation panic.
    let frame_width = max_dim.saturating_add(1);
    assert!(frame_width > 1);
    let frame_bytes = usize::try_from(frame_width)
        .unwrap_or(usize::MAX)
        .saturating_mul(4);
    let oversized_frame = || {
        VideoFrame::rgba8(
            frame_width,
            1,
            vec![255_u8; frame_bytes],
            ColorMetadata::default(),
            0,
        )
    };
    assert!(
        oversized_frame().validate_layout().is_ok(),
        "test fixture must be a valid RGBA layout"
    );
    let mut placeholder_project = project_with_tracks(
        320,
        180,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    placeholder_project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 320, 180, 0),
    );
    let mut oversized_provider = MockProvider::new().with("src", oversized_frame());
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
    let mut repeat_provider = MockProvider::new().with("src", oversized_frame());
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
                let expected_alpha = (coverage * 255.0 + 0.5).floor() as u8;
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
fn gpu_anchor_non_center_places_layer_at_expected_corner() {
    let (gpu, compositor) = setup();

    // --- anchor (0.2, 0.7) with position (-0.5, 0.5): layer top-left at canvas (10, 5) ---
    let mut project = Project::new(canvas(200, 100));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 100, 50, 0),
    );
    let mut clip = media_clip("clip", "src", 0, 1_000_000);
    clip.transform.position = Animated::Static(Vec2::new(-0.5, 0.5));
    clip.transform.anchor = Vec2::new(0.2, 0.7);
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
    let mut provider = MockProvider::new().with("src", quadrant_rgba(100, 50, QUADRANTS));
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
    assert_pixel_close(&frame, 200, 60, 30, QUADRANTS[0], 2, "anchor TL");
    assert_pixel_close(&frame, 200, 160, 30, QUADRANTS[1], 2, "anchor TR");
    assert_pixel_close(&frame, 200, 60, 80, QUADRANTS[2], 2, "anchor BL");
    assert_pixel_close(&frame, 200, 160, 80, QUADRANTS[3], 2, "anchor BR");
}

#[test]
fn gpu_anchor_top_left_at_center_clips_overflow() {
    let (gpu, compositor) = setup();

    // --- anchor (0,0) at position (0,0): top-left corner at canvas center (100,50) ---
    let mut project = Project::new(canvas(200, 100));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 100, 50, 0),
    );
    let mut clip = media_clip("clip", "src", 0, 1_000_000);
    clip.transform.anchor = Vec2::new(0.0, 0.0);
    clip.transform.position = Animated::Static(Vec2::new(-0.5, -0.5));
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
    let mut provider = MockProvider::new().with("src", quadrant_rgba(100, 50, QUADRANTS));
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
    assert_pixel_close(&frame, 200, 70, 40, QUADRANTS[0], 2, "anchor00 TL");
    assert_pixel_close(&frame, 200, 180, 40, QUADRANTS[1], 2, "anchor00 TR");
    assert_pixel_close(&frame, 200, 70, 90, QUADRANTS[2], 2, "anchor00 BL");
    assert_pixel_close(&frame, 200, 180, 90, QUADRANTS[3], 2, "anchor00 BR");
}

#[test]
fn gpu_offscreen_position_clips_without_stretching() {
    let (gpu, compositor) = setup();

    // --- position partly offscreen: transparent outside, no edge smear/clamp ---
    let mut project = Project::new(canvas(200, 100));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 100, 50, 0),
    );
    let mut clip = media_clip("clip", "src", 0, 1_000_000);
    clip.transform.position = Animated::Static(Vec2::new(0.8, 0.0));
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
    let mut provider = MockProvider::new().with("src", quadrant_rgba(100, 50, QUADRANTS));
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
    assert_pixel_close(&frame, 200, 100, 70, QUADRANTS[2], 2, "visible left-bottom");
    assert_pixel_close(
        &frame,
        200,
        190,
        70,
        QUADRANTS[3],
        2,
        "visible right-bottom",
    );
    // Right side is clipped by the canvas, not stretched to fill it.
    assert_pixel_close(&frame, 200, 195, 20, QUADRANTS[1], 2, "visible top-right");
}

#[test]
fn gpu_contain_fit_portrait_adds_pillarbox_margins() {
    let (gpu, compositor) = setup();

    // --- contain-fit 9:16 source into 16:9 canvas: pillarbox transparent margins, no stretch ---
    let mut project = Project::new(canvas(320, 180));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 90, 160, 0),
    );
    let clip = media_clip("clip", "src", 0, 1_000_000);
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
    let mut provider = MockProvider::new().with("src", quadrant_rgba(90, 160, QUADRANTS));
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
    assert_pixel_close(&frame, 320, 112, 45, QUADRANTS[0], 2, "9:16 TL");
    assert_pixel_close(&frame, 320, 205, 45, QUADRANTS[1], 2, "9:16 TR");
    assert_pixel_close(&frame, 320, 112, 135, QUADRANTS[2], 2, "9:16 BL");
    assert_pixel_close(&frame, 320, 205, 135, QUADRANTS[3], 2, "9:16 BR");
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
        Arc::make_mut(&mut asset).metadata.rotation_deg = rotation;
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

struct TimeColorProvider {
    width: u32,
    height: u32,
    calls: Vec<i64>,
}

impl FrameProvider for TimeColorProvider {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        self.calls.push(request.target_pts_us);
        let ms = request.target_pts_us.max(0) / 1000;
        let color = [
            (ms & 0xFF) as u8,
            ((ms >> 8) & 0xFF) as u8,
            ((ms % 7) * 30) as u8,
            255,
        ];

        Ok(FrameSet::single(solid_rgba(self.width, self.height, color)))
    }
}

#[test]
fn gpu_keyframed_position_and_opacity_use_clip_local_time() {
    let (gpu, compositor) = setup();
    let size = 200_u32;

    // --- keyframed position + opacity use clip-local time ---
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

#[test]
fn gpu_disabled_clip_renders_empty_rgba_and_black_nv12() {
    let (gpu, compositor) = setup();

    // --- disabled clip renders a fully transparent RGBA8 / black NV12 frame ---
    let mut project = Project::new(canvas(80, 45));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 80, 45, 0),
    );
    let mut clip = media_clip("clip", "src", 0, 1_000_000);
    clip.enabled = false;
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];
    let mut provider = MockProvider::new().with("src", solid_rgba(80, 45, [255, 255, 255, 255]));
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

    let nv12 =
        match compositor.render_nv12(&gpu.device, &gpu.queue, &project, 0, &mut provider, 80, 46) {
            Ok(frame) => frame,
            Err(error) => panic!("disabled NV12 render failed: {error}"),
        };
    assert!(nv12.y.iter().all(|&value| value == 16));
    assert!(nv12.uv.iter().all(|&value| value == 128));
    assert!(provider.calls.is_empty());
}

#[test]
fn gpu_video_source_time_speed_and_source_in_select_provider_timestamp() {
    let (gpu, compositor) = setup();

    // --- speed/source_in selects the provider timestamp rendered into pixels ---
    let width = 32_u32;
    let height = 32_u32;
    let mut project = Project::new(canvas(width, height));
    project.assets.insert(
        AssetId::from("vid"),
        media_asset("vid", AssetKind::Video, width, height, 10_000_000),
    );
    let mut clip = media_clip("clip", "vid", 1_000_000, 1_000_000);
    clip.source_in = 100_000;
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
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

fn yuv_format_frame(
    format: &str,
    size: u32,
    codes: (u32, u32, u32),
    meta: ColorMetadata,
) -> VideoFrame {
    match format {
        "nv12" => solid_nv12(
            size,
            size,
            codes.0 as u8,
            codes.1 as u8,
            codes.2 as u8,
            meta,
        ),
        "yuv420p" => solid_yuv420p(
            size,
            size,
            codes.0 as u8,
            codes.1 as u8,
            codes.2 as u8,
            meta,
        ),
        _ => solid_p010(
            size,
            size,
            codes.0 as u16,
            codes.1 as u16,
            codes.2 as u16,
            meta,
        ),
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
                    let frame = yuv_format_frame(
                        format,
                        size,
                        (y_code, u_code, v_code),
                        color_meta(matrix, range),
                    );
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
}

#[test]
fn gpu_bt2020_ncl_saturated_p010_matches_reference() {
    let (gpu, compositor) = setup();

    for (range, offset, span, chroma) in [
        (ColorRange::Limited, 64.0, 876.0, 896.0),
        (ColorRange::Full, 0.0, 1023.0, 1023.0),
    ] {
        for (y, u, v) in [(400, 100, 800), (610, 870, 160), (450, 320, 95)] {
            let frame = solid_p010(8, 8, y, u, v, color_meta(ColorMatrix::Bt2020Ncl, range));
            let rendered = render_single_frame(&gpu, &compositor, 8, 8, frame);

            let luma = (f64::from(y) - offset) / span;
            let cb = (f64::from(u) - 512.0) / chroma;
            let cr = (f64::from(v) - 512.0) / chroma;
            let expected = [
                luma + 1.4746 * cr,
                luma - 0.164553 * cb - 0.571353 * cr,
                luma + 1.8814 * cb,
            ]
            .map(|code| (code.clamp(0.0, 1.0) * 255.0).round() as u8);
            let actual = pixel_rgba(&rendered, 8, 4, 4);
            for channel in 0..3 {
                assert!(
                    actual[channel].abs_diff(expected[channel]) <= 2,
                    "{range:?} {actual:?} vs {expected:?}"
                );
            }
        }
    }
}

#[test]
fn gpu_yuv_black_white_codes_are_exact_for_all_formats_matrices_and_ranges() {
    let (gpu, compositor) = setup();
    let size = 8_u32;

    // Exact black/white codes for every format, matrix, and range.
    // P010 fixtures use the raw MSB-aligned u16 LE hand-off contract (`code << 6`); the
    // helper accepts 10-bit code values (0..=1023) and shifts them.
    for matrix in [ColorMatrix::Bt709, ColorMatrix::Bt601] {
        for (range, limited) in [(ColorRange::Limited, true), (ColorRange::Full, false)] {
            for format in ["nv12", "yuv420p", "p010"] {
                let is_10 = format == "p010";
                let (black_codes, white_codes) = if is_10 {
                    if limited {
                        ((64_u32, 512, 512), (940_u32, 512, 512))
                    } else {
                        ((0_u32, 512, 512), (1023_u32, 512, 512))
                    }
                } else if limited {
                    ((16_u32, 128, 128), (235_u32, 128, 128))
                } else {
                    ((0_u32, 128, 128), (255_u32, 128, 128))
                };

                for (codes, expected_rgba, label) in [
                    (black_codes, [0_u8, 0, 0, 255], "black"),
                    (white_codes, [255_u8, 255, 255, 255], "white"),
                ] {
                    let frame = yuv_format_frame(format, size, codes, color_meta(matrix, range));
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
fn gpu_unknown_hd_matrix_selects_bt709() {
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
}

#[test]
fn gpu_gray8_export_uses_srgb_transfer() {
    let (gpu, compositor) = setup();

    // Gray8 is treated as sRGB-encoded: export NV12 Y follows the display-referred sRGB
    // decode -> sRGB OETF path, distinguishing it from the removed BT.709 camera OETF branch.
    let mut gray_project = project_with_tracks(
        16,
        16,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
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
    Arc::make_mut(&mut project.timeline.tracks[0]).clips = vec![Arc::new(Clip::new_text(
        ClipId::from("t"),
        kerframe_core::TextClipData::plain("placeholder"),
        0,
        1_000_000,
    ))];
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
fn gpu_alpha_over_alpha_overlap_matches_w3c_source_over() {
    let (gpu, compositor) = setup();
    let size = 64_u32;

    // Two semi-transparent layers overlapping over a transparent canvas (W3C source-over).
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

#[test]
fn gpu_rounded_translucent_edge_keeps_straight_white_without_dark_fringe() {
    let (gpu, compositor) = setup();
    let size = 64_u32;

    // Semi-transparent white layer with rounded corners: partial SDF coverage must keep straight
    // RGB white (unpremultiplied output) with no dark fringe at the anti-aliased edge.
    let mut project = single_layer_project(size);
    clip_mut(&mut project, 0, 0).layer_params.corner_radius = Animated::Static(0.25);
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

#[test]
fn layer_masks_are_canvas_relative_feathered_and_invertible() -> Result<(), RenderError> {
    let (gpu, compositor) = setup();
    let mut project = single_layer_project(64);
    let mut provider = MockProvider::new().with("src", solid_rgba(64, 64, [240, 40, 100, 255]));
    let mut mask = Mask {
        size: Animated::Static(Vec2::new(0.5, 0.25)),
        ..Default::default()
    };

    for (kind, invert, angle, feather) in [
        (MaskKind::Rect, false, 0., 0.),
        (MaskKind::Ellipse, true, 90., 0.),
        (MaskKind::Rect, false, 0., 0.25),
    ] {
        mask.kind = kind;
        mask.invert = invert;
        mask.rotation_deg = Animated::Static(angle);
        mask.feather = Animated::Static(feather);
        clip_mut(&mut project, 0, 0).mask = Some(mask.clone());

        let frame =
            compositor.render_rgba8(&gpu.device, &gpu.queue, &project, 0, &mut provider, 64, 64)?;
        let alpha = |x, y| pixel_rgba(&frame, 64, x, y)[3];

        assert!(alpha(32, 32).abs_diff(if invert { 0 } else { 255 }) <= 1);
        assert_eq!(alpha(2, 2), if invert { 255 } else { 0 });
        if invert {
            assert_eq!(alpha(32, 20), 0);
            assert_eq!(alpha(20, 32), 255);
            assert_eq!(alpha(25, 18), 255);
        } else if feather > 0.0 {
            assert!((1..128).contains(&alpha(15, 32)));
            assert!((128..255).contains(&alpha(16, 32)));
        } else {
            assert_eq!(alpha(15, 32), 0);
            assert_eq!(alpha(16, 32), 255);
        }
    }
    Ok(())
}

#[test]
fn masked_chroma_key_and_grade_follow_stack_order_on_premultiplied_input() -> Result<(), RenderError>
{
    let (gpu, compositor) = setup();
    let mut project = single_layer_project(32);
    let mut provider = MockProvider::new().with("src", solid_rgba(32, 32, [0, 255, 0, 128]));
    let mut key = Effect::new(
        EffectId::from("key"),
        EffectKind::ChromaKey {
            key_color: Rgba::new(0., 1., 0., 1.),
            similarity: Animated::Static(0.05),
            smoothness: Animated::Static(0.),
            spill: Animated::Static(0.),
        },
    );
    key.mask = Some(Mask {
        center: Animated::Static(Vec2::new(0.25, 0.5)),
        size: Animated::Static(Vec2::new(0.5, 1.)),
        ..Default::default()
    });
    let mut grade = Effect::new(EffectId::from("grade"), EffectKind::color_grade());
    if let EffectKind::ColorGrade { saturation, .. } = &mut grade.kind {
        *saturation = Animated::Static(0.);
    }
    clip_mut(&mut project, 0, 0).effects = vec![key, grade];

    let first =
        compositor.render_rgba8(&gpu.device, &gpu.queue, &project, 0, &mut provider, 32, 32)?;
    clip_mut(&mut project, 0, 0).effects.reverse();
    let last =
        compositor.render_rgba8(&gpu.device, &gpu.queue, &project, 0, &mut provider, 32, 32)?;

    assert_eq!(pixel_rgba(&first, 32, 8, 16), [0; 4]);
    assert_eq!(pixel_rgba(&first, 32, 24, 16)[3], 128);
    assert_eq!(pixel_rgba(&last, 32, 8, 16)[3], 128);
    assert_eq!(pixel_rgba(&last, 32, 8, 16), pixel_rgba(&first, 32, 24, 16));
    Ok(())
}

#[test]
fn constant_luminance_errors_reach_compositor_without_a_placeholder() {
    struct Unsupported;
    impl FrameProvider for Unsupported {
        fn frames(&mut self, _: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
            Err(FrameError::UnsupportedConstantLuminance)
        }
    }
    let (gpu, compositor) = setup();
    let project = single_layer_project(8);
    let frame = solid_p010(
        8,
        8,
        512,
        512,
        512,
        color_meta(ColorMatrix::Bt2020Cl, ColorRange::Limited),
    );
    let mut supplied = MockProvider::new().with("src", frame);

    let providers: [&mut dyn FrameProvider; 2] = [&mut Unsupported, &mut supplied];
    for provider in providers {
        let result = compositor.render_rgba8(&gpu.device, &gpu.queue, &project, 0, provider, 8, 8);

        assert!(matches!(
            result,
            Err(RenderError::UnsupportedConstantLuminance)
        ));
    }
}

#[test]
fn wide_gamut_layers_convert_linear_primaries_and_preserve_alpha() {
    let (gpu, compositor) = setup();
    let input = [165, 120, 75];
    let [r, g, b] = input.map(srgb8_to_linear);
    let xyz_to_rgb = |[x, y, z]: [f64; 3]| {
        [
            3.240970 * x - 1.537383 * y - 0.498611 * z,
            -0.969244 * x + 1.875968 * y + 0.041555 * z,
            0.055630 * x - 0.203977 * y + 1.056972 * z,
        ]
        .map(linear_to_srgb8)
    };

    for (primaries, xyz) in [
        (
            ColorPrimaries::DisplayP3,
            [
                0.486571 * r + 0.265668 * g + 0.198217 * b,
                0.228975 * r + 0.691739 * g + 0.079287 * b,
                0.045113 * g + 1.043944 * b,
            ],
        ),
        (
            ColorPrimaries::Bt2020,
            [
                0.636958 * r + 0.144617 * g + 0.168881 * b,
                0.262700 * r + 0.677998 * g + 0.059302 * b,
                0.028073 * g + 1.060985 * b,
            ],
        ),
    ] {
        let [red, green, blue] = xyz_to_rgb(xyz);
        for alpha in [128, 255] {
            let mut frame = solid_rgba(8, 8, [input[0], input[1], input[2], alpha]);
            frame.meta.color.primaries = primaries;

            let actual = render_single_frame(&gpu, &compositor, 8, 8, frame);

            assert_pixel_close(
                &actual,
                8,
                4,
                4,
                [red, green, blue, alpha],
                1,
                "linear gamut conversion",
            );
        }
    }
}

#[test]
fn vignette_uses_unclipped_bounds_and_canvas_mask_without_changing_alpha() -> Result<(), RenderError>
{
    let (gpu, compositor) = setup();
    let mut project = single_layer_project(64);
    let mut provider = MockProvider::new().with("src", solid_rgba(64, 64, [255, 255, 255, 128]));
    let clip = clip_mut(&mut project, 0, 0);
    clip.transform.position = Animated::Static(Vec2::new(0.5, 0.0));
    let mut vignette = Effect::new(
        EffectId::from("edge"),
        EffectKind::Vignette {
            amount: Animated::Keyframed(vec![
                Keyframe::new(0, 0., Interpolation::Linear),
                Keyframe::new(500_000, 1., Interpolation::Linear),
            ]),
            midpoint: Animated::Static(0.25),
            feather: Animated::Static(0.),
        },
    );
    vignette.mask = Some(Mask {
        size: Animated::Static(Vec2::new(0.5, 1.0)),
        ..Default::default()
    });
    clip.effects.push(vignette);

    for (time, value) in [(0, 255), (250_000, linear_to_srgb8(0.5)), (500_000, 0)] {
        let frame = compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            time,
            &mut provider,
            64,
            64,
        )?;

        assert_pixel_close(&frame, 64, 36, 32, [value, value, value, 128], 2, "falloff");
        assert_pixel_close(&frame, 64, 46, 32, [255, 255, 255, 128], 2, "center");
        assert_pixel_close(&frame, 64, 60, 32, [255, 255, 255, 128], 2, "outside mask");
    }
    Ok(())
}

#[test]
fn hard_source_masks_keep_one_pixel_of_coverage_at_each_scale() -> Result<(), RenderError> {
    let (gpu, compositor) = setup();
    let mut project = single_layer_project(100);
    let mut provider = MockProvider::new().with("src", solid_rgba(100, 100, [0, 255, 0, 255]));
    let mut key = Effect::new(
        EffectId::from("key"),
        EffectKind::ChromaKey {
            key_color: Rgba::new(0., 1., 0., 1.),
            similarity: Animated::Static(0.05),
            smoothness: Animated::Static(0.),
            spill: Animated::Static(0.),
        },
    );

    for scale in [0.5, 1., 2.7] {
        for kind in [MaskKind::Rect, MaskKind::Ellipse] {
            // Align the left contour at (43.5, 50.5) in output coordinates.
            let span = 100. * scale;
            key.mask = Some(Mask {
                kind,
                center: Animated::Static(Vec2::new(0.625 - 6.5 / span, 0.5 + 0.5 / span)),
                size: Animated::Static(Vec2::new(0.25, 0.5)),
                feather: Animated::Static(0.),
                ..Default::default()
            });
            let clip = clip_mut(&mut project, 0, 0);
            clip.transform.scale = Animated::Static(scale);
            clip.effects = vec![key.clone()];

            let frame = compositor.render_rgba8(
                &gpu.device,
                &gpu.queue,
                &project,
                0,
                &mut provider,
                100,
                100,
            )?;
            let alpha = |x| pixel_rgba(&frame, 100, x, 50)[3];

            assert_eq!(alpha(42), 255);
            assert!(
                alpha(43).abs_diff(128) <= 1,
                "{kind:?} at {scale}: {}",
                alpha(43)
            );
            assert_eq!(alpha(44), 0);
        }
    }
    Ok(())
}
