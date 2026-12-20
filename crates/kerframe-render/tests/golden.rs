//! Headless golden-frame and behaviour tests for the `kerframe-render` compositor.
//!
//! Every test creates its own headless `wgpu` device (`RenderDevice::new_headless`) and runs the
//! same offscreen compositor used by export and MCP `render_frame`. Expected pixels are computed
//! analytically in `tests/common/mod.rs` with independent f64 implementations of the sRGB exact
//! EOTF/OETF (unified SDR input transfer) plus PQ/HLG references; no PNG goldens are stored, so
//! the assertions are robust across GPU backends while still enforcing tight per-channel
//! tolerances and PSNR thresholds.

mod common;

use std::sync::Arc;

use common::{
    CANVAS_H, CANVAS_W, MockProvider, assert_frame_close, assert_pixel_close, canvas, clip_mut,
    color_meta, hlg_decode, hlg_decode_rgb, linear_premul, linear_rgb_to_nv12_codes,
    linear_to_srgb8, max_channel_diff, media_asset, media_clip, nv12_to_yuv420p, pixel_rgba,
    pq_decode, quadrant_rgba, reorder_rgba_frame, solid_gray, solid_nv12, solid_p010, solid_rgba,
    solid_yuv420p, solid_yuva420p, srgb_decode, srgb_encode, srgb8_to_linear, track,
};
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, BlendMode, Clip, ClipId, ColorMatrix,
    ColorMetadata, ColorRange, Crop, EditCommand, EditSource, LayerParams, PixelFormat, Project,
    ProjectEngine, PropertyChange, Rgba, TimeRemap, Track, TrackId, TrackKind, Transaction,
    TransferFunction, Transform, TrimEdge, Vec2,
};
use kerframe_media::{Plane, VideoFrame};
use kerframe_render::{Compositor, PreviewOverride, RenderDevice, RenderError};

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

fn project_with_tracks(width: u32, height: u32, tracks: Vec<Arc<Track>>) -> Project {
    let mut project = Project::new(canvas(width, height));
    project.timeline.tracks = tracks;
    project
}

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Analytic CPU reference for the two-layer golden scene (background split color + rotated,
/// scaled, cropped, semi-transparent foreground with a simple unrounded quad).
fn reference_two_layer_scene(width: u32, height: u32) -> (Vec<u8>, Vec<u8>) {
    let bg_left = [30_u8, 60, 200, 255];
    let bg_right = [200_u8, 90, 40, 255];
    let fg = [220_u8, 180, 60, 160];

    let canvas_w = f64::from(width);
    let canvas_h = f64::from(height);
    // Logical contain fit of 160x120 into 320x180 -> 240x180 (local coordinates 0..240, 0..180).
    let layer_w = 240.0_f64;
    let layer_h = 180.0_f64;
    let anchor = (0.5 * layer_w, 0.5 * layer_h);
    let crop = (0.125_f64, 0.125_f64, 0.1_f64, 0.1_f64);
    let local_x0 = crop.0 * layer_w;
    let local_y0 = crop.2 * layer_h;
    let quad_w = (1.0 - crop.0 - crop.1) * layer_w;
    let quad_h = (1.0 - crop.2 - crop.3) * layer_h;
    let position = (0.2_f64, -0.1_f64);
    let pos_px = (
        canvas_w * 0.5 + position.0 * canvas_w * 0.5,
        canvas_h * 0.5 + position.1 * canvas_h * 0.5,
    );
    let scale = 0.7_f64;
    let rotation = 25.0_f64.to_radians();
    let (sin_r, cos_r) = (rotation.sin(), rotation.cos());
    let opacity = 0.8_f64;

    let fg_alpha = f64::from(fg[3]) / 255.0;
    let fg_linear = [
        srgb8_to_linear(fg[0]),
        srgb8_to_linear(fg[1]),
        srgb8_to_linear(fg[2]),
    ];

    let mut expected = Vec::with_capacity((width * height * 4) as usize);
    for py in 0..height {
        for px in 0..width {
            let cx = f64::from(px) + 0.5;
            let cy = f64::from(py) + 0.5;
            let bg_srgb = if px < width / 2 { bg_left } else { bg_right };
            let bg_linear = [
                srgb8_to_linear(bg_srgb[0]),
                srgb8_to_linear(bg_srgb[1]),
                srgb8_to_linear(bg_srgb[2]),
            ];

            // Inverse transform: canvas px -> rotated/scaled local logical layer px.
            let dx = cx - pos_px.0;
            let dy = cy - pos_px.1;
            let inv_x = (cos_r * dx + sin_r * dy) / scale;
            let inv_y = (-sin_r * dx + cos_r * dy) / scale;
            let lx = anchor.0 + inv_x;
            let ly = anchor.1 + inv_y;
            let qx = lx - local_x0;
            let qy = ly - local_y0;
            // Rounded-rect SDF with radius 0 evaluated everywhere (matches layer.wgsl); the
            // coverage transition is 1 output pixel wide, so its local-pixel width scales
            // inversely with the local-to-output scale (transform scale * output scale = 0.7).
            let half = (quad_w * 0.5, quad_h * 0.5);
            let d = (qx - half.0, qy - half.1);
            let adx = d.0.abs() - half.0;
            let ady = d.1.abs() - half.1;
            let dist = (adx.max(0.0).powi(2) + ady.max(0.0).powi(2)).sqrt() + adx.max(ady).min(0.0);
            let local_to_output =
                scale * (f64::from(width) / canvas_w) * (f64::from(height) / canvas_h);
            let coverage = 1.0 - smoothstep(-0.5, 0.5, dist * local_to_output);

            let alpha_eff = fg_alpha * coverage * opacity;
            let mut out = [0_u8; 4];
            for channel in 0..3 {
                let premul_over =
                    fg_linear[channel] * alpha_eff + bg_linear[channel] * (1.0 - alpha_eff);
                out[channel] = linear_to_srgb8(premul_over);
            }
            out[3] = 255;
            expected.extend_from_slice(&out);
        }
    }
    // Return the foreground source color too so callers can check specific pixels.
    (expected, vec![fg[0], fg[1], fg[2], fg[3]])
}

fn two_layer_project() -> Project {
    let mut project = project_with_tracks(
        CANVAS_W,
        CANVAS_H,
        vec![
            track(
                "bg-track",
                TrackKind::Video,
                vec![media_clip("bg-clip", "bg", 0, 1_000_000)],
            ),
            track(
                "fg-track",
                TrackKind::Video,
                vec![media_clip("fg-clip", "fg", 0, 1_000_000)],
            ),
        ],
    );
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, CANVAS_W, CANVAS_H, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, 160, 120, 0),
    );
    let fg_clip = Clip {
        crop: Crop {
            left: 0.125,
            right: 0.125,
            top: 0.1,
            bottom: 0.1,
        },
        transform: Transform {
            position: Animated::Static(Vec2::new(0.2, -0.1)),
            scale: Animated::Static(0.7),
            rotation: Animated::Static(25.0),
            anchor: Vec2::new(0.5, 0.5),
            opacity: Animated::Static(0.8),
            blend_mode: BlendMode::Normal,
        },
        ..Clip::new_media(
            ClipId::from("fg-clip"),
            AssetId::from("fg"),
            0,
            0,
            1_000_000,
        )
    };
    *clip_mut(&mut project, 1, 0) = fg_clip;
    project
}

