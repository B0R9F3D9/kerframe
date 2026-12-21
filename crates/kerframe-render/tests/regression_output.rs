//! Regression tests for output alignment, chroma siting, odd dimensions, crop/mipmap sampling,
//! dithering, unpremultiply thresholds, Multiply fast-path, layer cache keys and texture reuse.
//!
//! Every test creates its own headless `wgpu` device and computes expectations analytically.

#![expect(
    clippy::panic,
    reason = "integration test helpers report failures directly"
)]

mod common;

use std::sync::Arc;

use common::{
    MockProvider, assert_frame_close, assert_pixel_close, canvas, clip_mut, color_meta,
    expected_yuv_display, linear_premul, linear_rgb_to_nv12_codes, linear_to_srgb8, media_asset,
    media_clip, pixel_rgba, project_with_tracks, quadrant_rgba, render_single_frame,
    reorder_rgba_frame, setup, single_layer_project, solid_gray, solid_nv12, solid_p010,
    solid_rgba, solid_yuv420p, solid_yuva420p, srgb8_to_linear, track, w3c_multiply_expected,
};
use kerframe_core::{
    Animated, AssetId, AssetKind, BlendMode, ColorMatrix, ColorMetadata, ColorRange, Crop,
    LayerParams, PixelFormat, Project, Rgba, TrackKind, Vec2,
};
use kerframe_media::{FrameProvider, FrameRequest, FrameSet, MediaError, Plane, VideoFrame};
use kerframe_render::wgpu;
use kerframe_render::{Compositor, RenderDevice};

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
    let source = VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0);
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
    let nv12 = VideoFrame::new(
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
    let p010 = VideoFrame::new(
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
    let varied = VideoFrame::new(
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

fn crop_pattern_frame(width: u32, height: u32, inside: (u32, u32, u32, u32)) -> VideoFrame {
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
    VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0)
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
        Arc::make_mut(&mut asset).metadata.rotation_deg = 90;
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
        let fg_clip = clip_mut(&mut project, 1, 0);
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

    fn striped_frame(width: u32, height: u32) -> VideoFrame {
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
        VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0)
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
    let source = VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0);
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
    clip_mut(&mut project, 0, 0).transform.opacity = Animated::Static(0.001);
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
    let rgba_bytes = match rgba.plane(0) {
        Some(plane) => plane.data.to_vec(),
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
        fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
            self.calls
                .push((request.asset.id.as_str().to_owned(), request.target_pts_us));
            let (r, g, b) = match request.asset.id.as_str() {
                "a" => (200_u8, 20_u8, 20_u8),
                "b" => (20, 200, 20),
                "v" if request.target_pts_us == 0 => (30, 60, 200),
                "v" => (200, 60, 30),
                _ => (128, 128, 128),
            };
            Ok(FrameSet::single(solid_rgba(
                self.width,
                self.height,
                [r, g, b, 255],
            )))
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
