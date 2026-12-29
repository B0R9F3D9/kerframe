//! Overlay shader, safe-zone, hit-test and gesture math tests.

use iced::widget::shader::{Pipeline, Primitive, Viewport};
use iced::{Color, Rectangle, Size};
use kerframe_core::{BlendMode, Crop, FitMode, Rational, SampledTransform, Vec2};
use kerframe_render::{GpuContext, LayerScreenGeometry};

use super::gizmos::{
    CropEdge, GizmoDragStart, GizmoHandle, GizmoModifiers, compute_crop_update,
    compute_drag_update, hit_test_gizmo,
};
use super::shader::{
    OverlayInstance, PlayerOverlayPipeline, PlayerOverlayPrimitive, premultiplied_color,
    srgb_to_linear,
};
use super::zones::safe_zone_instances;
use super::{CanvasMapping, SafeZoneMode};
use kerframe_design::theme::{ThemeOverrides, ThemeRegistry};

fn identity_transform() -> SampledTransform {
    SampledTransform {
        position: Vec2::ZERO,
        scale: 0.5,
        rotation: 0.0,
        anchor: Vec2::new(0.5, 0.5),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        fit: FitMode::Contain,
        flip_x: false,
        flip_y: false,
    }
}

fn centered_geometry(transform: &SampledTransform) -> LayerScreenGeometry {
    LayerScreenGeometry::compute(
        320.0,
        180.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        transform,
        &Crop::NONE,
    )
    .expect("geometry")
}