fn two_layer_provider() -> MockProvider {
    let bg = quadrant_rgba(
        CANVAS_W,
        CANVAS_H,
        [
            [30, 60, 200, 255],
            [200, 90, 40, 255],
            [30, 60, 200, 255],
            [200, 90, 40, 255],
        ],
    );
    let fg = solid_rgba(160, 120, [220, 180, 60, 160]);
    MockProvider::new().with("bg", bg).with("fg", fg)
}

#[test]
fn golden_two_layer_alpha_crop_transform_matches_analytic_reference() {
    let (gpu, compositor) = setup();
    let project = two_layer_project();
    let mut provider = two_layer_provider();

    let actual = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    let (expected, _fg) = reference_two_layer_scene(CANVAS_W, CANVAS_H);
    assert_eq!(actual.len(), expected.len());
    assert_frame_close(&actual, &expected, 3, 40.0, "two-layer analytic golden");

    // Explicit point checks: background corners and the anchor position (position 0.2,-0.1 ->
    // canvas pixel 192, 81) inside the transformed foreground quad.
    assert_pixel_close(&actual, CANVAS_W, 10, 10, [30, 60, 200, 255], 2, "bg left");
    assert_pixel_close(
        &actual,
        CANVAS_W,
        300,
        170,
        [200, 90, 40, 255],
        2,
        "bg right",
    );
    let anchor_pixel = pixel_rgba(&expected, CANVAS_W, 192, 81);
    let actual_anchor = pixel_rgba(&actual, CANVAS_W, 192, 81);
    for channel in 0..3 {
        assert!(
            actual_anchor[channel].abs_diff(anchor_pixel[channel]) <= 3,
            "anchor pixel mismatch: actual {actual_anchor:?}, expected {anchor_pixel:?}"
        );
    }
    assert!(
        actual_anchor != [30, 60, 200, 255] && actual_anchor != [220, 180, 60, 255],
        "anchor pixel must be a blend of foreground and background, got {actual_anchor:?}"
    );
    assert_eq!(actual_anchor[3], 255);

    // Determinism: a second full render on the same device yields bit-identical bytes.
    let mut provider_again = two_layer_provider();
    let repeat = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider_again,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("second render failed: {error}"),
    };
    assert_eq!(actual, repeat, "render_rgba8 must be deterministic");
}

#[test]
fn crop_trims_without_stretching_and_preserves_quadrant_orientation() {
    let (gpu, compositor) = setup();
    let colors = [
        [230, 40, 40, 255],
        [40, 220, 60, 255],
        [50, 70, 230, 255],
        [240, 220, 50, 255],
    ];
    let mut project = project_with_tracks(
        CANVAS_W,
        CANVAS_H,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, CANVAS_W, CANVAS_H, 0),
    );
    clip_mut(&mut project, 0, 0).crop = Crop {
        left: 0.25,
        right: 0.25,
        top: 0.25,
        bottom: 0.25,
    };
    let mut provider = MockProvider::new().with("src", quadrant_rgba(CANVAS_W, CANVAS_H, colors));
    let frame = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    // Visible quad occupies canvas x 80..240, y 45..135; UV [0.25..0.75]^2 maps quadrants:
    assert_pixel_close(&frame, CANVAS_W, 100, 60, colors[0], 2, "crop top-left");
    assert_pixel_close(&frame, CANVAS_W, 200, 60, colors[1], 2, "crop top-right");
    assert_pixel_close(&frame, CANVAS_W, 100, 110, colors[2], 2, "crop bottom-left");
    assert_pixel_close(
        &frame,
        CANVAS_W,
        200,
        110,
        colors[3],
        2,
        "crop bottom-right",
    );
    // Trimmed edges are transparent (canvas starts transparent).
    assert_pixel_close(&frame, CANVAS_W, 40, 60, [0, 0, 0, 0], 0, "left trim");
    assert_pixel_close(&frame, CANVAS_W, 280, 60, [0, 0, 0, 0], 0, "right trim");
    assert_pixel_close(&frame, CANVAS_W, 100, 20, [0, 0, 0, 0], 0, "top trim");
    assert_pixel_close(&frame, CANVAS_W, 100, 160, [0, 0, 0, 0], 0, "bottom trim");
}

#[test]
fn rgba_channel_orders_and_straight_alpha_match() {
    let (gpu, compositor) = setup();
    let colors = [
        [230, 40, 40, 255],
        [40, 220, 60, 180],
        [50, 70, 230, 90],
        [240, 220, 50, 255],
    ];
    let rgba_source = quadrant_rgba(4, 4, colors);
    let Some(plane) = rgba_source.plane(0) else {
        panic!("RGBA source frame has no plane");
    };
    let rgba_bytes = plane.data;

    let mut project = project_with_tracks(
        CANVAS_W,
        CANVAS_H,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 4, 4, 0),
    );

    let mut reference: Option<Vec<u8>> = None;
    for format in [
        PixelFormat::Rgba,
        PixelFormat::Bgra,
        PixelFormat::Argb,
        PixelFormat::Abgr,
    ] {
        let frame = reorder_rgba_frame(rgba_bytes, 4, 4, format.clone());
        let mut provider = MockProvider::new().with("src", frame);
        let rendered = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            CANVAS_W,
            CANVAS_H,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("render failed for {format}: {error}"),
        };
        // 4x4 contain-fits into 180x180 centered at x 70..250. Sample the four quadrants.
        assert_pixel_close(&rendered, CANVAS_W, 115, 45, colors[0], 2, "TL");
        assert_pixel_close(
            &rendered,
            CANVAS_W,
            205,
            45,
            colors[1],
            3,
            "TR semi-transparent",
        );
        assert_pixel_close(
            &rendered,
            CANVAS_W,
            115,
            135,
            colors[2],
            3,
            "BL semi-transparent",
        );
        assert_pixel_close(&rendered, CANVAS_W, 205, 135, colors[3], 2, "BR");
        // Pillarboxed areas stay transparent.
        assert_pixel_close(&rendered, CANVAS_W, 20, 90, [0, 0, 0, 0], 0, "pillarbox");
        match &reference {
            None => reference = Some(rendered),
            Some(first) => assert_eq!(
                first, &rendered,
                "channel order {format} must render identically to RGBA"
            ),
        }
    }
}

