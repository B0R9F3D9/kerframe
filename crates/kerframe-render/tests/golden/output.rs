use super::support::*;

#[test]
fn nv12_render_is_deterministic_and_even_dimensions_are_enforced() {
    let (gpu, compositor) = setup();
    let project = two_layer_project();
    let mut first_provider = two_layer_provider();
    let mut second_provider = two_layer_provider();
    let first = match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut first_provider,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render_nv12 failed: {error}"),
    };
    let second = match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut second_provider,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render_nv12 failed: {error}"),
    };
    assert_eq!(first, second, "render_nv12 must be deterministic");
    assert_eq!(first.y.len(), (CANVAS_W * CANVAS_H) as usize);
    assert_eq!(first.uv.len(), (CANVAS_W * CANVAS_H / 2) as usize);
}

#[test]
fn clearing_output_buffer_pool_keeps_rendering_deterministic() {
    let (gpu, compositor) = setup();
    let project = two_layer_project();
    let render = |provider: &mut MockProvider| match compositor.render_nv12(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        provider,
        CANVAS_W,
        CANVAS_H,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("render_nv12 failed: {error}"),
    };
    let first = render(&mut two_layer_provider());
    compositor.clear_output_buffer_pool();
    let second = render(&mut two_layer_provider());
    assert_eq!(
        first, second,
        "clearing idle output slots must not affect rendering"
    );
}

#[test]
fn yuv420p_and_p010le_outputs_match_nv12_and_planar10_across_all_widths() {
    let (gpu, compositor) = setup();
    let base_project = two_layer_project();

    // Test width % 8 == 0 (fast yuv420p + fast nv12/p010/yuv420p10),
    // width % 8 == 4 (atomic yuv420p vs fast nv12), width % 4 == 2 (all atomic),
    // and minimal sub-workgroup widths (2x2..8x2) across flat, gradient, and checkerboard scenes.
    for (width, height) in YUV_PARITY_DIMENSIONS {
        let pat_project = pattern_project(width, height);
        let scenes = [
            ("two_layer", &base_project, two_layer_provider()),
            ("gradient", &pat_project, gradient_provider(width, height)),
            (
                "checkerboard",
                &pat_project,
                checkerboard_provider(width, height),
            ),
        ];
        for (scene_name, project, mut provider) in scenes {
            let nv12 = compositor
                .render_nv12_on(&gpu, project, 0, &mut provider, width, height)
                .expect("render_nv12_on failed");
            let yuv420p = compositor
                .render_yuv420p_on(&gpu, project, 0, &mut provider, width, height)
                .expect("render_yuv420p_on failed");
            assert_eq!(
                yuv420p.data(),
                nv12_to_yuv420p(&nv12),
                "{scene_name}: yuv420p must match nv12 bit-for-bit at {width}x{height}"
            );

            let planar10 = compositor
                .render_yuv420p10_on(&gpu, project, 0, &mut provider, width, height)
                .expect("render_yuv420p10_on failed");
            let p010 = compositor
                .render_p010le_on(&gpu, project, 0, &mut provider, width, height)
                .expect("render_p010le_on failed");

            let expected_y: Vec<u16> = planar10.y.iter().map(|&code| code << 6).collect();
            assert_eq!(
                p010.y, expected_y,
                "{scene_name}: P010LE Y plane must match planar10 << 6 at {width}x{height}"
            );
            let mut expected_uv = Vec::with_capacity(planar10.u.len() * 2);
            for (&u_code, &v_code) in planar10.u.iter().zip(planar10.v.iter()) {
                expected_uv.push(u_code << 6);
                expected_uv.push(v_code << 6);
            }
            assert_eq!(
                p010.uv, expected_uv,
                "{scene_name}: P010LE UV plane must match interleaved planar10 << 6 at {width}x{height}"
            );
        }
    }
}

