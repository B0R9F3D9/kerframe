use super::support::*;

use kerframe_render::{Nv12Frame, Yuv420p10Frame};

fn single_source_project(size: u32) -> Project {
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

    project
}

#[test]
fn nv12_and_yuv420p_input_conversion_covers_matrices_and_ranges() {
    let (gpu, compositor) = setup();
    let size = 8_u32;

    // 1) NV12, BT.709 limited.
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            8,
            8,
            126,
            150,
            195,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected = expected_yuv_display(126.0, 150.0, 195.0, true, true, 8);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 255],
        3,
        "NV12 709 limited",
    );

    // 2) NV12, BT.601 full.
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            8,
            8,
            140,
            160,
            110,
            color_meta(ColorMatrix::Bt601, ColorRange::Full),
        ),
    );
    let expected = expected_yuv_display(140.0, 160.0, 110.0, false, false, 8);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 255],
        3,
        "NV12 601 full",
    );

    // 3) YUV420P with Unknown matrix/range on an SD frame -> BT.601 limited fallback.
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_yuv420p(8, 8, 120, 135, 150, ColorMetadata::default()),
    );
    let expected = expected_yuv_display(120.0, 135.0, 150.0, false, true, 8);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 255],
        3,
        "YUV420P unknown fallback",
    );
}

#[test]
fn p010_input_conversion_distinguishes_limited_and_full_range() {
    let (gpu, compositor) = setup();
    let size = 8_u32;

    // P010, BT.709 limited (10-bit code values / 1023).
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_p010(
            8,
            8,
            512,
            600,
            700,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected = expected_yuv_display(512.0, 600.0, 700.0, true, true, 10);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 255],
        3,
        "P010 709 limited",
    );
    // Same P010 sample values with explicit Full range must decode differently.
    let frame_full = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_p010(
            8,
            8,
            512,
            600,
            700,
            color_meta(ColorMatrix::Bt709, ColorRange::Full),
        ),
    );
    let expected_full = expected_yuv_display(512.0, 600.0, 700.0, true, false, 10);
    assert_pixel_close(
        &frame_full,
        size,
        4,
        4,
        [expected_full[0], expected_full[1], expected_full[2], 255],
        3,
        "P010 709 full",
    );
}

#[test]
fn yuva420p_and_gray8_input_conversion_preserve_alpha_and_transfer() {
    let (gpu, compositor) = setup();
    let size = 8_u32;

    // YUVA420P straight alpha -> premultiplied linear -> straight sRGB output.
    let frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_yuva420p(
            8,
            8,
            180,
            120,
            150,
            128,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    let expected = expected_yuv_display(180.0, 120.0, 150.0, true, true, 8);
    assert_pixel_close(
        &frame,
        size,
        4,
        4,
        [expected[0], expected[1], expected[2], 128],
        3,
        "YUVA420P alpha",
    );

    // Gray8 is linearized with the sRGB EOTF and re-encoded on RGBA8 output.
    let frame = render_single_frame(&gpu, &compositor, 4, 4, solid_gray(4, 4, 77));
    assert_pixel_close(&frame, 4, 2, 2, [77, 77, 77, 255], 1, "Gray8");
}

#[test]
fn padded_nv12_strides_match_tight_frame() {
    let (gpu, compositor) = setup();
    let size = 8_u32;

    let mut y_padded = Vec::new();
    let mut uv_padded = Vec::new();
    for _ in 0..8 {
        y_padded.extend_from_slice(&[126_u8; 8]);
        y_padded.extend_from_slice(&[0_u8; 8]); // padding bytes must be ignored
    }
    for _ in 0..4 {
        for _ in 0..4 {
            uv_padded.extend_from_slice(&[150_u8, 195]);
        }
        uv_padded.extend_from_slice(&[9_u8; 8]);
    }
    let padded = VideoFrame::new(
        8,
        8,
        PixelFormat::Nv12,
        vec![Plane::new(y_padded, 16), Plane::new(uv_padded, 16)],
        color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        0,
    );
    let padded_frame = render_single_frame(&gpu, &compositor, size, size, padded);
    let tight_frame = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            8,
            8,
            126,
            150,
            195,
            color_meta(ColorMatrix::Bt709, ColorRange::Limited),
        ),
    );
    assert_eq!(
        padded_frame, tight_frame,
        "padded strides must match tight frames"
    );
}