#[test]
fn layer_params_sdf_border_and_blend_modes_match_analytic_formulas() {
    let (gpu, compositor) = setup();
    let canvas_size = 160_u32;

    // --- Part A: rounded corners + border over an opaque background ---
    let mut project = project_with_tracks(
        canvas_size,
        canvas_size,
        vec![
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
        ],
    );
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, canvas_size, canvas_size, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, canvas_size, canvas_size, 0),
    );
    let border_srgb = [230_u8, 30, 40];
    clip_mut(&mut project, 1, 0).layer_params = LayerParams {
        corner_radius: Animated::Static(0.25),
        border_width: Animated::Static(0.1),
        border_color: Rgba::new(
            f32::from(border_srgb[0]) / 255.0,
            f32::from(border_srgb[1]) / 255.0,
            f32::from(border_srgb[2]) / 255.0,
            1.0,
        ),
    };
    let mut provider = MockProvider::new()
        .with(
            "bg",
            solid_rgba(canvas_size, canvas_size, [64, 128, 192, 255]),
        )
        .with(
            "fg",
            solid_rgba(canvas_size, canvas_size, [255, 255, 255, 255]),
        );
    let rendered = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        canvas_size,
        canvas_size,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert_pixel_close(
        &rendered,
        canvas_size,
        80,
        80,
        [255, 255, 255, 255],
        2,
        "inner fill",
    );
    assert_pixel_close(
        &rendered,
        canvas_size,
        8,
        80,
        [230, 30, 40, 255],
        3,
        "left border",
    );
    assert_pixel_close(
        &rendered,
        canvas_size,
        80,
        8,
        [230, 30, 40, 255],
        3,
        "top border",
    );
    assert_pixel_close(
        &rendered,
        canvas_size,
        80,
        25,
        [255, 255, 255, 255],
        2,
        "inside border",
    );
    assert_pixel_close(
        &rendered,
        canvas_size,
        2,
        2,
        [64, 128, 192, 255],
        2,
        "rounded corner TL",
    );
    assert_pixel_close(
        &rendered,
        canvas_size,
        157,
        157,
        [64, 128, 192, 255],
        2,
        "rounded corner BR",
    );

    // --- Part B: blend modes with opaque background and opaque foreground ---
    let bg_srgb = [64_u8, 128, 192];
    let fg_srgb = [200_u8, 100, 50];
    let bg_lin = [
        srgb8_to_linear(bg_srgb[0]),
        srgb8_to_linear(bg_srgb[1]),
        srgb8_to_linear(bg_srgb[2]),
    ];
    let fg_lin = [
        srgb8_to_linear(fg_srgb[0]),
        srgb8_to_linear(fg_srgb[1]),
        srgb8_to_linear(fg_srgb[2]),
    ];
    let expected = |blend: BlendMode| -> [u8; 4] {
        let mut out = [0_u8; 4];
        for channel in 0..3 {
            let f = fg_lin[channel];
            let b = bg_lin[channel];
            let linear = match blend {
                BlendMode::Normal => f,
                BlendMode::Add => (f + b).clamp(0.0, 1.0),
                BlendMode::Screen => f + b - f * b,
                BlendMode::Multiply => f * b,
            };
            out[channel] = linear_to_srgb8(linear);
        }
        out[3] = 255;
        out
    };
    for blend in [
        BlendMode::Normal,
        BlendMode::Add,
        BlendMode::Screen,
        BlendMode::Multiply,
    ] {
        let mut project = project_with_tracks(
            canvas_size,
            canvas_size,
            vec![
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
            ],
        );
        project.assets.insert(
            AssetId::from("bg"),
            media_asset("bg", AssetKind::Image, canvas_size, canvas_size, 0),
        );
        project.assets.insert(
            AssetId::from("fg"),
            media_asset("fg", AssetKind::Image, canvas_size, canvas_size, 0),
        );
        clip_mut(&mut project, 1, 0).transform.blend_mode = blend;
        let mut provider = MockProvider::new()
            .with(
                "bg",
                solid_rgba(canvas_size, canvas_size, [64, 128, 192, 255]),
            )
            .with(
                "fg",
                solid_rgba(canvas_size, canvas_size, [200, 100, 50, 255]),
            );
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
            Err(error) => panic!("render failed for {blend:?}: {error}"),
        };
        assert_pixel_close(
            &frame,
            canvas_size,
            80,
            80,
            expected(blend),
            2,
            &format!("blend {blend:?}"),
        );
    }

    // --- Part C: straight alpha + layer opacity composite in linear light ---
    let mut project = project_with_tracks(
        canvas_size,
        canvas_size,
        vec![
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
        ],
    );
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, canvas_size, canvas_size, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, canvas_size, canvas_size, 0),
    );
    clip_mut(&mut project, 1, 0).transform.opacity = Animated::Static(0.5);
    let fg_half = [200_u8, 100, 50, 128];
    let mut provider = MockProvider::new()
        .with(
            "bg",
            solid_rgba(canvas_size, canvas_size, [64, 128, 192, 255]),
        )
        .with("fg", solid_rgba(canvas_size, canvas_size, fg_half));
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
        Err(error) => panic!("render failed: {error}"),
    };
    let fg_premul = linear_premul(fg_half);
    let alpha_eff = fg_premul[3] * 0.5;
    let mut expected_alpha = [0_u8; 4];
    for channel in 0..3 {
        let linear = fg_premul[channel] * 0.5 + bg_lin[channel] * (1.0 - alpha_eff);
        expected_alpha[channel] = linear_to_srgb8(linear);
    }
    expected_alpha[3] = 255;
    assert_pixel_close(
        &frame,
        canvas_size,
        80,
        80,
        expected_alpha,
        2,
        "opacity+alpha blend",
    );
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
    // SDR input conversion uses the exact sRGB EOTF for every format; the RGBA8 output pass
    // re-encodes with the exact sRGB OETF, so in-gamut display values round-trip unchanged.
    let r_lin = srgb_decode(y + 2.0 * (1.0 - kr) * cr);
    let g_lin = srgb_decode(y - 2.0 * (1.0 - kb) * kb / kg * cb - 2.0 * (1.0 - kr) * kr / kg * cr);
    let b_lin = srgb_decode(y + 2.0 * (1.0 - kb) * cb);
    [
        linear_to_srgb8(r_lin),
        linear_to_srgb8(g_lin),
        linear_to_srgb8(b_lin),
    ]
}

