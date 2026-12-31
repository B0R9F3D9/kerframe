use crate::common::{
    MockProvider, assert_pixel_close, canvas, clip_mut, linear_premul, linear_rgb_to_nv12_codes,
    linear_to_srgb8, max_channel_diff, media_asset, media_clip, pixel_rgba, project_with_tracks,
    setup, solid_gray, solid_rgba, srgb8_to_linear, track,
};
use kerframe_core::frames::VideoFrame;
use kerframe_core::{
    Animated, AssetId, AssetKind, ColorMetadata, Crop, LayerParams, PixelFormat, Project, Rgba,
    TrackKind, Vec2,
};
use kerframe_render::{Compositor, RenderDevice};
use std::sync::Arc;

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
fn crop_edge_half_texel_clamp_prevents_bleed_without_rotation() {
    let (gpu, compositor) = setup();

    // --- no display rotation: half-pixel shifted crop edges land between output pixels ---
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

#[test]
fn crop_edge_half_texel_clamp_prevents_bleed_with_display_rotation() {
    let (gpu, compositor) = setup();

    // --- 90-degree display rotation: displayed/coded texture dimensions are swapped ---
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

const BORDER_SIZE: u32 = 96;
const BORDER_BG_SRGB: [u8; 4] = [40, 80, 160, 255];
const BORDER_FG_SRGB: [u8; 4] = [220, 60, 40, 255];
const BORDER_SRGB: [u8; 3] = [30, 200, 80];
const BORDER_ALPHA: f32 = 0.5;

fn render_border_frame(gpu: &RenderDevice, compositor: &Compositor, border_width: f32) -> Vec<u8> {
    let mut project = Project::new(canvas(BORDER_SIZE, BORDER_SIZE));
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, BORDER_SIZE, BORDER_SIZE, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, BORDER_SIZE, BORDER_SIZE, 0),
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
            f32::from(BORDER_SRGB[0]) / 255.0,
            f32::from(BORDER_SRGB[1]) / 255.0,
            f32::from(BORDER_SRGB[2]) / 255.0,
            BORDER_ALPHA,
        ),
    };
    let mut provider = MockProvider::new()
        .with("bg", solid_rgba(BORDER_SIZE, BORDER_SIZE, BORDER_BG_SRGB))
        .with("fg", solid_rgba(BORDER_SIZE, BORDER_SIZE, BORDER_FG_SRGB));
    match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        BORDER_SIZE,
        BORDER_SIZE,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("border render failed: {error}"),
    }
}

#[test]
fn semi_transparent_border_reveals_source_instead_of_punching_a_hole() {
    let (gpu, compositor) = setup();
    let size = BORDER_SIZE;
    let frame = render_border_frame(&gpu, &compositor, 0.15);
    let bg = linear_premul(BORDER_BG_SRGB);
    let fg = linear_premul(BORDER_FG_SRGB);
    let a = f64::from(BORDER_ALPHA);
    let border = [
        srgb8_to_linear(BORDER_SRGB[0]) * a,
        srgb8_to_linear(BORDER_SRGB[1]) * a,
        srgb8_to_linear(BORDER_SRGB[2]) * a,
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
        [BORDER_FG_SRGB[0], BORDER_FG_SRGB[1], BORDER_FG_SRGB[2], 255],
        2,
        "interior fill",
    );
    assert_pixel_close(
        &frame,
        size,
        10,
        10,
        [BORDER_BG_SRGB[0], BORDER_BG_SRGB[1], BORDER_BG_SRGB[2], 255],
        2,
        "outside layer shows background",
    );

    // As border_width -> 0 the border must fade continuously into the borderless fast path.
    let tiny = render_border_frame(&gpu, &compositor, 0.0001);
    let none = render_border_frame(&gpu, &compositor, 0.0);
    let max_diff = max_channel_diff(&tiny, &none);
    assert!(
        max_diff <= 1,
        "border_px -> 0 must be continuous with border=0 (max diff {max_diff})"
    );
}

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

