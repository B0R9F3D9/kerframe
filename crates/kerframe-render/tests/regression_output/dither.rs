use crate::common::{
    MockProvider, assert_pixel_close, clip_mut, linear_rgb_to_nv12_codes, media_asset, media_clip,
    project_with_tracks, setup, single_layer_project, solid_rgba, srgb8_to_linear, track,
};
use kerframe_core::{Animated, AssetId, AssetKind, Project, TrackKind};
use kerframe_render::{Compositor, Nv12Frame, RenderDevice, Yuv420p10Frame};

struct DitherFixture {
    size: u32,
    color: [u8; 4],
    project: Project,
}

impl DitherFixture {
    fn new(size: u32, color: [u8; 4]) -> Self {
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

        Self {
            size,
            color,
            project,
        }
    }

    fn render_pair(
        &self,
        compositor: &Compositor,
        gpu: &RenderDevice,
    ) -> (Nv12Frame, Yuv420p10Frame) {
        let mut provider_nv12 =
            MockProvider::new().with("src", solid_rgba(self.size, self.size, self.color));
        let nv12 = match compositor.render_nv12(
            &gpu.device,
            &gpu.queue,
            &self.project,
            0,
            &mut provider_nv12,
            self.size,
            self.size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("NV12 render failed: {error}"),
        };
        let mut provider10 =
            MockProvider::new().with("src", solid_rgba(self.size, self.size, self.color));
        let frame10 = match compositor.render_yuv420p10(
            &gpu.device,
            &gpu.queue,
            &self.project,
            0,
            &mut provider10,
            self.size,
            self.size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("10-bit render failed: {error}"),
        };

        (nv12, frame10)
    }
}

#[test]
fn output_dithering_is_deterministic_and_preserves_limited_endpoints() {
    let (gpu, compositor) = setup();
    let fixture = DitherFixture::new(32, [120, 170, 90, 255]);
    let color = fixture.color;

    let (nv12_a, ten_a) = fixture.render_pair(&compositor, &gpu);
    let (nv12_b, ten_b) = fixture.render_pair(&compositor, &gpu);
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