fn render_frame(
    format: wgpu::TextureFormat,
    instances: Vec<OverlayInstance>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = GpuContext::new() else {
        return Err("headless GPU unavailable".into());
    };
    let device = gpu.device();
    let queue = gpu.queue();
    let mut pipeline = PlayerOverlayPipeline::new(device, queue, format);
    let primitive = PlayerOverlayPrimitive::with_id(7, instances);
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 16.0,
        height: 16.0,
    };
    let viewport = Viewport::with_physical_size(Size::new(16, 16), 1.0);
    primitive.prepare(&mut pipeline, device, queue, &bounds, &viewport);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kerframe-overlay-test-target"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kerframe-overlay-test-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        assert!(primitive.draw(&pipeline, &mut pass));
    }
    let padded = 256u32;
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kerframe-overlay-test-readback"),
        size: u64::from(padded * 16),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(16),
            },
        },
        wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
    );
    let submission = queue.submit(Some(encoder.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    staging
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(std::time::Duration::from_secs(10)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(10))??;
    let data = staging.slice(..).get_mapped_range();
    let mut pixels = Vec::with_capacity(16 * 16 * 4);
    for row in 0..16 {
        let start = row * padded as usize;
        pixels.extend_from_slice(&data[start..start + 16 * 4]);
    }
    drop(data);
    staging.unmap();
    Ok(pixels)
}

fn render_pixel(
    format: wgpu::TextureFormat,
    instances: Vec<OverlayInstance>,
) -> Result<[u8; 4], Box<dyn std::error::Error>> {
    let pixels = render_frame(format, instances)?;
    Ok(pixel_at(&pixels, 8, 8))
}

fn pixel_at(pixels: &[u8], x: usize, y: usize) -> [u8; 4] {
    let offset = (y * 16 + x) * 4;
    [
        pixels[offset],
        pixels[offset + 1],
        pixels[offset + 2],
        pixels[offset + 3],
    ]
}

#[test]
fn overlay_shader_pixel_matches_srgb_and_unorm_targets() -> Result<(), Box<dyn std::error::Error>> {
    let color = Color::from_rgba(0.5, 0.25, 0.75, 1.0);
    let instances = vec![OverlayInstance::filled_rect(
        Vec2::new(8.0, 8.0),
        Vec2::new(8.0, 8.0),
        0.0,
        0.0,
        0.0,
        color,
        Color::TRANSPARENT,
    )];
    let srgb = render_pixel(wgpu::TextureFormat::Rgba8UnormSrgb, instances.clone())?;
    let unorm = render_pixel(wgpu::TextureFormat::Rgba8Unorm, instances)?;
    assert!(srgb[3] == 255 && unorm[3] == 255);
    for channel in 0..3 {
        assert!(
            srgb[channel].abs_diff(unorm[channel]) <= 1,
            "sRGB {srgb:?} vs UNORM {unorm:?}"
        );
    }
    assert!(srgb[0].abs_diff(128) <= 2, "red {srgb:?}");
    assert!(srgb[1].abs_diff(64) <= 2, "green {srgb:?}");
    assert!(srgb[2].abs_diff(191) <= 2, "blue {srgb:?}");
    assert!(srgb_to_linear(0.0).abs() < 1e-6);
    assert!((srgb_to_linear(1.0) - 1.0).abs() < 1e-5);
    let premul = premultiplied_color(Color::from_rgba(1.0, 1.0, 1.0, 0.5));
    assert!((premul[0] - 0.5).abs() < 1e-5);
    assert!((premul[3] - 0.5).abs() < 1e-5);
    Ok(())
}

#[test]
fn overlay_segments_rects_and_circles_compile_and_cover_touches()
-> Result<(), Box<dyn std::error::Error>> {
    let instances = vec![
        OverlayInstance::segment(
            Vec2::new(0.0, 2.0),
            Vec2::new(16.0, 2.0),
            2.0,
            0.0,
            Color::WHITE,
        ),
        OverlayInstance::segment(
            Vec2::new(0.0, 6.0),
            Vec2::new(16.0, 6.0),
            2.0,
            4.0,
            Color::WHITE,
        ),
        OverlayInstance::circle(Vec2::new(8.0, 8.0), 7.5, 1.0, Color::WHITE, Color::BLACK),
    ];
    let srgb = render_pixel(wgpu::TextureFormat::Rgba8UnormSrgb, instances.clone())?;
    let unorm = render_pixel(wgpu::TextureFormat::Rgba8Unorm, instances)?;
    assert!(srgb[0] > 200 && unorm[0] > 200);
    Ok(())
}

#[test]
fn dashed_segment_keeps_dash_centers_and_clears_gaps_and_ends()
-> Result<(), Box<dyn std::error::Error>> {
    // Period 8px, dash 0..4, gap 4..8; thickness 2px keeps dash/gap boundaries distinct.
    let instances = vec![OverlayInstance::segment(
        Vec2::new(0.0, 8.0),
        Vec2::new(16.0, 8.0),
        2.0,
        8.0,
        Color::WHITE,
    )];
    let pixels = render_frame(wgpu::TextureFormat::Rgba8UnormSrgb, instances)?;
    assert!(
        pixel_at(&pixels, 1, 8)[0] > 240,
        "first dash center {:?}",
        pixel_at(&pixels, 1, 8)
    );
    assert!(pixel_at(&pixels, 10, 8)[0] > 240);
    assert!(pixel_at(&pixels, 6, 8)[0] < 20);
    assert!(pixel_at(&pixels, 14, 8)[0] < 20);

    // A segment ending inside a gap must not paint an extra endpoint dot.
    let short = vec![OverlayInstance::segment(
        Vec2::new(0.0, 8.0),
        Vec2::new(6.0, 8.0),
        2.0,
        8.0,
        Color::WHITE,
    )];
    let pixels = render_frame(wgpu::TextureFormat::Rgba8UnormSrgb, short)?;
    assert!(pixel_at(&pixels, 2, 8)[0] > 240);
    assert!(
        pixel_at(&pixels, 6, 8)[0] < 20,
        "segment end inside a dash gap must remain transparent"
    );
    Ok(())
}

#[test]
fn thick_dashes_stop_at_both_segment_ends() -> Result<(), Box<dyn std::error::Error>> {
    let line = OverlayInstance::segment(
        Vec2::new(3.0, 8.0),
        Vec2::new(13.0, 8.0),
        12.0,
        8.0,
        Color::WHITE,
    );
    let pixels = render_frame(wgpu::TextureFormat::Rgba8Unorm, vec![line])?;
    for x in 0..16 {
        let expected = if matches!(x, 3..=6 | 11..=12) { 255 } else { 0 };
        assert!(pixel_at(&pixels, x, 8)[0].abs_diff(expected) <= 1, "x={x}");
    }
    Ok(())
}

#[test]
fn zero_length_segments_keep_only_solid_caps() -> Result<(), Box<dyn std::error::Error>> {
    let point = |x, period| {
        let p = Vec2::new(x, 8.5);
        OverlayInstance::segment(p, p, 4.0, period, Color::WHITE)
    };
    let pixels = render_frame(
        wgpu::TextureFormat::Rgba8Unorm,
        vec![point(4.5, 8.0), point(12.5, 0.0)],
    )?;
    assert_eq!(pixel_at(&pixels, 4, 8)[0], 0);
    assert_eq!(pixel_at(&pixels, 12, 8)[0], 255);
    Ok(())
}

#[test]
fn rotated_rect_preserves_long_axis_and_corners() -> Result<(), Box<dyn std::error::Error>> {
    let rect = OverlayInstance::filled_rect(
        Vec2::new(8.5, 8.5),
        Vec2::new(6.0, 2.0),
        std::f32::consts::FRAC_PI_4,
        0.0,
        0.0,
        Color::WHITE,
        Color::TRANSPARENT,
    );
    let pixels = render_frame(wgpu::TextureFormat::Rgba8Unorm, vec![rect])?;
    assert_eq!(pixel_at(&pixels, 11, 11)[0], 255);
    assert_eq!(pixel_at(&pixels, 11, 5)[0], 0);
    assert!(pixel_at(&pixels, 13, 11)[0].abs_diff(215) <= 2);
    Ok(())
}

#[test]
fn empty_shapes_and_subpixel_border_coverage() -> Result<(), Box<dyn std::error::Error>> {
    let instances = vec![
        OverlayInstance::circle(Vec2::new(1.5, 1.5), 0.0, 0.0, Color::WHITE, Color::BLACK),
        OverlayInstance::filled_rect(
            Vec2::new(3.5, 3.5),
            Vec2::new(0.0, 2.0),
            0.0,
            0.0,
            0.0,
            Color::WHITE,
            Color::BLACK,
        ),
        OverlayInstance::filled_rect(
            Vec2::new(10.25, 8.5),
            Vec2::new(4.0, 4.0),
            0.0,
            0.0,
            0.5,
            Color::TRANSPARENT,
            Color::WHITE,
        ),
    ];
    let pixels = render_frame(wgpu::TextureFormat::Rgba8Unorm, instances)?;
    assert_eq!(pixel_at(&pixels, 1, 1)[0], 0);
    assert_eq!(pixel_at(&pixels, 3, 3)[0], 0);
    assert!(pixel_at(&pixels, 6, 8)[0].abs_diff(128) <= 1);
    Ok(())
}

#[test]
fn translucent_overlay_on_unorm_encodes_straight_color_not_premultiplied()
-> Result<(), Box<dyn std::error::Error>> {
    let white_half = Color::from_rgba(1.0, 1.0, 1.0, 0.5);
    let instances = vec![OverlayInstance::filled_rect(
        Vec2::new(8.0, 8.0),
        Vec2::new(8.0, 8.0),
        0.0,
        0.0,
        0.0,
        white_half,
        Color::TRANSPARENT,
    )];
    let unorm = render_pixel(wgpu::TextureFormat::Rgba8Unorm, instances)?;
    assert!(unorm[0].abs_diff(128) <= 2, "unorm premultiplied {unorm:?}");

    let fill = Color::from_rgba(1.0, 1.0, 1.0, 0.18);
    let instances = vec![OverlayInstance::filled_rect(
        Vec2::new(8.0, 8.0),
        Vec2::new(8.0, 8.0),
        0.0,
        0.0,
        0.0,
        fill,
        Color::TRANSPARENT,
    )];
    let unorm = render_pixel(wgpu::TextureFormat::Rgba8Unorm, instances)?;
    assert!(unorm[0] <= 50, "0.18 fill must not brighten: {unorm:?}");
    Ok(())
}

#[test]
fn overlay_buffer_versioning_skips_unchanged_writes() -> Result<(), Box<dyn std::error::Error>> {
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let mut pipeline = PlayerOverlayPipeline::new(
        gpu.device(),
        gpu.queue(),
        wgpu::TextureFormat::Rgba8UnormSrgb,
    );
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 16.0,
        height: 16.0,
    };
    let viewport = Viewport::with_physical_size(Size::new(16, 16), 1.0);
    let make = || {
        PlayerOverlayPrimitive::with_id(
            11,
            vec![OverlayInstance::circle(
                Vec2::new(8.0, 8.0),
                4.0,
                1.0,
                Color::WHITE,
                Color::BLACK,
            )],
        )
    };
    let primitive = make();
    primitive.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    let writes = pipeline.write_count();
    assert!(writes >= 1);
    primitive.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert_eq!(pipeline.write_count(), writes, "same frame skips write");
    pipeline.trim();
    primitive.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert_eq!(
        pipeline.write_count(),
        writes,
        "unchanged next frame reuses buffered slot"
    );
    let changed = PlayerOverlayPrimitive::with_id(
        11,
        vec![OverlayInstance::segment(
            Vec2::new(1.0, 1.0),
            Vec2::new(8.0, 8.0),
            1.0,
            0.0,
            Color::WHITE,
        )],
    );
    changed.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert_eq!(pipeline.write_count(), writes + 1);
    Ok(())
}