#[test]
fn downscaled_full_canvas_source_uses_mipmaps_without_aliasing() {
    let (gpu, compositor) = setup();
    let expected_gray = linear_to_srgb8(0.5);

    // Full-canvas 3x minification (192px source -> 64px output): without mipmaps the 1px stripes
    // alias into alternating black/white output pixels; the mip chain averages them to mid-gray.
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

#[test]
fn downscaled_pip_source_uses_mipmaps_without_aliasing() {
    let (gpu, compositor) = setup();
    let expected_gray = linear_to_srgb8(0.5);

    // Picture-in-picture downscale: 250px source at 25% transform scale inside a 128px canvas.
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

#[test]
fn nv12_chroma_is_left_sited_for_horizontal_gradient() {
    fn color_at(x: u32) -> [u8; 4] {
        let r = (x * 17).min(255) as u8;
        let b = (255 - x * 17).min(255) as u8;
        [r, 100, b, 255]
    }

    let (gpu, compositor) = setup();
    let width = 16_u32;
    let height = 4_u32;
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
fn cubic_upscale_matches_step_response_and_ignores_transparent_rgb()
-> Result<(), Box<dyn std::error::Error>> {
    let (gpu, compositor) = setup();
    let mut project = Project::new(canvas(32, 32));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 16, 16, 0),
    );
    project.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "src", 0, 1_000_000)],
    )];
    let pixels = (0..256)
        .flat_map(|i| {
            if i % 16 < 8 {
                [255, 0, 0, 0]
            } else {
                [0, 255, 0, 255]
            }
        })
        .collect();
    let mut provider = MockProvider::new().with(
        "src",
        VideoFrame::rgba8(16, 16, pixels, ColorMetadata::default(), 0),
    );

    let frame =
        compositor.render_rgba8(&gpu.device, &gpu.queue, &project, 0, &mut provider, 32, 32)?;

    // At t = 1/4 the unit step has value (t + 3t² - 2t³) / 2 = 13/64.
    for (x, alpha) in [(14, 0), (15, 52), (16, 203), (17, 255)] {
        let green = if alpha > 0 { 255 } else { 0 };
        assert_pixel_close(&frame, 32, x, 16, [0, green, 0, alpha], 2, "cubic alpha");
    }
    Ok(())
}

#[test]
fn adjacent_covers_match_unculled_composite_at_integer_and_fractional_seams()
-> Result<(), Box<dyn std::error::Error>> {
    let (gpu, compositor) = setup();
    let render = |start, uncertain| {
        let mut project = Project::new(canvas(64, 64));
        let mut provider = MockProvider::new();
        for (id, value) in [("base", 255), ("left", 32), ("right", 96)] {
            let mut asset = media_asset(id, AssetKind::Video, 64, 64, 1_000_000);
            let meta = &mut Arc::make_mut(&mut asset).metadata;
            meta.pixel_format = PixelFormat::Gray;
            // Keep identical decoded pixels while disabling the opacity proof for the reference.
            meta.has_alpha = uncertain;
            project.assets.insert(asset.id.clone(), asset);
            let mut clip = media_clip(id, id, 0, 1_000_000);
            match id {
                "left" => clip.crop.right = 0.5,
                "right" => clip.crop.left = start,
                _ => {}
            }
            project
                .timeline
                .tracks
                .push(track(id, TrackKind::Video, vec![clip]));
            provider = provider.with(id, solid_gray(64, 64, value));
        }

        let pixels =
            compositor.render_rgba8(&gpu.device, &gpu.queue, &project, 0, &mut provider, 64, 64)?;
        Ok::<_, kerframe_render::RenderError>((pixels, provider.calls.len()))
    };

    for (start, calls) in [(0.5, 2), (0.5 + 0.25 / 64.0, 3), (0.5 - 0.25 / 64.0, 2)] {
        let (reference, all) = render(start, true)?;
        let (culled, decoded) = render(start, false)?;

        assert_eq!(all, 3);
        assert_eq!(decoded, calls);
        assert!(reference == culled, "output differs at seam {start}");
    }
    Ok(())
}
