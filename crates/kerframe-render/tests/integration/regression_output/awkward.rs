use crate::common::{
    MockProvider, linear_rgb_to_nv12_codes, media_asset, media_clip, pixel_rgba,
    project_with_tracks, setup, srgb8_to_linear, track,
};
use kerframe_core::frames::VideoFrame;
use kerframe_core::{AssetId, AssetKind, ColorMetadata, Project, TrackKind};

const AWKWARD_WIDTH: u32 = 322;
const AWKWARD_HEIGHT: u32 = 182;

fn awkward_color_at(x: u32, y: u32) -> [u8; 4] {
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

fn awkward_source() -> VideoFrame {
    let mut data = Vec::with_capacity((AWKWARD_WIDTH * AWKWARD_HEIGHT * 4) as usize);
    for y in 0..AWKWARD_HEIGHT {
        for x in 0..AWKWARD_WIDTH {
            data.extend_from_slice(&awkward_color_at(x, y));
        }
    }

    VideoFrame::rgba8(
        AWKWARD_WIDTH,
        AWKWARD_HEIGHT,
        data,
        ColorMetadata::default(),
        0,
    )
}

fn awkward_project() -> Project {
    let mut project = project_with_tracks(
        AWKWARD_WIDTH,
        AWKWARD_HEIGHT,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("clip", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, AWKWARD_WIDTH, AWKWARD_HEIGHT, 0),
    );

    project
}

struct AwkwardReference {
    y: Vec<u8>,
    y10: Vec<i32>,
    uv: Vec<u8>,
    uv10: Vec<i32>,
}

fn awkward_reference() -> AwkwardReference {
    let width = AWKWARD_WIDTH;
    let height = AWKWARD_HEIGHT;
    let srgb_linear: Vec<f64> = (0..=255)
        .map(|value| srgb8_to_linear(value as u8))
        .collect();
    let mut expected_y = vec![0_u8; (width * height) as usize];
    let mut expected_y10 = vec![0_i32; (width * height) as usize];
    let mut expected_uv = vec![0_u8; (width * height / 2) as usize];
    let mut expected_uv10 = vec![0_i32; (width / 2 * height / 2 * 2) as usize];

    for y in 0..height {
        for x in 0..width {
            let c = awkward_color_at(x, y);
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

    // Independent f64 reference: display-referred sRGB OETF + BT.709 luma matrix, limited
    // range. Chroma is left-sited (AVCHROMA_LOC_LEFT): a 2-luma-px box low-pass centered on
    // luma column 2*bx gives horizontal weights [1/4, 1/2, 1/4] over columns (2*bx-1, 2*bx,
    // 2*bx+1) with clamp-to-edge, averaged equally over the two luma rows.
    for by in 0..height / 2 {
        for bx in 0..width / 2 {
            let mut cb_sum = 0.0_f64;
            let mut cr_sum = 0.0_f64;
            for dy in 0..2 {
                let y = by * 2 + dy;
                for (dx, weight) in [(-1_i32, 0.25_f64), (0, 0.5), (1, 0.25)] {
                    let x =
                        (i64::from(bx) * 2 + i64::from(dx)).clamp(0, i64::from(width) - 1) as u32;
                    let c = awkward_color_at(x, y);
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

    AwkwardReference {
        y: expected_y,
        y10: expected_y10,
        uv: expected_uv,
        uv10: expected_uv10,
    }
}

#[test]
fn awkward_322x182_rgba_rows_have_no_skew() {
    let (gpu, compositor) = setup();
    let project = awkward_project();
    let mut provider = MockProvider::new().with("src", awkward_source());
    let rgba = match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        AWKWARD_WIDTH,
        AWKWARD_HEIGHT,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("322x182 RGBA render failed: {error}"),
    };

    assert_eq!(rgba.len(), (AWKWARD_WIDTH * AWKWARD_HEIGHT * 4) as usize);
    for y in 0..AWKWARD_HEIGHT {
        for x in 0..AWKWARD_WIDTH {
            let actual = pixel_rgba(&rgba, AWKWARD_WIDTH, x, y);
            let expected = awkward_color_at(x, y);
            for channel in 0..4 {
                assert!(
                    actual[channel].abs_diff(expected[channel]) <= 1,
                    "322x182 RGBA ({x},{y}) channel {channel}: actual {actual:?}, expected {expected:?}"
                );
            }
        }
    }
}

#[test]
fn awkward_322x182_nv12_rows_have_no_skew_or_padding_bug() {
    let (gpu, compositor) = setup();
    let width = AWKWARD_WIDTH;
    let height = AWKWARD_HEIGHT;
    let project = awkward_project();
    let mut provider_nv12 = MockProvider::new().with("src", awkward_source());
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

    let reference = awkward_reference();
    let mut max_y_diff = 0_u8;
    for (index, (&actual, &expected)) in nv12.y.iter().zip(reference.y.iter()).enumerate() {
        max_y_diff = max_y_diff.max(actual.abs_diff(expected));
        if actual.abs_diff(expected) > 2 {
            let x = (index as u32) % width;
            let y = (index as u32) / width;
            panic!("322x182 NV12 luma skew at ({x},{y}): actual {actual}, expected {expected}");
        }
    }
    let mut max_uv_diff = 0_u8;
    for (index, (&actual, &expected)) in nv12.uv.iter().zip(reference.uv.iter()).enumerate() {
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
}

#[test]
fn awkward_322x182_yuv420p10_rows_have_no_skew() {
    let (gpu, compositor) = setup();
    let width = AWKWARD_WIDTH;
    let height = AWKWARD_HEIGHT;
    let project = awkward_project();
    let mut provider_10 = MockProvider::new().with("src", awkward_source());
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

    // 10-bit planar output at 322x182 has an odd chroma row stride (W/2 = 161): dense u16
    // packing via atomicOr must stay aligned without row padding or sample drift.
    assert_eq!(frame10.y.len(), 322 * 182);
    assert_eq!(frame10.u.len(), 161 * 91);
    assert_eq!(frame10.v.len(), 161 * 91);
    assert_eq!(
        frame10.to_le_bytes().len(),
        (322 * 182 * 3) as usize,
        "yuv420p10le dense frame size"
    );
    let reference = awkward_reference();
    for (index, (&actual, &expected)) in frame10.y.iter().zip(reference.y10.iter()).enumerate() {
        assert!(
            (i32::from(actual) - expected).abs() <= 2,
            "322x182 Y10 skew at index {index}: actual {actual}, expected {expected}"
        );
    }
    for (index, (&u, &v)) in frame10.u.iter().zip(frame10.v.iter()).enumerate() {
        let expected_u = reference.uv10[index * 2];
        let expected_v = reference.uv10[index * 2 + 1];
        assert!(
            (i32::from(u) - expected_u).abs() <= 2 && (i32::from(v) - expected_v).abs() <= 2,
            "322x182 UV10 skew at sample {index}: actual ({u}, {v}), expected ({expected_u}, {expected_v})"
        );
    }
}
