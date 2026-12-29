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

struct FrameRenderer<'a> {
    gpu: &'a RenderDevice,
    compositor: &'a Compositor,
    width: u32,
    height: u32,
}

impl<'a> FrameRenderer<'a> {
    fn new(gpu: &'a RenderDevice, compositor: &'a Compositor, width: u32, height: u32) -> Self {
        Self {
            gpu,
            compositor,
            width,
            height,
        }
    }

    fn rgba(
        &self,
        project: &Project,
        time_us: i64,
        provider: &mut MockProvider,
    ) -> Result<Vec<u8>, RenderError> {
        self.compositor.render_rgba8(
            &self.gpu.device,
            &self.gpu.queue,
            project,
            time_us,
            provider,
            self.width,
            self.height,
        )
    }

    fn rgba_frame(
        &self,
        project: &Project,
        time_us: i64,
        provider: &mut MockProvider,
    ) -> Result<Vec<u8>, RenderError> {
        self.compositor
            .render_rgba8_frame(
                &self.gpu.device,
                &self.gpu.queue,
                project,
                time_us,
                provider,
                self.width,
                self.height,
            )
            .map(|frame| frame.data)
    }

    fn rgba_frame_with_override(
        &self,
        project: &Project,
        time_us: i64,
        provider: &mut MockProvider,
        preview: &PreviewOverride,
    ) -> Result<Vec<u8>, RenderError> {
        self.compositor
            .render_rgba8_frame_with_override(
                &self.gpu.device,
                &self.gpu.queue,
                project,
                time_us,
                provider,
                self.width,
                self.height,
                Some(preview),
            )
            .map(|frame| frame.data)
    }
}

fn two_layer_size_project(canvas_size: u32) -> Project {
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

    project
}

fn two_layer_size_provider(canvas_size: u32, bg: [u8; 4], fg: [u8; 4]) -> MockProvider {
    MockProvider::new()
        .with("bg", solid_rgba(canvas_size, canvas_size, bg))
        .with("fg", solid_rgba(canvas_size, canvas_size, fg))
}

#[test]
fn rounded_corners_and_border_match_analytic_layer_params() {
    let (gpu, compositor) = setup();
    let canvas_size = 160_u32;
    let renderer = FrameRenderer::new(&gpu, &compositor, canvas_size, canvas_size);

    let mut project = two_layer_size_project(canvas_size);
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
    let mut provider =
        two_layer_size_provider(canvas_size, [64, 128, 192, 255], [255, 255, 255, 255]);
    let rendered = renderer
        .rgba(&project, 0, &mut provider)
        .expect("render border params");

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
}

#[test]
fn blend_modes_match_analytic_formulas() {
    let (gpu, compositor) = setup();
    let canvas_size = 160_u32;
    let renderer = FrameRenderer::new(&gpu, &compositor, canvas_size, canvas_size);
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
        let mut project = two_layer_size_project(canvas_size);
        clip_mut(&mut project, 1, 0).transform.blend_mode = blend;
        let mut provider =
            two_layer_size_provider(canvas_size, [64, 128, 192, 255], [200, 100, 50, 255]);
        let frame = renderer
            .rgba(&project, 0, &mut provider)
            .expect("render blend mode");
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
}

