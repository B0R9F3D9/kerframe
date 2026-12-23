use super::support::*;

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
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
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
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        }],
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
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