#[test]
fn safe_zone_modes_build_expected_guide_instances() -> Result<(), Box<dyn std::error::Error>> {
    let tokens = ThemeRegistry::builtin().resolve(
        kerframe_design::theme::DEFAULT_THEME_ID,
        &ThemeOverrides::default(),
    )?;
    let rect = Rectangle {
        x: 10.0,
        y: 20.0,
        width: 320.0,
        height: 180.0,
    };
    assert!(safe_zone_instances(&tokens, SafeZoneMode::Off, rect, 1.0).is_empty());
    let broadcast = safe_zone_instances(&tokens, SafeZoneMode::Broadcast16x9, rect, 1.0);
    assert_eq!(broadcast.len(), 10);
    assert!(broadcast.iter().all(|instance| instance.kind() == 0));
    let short_horizontal =
        safe_zone_instances(&tokens, SafeZoneMode::VerticalShorts9x16, rect, 1.0);
    assert!(short_horizontal.iter().any(|instance| instance.kind() == 1));
    assert!(
        short_horizontal.len() >= 20,
        "9:16 zones include crop boundaries, UI zones and content safe contour"
    );
    let vertical_rect = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 180.0,
        height: 320.0,
    };
    let short_vertical = safe_zone_instances(
        &tokens,
        SafeZoneMode::VerticalShorts9x16,
        vertical_rect,
        1.0,
    );
    assert_eq!(short_vertical.len() + 2, short_horizontal.len());
    Ok(())
}