#[test]
fn straight_alpha_and_layer_opacity_composite_in_linear_light() {
    let (gpu, compositor) = setup();
    let canvas_size = 160_u32;
    let renderer = FrameRenderer::new(&gpu, &compositor, canvas_size, canvas_size);
    let bg_srgb = [64_u8, 128, 192];
    let bg_lin = [
        srgb8_to_linear(bg_srgb[0]),
        srgb8_to_linear(bg_srgb[1]),
        srgb8_to_linear(bg_srgb[2]),
    ];

    let mut project = two_layer_size_project(canvas_size);
    clip_mut(&mut project, 1, 0).transform.opacity = Animated::Static(0.5);
    let fg_half = [200_u8, 100, 50, 128];
    let mut provider = two_layer_size_provider(canvas_size, [64, 128, 192, 255], fg_half);
    let frame = renderer
        .rgba(&project, 0, &mut provider)
        .expect("render opacity blend");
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

const PLACEHOLDER_WIDTH: u32 = 160;
const PLACEHOLDER_HEIGHT: u32 = 90;

fn missing_media_project() -> Project {
    let missing_asset = Asset::new(
        AssetId::from("src"),
        AssetKind::Image,
        "missing.png",
        "",
        AssetMetadata {
            width: PLACEHOLDER_WIDTH,
            height: PLACEHOLDER_HEIGHT,
            ..AssetMetadata::default()
        },
    );
    assert_eq!(
        missing_asset.status,
        kerframe_core::AssetStatus::MissingMedia
    );
    let mut project = project_with_tracks(
        PLACEHOLDER_WIDTH,
        PLACEHOLDER_HEIGHT,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project
        .assets
        .insert(AssetId::from("src"), Arc::new(missing_asset));

    project
}

fn online_source_project() -> Project {
    let mut project = project_with_tracks(
        PLACEHOLDER_WIDTH,
        PLACEHOLDER_HEIGHT,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset(
            "src",
            AssetKind::Image,
            PLACEHOLDER_WIDTH,
            PLACEHOLDER_HEIGHT,
            0,
        ),
    );

    project
}

fn render_placeholder_with(
    gpu: &RenderDevice,
    compositor: &Compositor,
    project: &Project,
    provider: &mut MockProvider,
) -> Result<Vec<u8>, RenderError> {
    compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        project,
        0,
        provider,
        PLACEHOLDER_WIDTH,
        PLACEHOLDER_HEIGHT,
    )
}

fn missing_media_placeholder(
    gpu: &RenderDevice,
    compositor: &Compositor,
) -> Result<Vec<u8>, RenderError> {
    let project = missing_media_project();
    let mut failing = MockProvider::failing();

    render_placeholder_with(gpu, compositor, &project, &mut failing)
}

#[test]
fn missing_media_placeholder_is_deterministic_and_opaque_stripes() {
    let (gpu, compositor) = setup();
    let missing_project = missing_media_project();
    let mut failing = MockProvider::failing();
    let first = render_placeholder_with(&gpu, &compositor, &missing_project, &mut failing)
        .expect("render placeholder");
    assert!(
        failing.calls.is_empty(),
        "offline assets must not call the provider"
    );

    let second = render_placeholder_with(&gpu, &compositor, &missing_project, &mut failing)
        .expect("render placeholder repeat");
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
}

#[test]
fn provider_decode_error_matches_missing_media_placeholder() {
    let (gpu, compositor) = setup();
    let first = missing_media_placeholder(&gpu, &compositor).expect("render placeholder");
    let online_project = online_source_project();
    let mut provider_fail = MockProvider::failing();
    let from_error =
        render_placeholder_with(&gpu, &compositor, &online_project, &mut provider_fail)
            .expect("render decode error placeholder");
    assert_eq!(
        from_error, first,
        "decode error placeholder must match offline placeholder"
    );
    assert_eq!(provider_fail.calls.len(), 1);
}

#[test]
fn unsupported_pixel_format_matches_missing_media_placeholder() {
    let (gpu, compositor) = setup();
    let first = missing_media_placeholder(&gpu, &compositor).expect("render placeholder");
    let online_project = online_source_project();
    let invalid = VideoFrame::new(
        2,
        2,
        PixelFormat::Other("yuv411p".to_owned()),
        Vec::new(),
        ColorMetadata::default(),
        0,
    );
    let mut provider_invalid = MockProvider::new().with("src", invalid);
    let from_invalid =
        render_placeholder_with(&gpu, &compositor, &online_project, &mut provider_invalid)
            .expect("render invalid frame placeholder");
    assert_eq!(from_invalid, first, "invalid frame placeholder must match");
}

#[test]
fn text_clip_matches_missing_media_placeholder() {
    let (gpu, compositor) = setup();
    let first = missing_media_placeholder(&gpu, &compositor).expect("render placeholder");
    // Text clips render the same deterministic placeholder in Phase 1.
    let mut text_project = project_with_tracks(
        PLACEHOLDER_WIDTH,
        PLACEHOLDER_HEIGHT,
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
    let from_text = render_placeholder_with(&gpu, &compositor, &text_project, &mut provider_empty)
        .expect("render text placeholder");
    assert_eq!(
        from_text, first,
        "text placeholder must match missing-media placeholder"
    );
}

const TIMELINE_WIDTH: u32 = 80;
const TIMELINE_HEIGHT: u32 = 45;

fn timeline_layering_project() -> (Project, MockProvider) {
    let mut project = project_with_tracks(
        TIMELINE_WIDTH,
        TIMELINE_HEIGHT,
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
        media_asset("red", AssetKind::Image, TIMELINE_WIDTH, TIMELINE_HEIGHT, 0),
    );
    project.assets.insert(
        AssetId::from("blue"),
        media_asset("blue", AssetKind::Image, TIMELINE_WIDTH, TIMELINE_HEIGHT, 0),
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
    let provider = MockProvider::new()
        .with(
            "red",
            solid_rgba(TIMELINE_WIDTH, TIMELINE_HEIGHT, [255, 0, 0, 255]),
        )
        .with(
            "blue",
            solid_rgba(TIMELINE_WIDTH, TIMELINE_HEIGHT, [0, 0, 255, 255]),
        );

    (project, provider)
}

#[test]
fn timeline_order_and_half_open_intervals_select_visible_layers() {
    let (gpu, compositor) = setup();
    let renderer = FrameRenderer::new(&gpu, &compositor, TIMELINE_WIDTH, TIMELINE_HEIGHT);
    let (project, mut provider) = timeline_layering_project();

    let at_zero = renderer
        .rgba(&project, 0, &mut provider)
        .expect("render timeline start");
    assert_pixel_close(
        &at_zero,
        TIMELINE_WIDTH,
        10,
        20,
        [0, 0, 255, 255],
        2,
        "top layer visible",
    );
    assert_pixel_close(
        &at_zero,
        TIMELINE_WIDTH,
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
    let at_half = renderer
        .rgba(&project, 500_000, &mut provider)
        .expect("render timeline half");
    assert_pixel_close(
        &at_half,
        TIMELINE_WIDTH,
        10,
        20,
        [0, 0, 255, 255],
        2,
        "top still visible",
    );
    assert_pixel_close(
        &at_half,
        TIMELINE_WIDTH,
        70,
        20,
        [0, 0, 0, 0],
        0,
        "bottom inactive",
    );
    assert_eq!(provider.calls, vec![("blue".to_owned(), 0)]);

    // At t = 1_000_000 no clip is active -> fully transparent output.
    let at_end = renderer
        .rgba(&project, 1_000_000, &mut provider)
        .expect("render timeline end");
    assert!(
        at_end.iter().all(|&byte| byte == 0),
        "no active clips -> transparent frame"
    );
}

fn video_speed_project_and_provider() -> (Project, MockProvider) {
    let mut video_project = project_with_tracks(
        TIMELINE_WIDTH,
        TIMELINE_HEIGHT,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "vid", 1_000_000, 1_000_000)],
        )],
    );
    video_project.assets.insert(
        AssetId::from("vid"),
        media_asset(
            "vid",
            AssetKind::Video,
            TIMELINE_WIDTH,
            TIMELINE_HEIGHT,
            10_000_000,
        ),
    );
    {
        let clip = clip_mut(&mut video_project, 0, 0);
        clip.source_in = 100_000;
        clip.time_remap = TimeRemap::Constant {
            speed: 2.0,
            reverse: false,
        };
    }
    let video_provider = MockProvider::new().with(
        "vid",
        solid_rgba(TIMELINE_WIDTH, TIMELINE_HEIGHT, [9, 9, 9, 255]),
    );

    (video_project, video_provider)
}

