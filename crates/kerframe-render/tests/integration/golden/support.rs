//! Headless golden-frame and behaviour tests for the `kerframe-render` compositor.
//!
//! Every test creates its own headless `wgpu` device (`RenderDevice::new_headless`) and runs the
//! same offscreen compositor used by export and MCP `render_frame`. Expected pixels are computed
//! analytically in `tests/common/mod.rs` with independent f64 implementations of the sRGB exact
//! EOTF/OETF (unified SDR input transfer) plus PQ/HLG references; no PNG goldens are stored, so
//! the assertions are robust across GPU backends while still enforcing tight per-channel
//! tolerances and PSNR thresholds.

#![expect(
    clippy::panic,
    reason = "golden test helpers report setup failures directly"
)]

pub(crate) use std::sync::Arc;

pub(crate) use crate::common::{
    CANVAS_H, CANVAS_W, MockProvider, assert_frame_close, assert_pixel_close, canvas, clip_mut,
    color_meta, hlg_decode, hlg_decode_rgb, linear_premul, linear_rgb_to_nv12_codes,
    linear_to_srgb8, max_channel_diff, media_asset, media_clip, nv12_to_yuv420p, pixel_rgba,
    pq_decode, quadrant_rgba, reorder_rgba_frame, solid_gray, solid_nv12, solid_p010, solid_rgba,
    solid_yuv420p, solid_yuva420p, srgb_decode, srgb_encode, srgb8_to_linear, track,
};
pub(crate) use kerframe_core::frames::{Plane, VideoFrame};
pub(crate) use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, BlendMode, Clip, ClipId, ColorMatrix,
    ColorMetadata, ColorRange, Crop, EditCommand, EditSource, LayerParams, PixelFormat, Project,
    ProjectEngine, PropertyChange, Rgba, TimeRemap, Track, TrackId, TrackKind, Transaction,
    TransferFunction, Transform, TrimEdge, Vec2,
};
pub(crate) use kerframe_render::{Compositor, PreviewOverride, RenderDevice, RenderError};

pub(crate) fn setup() -> (RenderDevice, Compositor) {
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

pub(crate) fn project_with_tracks(width: u32, height: u32, tracks: Vec<Arc<Track>>) -> Project {
    let mut project = Project::new(canvas(width, height));
    project.timeline.tracks = tracks;
    project
}

pub(crate) fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(crate) fn reference_two_layer_scene(width: u32, height: u32) -> (Vec<u8>, Vec<u8>) {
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

pub(crate) fn two_layer_project() -> Project {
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
            fit: kerframe_core::FitMode::Contain,
            flip_x: false,
            flip_y: false,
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

pub(crate) fn two_layer_provider() -> MockProvider {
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

pub(crate) fn expected_yuv_display(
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

pub(crate) fn render_single_frame(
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

pub(crate) fn pattern_project(width: u32, height: u32) -> Project {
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

pub(crate) fn gradient_provider(width: u32, height: u32) -> MockProvider {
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

pub(crate) fn checkerboard_provider(width: u32, height: u32) -> MockProvider {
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

pub(crate) const YUV_PARITY_DIMENSIONS: [(u32, u32); 7] = [
    (160, 90),
    (164, 90),
    (162, 90),
    (2, 2),
    (4, 2),
    (6, 2),
    (8, 2),
];