fn render_single_frame(
    gpu: &RenderDevice,
    compositor: &Compositor,
    width: u32,
    height: u32,
    frame: VideoFrame,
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

#[test]
fn yuv_input_conversion_covers_formats_matrices_ranges_and_p010() {
    let (gpu, compositor) = setup();
    let size = 8_u32;

    // 1) NV12, BT.709 limited.
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            8,
            8,
            126,
            150,
            195,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected = expected_yuv_display(126.0, 150.0, 195.0, true, true, 8);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 255],
        3,
        "NV12 709 limited",
    );

    // 2) NV12, BT.601 full.
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            8,
            8,
            140,
            160,
            110,
            color_meta(ColorMatrix::Bt601, ColorRange::Full),
        ),
    );
    let expected = expected_yuv_display(140.0, 160.0, 110.0, false, false, 8);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 255],
        3,
        "NV12 601 full",
    );

    // 3) YUV420P with Unknown matrix/range on an SD frame -> BT.601 limited fallback.
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_yuv420p(8, 8, 120, 135, 150, ColorMetadata::default()),
    );
    let expected = expected_yuv_display(120.0, 135.0, 150.0, false, true, 8);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 255],
        3,
        "YUV420P unknown fallback",
    );

    // 4) P010, BT.709 limited (10-bit code values / 1023).
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_p010(
            8,
            8,
            512,
            600,
            700,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected = expected_yuv_display(512.0, 600.0, 700.0, true, true, 10);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 255],
        3,
        "P010 709 limited",
    );
    // Same P010 sample values with explicit Full range must decode differently.
    let frame_full = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_p010(
            8,
            8,
            512,
            600,
            700,
            color_meta(ColorMatrix::Bt709, ColorRange::Full),
        ),
    );
    let expected_full = expected_yuv_display(512.0, 600.0, 700.0, true, false, 10);
    assert_pixel_close(
        &frame_full,
        size,
        4,
        4,
        [expected_full[0], expected_full[1], expected_full[2], 255],
        3,
        "P010 709 full",
    );

    // 5) YUVA420P straight alpha -> premultiplied linear -> straight sRGB output.
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_yuva420p(
            8,
            8,
            180,
            120,
            150,
            128,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected = expected_yuv_display(180.0, 120.0, 150.0, true, true, 8);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 128],
        3,
        "YUVA420P alpha",
    );

    // 6) Gray8 is linearized with the sRGB EOTF and re-encoded on RGBA8 output.
    let frame = render_single_frame(&gpu, &compositor, 4, 4, solid_gray(4, 4, 77));
    assert_pixel_close(&frame, 4, 2, 2, [77, 77, 77, 255], 1, "Gray8");

    // 7) Padded source strides are repacked before upload.
    let mut y_padded = Vec::new();
    let mut uv_padded = Vec::new();
    for _ in 0..8 {
        y_padded.extend_from_slice(&[126_u8; 8]);
        y_padded.extend_from_slice(&[0_u8; 8]); // padding bytes must be ignored
    }
    for _ in 0..4 {
        for _ in 0..4 {
            uv_padded.extend_from_slice(&[150_u8, 195]);
        }
        uv_padded.extend_from_slice(&[9_u8; 8]);
    }
    let padded = VideoFrame::new(
        8,
        8,
        PixelFormat::Nv12,
        vec![Plane::new(y_padded, 16), Plane::new(uv_padded, 16)],
        color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        0,
    );
    let padded_frame = render_single_frame(&gpu, &compositor, size, size, padded);
    let tight_frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            8,
            8,
            126,
            150,
            195,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    assert_eq!(
        padded_frame, tight_frame,
        "padded strides must match tight frames"
    );
}

#[test]
fn nv12_and_yuv420p10_output_conversion_reports_limited_range_codes() {
    let (gpu, compositor) = setup();
    let size = 16_u32;
    let colors: [[u8; 4]; 6] = [
        [0, 0, 0, 255],
        [255, 255, 255, 255],
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [128, 64, 32, 255],
    ];
    for color in colors {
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
        let mut provider = MockProvider::new().with("src", solid_rgba(size, size, color));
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
            Err(error) => panic!("render_nv12 failed: {error}"),
        };
        assert_eq!(nv12.y.len(), (size * size) as usize);
        assert_eq!(nv12.uv.len(), (size * size / 2) as usize);
        assert_eq!(nv12.byte_len(), (size * size * 3 / 2) as usize);
        let linear = [
            srgb8_to_linear(color[0]),
            srgb8_to_linear(color[1]),
            srgb8_to_linear(color[2]),
        ];
        // Display-referred sRGB OETF + BT.709 luma matrix; +-0.5 LSB dithering adds at most 1.
        let (ey, eu, ev) = linear_rgb_to_nv12_codes(linear);
        let expected_y = ey.round().clamp(0.0, 255.0) as u8;
        let expected_u = eu.round().clamp(0.0, 255.0) as u8;
        let expected_v = ev.round().clamp(0.0, 255.0) as u8;
        for &value in &nv12.y {
            assert!(
                value.abs_diff(expected_y) <= 2,
                "color {color:?}: Y {value} != expected {expected_y}"
            );
        }
        let (uv_pairs, _remainder) = nv12.uv.as_chunks::<2>();
        for pair in uv_pairs {
            assert!(
                pair[0].abs_diff(expected_u) <= 2 && pair[1].abs_diff(expected_v) <= 2,
                "color {color:?}: UV {:?} != expected ({expected_u}, {expected_v})",
                pair
            );
        }
        if color == [0, 0, 0, 255] {
            assert!(
                nv12.y.iter().all(|&value| value == 16),
                "black Y must be 16"
            );
            assert!(
                uv_pairs.iter().all(|pair| *pair == [128, 128]),
                "black UV must be 128"
            );
        }
        if color == [255, 255, 255, 255] {
            assert!(
                nv12.y.iter().all(|&value| value == 235),
                "white Y must be 235"
            );
            assert!(
                uv_pairs.iter().all(|pair| *pair == [128, 128]),
                "white UV must be 128"
            );
        }

        // 10-bit planar output (limited range codes 64..940 / 64..960).
        let mut provider = MockProvider::new().with("src", solid_rgba(size, size, color));
        let frame10 = match compositor.render_yuv420p10(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("render_yuv420p10 failed: {error}"),
        };
        assert_eq!(frame10.y.len(), (size * size) as usize);
        assert_eq!(frame10.u.len(), (size * size / 4) as usize);
        assert_eq!(frame10.v.len(), (size * size / 4) as usize);
        assert_eq!(
            frame10.to_le_bytes().len(),
            (size * size * 3 / 2) as usize * 2
        );
        let r = srgb_encode(linear[0]);
        let g = srgb_encode(linear[1]);
        let b = srgb_encode(linear[2]);
        let y_prime = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let cb = (b - y_prime) / 1.8556;
        let cr = (r - y_prime) / 1.5748;
        let ey10 = (64.0 + 876.0 * y_prime).round() as i32;
        let eu10 = (512.0 + 896.0 * cb).round() as i32;
        let ev10 = (512.0 + 896.0 * cr).round() as i32;
        for &value in &frame10.y {
            assert!(
                (i32::from(value) - ey10).abs() <= 2,
                "color {color:?}: Y10 {value} != expected {ey10}"
            );
        }
        for (&u, &v) in frame10.u.iter().zip(frame10.v.iter()) {
            assert!(
                (i32::from(u) - eu10).abs() <= 2 && (i32::from(v) - ev10).abs() <= 2,
                "color {color:?}: UV10 ({u}, {v}) != expected ({eu10}, {ev10})"
            );
        }
        if color == [0, 0, 0, 255] {
            assert!(frame10.y.iter().all(|&value| value == 64));
            assert!(frame10.u.iter().all(|&value| value == 512));
            assert!(frame10.v.iter().all(|&value| value == 512));
        }
        if color == [255, 255, 255, 255] {
            assert!(frame10.y.iter().all(|&value| value == 940));
            assert!(frame10.u.iter().all(|&value| value == 512));
            assert!(frame10.v.iter().all(|&value| value == 512));
        }
    }

    // Odd dimensions must be rejected for YUV420 output; zero dimensions for every output.
    let project = project_with_tracks(
        16,
        16,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    let mut provider = MockProvider::new().with("src", solid_rgba(16, 16, [10, 20, 30, 255]));
    let odd = compositor.render_nv12(&gpu.device, &gpu.queue, &project, 0, &mut provider, 15, 16);
    assert!(matches!(
        odd,
        Err(RenderError::OddDimensions {
            width: 15,
            height: 16
        })
    ));
    let odd10 =
        compositor.render_yuv420p10(&gpu.device, &gpu.queue, &project, 0, &mut provider, 16, 15);
    assert!(matches!(
        odd10,
        Err(RenderError::OddDimensions {
            width: 16,
            height: 15
        })
    ));
    let zero = compositor.render_rgba8(&gpu.device, &gpu.queue, &project, 0, &mut provider, 0, 16);
    assert!(matches!(zero, Err(RenderError::InvalidConfig(_))));
}