#[test]
fn gizmo_hit_testing_follows_handle_priority() {
    let transform = identity_transform();
    let geometry = centered_geometry(&transform);
    let mapping = CanvasMapping::new(Size::new(640.0, 360.0), (320, 180), false, 1.0);
    // scale 0.5 -> corners canvas (80,45),(240,45),(240,135),(80,135); center (160,90).
    let corner_screen = mapping.canvas_to_screen(geometry.corners[0]);
    assert_eq!(
        hit_test_gizmo(&geometry, &mapping, corner_screen, 1.0),
        Some(GizmoHandle::ScaleCorner(0))
    );
    let top_mid = mapping.canvas_to_screen(Vec2::new(160.0, 45.0));
    let rotate_screen = Vec2::new(top_mid.x, top_mid.y - 22.0);
    assert_eq!(
        hit_test_gizmo(&geometry, &mapping, rotate_screen, 1.0),
        Some(GizmoHandle::Rotate)
    );
    assert_eq!(
        hit_test_gizmo(&geometry, &mapping, top_mid, 1.0),
        Some(GizmoHandle::CropEdge(CropEdge::Top))
    );
    let center = mapping.canvas_to_screen(Vec2::new(160.0, 90.0));
    assert_eq!(
        hit_test_gizmo(&geometry, &mapping, center, 1.0),
        Some(GizmoHandle::Move)
    );
    assert_eq!(
        hit_test_gizmo(&geometry, &mapping, Vec2::new(0.0, 0.0), 1.0),
        None
    );
}

#[test]
fn gizmo_cover_keeps_true_frame_and_visible_edge_handles() {
    let mut transform = identity_transform();
    transform.scale = 1.0;
    transform.fit = FitMode::Cover;
    let geometry = LayerScreenGeometry::compute(
        180.0,
        320.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &Crop::NONE,
    )
    .expect("cover geometry");
    // Canvas 180x320 fitted into a 320x320 widget: canvas screen rect is x=70..250, y=0..320.
    let mapping = CanvasMapping::new(Size::new(320.0, 320.0), (180, 320), false, 1.0);
    let layout = super::gizmos::screen_layout(&geometry, &mapping, 1.0);
    assert!(layout.visible);
    let expected = geometry
        .corners
        .map(|corner| mapping.canvas_to_screen(corner));
    for (actual, expected) in layout.corners.iter().zip(expected) {
        assert!((actual.x - expected.x).abs() < 1e-4);
        assert!((actual.y - expected.y).abs() < 1e-4);
    }
    // The cover quad extends past the canvas horizontally; the true frame is not compressed.
    assert!((layout.corners[0].x + 124.444).abs() < 1e-2);
    assert!((layout.corners[1].x - 444.444).abs() < 1e-2);
    assert!((layout.corners[0].y).abs() < 1e-4);
    assert!((layout.corners[2].y - 320.0).abs() < 1e-4);
    assert!(layout.frame_segments[0].is_some());
    assert!(layout.frame_segments[2].is_some());
    assert!(layout.frame_segments[1].is_none());
    assert!(layout.frame_segments[3].is_none());
    let top = layout.crop_centers[0].expect("top crop handle");
    let bottom = layout.crop_centers[2].expect("bottom crop handle");
    assert!((top.x - 160.0).abs() < 1e-4 && (top.y - 5.0).abs() < 1e-4);
    assert!((bottom.x - 160.0).abs() < 1e-4 && (bottom.y - 315.0).abs() < 1e-4);
    assert!(layout.crop_centers[1].is_none());
    assert!(layout.crop_centers[3].is_none());
    let expected_corners = [
        Vec2::new(75.0, 5.0),
        Vec2::new(245.0, 5.0),
        Vec2::new(245.0, 315.0),
        Vec2::new(75.0, 315.0),
    ];
    for (actual, expected) in layout.scale_centers.iter().zip(expected_corners) {
        let actual = actual.expect("visible scale corner");
        assert!((actual.x - expected.x).abs() < 1e-4);
        assert!((actual.y - expected.y).abs() < 1e-4);
    }
}

