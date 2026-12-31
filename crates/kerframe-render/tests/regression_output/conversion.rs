use crate::common::{
    MockProvider, assert_frame_close, assert_pixel_close, color_meta, expected_yuv_display,
    media_asset, media_clip, pixel_rgba, project_with_tracks, render_single_frame, setup,
    solid_gray, solid_nv12, solid_p010, solid_rgba, solid_yuv420p, solid_yuva420p, track,
};
use kerframe_core::frames::{Plane, VideoFrame};
use kerframe_core::{
    AssetId, AssetKind, ChromaLocation, ColorMatrix, ColorRange, PixelFormat, TrackKind,
};
use kerframe_render::Compositor;
use kerframe_render::wgpu;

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
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        #[cfg(windows)]
        flags: kerframe_render::RenderDevice::dx12_instance_flags(),
        ..Default::default()
    });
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

const ODD_WIDTH: u32 = 5;
const ODD_HEIGHT: u32 = 3;

fn assert_odd_frame_clamped(frame: &[u8], expected: [u8; 4], tolerance: u8, label: &str) {
    for y in 0..ODD_HEIGHT {
        for x in 0..ODD_WIDTH {
            assert_pixel_close(frame, ODD_WIDTH, x, y, expected, tolerance, label);
        }
    }
}

#[test]
fn odd_dimension_yuv_inputs_clamp_loads_for_all_formats() {
    let (gpu, compositor) = setup();
    let width = ODD_WIDTH;
    let height = ODD_HEIGHT;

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
    assert_odd_frame_clamped(
        &nv12,
        [expected[0], expected[1], expected[2], 255],
        3,
        "odd NV12 clamp",
    );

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
    assert_odd_frame_clamped(
        &yuv420p,
        [expected[0], expected[1], expected[2], 255],
        3,
        "odd YUV420P clamp",
    );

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
    assert_odd_frame_clamped(
        &yuva,
        [expected_yuva[0], expected_yuva[1], expected_yuva[2], 128],
        3,
        "odd YUVA420P clamp",
    );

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
    assert_odd_frame_clamped(
        &p010,
        [expected_p010[0], expected_p010[1], expected_p010[2], 255],
        3,
        "odd P010 clamp",
    );
}

#[test]
fn odd_dimension_rgb_and_gray_inputs_clamp_loads() {
    let (gpu, compositor) = setup();
    let width = ODD_WIDTH;
    let height = ODD_HEIGHT;

    let gray = render_single_frame(
        &gpu,
        &compositor,
        width,
        height,
        solid_gray(width, height, 77),
    );
    assert_odd_frame_clamped(&gray, [77, 77, 77, 255], 1, "odd Gray clamp");

    let rgba = render_single_frame(
        &gpu,
        &compositor,
        width,
        height,
        solid_rgba(width, height, [200, 100, 50, 255]),
    );
    assert_odd_frame_clamped(&rgba, [200, 100, 50, 255], 1, "odd RGBA clamp");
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

#[test]
fn chroma_siting_changes_horizontal_and_vertical_sampling_on_cached_frames() {
    let (gpu, compositor) = setup();

    for (location, u) in [
        (ChromaLocation::Center, 146.),
        (ChromaLocation::Left, 155.),
        (ChromaLocation::TopLeft, 164.),
        (ChromaLocation::Top, 155.),
        (ChromaLocation::BottomLeft, 146.),
        (ChromaLocation::Bottom, 137.),
    ] {
        let mut meta = color_meta(ColorMatrix::Bt709, ColorRange::Limited);
        meta.chroma_location = location;
        let frame = VideoFrame::new(
            4,
            4,
            PixelFormat::Nv12,
            vec![
                Plane::new(vec![126; 16], 4),
                Plane::new(vec![128, 128, 164, 128, 164, 128, 200, 128], 4),
            ],
            meta,
            0,
        );

        let actual = render_single_frame(&gpu, &compositor, 4, 4, frame);
        let [r, g, b] = expected_yuv_display(126., u, 128., true, true, 8);

        assert_pixel_close(&actual, 4, 1, 1, [r, g, b, 255], 2, "chroma siting");
    }
}