#[test]
fn missing_media_placeholder_is_deterministic_and_shared_by_all_fallbacks() {
    let (gpu, compositor) = setup();
    let width = 160_u32;
    let height = 90_u32;
    let missing_asset = Asset::new(
        AssetId::from("src"),
        AssetKind::Image,
        "missing.png",
        "",
        AssetMetadata {
            width,
            height,
            ..AssetMetadata::default()
        },
    );
    assert_eq!(
        missing_asset.status,
        kerframe_core::AssetStatus::MissingMedia
    );
    let mut missing_project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    missing_project
        .assets
        .insert(AssetId::from("src"), Arc::new(missing_asset));

    let mut failing = MockProvider::failing();
    let first = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &missing_project,
        0,
        &mut failing,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert!(
        failing.calls.is_empty(),
        "offline assets must not call the provider"
    );
    let second = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &missing_project,
        0,
        &mut failing,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert_eq!(first, second, "placeholder must be deterministic");
    // Opaque diagonal stripes: all pixels opaque, at least two distinct gray levels.
    let (pixels, _remainder) = first.as_chunks::<4>();
    assert!(
        pixels.iter().all(|px| px[3] == 255),
        "placeholder must be opaque"
    );
    let unique: std::collections::BTreeSet<[u8; 4]> = pixels.iter().copied().collect();
    assert!(
        unique.len() >= 2,
        "placeholder must contain deterministic stripes"
    );

    // Online asset whose provider fails with a decode error draws the same placeholder.
    let online_project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    let mut online_project = online_project;
    online_project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    let mut provider_fail = MockProvider::failing();
    let from_error = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &online_project,
        0,
        &mut provider_fail,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert_eq!(
        from_error, first,
        "decode error placeholder must match offline placeholder"
    );
    assert_eq!(provider_fail.calls.len(), 1);

    // Unsupported pixel format from the provider also degrades to the same placeholder.
    let invalid = VideoFrame::new(
        2,
        2,
        PixelFormat::Other("yuv411p".to_owned()),
        Vec::new(),
        ColorMetadata::default(),
        0,
    );
    let mut provider_invalid = MockProvider::new().with("src", invalid);
    let from_invalid = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &online_project,
        0,
        &mut provider_invalid,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert_eq!(from_invalid, first, "invalid frame placeholder must match");

    // Text clips render the same deterministic placeholder in Phase 1.
    let mut text_project = project_with_tracks(
        width,
        height,
        vec![track(
            "text",
            TrackKind::OverlayText,
            vec![Clip::new_text(
                ClipId::from("t"),
                kerframe_core::TextClipData::plain("Hello"),
                0,
                1_000_000,
            )],
        )],
    );
    text_project.assets.clear();
    let mut provider_empty = MockProvider::new();
    let from_text = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &text_project,
        0,
        &mut provider_empty,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert_eq!(
        from_text, first,
        "text placeholder must match missing-media placeholder"
    );
}

#[test]
fn timeline_order_time_interval_speed_and_render_frame_scaling_work() {
    let (gpu, compositor) = setup();
    let width = 80_u32;
    let height = 45_u32;
    let mut project = project_with_tracks(
        width,
        height,
        vec![
            track(
                "bottom",
                TrackKind::Video,
                vec![media_clip("bottom-clip", "red", 0, 500_000)],
            ),
            track(
                "top",
                TrackKind::Video,
                vec![media_clip("top-clip", "blue", 0, 1_000_000)],
            ),
        ],
    );
    project.assets.insert(
        AssetId::from("red"),
        media_asset("red", AssetKind::Image, width, height, 0),
    );
    project.assets.insert(
        AssetId::from("blue"),
        media_asset("blue", AssetKind::Image, width, height, 0),
    );
    // Top track clip covers the left half only via crop right = 0.5, so the right half at
    // t < 500ms shows the bottom track; at t >= 500ms the bottom clip is inactive.
    {
        let top = clip_mut(&mut project, 1, 0);
        top.crop = Crop {
            left: 0.0,
            right: 0.5,
            top: 0.0,
            bottom: 0.0,
        };
        top.time_remap = TimeRemap::Constant {
            speed: 2.0,
            reverse: false,
        };
        top.source_in = 100_000;
    }
    let mut provider = MockProvider::new()
        .with("red", solid_rgba(width, height, [255, 0, 0, 255]))
        .with("blue", solid_rgba(width, height, [0, 0, 255, 255]));

    let at_zero = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert_pixel_close(
        &at_zero,
        width,
        10,
        20,
        [0, 0, 255, 255],
        2,
        "top layer visible",
    );
    assert_pixel_close(
        &at_zero,
        width,
        70,
        20,
        [255, 0, 0, 255],
        2,
        "bottom layer visible",
    );
    // Static image clips always request source time 0; provider is called bottom-to-top.
    assert_eq!(
        provider.calls,
        vec![("red".to_owned(), 0), ("blue".to_owned(), 0)]
    );

    // Half-open interval: at t = 500_000 the bottom clip is no longer active; the top clip
    // remains and its requested static image time stays 0.
    provider.calls.clear();
    let at_half = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        500_000,
        &mut provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert_pixel_close(
        &at_half,
        width,
        10,
        20,
        [0, 0, 255, 255],
        2,
        "top still visible",
    );
    assert_pixel_close(&at_half, width, 70, 20, [0, 0, 0, 0], 0, "bottom inactive");
    assert_eq!(provider.calls, vec![("blue".to_owned(), 0)]);

    // At t = 1_000_000 no clip is active -> fully transparent output.
    let at_end = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        1_000_000,
        &mut provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render failed: {error}"),
    };
    assert!(
        at_end.iter().all(|&byte| byte == 0),
        "no active clips -> transparent frame"
    );

    // Video clip source time = source_in + round(local_time * speed).
    let mut video_project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "vid", 1_000_000, 1_000_000)],
        )],
    );
    video_project.assets.insert(
        AssetId::from("vid"),
        media_asset("vid", AssetKind::Video, width, height, 10_000_000),
    );
    {
        let clip = clip_mut(&mut video_project, 0, 0);
        clip.source_in = 100_000;
        clip.time_remap = TimeRemap::Constant {
            speed: 2.0,
            reverse: false,
        };
    }
    let mut video_provider =
        MockProvider::new().with("vid", solid_rgba(width, height, [9, 9, 9, 255]));
    let _ = compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &video_project,
        1_250_000,
        &mut video_provider,
        width,
        height,
    );
    assert_eq!(video_provider.calls, vec![("vid".to_owned(), 600_000)]);

    // Disabled clips are skipped.
    clip_mut(&mut video_project, 0, 0).enabled = false;
    video_provider.calls.clear();
    let _ = compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &video_project,
        1_250_000,
        &mut video_provider,
        width,
        height,
    );
    assert!(video_provider.calls.is_empty());

    // render_frame_rgba8 honours max_width while preserving aspect and never upscaling.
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
    let mut empty = MockProvider::failing();
    let half =
        match compositor.render_frame_rgba8(&gpu, &placeholder_project, 0, &mut empty, Some(160)) {
            Ok(frame) => frame,
            Err(error) => panic!("render_frame_rgba8 failed: {error}"),
        };
    assert_eq!((half.width, half.height), (160, 90));
    assert_eq!(half.data.len(), 160 * 90 * 4);
    let full = match compositor.render_frame_rgba8(&gpu, &placeholder_project, 0, &mut empty, None)
    {
        Ok(frame) => frame,
        Err(error) => panic!("render_frame_rgba8 failed: {error}"),
    };
    assert_eq!((full.width, full.height), (320, 180));
    let not_upscaled = match compositor.render_frame_rgba8(
        &gpu,
        &placeholder_project,
        0,
        &mut empty,
        Some(4096),
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render_frame_rgba8 failed: {error}"),
    };
    assert_eq!((not_upscaled.width, not_upscaled.height), (320, 180));
}