#[test]
fn gizmo_cover_hit_testing_prioritizes_rotate_scale_crop_and_move() {
    let mut transform = identity_transform();
    transform.scale = 1.0;
    transform.fit = FitMode::Cover;
    let geometry = LayerScreenGeometry::compute(
        180.0,
        320.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &Crop::NONE,
    )
    .expect("cover geometry");
    let mapping = CanvasMapping::new(Size::new(320.0, 320.0), (180, 320), false, 1.0);
    let layout = super::gizmos::screen_layout(&geometry, &mapping, 1.0);
    let top = layout.crop_centers[0].expect("top crop handle");
    let rotate = layout.rotate_center.expect("rotate handle");
    assert!((rotate.x - 160.0).abs() < 1e-4);
    assert!((rotate.y - 22.0).abs() < 1e-4);
    assert!(hit_test_gizmo(&geometry, &mapping, rotate, 1.0) == Some(GizmoHandle::Rotate));
    let expected_corners = [
        Vec2::new(75.0, 5.0),
        Vec2::new(245.0, 5.0),
        Vec2::new(245.0, 315.0),
        Vec2::new(75.0, 315.0),
    ];
    assert!(
        hit_test_gizmo(&geometry, &mapping, expected_corners[0], 1.0)
            == Some(GizmoHandle::ScaleCorner(0))
    );
    assert!(
        hit_test_gizmo(
            &geometry,
            &mapping,
            layout.scale_centers[0].expect("scale corner"),
            1.0
        ) == Some(GizmoHandle::ScaleCorner(0))
    );
    assert!(
        hit_test_gizmo(&geometry, &mapping, top, 1.0) == Some(GizmoHandle::CropEdge(CropEdge::Top))
    );
    assert!(
        hit_test_gizmo(&geometry, &mapping, Vec2::new(160.0, 160.0), 1.0)
            == Some(GizmoHandle::Move)
    );
}

#[test]
fn gizmo_rotated_cover_keeps_handles_distinct_and_visible() {
    let mut transform = identity_transform();
    transform.scale = 1.0;
    transform.fit = FitMode::Cover;
    transform.rotation = 45.0;
    let rotated = LayerScreenGeometry::compute(
        180.0,
        320.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &Crop::NONE,
    )
    .expect("rotated cover geometry");
    let mapping = CanvasMapping::new(Size::new(320.0, 320.0), (180, 320), false, 1.0);
    let layout = super::gizmos::screen_layout(&rotated, &mapping, 1.0);
    let expected = rotated
        .corners
        .map(|corner| mapping.canvas_to_screen(corner));
    for (actual, expected) in layout.corners.iter().zip(expected) {
        assert!((actual.x - expected.x).abs() < 1e-4);
        assert!((actual.y - expected.y).abs() < 1e-4);
    }
    let scales: Vec<Vec2> = layout
        .scale_centers
        .iter()
        .map(|center| center.expect("rotated cover scale handle"))
        .collect();
    for (index, corner) in scales.iter().enumerate() {
        for other in scales.iter().skip(index + 1) {
            let dx = corner.x - other.x;
            let dy = corner.y - other.y;
            assert!(
                (dx * dx + dy * dy).sqrt() > 10.0,
                "rotated cover handles must stay distinct: {corner:?} vs {other:?}"
            );
        }
    }
    let rotate = layout.rotate_center.expect("rotated rotate handle");
    for point in scales
        .iter()
        .chain(layout.crop_centers.iter().flatten())
        .chain(std::iter::once(&rotate))
    {
        assert!(
            (70.0..=250.0).contains(&point.x) && (0.0..=320.0).contains(&point.y),
            "handle {point:?} must stay inside the visible canvas view"
        );
    }
    assert!(hit_test_gizmo(&rotated, &mapping, rotate, 1.0) == Some(GizmoHandle::Rotate));
}