fn assert_nv12_output_matches_color(nv12: &Nv12Frame, color: [u8; 4], linear: [f64; 3]) {
    let size = 16_u32;
    assert_eq!(nv12.y.len(), (size * size) as usize);
    assert_eq!(nv12.uv.len(), (size * size / 2) as usize);
    assert_eq!(nv12.byte_len(), (size * size * 3 / 2) as usize);

    // Display-referred sRGB OETF + BT.709 luma matrix; +-0.5 LSB dithering adds at most 1.
    let (ey, eu, ev) = linear_rgb_to_nv12_codes(linear);
    let expected_y = ey.round().clamp(0.0, 255.0) as u8;
    let expected_u = eu.round().clamp(0.0, 255.0) as u8;
    let expected_v = ev.round().clamp(0.0, 255.0) as u8;
    for &value in &nv12.y {
        assert!(
            value.abs_diff(expected_y) <= 2,
            "color {color:?}: Y {value} != expected {expected_y}"
        );
    }
    let (uv_pairs, _remainder) = nv12.uv.as_chunks::<2>();
    for pair in uv_pairs {
        assert!(
            pair[0].abs_diff(expected_u) <= 2 && pair[1].abs_diff(expected_v) <= 2,
            "color {color:?}: UV {:?} != expected ({expected_u}, {expected_v})",
            pair
        );
    }
    if color == [0, 0, 0, 255] {
        assert!(
            nv12.y.iter().all(|&value| value == 16),
            "black Y must be 16"
        );
        assert!(
            uv_pairs.iter().all(|pair| *pair == [128, 128]),
            "black UV must be 128"
        );
    }
    if color == [255, 255, 255, 255] {
        assert!(
            nv12.y.iter().all(|&value| value == 235),
            "white Y must be 235"
        );
        assert!(
            uv_pairs.iter().all(|pair| *pair == [128, 128]),
            "white UV must be 128"
        );
    }
}

fn assert_yuv420p10_output_matches_color(
    frame10: &Yuv420p10Frame,
    color: [u8; 4],
    linear: [f64; 3],
) {
    let size = 16_u32;
    assert_eq!(frame10.y.len(), (size * size) as usize);
    assert_eq!(frame10.u.len(), (size * size / 4) as usize);
    assert_eq!(frame10.v.len(), (size * size / 4) as usize);
    assert_eq!(
        frame10.to_le_bytes().len(),
        (size * size * 3 / 2) as usize * 2
    );

    // 10-bit planar output (limited range codes 64..940 / 64..960).
    let r = srgb_encode(linear[0]);
    let g = srgb_encode(linear[1]);
    let b = srgb_encode(linear[2]);
    let y_prime = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y_prime) / 1.8556;
    let cr = (r - y_prime) / 1.5748;
    let ey10 = (64.0 + 876.0 * y_prime).round() as i32;
    let eu10 = (512.0 + 896.0 * cb).round() as i32;
    let ev10 = (512.0 + 896.0 * cr).round() as i32;
    for &value in &frame10.y {
        assert!(
            (i32::from(value) - ey10).abs() <= 2,
            "color {color:?}: Y10 {value} != expected {ey10}"
        );
    }
    for (&u, &v) in frame10.u.iter().zip(frame10.v.iter()) {
        assert!(
            (i32::from(u) - eu10).abs() <= 2 && (i32::from(v) - ev10).abs() <= 2,
            "color {color:?}: UV10 ({u}, {v}) != expected ({eu10}, {ev10})"
        );
    }
    if color == [0, 0, 0, 255] {
        assert!(frame10.y.iter().all(|&value| value == 64));
        assert!(frame10.u.iter().all(|&value| value == 512));
        assert!(frame10.v.iter().all(|&value| value == 512));
    }
    if color == [255, 255, 255, 255] {
        assert!(frame10.y.iter().all(|&value| value == 940));
        assert!(frame10.u.iter().all(|&value| value == 512));
        assert!(frame10.v.iter().all(|&value| value == 512));
    }
}