#[test]
fn nv12_render_is_deterministic_and_even_dimensions_are_enforced() {
    let (gpu, compositor) = setup();
    let project = two_layer_project();
    let mut first_provider = two_layer_provider();
    let mut second_provider = two_layer_provider();
    let first = match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut first_provider,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render_nv12 failed: {error}"),
    };
    let second = match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut second_provider,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render_nv12 failed: {error}"),
    };
    assert_eq!(first, second, "render_nv12 must be deterministic");
    assert_eq!(first.y.len(), (CANVAS_W * CANVAS_H) as usize);
    assert_eq!(first.uv.len(), (CANVAS_W * CANVAS_H / 2) as usize);
}

#[test]
fn clearing_output_buffer_pool_keeps_rendering_deterministic() {
    let (gpu, compositor) = setup();
    let project = two_layer_project();
    let render = |provider: &mut MockProvider| match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        provider,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render_nv12 failed: {error}"),
    };
    let first = render(&mut two_layer_provider());
    compositor.clear_output_buffer_pool();
    let second = render(&mut two_layer_provider());
    assert_eq!(
        first, second,
        "clearing idle output slots must not affect rendering"
    );
}

#[test]
fn full_range_yuv_0_5_maps_to_srgb_128_via_unified_srgb_eotf() {
    let (gpu, compositor) = setup();
    let size = 8_u32;
    // Full-range Y = 128 is display-referred ~0.5 with neutral chroma. Decoding with the exact
    // sRGB EOTF and re-encoding with the sRGB OETF must return 128, not the ~139 produced by
    // mixing the BT.709 camera EOTF inverse with an sRGB output.
    let nv12 = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            size,
            size,
            128,
            128,
            128,
            color_meta(ColorMatrix::Bt709, ColorRange::Full),
        ),
    );
    assert_pixel_close(
        &nv12,
        size,
        4,
        4,
        [128, 128, 128, 255],
        1,
        "NV12 full Y=128",
    );
    assert!(
        pixel_rgba(&nv12, size, 4, 4)[0].abs_diff(139) > 5,
        "mixed BT.709-EOTF/sRGB-OETF path would shift 128 toward 139"
    );

    let p010 = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_p010(
            size,
            size,
            512,
            512,
            512,
            color_meta(ColorMatrix::Bt709, ColorRange::Full),
        ),
    );
    assert_pixel_close(
        &p010,
        size,
        4,
        4,
        [128, 128, 128, 255],
        1,
        "P010 full code 512/1023",
    );
}

#[test]
fn hdr_transfer_metadata_applies_pq_hlg_and_sdr_remains_srgb() {
    let (gpu, compositor) = setup();
    let size = 8_u32;
    let base = color_meta(ColorMatrix::Bt709, ColorRange::Limited);
    let with_transfer = |transfer| ColorMetadata { transfer, ..base };

    let nv12_y = 126_u8;
    let nv12_display = (f64::from(nv12_y) - 16.0) / 219.0;
    let p010_y = 502_u16;
    let p010_display = (f64::from(p010_y) - 64.0) / 876.0;

    for (display, expected_nv12_luma_vary) in [(nv12_display, true), (p010_display, false)] {
        let sdr_expected = linear_to_srgb8(srgb_decode(display));
        let pq_expected = linear_to_srgb8(pq_decode(display));
        let hlg_expected = linear_to_srgb8(hlg_decode(display));
        assert!(
            sdr_expected.abs_diff(pq_expected) > 20 && sdr_expected.abs_diff(hlg_expected) > 20,
            "test display value must separate SDR/PQ/HLG appreciably"
        );

        let render = |transfer: TransferFunction| -> Vec<u8> {
            let frame = if expected_nv12_luma_vary {
                solid_nv12(size, size, nv12_y, 128, 128, with_transfer(transfer))
            } else {
                solid_p010(size, size, p010_y, 512, 512, with_transfer(transfer))
            };
            render_single_frame(&gpu, &compositor, size, size, frame)
        };

        let sdr_bt709 = render(TransferFunction::Bt709);
        let sdr_srgb = render(TransferFunction::Srgb);
        let sdr_unknown = render(TransferFunction::Unknown);
        assert_eq!(sdr_bt709, sdr_srgb, "Bt709 SDR metadata maps to sRGB");
        assert_eq!(sdr_bt709, sdr_unknown, "Unknown SDR metadata maps to sRGB");
        let sdr_pixel = pixel_rgba(&sdr_bt709, size, 4, 4);
        assert!(
            sdr_pixel[0].abs_diff(sdr_expected) <= 2,
            "SDR output {sdr_pixel:?} != expected sRGB {:?}",
            [sdr_expected; 3]
        );

        let pq = render(TransferFunction::Smpte2084);
        let pq_pixel = pixel_rgba(&pq, size, 4, 4);
        assert!(
            pq_pixel[0].abs_diff(pq_expected) <= 3,
            "PQ output {pq_pixel:?} != expected {pq_expected}"
        );
        let hlg = render(TransferFunction::Hlg);
        let hlg_pixel = pixel_rgba(&hlg, size, 4, 4);
        assert!(
            hlg_pixel[0].abs_diff(hlg_expected) <= 3,
            "HLG output {hlg_pixel:?} != expected {hlg_expected}"
        );
        assert!(
            pq_pixel[0].abs_diff(hlg_pixel[0]) > 10,
            "PQ and HLG must produce distinct outputs"
        );
    }

    // Chromatic HLG check: the BT.2100 OOTF is a scalar luminance gain, not a per-channel
    // pow(scene, 1.2), so saturated colors must match the luminance-based reference.
    let (y, u, v) = (126.0_f64, 150.0_f64, 180.0_f64);
    let yd = (y - 16.0) / 219.0;
    let cb = (u - 128.0) / 224.0;
    let cr = (v - 128.0) / 224.0;
    let display_rgb = [
        yd + 1.5748 * cr,
        yd - 0.187_324 * cb - 0.468_124 * cr,
        yd + 1.8556 * cb,
    ];
    let expected_hlg = hlg_decode_rgb(display_rgb);
    let expected_pixel = [
        linear_to_srgb8(expected_hlg[0]),
        linear_to_srgb8(expected_hlg[1]),
        linear_to_srgb8(expected_hlg[2]),
        255,
    ];
    let colored = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            size,
            size,
            126,
            150,
            180,
            with_transfer(TransferFunction::Hlg),
        ),
    );
    assert_pixel_close(
        &colored,
        size,
        4,
        4,
        expected_pixel,
        4,
        "HLG chromatic OOTF",
    );
}