#[test]
fn tier1_storage_surface_outputs_match_tier3_when_supported() {
    let (gpu, compositor) = setup();
    let base_project = two_layer_project();

    for (width, height) in YUV_PARITY_DIMENSIONS {
        let pat_project = pattern_project(width, height);
        let scenes = [
            ("two_layer", &base_project, two_layer_provider()),
            ("gradient", &pat_project, gradient_provider(width, height)),
            (
                "checkerboard",
                &pat_project,
                checkerboard_provider(width, height),
            ),
        ];
        for (scene_name, project, mut provider) in scenes {
            if compositor.supports_nv12_surface() {
                let tier3 = compositor
                    .render_nv12_on(&gpu, project, 0, &mut provider, width, height)
                    .expect("tier3 nv12 failed");
                let tier1 = compositor
                    .render_nv12_surface_on(&gpu, project, 0, &mut provider, width, height)
                    .expect("tier1 nv12 surface failed");
                assert_eq!(
                    tier1.y, tier3.y,
                    "{scene_name}: NV12 Tier-1 Y differs at {width}x{height}"
                );
                assert_eq!(
                    tier1.uv, tier3.uv,
                    "{scene_name}: NV12 Tier-1 UV differs at {width}x{height}"
                );
            } else {
                assert!(matches!(
                    compositor.render_nv12_surface_on(
                        &gpu,
                        project,
                        0,
                        &mut provider,
                        width,
                        height
                    ),
                    Err(RenderError::InvalidConfig(_))
                ));
            }

            if compositor.supports_p010_surface() {
                let tier3 = compositor
                    .render_p010le_on(&gpu, project, 0, &mut provider, width, height)
                    .expect("tier3 p010 failed");
                let tier1 = compositor
                    .render_p010_surface_on(&gpu, project, 0, &mut provider, width, height)
                    .expect("tier1 p010 surface failed");
                assert_eq!(
                    tier1.y, tier3.y,
                    "{scene_name}: P010 Tier-1 Y differs at {width}x{height}"
                );
                assert_eq!(
                    tier1.uv, tier3.uv,
                    "{scene_name}: P010 Tier-1 UV differs at {width}x{height}"
                );
            } else {
                assert!(matches!(
                    compositor.render_p010_surface_on(
                        &gpu,
                        project,
                        0,
                        &mut provider,
                        width,
                        height
                    ),
                    Err(RenderError::InvalidConfig(_))
                ));
            }
        }
    }
}

#[test]
fn planar_422_keeps_chroma_on_each_scanline() -> Result<(), RenderError> {
    let (gpu, compositor) = setup();
    // Near black the sRGB transfer amplifies tiny differences in layer filtering.
    // Use midtones for alternating rows and test saturated endpoints on flat fields.
    let patterns = [
        [[192, 96, 96], [96, 96, 192]],
        [[255, 0, 0]; 2],
        [[0, 0, 255]; 2],
    ];

    for width in [2, 162, 164] {
        let height = 4;
        let project = pattern_project(width, height);
        for rows in patterns {
            let expected = rows.map(|rgb| {
                let (y, u, v) = linear_rgb_to_nv12_codes(rgb.map(srgb8_to_linear));
                [y, u, v].map(|code| (4.0 * code).round() as u16)
            });
            let mut data = Vec::new();
            for row in 0..height {
                let [r, g, b] = rows[row as usize % 2];
                data.extend([r, g, b, 255].repeat(width as usize));
            }
            let frame = VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0);
            let mut provider = MockProvider::new().with("pat", frame);

            let pending = compositor.submit_output_timed_export(
                &gpu.device,
                &gpu.queue,
                &project,
                0,
                &mut provider,
                width,
                height,
                kerframe_render::OutputFormat::Yuv422p10le,
                false,
            )?;
            let (codes, _) = compositor.finish_pending_with(&gpu.device, pending, |bytes| {
                Ok(bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| u16::from_le_bytes(*p))
                    .collect::<Vec<_>>())
            })?;

            let pixels = (width * height) as usize;
            assert_eq!(codes.len(), pixels * 2);
            let (y, chroma) = codes.split_at(pixels);
            let (u, v) = chroma.split_at(pixels / 2);
            for (channel, plane) in [y, u, v].into_iter().enumerate() {
                let stride = plane.len() / height as usize;
                for (i, &code) in plane.iter().enumerate() {
                    let row = i / stride;
                    let reference = expected[row % 2][channel];
                    assert!(
                        code.abs_diff(reference) <= 2,
                        "{width}x{height} row {row} RGB {:?} plane {channel} sample {}: {code} != {reference}",
                        rows[row % 2],
                        i % stride
                    );
                }
            }
        }
    }
    Ok(())
}