#[test]
fn nv12_and_yuv420p10_output_conversion_reports_limited_range_codes() {
    let (gpu, compositor) = setup();
    let size = 16_u32;
    let colors: [[u8; 4]; 6] = [
        [0, 0, 0, 255],
        [255, 255, 255, 255],
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [128, 64, 32, 255],
    ];
    for color in colors {
        let project = single_source_project(size);
        let linear = [
            srgb8_to_linear(color[0]),
            srgb8_to_linear(color[1]),
            srgb8_to_linear(color[2]),
        ];

        let mut provider = MockProvider::new().with("src", solid_rgba(size, size, color));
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
            Err(error) => panic!("render_nv12 failed: {error}"),
        };
        assert_nv12_output_matches_color(&nv12, color, linear);

        let mut provider = MockProvider::new().with("src", solid_rgba(size, size, color));
        let frame10 = match compositor.render_yuv420p10(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            size,
            size,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("render_yuv420p10 failed: {error}"),
        };
        assert_yuv420p10_output_matches_color(&frame10, color, linear);
    }
}

#[test]
fn yuv_output_conversion_rejects_odd_and_zero_dimensions() {
    let (gpu, compositor) = setup();
    let project = single_source_project(16);
    let mut provider = MockProvider::new().with("src", solid_rgba(16, 16, [10, 20, 30, 255]));

    let odd = compositor.render_nv12(&gpu.device, &gpu.queue, &project, 0, &mut provider, 15, 16);
    assert!(matches!(
        odd,
        Err(RenderError::OddDimensions {
            width: 15,
            height: 16
        })
    ));

    let odd10 =
        compositor.render_yuv420p10(&gpu.device, &gpu.queue, &project, 0, &mut provider, 16, 15);
    assert!(matches!(
        odd10,
        Err(RenderError::OddDimensions {
            width: 16,
            height: 15
        })
    ));

    let zero = compositor.render_rgba8(&gpu.device, &gpu.queue, &project, 0, &mut provider, 0, 16);
    assert!(matches!(zero, Err(RenderError::InvalidConfig(_))));
}

#[test]
fn full_range_yuv_0_5_maps_to_srgb_128_via_unified_srgb_eotf() {
    let (gpu, compositor) = setup();
    let size = 8_u32;
    // Full-range Y = 128 is display-referred ~0.5 with neutral chroma. Decoding with the exact
    // sRGB EOTF and re-encoding with the sRGB OETF must return 128, not the ~139 produced by
    // mixing the BT.709 camera EOTF inverse with an sRGB output.
    let nv12 = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            size,
            size,
            128,
            128,
            128,
            color_meta(ColorMatrix::Bt709, ColorRange::Full),
        ),
    );
    assert_pixel_close(
        &nv12,
        size,
        4,
        4,
        [128, 128, 128, 255],
        1,
        "NV12 full Y=128",
    );
    assert!(
        pixel_rgba(&nv12, size, 4, 4)[0].abs_diff(139) > 5,
        "mixed BT.709-EOTF/sRGB-OETF path would shift 128 toward 139"
    );

    let p010 = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_p010(
            size,
            size,
            512,
            512,
            512,
            color_meta(ColorMatrix::Bt709, ColorRange::Full),
        ),
    );
    assert_pixel_close(
        &p010,
        size,
        4,
        4,
        [128, 128, 128, 255],
        1,
        "P010 full code 512/1023",
    );
}