fn pattern_project(width: u32, height: u32) -> Project {
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "pat-track",
            TrackKind::Video,
            vec![media_clip("pat-clip", "pat", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("pat"),
        media_asset("pat", AssetKind::Image, width, height, 0),
    );
    project
}

fn gradient_provider(width: u32, height: u32) -> MockProvider {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    let max_x = width.saturating_sub(1).max(1);
    for y in 0..height {
        for x in 0..width {
            let ramp = ((x * 255) / max_x) as u8;
            let r = ramp.wrapping_add(((x * 13 + y * 29) & 0x3f) as u8);
            let g = (((x * 19 + y * 7) % 256) as u8) ^ (((y & 1) * 37) as u8);
            let b = 255_u8.saturating_sub(((x * 11 + y * 17) % 256) as u8);
            data.extend_from_slice(&[r, g, b, 255]);
        }
    }
    let frame = VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0);
    MockProvider::new().with("pat", frame)
}

fn checkerboard_provider(width: u32, height: u32) -> MockProvider {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            // Saturated alternating pixels stress AVCHROMA_LOC_LEFT halo across workgroup seams.
            let px = if ((x + y) & 1) == 0 {
                [248, 22, 215, 255]
            } else {
                [18, 238, 34, 255]
            };
            data.extend_from_slice(&px);
        }
    }
    let frame = VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0);
    MockProvider::new().with("pat", frame)
}

const YUV_PARITY_DIMENSIONS: [(u32, u32); 7] = [
    (160, 90),
    (164, 90),
    (162, 90),
    (2, 2),
    (4, 2),
    (6, 2),
    (8, 2),
];

#[test]
fn yuv420p_and_p010le_outputs_match_nv12_and_planar10_across_all_widths() {
    let (gpu, compositor) = setup();
    let base_project = two_layer_project();

    // Test width % 8 == 0 (fast yuv420p + fast nv12/p010/yuv420p10),
    // width % 8 == 4 (atomic yuv420p vs fast nv12), width % 4 == 2 (all atomic),
    // and minimal sub-workgroup widths (2x2..8x2) across flat, gradient, and checkerboard scenes.
    for (width, height) in YUV_PARITY_DIMENSIONS {
        let pat_project = pattern_project(width, height);
        let scenes = [
            ("two_layer", &base_project, two_layer_provider()),
            ("gradient", &pat_project, gradient_provider(width, height)),
            (
                "checkerboard",
                &pat_project,
                checkerboard_provider(width, height),
            ),
        ];
        for (scene_name, project, mut provider) in scenes {
            let nv12 = compositor
                .render_nv12_on(&gpu, project, 0, &mut provider, width, height)
                .expect("render_nv12_on failed");
            let yuv420p = compositor
                .render_yuv420p_on(&gpu, project, 0, &mut provider, width, height)
                .expect("render_yuv420p_on failed");
            assert_eq!(
                yuv420p.data(),
                nv12_to_yuv420p(&nv12),
                "{scene_name}: yuv420p must match nv12 bit-for-bit at {width}x{height}"
            );

            let planar10 = compositor
                .render_yuv420p10_on(&gpu, project, 0, &mut provider, width, height)
                .expect("render_yuv420p10_on failed");
            let p010 = compositor
                .render_p010le_on(&gpu, project, 0, &mut provider, width, height)
                .expect("render_p010le_on failed");

            let expected_y: Vec<u16> = planar10.y.iter().map(|&code| code << 6).collect();
            assert_eq!(
                p010.y, expected_y,
                "{scene_name}: P010LE Y plane must match planar10 << 6 at {width}x{height}"
            );
            let mut expected_uv = Vec::with_capacity(planar10.u.len() * 2);
            for (&u_code, &v_code) in planar10.u.iter().zip(planar10.v.iter()) {
                expected_uv.push(u_code << 6);
                expected_uv.push(v_code << 6);
            }
            assert_eq!(
                p010.uv, expected_uv,
                "{scene_name}: P010LE UV plane must match interleaved planar10 << 6 at {width}x{height}"
            );
        }
    }
}

#[test]
fn tier1_storage_surface_outputs_match_tier3_when_supported() {
    let (gpu, compositor) = setup();
    let base_project = two_layer_project();

    for (width, height) in YUV_PARITY_DIMENSIONS {
        let pat_project = pattern_project(width, height);
        let scenes = [
            ("two_layer", &base_project, two_layer_provider()),
            ("gradient", &pat_project, gradient_provider(width, height)),
            (
                "checkerboard",
                &pat_project,
                checkerboard_provider(width, height),
            ),
        ];
        for (scene_name, project, mut provider) in scenes {
            if compositor.supports_nv12_surface() {
                let tier3 = compositor
                    .render_nv12_on(&gpu, project, 0, &mut provider, width, height)
                    .expect("tier3 nv12 failed");
                let tier1 = compositor
                    .render_nv12_surface_on(&gpu, project, 0, &mut provider, width, height)
                    .expect("tier1 nv12 surface failed");
                assert_eq!(
                    tier1.y, tier3.y,
                    "{scene_name}: NV12 Tier-1 Y differs at {width}x{height}"
                );
                assert_eq!(
                    tier1.uv, tier3.uv,
                    "{scene_name}: NV12 Tier-1 UV differs at {width}x{height}"
                );
            } else {
                assert!(matches!(
                    compositor.render_nv12_surface_on(
                        &gpu,
                        project,
                        0,
                        &mut provider,
                        width,
                        height
                    ),
                    Err(RenderError::InvalidConfig(_))
                ));
            }

            if compositor.supports_p010_surface() {
                let tier3 = compositor
                    .render_p010le_on(&gpu, project, 0, &mut provider, width, height)
                    .expect("tier3 p010 failed");
                let tier1 = compositor
                    .render_p010_surface_on(&gpu, project, 0, &mut provider, width, height)
                    .expect("tier1 p010 surface failed");
                assert_eq!(
                    tier1.y, tier3.y,
                    "{scene_name}: P010 Tier-1 Y differs at {width}x{height}"
                );
                assert_eq!(
                    tier1.uv, tier3.uv,
                    "{scene_name}: P010 Tier-1 UV differs at {width}x{height}"
                );
            } else {
                assert!(matches!(
                    compositor.render_p010_surface_on(
                        &gpu,
                        project,
                        0,
                        &mut provider,
                        width,
                        height
                    ),
                    Err(RenderError::InvalidConfig(_))
                ));
            }
        }
    }
}