#[test]
fn gizmo_crop_handles_follow_true_edge_without_stick_or_jump() {
    let mut transform = identity_transform();
    transform.scale = 1.0;
    let mapping = CanvasMapping::new(Size::new(960.0, 540.0), (960, 540), false, 1.0);
    let mut previous_y = -1.0_f32;
    for top in [0.0_f32, 0.005, 0.01, 0.02, 0.03, 0.04, 0.05] {
        let crop = Crop { top, ..Crop::NONE };
        let geometry = LayerScreenGeometry::compute(
            960.0,
            540.0,
            960.0,
            540.0,
            Rational::new(1, 1),
            &transform,
            &crop,
        )
        .expect("geometry");
        let layout = super::gizmos::screen_layout(&geometry, &mapping, 1.0);
        assert!(layout.visible);
        let expected_y = geometry.corners[0].y;
        assert!((layout.corners[0].y - expected_y).abs() < 1e-4);
        let expected_handle_y = expected_y.clamp(5.0, 535.0);
        let top_handle = layout.crop_centers[0].expect("top crop handle");
        assert!(
            (top_handle.y - expected_handle_y).abs() < 1e-4,
            "crop handle must follow the true top edge clamped inside the handle inset: crop={top}, handle={top_handle:?}, edge_y={expected_y}"
        );
        assert!(top_handle.y + 1e-4 >= previous_y);
        previous_y = top_handle.y;
        let scale_top_left = layout.scale_centers[0].expect("scale corner");
        assert!((scale_top_left.x - 5.0).abs() < 1e-4);
        assert!(
            (scale_top_left.y - expected_handle_y).abs() < 1e-4,
            "scale corner must share the true frame corner clamped inside the handle inset"
        );
    }
}

#[test]
fn gizmo_offscreen_layer_exposes_no_handles_or_hits() {
    let mut transform = identity_transform();
    transform.scale = 0.5;
    transform.position = Vec2::new(3.0, 0.0);
    let geometry = LayerScreenGeometry::compute(
        960.0,
        540.0,
        960.0,
        540.0,
        Rational::new(1, 1),
        &transform,
        &Crop::NONE,
    )
    .expect("offscreen geometry");
    let mapping = CanvasMapping::new(Size::new(960.0, 540.0), (960, 540), false, 1.0);
    let layout = super::gizmos::screen_layout(&geometry, &mapping, 1.0);
    assert!(!layout.visible);
    assert!(layout.crop_centers.iter().all(Option::is_none));
    assert!(layout.scale_centers.iter().all(Option::is_none));
    assert!(layout.rotate_center.is_none());
    for point in [
        Vec2::new(955.0, 270.0),
        Vec2::new(960.0, 270.0),
        Vec2::new(480.0, 270.0),
    ] {
        assert_eq!(hit_test_gizmo(&geometry, &mapping, point, 1.0), None);
    }
}

#[test]
fn gizmo_partial_rotated_layer_keeps_true_frame_and_clipped_handles() {
    let mut transform = identity_transform();
    transform.scale = 0.5;
    transform.rotation = 30.0;
    transform.position = Vec2::new(0.9, 0.0);
    let geometry = LayerScreenGeometry::compute(
        320.0,
        180.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &Crop::NONE,
    )
    .expect("partial geometry");
    let mapping = CanvasMapping::new(Size::new(640.0, 360.0), (320, 180), false, 1.0);
    let layout = super::gizmos::screen_layout(&geometry, &mapping, 1.0);
    assert!(layout.visible);
    let expected = geometry
        .corners
        .map(|corner| mapping.canvas_to_screen(corner));
    for (actual, expected) in layout.corners.iter().zip(expected) {
        assert!((actual.x - expected.x).abs() < 1e-4);
        assert!((actual.y - expected.y).abs() < 1e-4);
    }
    assert!(layout.corners.iter().any(|corner| corner.x > 640.0));
    assert!(layout.frame_segments.iter().any(Option::is_some));
    for point in layout
        .crop_centers
        .iter()
        .flatten()
        .chain(layout.scale_centers.iter().flatten())
    {
        assert!(
            (0.0..=640.0).contains(&point.x) && (0.0..=360.0).contains(&point.y),
            "visible handle {point:?} must stay inside the viewport"
        );
    }
    assert!(
        hit_test_gizmo(&geometry, &mapping, Vec2::new(560.0, 180.0), 1.0)
            == Some(GizmoHandle::Move)
    );
}

