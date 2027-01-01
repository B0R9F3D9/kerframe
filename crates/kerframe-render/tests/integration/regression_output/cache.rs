use crate::common::{
    MockProvider, assert_pixel_close, canvas, media_asset, media_clip, pixel_rgba, quadrant_rgba,
    reorder_rgba_frame, setup, solid_rgba, track,
};
use kerframe_core::frames::{FrameError, FrameProvider, FrameRequest, FrameSet};
use kerframe_core::{Animated, AssetId, AssetKind, BlendMode, PixelFormat, Project, TrackKind};
use kerframe_render::Compositor;

#[test]
fn opaque_rgba_bgra_direct_srgb_matches_convert_path() {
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
}

#[test]
fn opaque_and_semi_transparent_rgba_upload_paths_update_cache_accounting() {
    let (gpu, _compositor) = setup();
    let width = 16_u32;
    let height = 16_u32;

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

struct KeyedProvider {
    width: u32,
    height: u32,
    calls: Vec<(String, i64)>,
}

impl FrameProvider for KeyedProvider {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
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

#[test]
fn vram_layer_cache_hits_same_frame_and_separates_asset_keys() {
    let (gpu, compositor) = setup();
    let size = 16_u32;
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
}

#[test]
fn vram_layer_cache_separates_video_time_keys_and_bounds_capacity() {
    let (gpu, compositor) = setup();
    let size = 16_u32;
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
    let mut provider = KeyedProvider {
        width: size,
        height: size,
        calls: Vec::new(),
    };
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
    assert_eq!(compositor.cached_layer_texture_count(), 1);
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
        2,
        "different source times must not mix cache entries"
    );
    let video_zero_again = render(&project_video, &mut provider, 0);
    assert_eq!(video_zero, video_zero_again);
    assert_eq!(compositor.cached_layer_texture_count(), 2);

    // Cache capacity is bounded (16 entries): rendering more distinct timestamps evicts LRU
    // entries instead of growing without limit.
    for step in 1..=24_i64 {
        let _ = render(&project_video, &mut provider, step * 100_000);
    }
    assert_eq!(compositor.cached_layer_texture_count(), 16);
    assert!(compositor.cached_layer_texture_bytes() <= 256 * 1024 * 1024);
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