#[test]
fn preview_video_fade_override_matches_committed_fade_and_does_not_mutate_project() {
    let (gpu, compositor) = setup();
    const W: u32 = 64;
    const H: u32 = 36;
    let mut project = Project::new(canvas(W, H));
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, W, H, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, W, H, 0),
    );
    let fg = Clip {
        transform: Transform {
            opacity: Animated::Static(0.8),
            ..Transform::default()
        },
        ..media_clip("fg-clip", "fg", 0, 1_000_000)
    };
    project.timeline.tracks = vec![
        track(
            "v1",
            TrackKind::Video,
            vec![media_clip("bg-clip", "bg", 0, 1_000_000)],
        ),
        track("v2", TrackKind::Video, vec![fg]),
    ];
    project.validate().expect("valid fade project");
    let before = project.clone();
    let mut provider = MockProvider::new()
        .with("bg", solid_rgba(W, H, [20, 40, 220, 255]))
        .with("fg", solid_rgba(W, H, [230, 50, 30, 255]));
    let base = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            &project,
            500_000,
            &mut provider,
            W,
            H,
        )
        .expect("base render");
    let override_preview = PreviewOverride {
        trim: None,
        clip_id: ClipId::from("fg-clip"),
        source_start: 0,
        target_track_id: TrackId::from("v2"),
        timeline_start: 0,
        video_fade: Some((TrimEdge::Start, 1_000_000)),
        group: Vec::new(),
    };
    let transient = compositor
        .render_rgba8_frame_with_override(
            &gpu.device,
            &gpu.queue,
            &project,
            500_000,
            &mut provider,
            W,
            H,
            Some(&override_preview),
        )
        .expect("transient fade render");
    let mut engine = ProjectEngine::new(project.clone()).expect("engine");
    let outcome = engine
        .apply(Transaction::new(
            "commit fade",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::VideoFade {
                    clip_id: ClipId::from("fg-clip"),
                    edge: TrimEdge::Start,
                    duration_us: 1_000_000,
                },
            }],
        ))
        .expect("fade transaction");
    let committed = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            outcome.snapshot.project(),
            500_000,
            &mut provider,
            W,
            H,
        )
        .expect("committed fade render");
    assert!(
        max_channel_diff(&transient.data, &base.data) >= 20,
        "midpoint fade override must visibly differ from the unfaded base frame"
    );
    assert!(
        max_channel_diff(&committed.data, &base.data) >= 20,
        "committed midpoint fade must visibly differ from the unfaded base frame"
    );
    assert_frame_close(
        &transient.data,
        &committed.data,
        2,
        45.0,
        "transient video fade override vs committed ProjectEngine frame",
    );
    assert_eq!(
        project, before,
        "rendering a transient override must not mutate the caller project"
    );
    assert!(project.validate().is_ok());
}

#[test]
fn preview_group_move_matches_committed_group_move_with_second_participant_visible() {
    let (gpu, compositor) = setup();
    const W: u32 = 64;
    const H: u32 = 36;
    let mut project = Project::new(canvas(W, H));
    project.assets.insert(
        AssetId::from("blue"),
        media_asset("blue", AssetKind::Image, W, H, 0),
    );
    project.assets.insert(
        AssetId::from("red"),
        media_asset("red", AssetKind::Image, W, H, 0),
    );
    let top = Clip {
        transform: Transform {
            opacity: Animated::Static(0.5),
            ..Transform::default()
        },
        ..media_clip("second", "red", 0, 1_000_000)
    };
    project.timeline.tracks = vec![
        track(
            "t1",
            TrackKind::Video,
            vec![media_clip("first", "blue", 0, 1_000_000)],
        ),
        track("t2", TrackKind::Video, vec![top]),
    ];
    project.validate().expect("valid group move project");
    let before = project.clone();
    let mut provider = MockProvider::new()
        .with("blue", solid_rgba(W, H, [10, 30, 220, 255]))
        .with("red", solid_rgba(W, H, [230, 40, 30, 255]));
    let base_late = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            &project,
            2_500_000,
            &mut provider,
            W,
            H,
        )
        .expect("base late render");
    let primary = PreviewOverride {
        trim: None,
        clip_id: ClipId::from("first"),
        source_start: 0,
        target_track_id: TrackId::from("t1"),
        timeline_start: 2_000_000,
        video_fade: None,
        group: vec![PreviewOverride {
            trim: None,
            clip_id: ClipId::from("second"),
            source_start: 0,
            target_track_id: TrackId::from("t2"),
            timeline_start: 2_000_000,
            video_fade: None,
            group: Vec::new(),
        }],
    };
    let transient_late = compositor
        .render_rgba8_frame_with_override(
            &gpu.device,
            &gpu.queue,
            &project,
            2_500_000,
            &mut provider,
            W,
            H,
            Some(&primary),
        )
        .expect("transient group move render");
    let transient_old = compositor
        .render_rgba8_frame_with_override(
            &gpu.device,
            &gpu.queue,
            &project,
            500_000,
            &mut provider,
            W,
            H,
            Some(&primary),
        )
        .expect("transient old position render");
    let mut engine = ProjectEngine::new(project.clone()).expect("engine");
    let outcome = engine
        .apply(Transaction::new(
            "move group",
            EditSource::Human,
            vec![
                EditCommand::MoveClip {
                    clip_id: ClipId::from("first"),
                    target_track_id: TrackId::from("t1"),
                    timeline_start: 2_000_000,
                },
                EditCommand::MoveClip {
                    clip_id: ClipId::from("second"),
                    target_track_id: TrackId::from("t2"),
                    timeline_start: 2_000_000,
                },
            ],
        ))
        .expect("group move transaction");
    let committed_late = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            outcome.snapshot.project(),
            2_500_000,
            &mut provider,
            W,
            H,
        )
        .expect("committed group move render");
    let committed_old = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            outcome.snapshot.project(),
            500_000,
            &mut provider,
            W,
            H,
        )
        .expect("committed old position render");
    let mixed = pixel_rgba(&transient_late.data, W, W / 2, H / 2);
    assert!(
        mixed[0] >= 80 && mixed[2] >= 80,
        "both moved group participants must contribute to the frame: {mixed:?}"
    );
    assert_eq!(
        pixel_rgba(&transient_old.data, W, W / 2, H / 2),
        [0, 0, 0, 0],
        "old position must be empty during transient group move"
    );
    assert_eq!(
        pixel_rgba(&committed_old.data, W, W / 2, H / 2),
        [0, 0, 0, 0],
        "old position must be empty after committed group move"
    );
    assert!(
        max_channel_diff(&transient_late.data, &base_late.data) >= 80,
        "group move preview must differ from the empty late base frame"
    );
    assert_frame_close(
        &transient_late.data,
        &committed_late.data,
        2,
        45.0,
        "transient group move override vs committed ProjectEngine group move frame",
    );
    assert_eq!(
        project, before,
        "group preview rendering must not mutate the caller project"
    );
    assert!(project.validate().is_ok());
}