#[test]
fn gizmo_move_math_snaps_center_edges_and_alt_disables_snap() {
    let transform = identity_transform();
    let geometry = centered_geometry(&transform);
    let make_start = |transform: SampledTransform, cursor: Vec2| GizmoDragStart {
        handle: GizmoHandle::Move,
        start_cursor_canvas: cursor,
        start_transform: transform,
        start_crop: Crop::NONE,
        geometry,
        canvas_size: Vec2::new(320.0, 180.0),
    };
    let start = make_start(transform, Vec2::new(160.0, 90.0));
    let update = compute_drag_update(&start, Vec2::new(165.0, 90.0), GizmoModifiers::default());
    assert!(
        update.transform.position.x.abs() < 1e-6,
        "snaps to center x"
    );
    assert!(
        update
            .snap_guides
            .iter()
            .any(|guide| guide.axis == super::SnapAxis::Vertical
                && (guide.position_px - 160.0).abs() < 1e-4)
    );
    let free = compute_drag_update(
        &start,
        Vec2::new(165.0, 90.0),
        GizmoModifiers {
            alt: true,
            ..GizmoModifiers::default()
        },
    );
    assert!((free.transform.position.x - 5.0 / 160.0).abs() < 1e-5);
    assert!(free.snap_guides.is_empty());

    // Position 0.5 puts the layer's right edge at canvas x=320; drag +4px snaps back.
    let mut edge_transform = transform;
    edge_transform.position = Vec2::new(0.5, 0.0);
    let edge_geometry = centered_geometry(&edge_transform);
    let edge_start = GizmoDragStart {
        handle: GizmoHandle::Move,
        start_cursor_canvas: Vec2::new(160.0, 90.0),
        start_transform: edge_transform,
        start_crop: Crop::NONE,
        geometry: edge_geometry,
        canvas_size: Vec2::new(320.0, 180.0),
    };
    let edge_update = compute_drag_update(
        &edge_start,
        Vec2::new(164.0, 90.0),
        GizmoModifiers {
            ui_scale: 1.0,
            canvas_to_screen_scale: 1.0,
            ..GizmoModifiers::default()
        },
    );
    assert!((edge_update.transform.position.x - 0.5).abs() < 1e-5);
    assert!(
        edge_update
            .snap_guides
            .iter()
            .any(|guide| guide.axis == super::SnapAxis::Vertical
                && (guide.position_px - 320.0).abs() < 1e-4)
    );
}

#[test]
fn gizmo_scale_rotation_and_crop_math_respects_clamps_and_modifiers() {
    let transform = identity_transform();
    let geometry = centered_geometry(&transform);
    let anchor = geometry.anchor_canvas;
    let start_corner = geometry.corners[0];
    let scale_start = GizmoDragStart {
        handle: GizmoHandle::ScaleCorner(0),
        start_cursor_canvas: start_corner,
        start_transform: transform,
        start_crop: Crop::NONE,
        geometry,
        canvas_size: Vec2::new(320.0, 180.0),
    };
    let doubled = Vec2::new(
        anchor.x + (start_corner.x - anchor.x) * 2.0,
        anchor.y + (start_corner.y - anchor.y) * 2.0,
    );
    let update = compute_drag_update(&scale_start, doubled, GizmoModifiers::default());
    assert!((update.transform.scale - 1.0).abs() < 1e-5);
    let collapsed = compute_drag_update(&scale_start, anchor, GizmoModifiers::default());
    assert!(collapsed.transform.scale >= 0.01);
    assert_eq!(collapsed.transform.scale, 0.01);

    let rotate_start = GizmoDragStart {
        handle: GizmoHandle::Rotate,
        start_cursor_canvas: Vec2::new(anchor.x + 100.0, anchor.y),
        start_transform: transform,
        start_crop: Crop::NONE,
        geometry,
        canvas_size: Vec2::new(320.0, 180.0),
    };
    let clockwise = compute_drag_update(
        &rotate_start,
        Vec2::new(anchor.x, anchor.y + 100.0),
        GizmoModifiers::default(),
    );
    assert!((clockwise.transform.rotation - 90.0).abs() < 1e-3);
    let twenty_deg = 20.0_f32.to_radians();
    let snapped = compute_drag_update(
        &rotate_start,
        Vec2::new(
            anchor.x + 100.0 * twenty_deg.cos(),
            anchor.y + 100.0 * twenty_deg.sin(),
        ),
        GizmoModifiers {
            shift: true,
            ..GizmoModifiers::default()
        },
    );
    assert!((snapped.transform.rotation - 15.0).abs() < 1e-3);
    let angle = |deg: f32| {
        let rad = deg.to_radians();
        Vec2::new(anchor.x + 100.0 * rad.cos(), anchor.y + 100.0 * rad.sin())
    };
    let across_branch = GizmoDragStart {
        handle: GizmoHandle::Rotate,
        start_cursor_canvas: angle(179.0),
        start_transform: transform,
        start_crop: Crop::NONE,
        geometry,
        canvas_size: Vec2::new(320.0, 180.0),
    };
    let wrapped = compute_drag_update(&across_branch, angle(-179.0), GizmoModifiers::default());
    assert!(
        (wrapped.transform.rotation - 2.0).abs() < 1e-2,
        "rotation across -X should move 2°, not -358°: {}",
        wrapped.transform.rotation
    );
}