#[test]
fn hdr_transfer_metadata_applies_pq_hlg_and_sdr_remains_srgb() {
    let (gpu, compositor) = setup();
    let size = 8_u32;
    let base = color_meta(ColorMatrix::Bt709, ColorRange::Limited);
    let with_transfer = |transfer| ColorMetadata { transfer, ..base };

    let nv12_y = 126_u8;
    let nv12_display = (f64::from(nv12_y) - 16.0) / 219.0;
    let p010_y = 502_u16;
    let p010_display = (f64::from(p010_y) - 64.0) / 876.0;

    for (display, expected_nv12_luma_vary) in [(nv12_display, true), (p010_display, false)] {
        let sdr_expected = linear_to_srgb8(srgb_decode(display));
        let pq_expected = linear_to_srgb8(pq_decode(display));
        let hlg_expected = linear_to_srgb8(hlg_decode(display));
        assert!(
            sdr_expected.abs_diff(pq_expected) > 20 && sdr_expected.abs_diff(hlg_expected) > 20,
            "test display value must separate SDR/PQ/HLG appreciably"
        );

        let render = |transfer: TransferFunction| -> Vec<u8> {
            let frame = if expected_nv12_luma_vary {
                solid_nv12(size, size, nv12_y, 128, 128, with_transfer(transfer))
            } else {
                solid_p010(size, size, p010_y, 512, 512, with_transfer(transfer))
            };
            render_single_frame(&gpu, &compositor, size, size, frame)
        };

        let sdr_bt709 = render(TransferFunction::Bt709);
        let sdr_srgb = render(TransferFunction::Srgb);
        let sdr_unknown = render(TransferFunction::Unknown);
        assert_eq!(sdr_bt709, sdr_srgb, "Bt709 SDR metadata maps to sRGB");
        assert_eq!(sdr_bt709, sdr_unknown, "Unknown SDR metadata maps to sRGB");
        let sdr_pixel = pixel_rgba(&sdr_bt709, size, 4, 4);
        assert!(
            sdr_pixel[0].abs_diff(sdr_expected) <= 2,
            "SDR output {sdr_pixel:?} != expected sRGB {:?}",
            [sdr_expected; 3]
        );

        let pq = render(TransferFunction::Smpte2084);
        let pq_pixel = pixel_rgba(&pq, size, 4, 4);
        assert!(
            pq_pixel[0].abs_diff(pq_expected) <= 3,
            "PQ output {pq_pixel:?} != expected {pq_expected}"
        );
        let hlg = render(TransferFunction::Hlg);
        let hlg_pixel = pixel_rgba(&hlg, size, 4, 4);
        assert!(
            hlg_pixel[0].abs_diff(hlg_expected) <= 3,
            "HLG output {hlg_pixel:?} != expected {hlg_expected}"
        );
        assert!(
            pq_pixel[0].abs_diff(hlg_pixel[0]) > 10,
            "PQ and HLG must produce distinct outputs"
        );
    }

    // Chromatic HLG check: the BT.2100 OOTF is a scalar luminance gain, not a per-channel
    // pow(scene, 1.2), so saturated colors must match the luminance-based reference.
    let (y, u, v) = (126.0_f64, 150.0_f64, 180.0_f64);
    let yd = (y - 16.0) / 219.0;
    let cb = (u - 128.0) / 224.0;
    let cr = (v - 128.0) / 224.0;
    let display_rgb = [
        yd + 1.5748 * cr,
        yd - 0.187_324 * cb - 0.468_124 * cr,
        yd + 1.8556 * cb,
    ];
    let expected_hlg = hlg_decode_rgb(display_rgb);
    let expected_pixel = [
        linear_to_srgb8(expected_hlg[0]),
        linear_to_srgb8(expected_hlg[1]),
        linear_to_srgb8(expected_hlg[2]),
        255,
    ];
    let colored = render_single_frame(
        &gpu,
        &compositor,
        size,
        size,
        solid_nv12(
            size,
            size,
            126,
            150,
            180,
            with_transfer(TransferFunction::Hlg),
        ),
    );
    assert_pixel_close(
        &colored,
        size,
        4,
        4,
        expected_pixel,
        4,
        "HLG chromatic OOTF",
    );
}
