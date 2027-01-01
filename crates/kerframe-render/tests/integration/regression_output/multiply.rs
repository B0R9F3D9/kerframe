use crate::common::{
    MockProvider, assert_pixel_close, canvas, media_asset, media_clip, pixel_rgba, setup,
    solid_rgba, track, w3c_multiply_expected,
};
use kerframe_core::{Animated, AssetId, AssetKind, BlendMode, Crop, Project, TrackKind, Vec2};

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