#[test]
fn gizmo_crop_update_respects_rotation_flips_and_clamps() {
    let transform = identity_transform();
    let mut rotated = transform;
    rotated.rotation = 90.0;
    rotated.scale = 1.0;
    let rotated_geometry = LayerScreenGeometry::compute(
        200.0,
        100.0,
        200.0,
        100.0,
        Rational::new(1, 1),
        &rotated,
        &Crop::NONE,
    )
    .expect("rotated geometry");
    let crop = compute_crop_update(
        Crop::NONE,
        &rotated_geometry,
        CropEdge::Left,
        Vec2::new(0.0, 20.0),
        1.0,
    );
    assert!((crop.left - 0.1).abs() < 1e-5);
    let flipped = compute_crop_update(
        Crop::NONE,
        &LayerScreenGeometry::compute(
            200.0,
            100.0,
            200.0,
            100.0,
            Rational::new(1, 1),
            &SampledTransform {
                flip_x: true,
                ..transform
            },
            &Crop::NONE,
        )
        .expect("flipped geometry"),
        CropEdge::Left,
        Vec2::new(20.0, 0.0),
        0.5,
    );
    assert!((flipped.left - 0.2).abs() < 1e-5);
    assert_eq!(flipped.right, 0.0);
    let clamped = compute_crop_update(
        Crop {
            left: 0.0,
            right: 0.5,
            top: 0.0,
            bottom: 0.0,
        },
        &rotated_geometry,
        CropEdge::Left,
        Vec2::new(0.0, 10_000.0),
        1.0,
    );
    assert!(clamped.left + clamped.right < 1.0);
    assert!((clamped.left + clamped.right - 0.99).abs() < 1e-5);
}

#[test]
fn gizmo_geometry_uses_shared_rotation_sar_dimensions_and_hidpi_mapping() {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use kerframe_core::{
        Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, Project, Track,
        TrackId, TrackKind,
    };

    let mut project = Project::new(CanvasSettings {
        width: 180,
        height: 320,
        ..CanvasSettings::default()
    });
    let asset = kerframe_core::online_asset(Asset::new(
        AssetId::from("a"),
        AssetKind::Image,
        "a.png",
        "",
        AssetMetadata {
            width: 160,
            height: 90,
            rotation_deg: 90,
            sar: Rational::new(2, 1),
            ..AssetMetadata::default()
        },
    ));
    let asset_id = asset.id.clone();
    project.assets.insert(asset_id.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("v"), TrackKind::Video, "V");
    track.push_clip(Clip::new_media(
        ClipId::from("c"),
        asset_id,
        0,
        0,
        1_000_000,
    ));
    project.push_track(track);
    let selected = BTreeSet::from([ClipId::from("c")]);
    let target = super::gizmos::find_gizmo_target(&project, &selected, 0, 180.0, 320.0)
        .expect("gizmo target");
    assert!((target.geometry.pre_crop_size_px.x - 90.0).abs() < 1e-4);
    assert!((target.geometry.pre_crop_size_px.y - 320.0).abs() < 1e-4);

    let mapping = CanvasMapping::new(Size::new(800.0, 600.0), (1000, 500), true, 2.0);
    assert!((mapping.size.x - 500.0).abs() < 1e-4);
    assert!((mapping.size.y - 250.0).abs() < 1e-4);
    assert!((mapping.origin.x - 150.0).abs() < 1e-4);
    assert!((mapping.origin.y - 175.0).abs() < 1e-4);
    let canvas_point = Vec2::new(250.0, 125.0);
    let round_trip = mapping.screen_to_canvas(mapping.canvas_to_screen(canvas_point));
    assert!((round_trip.x - canvas_point.x).abs() < 1e-4);
    assert!((round_trip.y - canvas_point.y).abs() < 1e-4);
}