#[test]
fn video_source_time_follows_speed_and_disabled_clips_are_skipped() {
    let (gpu, compositor) = setup();
    let renderer = FrameRenderer::new(&gpu, &compositor, TIMELINE_WIDTH, TIMELINE_HEIGHT);
    let (mut video_project, mut video_provider) = video_speed_project_and_provider();

    // Video clip source time = source_in + round(local_time * speed).
    let _ = renderer
        .rgba(&video_project, 1_250_000, &mut video_provider)
        .expect("render speed frame");
    assert_eq!(video_provider.calls, vec![("vid".to_owned(), 600_000)]);

    // Disabled clips are skipped.
    clip_mut(&mut video_project, 0, 0).enabled = false;
    video_provider.calls.clear();
    let _ = renderer
        .rgba(&video_project, 1_250_000, &mut video_provider)
        .expect("render speed frame");
    assert!(video_provider.calls.is_empty());
}

#[test]
fn render_frame_rgba8_honours_max_width_without_upscaling() {
    let (gpu, compositor) = setup();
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

const PREVIEW_WIDTH: u32 = 64;
const PREVIEW_HEIGHT: u32 = 36;

fn preview_fade_project_and_provider() -> (Project, MockProvider) {
    let mut project = Project::new(canvas(PREVIEW_WIDTH, PREVIEW_HEIGHT));
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, PREVIEW_WIDTH, PREVIEW_HEIGHT, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, PREVIEW_WIDTH, PREVIEW_HEIGHT, 0),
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
    assert!(project.validate().is_ok(), "fade project must validate");
    let provider = MockProvider::new()
        .with(
            "bg",
            solid_rgba(PREVIEW_WIDTH, PREVIEW_HEIGHT, [20, 40, 220, 255]),
        )
        .with(
            "fg",
            solid_rgba(PREVIEW_WIDTH, PREVIEW_HEIGHT, [230, 50, 30, 255]),
        );

    (project, provider)
}

fn fade_preview_override() -> PreviewOverride {
    PreviewOverride {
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
    }
}

#[test]
fn preview_video_fade_override_matches_committed_fade_and_does_not_mutate_project() {
    let (gpu, compositor) = setup();
    let renderer = FrameRenderer::new(&gpu, &compositor, PREVIEW_WIDTH, PREVIEW_HEIGHT);
    let (project, mut provider) = preview_fade_project_and_provider();
    let before = project.clone();

    let base = renderer
        .rgba_frame(&project, 500_000, &mut provider)
        .expect("base render");
    let transient = renderer
        .rgba_frame_with_override(&project, 500_000, &mut provider, &fade_preview_override())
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
    let committed = renderer
        .rgba_frame(outcome.snapshot.project(), 500_000, &mut provider)
        .expect("committed fade render");

    assert!(
        max_channel_diff(&transient, &base) >= 20,
        "midpoint fade override must visibly differ from the unfaded base frame"
    );
    assert!(
        max_channel_diff(&committed, &base) >= 20,
        "committed midpoint fade must visibly differ from the unfaded base frame"
    );
    assert_frame_close(
        &transient,
        &committed,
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

fn preview_group_project_and_provider() -> (Project, MockProvider) {
    let mut project = Project::new(canvas(PREVIEW_WIDTH, PREVIEW_HEIGHT));
    project.assets.insert(
        AssetId::from("blue"),
        media_asset("blue", AssetKind::Image, PREVIEW_WIDTH, PREVIEW_HEIGHT, 0),
    );
    project.assets.insert(
        AssetId::from("red"),
        media_asset("red", AssetKind::Image, PREVIEW_WIDTH, PREVIEW_HEIGHT, 0),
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
    assert!(
        project.validate().is_ok(),
        "group move project must validate"
    );
    let provider = MockProvider::new()
        .with(
            "blue",
            solid_rgba(PREVIEW_WIDTH, PREVIEW_HEIGHT, [10, 30, 220, 255]),
        )
        .with(
            "red",
            solid_rgba(PREVIEW_WIDTH, PREVIEW_HEIGHT, [230, 40, 30, 255]),
        );

    (project, provider)
}

fn group_move_preview_override() -> PreviewOverride {
    PreviewOverride {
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
    }
}

#[test]
fn preview_group_move_matches_committed_group_move_with_second_participant_visible() {
    let (gpu, compositor) = setup();
    let renderer = FrameRenderer::new(&gpu, &compositor, PREVIEW_WIDTH, PREVIEW_HEIGHT);
    let (project, mut provider) = preview_group_project_and_provider();
    let before = project.clone();

    let base_late = renderer
        .rgba_frame(&project, 2_500_000, &mut provider)
        .expect("base late render");
    let primary = group_move_preview_override();
    let transient_late = renderer
        .rgba_frame_with_override(&project, 2_500_000, &mut provider, &primary)
        .expect("transient group move render");
    let transient_old = renderer
        .rgba_frame_with_override(&project, 500_000, &mut provider, &primary)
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
    let committed_late = renderer
        .rgba_frame(outcome.snapshot.project(), 2_500_000, &mut provider)
        .expect("committed group move render");
    let committed_old = renderer
        .rgba_frame(outcome.snapshot.project(), 500_000, &mut provider)
        .expect("committed old position render");

    let mixed = pixel_rgba(
        &transient_late,
        PREVIEW_WIDTH,
        PREVIEW_WIDTH / 2,
        PREVIEW_HEIGHT / 2,
    );
    assert!(
        mixed[0] >= 80 && mixed[2] >= 80,
        "both moved group participants must contribute to the frame: {mixed:?}"
    );
    assert_eq!(
        pixel_rgba(
            &transient_old,
            PREVIEW_WIDTH,
            PREVIEW_WIDTH / 2,
            PREVIEW_HEIGHT / 2
        ),
        [0, 0, 0, 0],
        "old position must be empty during transient group move"
    );
    assert_eq!(
        pixel_rgba(
            &committed_old,
            PREVIEW_WIDTH,
            PREVIEW_WIDTH / 2,
            PREVIEW_HEIGHT / 2
        ),
        [0, 0, 0, 0],
        "old position must be empty after committed group move"
    );
    assert!(
        max_channel_diff(&transient_late, &base_late) >= 80,
        "group move preview must differ from the empty late base frame"
    );
    assert_frame_close(
        &transient_late,
        &committed_late,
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
