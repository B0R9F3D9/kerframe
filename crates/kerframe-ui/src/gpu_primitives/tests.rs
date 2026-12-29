//! Tests for the parent module.

use super::{
    ATLAS_SIZE, ATLAS_TILE_BYTES, ATLAS_TILE_HEIGHT, ATLAS_TILE_WIDTH, AtlasTile, FilmstripAtlas,
    FilmstripPrimitive, FilmstripTileUpdate, PeaksPrimitive, ThumbnailAtlas, TileKey,
    encode_filmstrip_slots, encode_filmstrip_tiles, encode_peak_bars, encode_peak_bars_i16,
};
use super::{BrowserFilmstripPrimitive, FilmstripInstance, FilmstripPipeline};
use super::{PeakInstance, PeaksPipeline};
use iced::Color;
use iced::Rectangle;
use iced::Size;
use iced::widget::shader::{Pipeline, Primitive, Viewport};
use kerframe_core::frames::AudioPeak;
use kerframe_core::{AssetId, Clip, ClipId, TimeRemap};
use kerframe_session::media::PeakBlock;

#[test]
fn peak_bars_cull_to_viewport_and_stay_inside_non_zero_bounds() {
    let peaks = vec![
        AudioPeak {
            min: -0.5,
            max: 0.5
        };
        100
    ];
    let clip = Clip::new_media(
        ClipId::from("clip"),
        AssetId::from("asset"),
        0,
        0,
        1_000_000,
    );
    let bars = encode_peak_bars(
        &peaks,
        10_000,
        &clip,
        200_000,
        400_000,
        Rectangle {
            x: 100.0,
            y: 40.0,
            width: 400.0,
            height: 100.0,
        },
        Color::WHITE,
    );
    assert_eq!(bars.len(), 20);
    assert!(
        bars.iter()
            .all(|bar| bar.rect[0] >= -1.0 && bar.rect[2] <= 1.0)
    );
    assert!(
        bars.iter()
            .all(|bar| bar.rect[1] >= -1.0 && bar.rect[3] <= 1.0)
    );
    assert!(PeaksPrimitive::new(bars).count() > 0);
}

#[test]
fn peak_bars_respect_source_in_and_keep_silence_visible() {
    let peaks = vec![
        AudioPeak {
            min: -0.2,
            max: 0.2
        };
        30
    ];
    let clip = Clip::new_media(
        ClipId::from("clip"),
        AssetId::from("asset"),
        500_000,
        100_000,
        100_000,
    );
    let bars = encode_peak_bars(
        &peaks,
        10_000,
        &clip,
        500_000,
        600_000,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 500.0,
            height: 100.0,
        },
        Color::WHITE,
    );
    assert_eq!(bars.len(), 10);
    assert!((bars[0].rect[0] + 1.0).abs() < 1e-4);
    assert!((bars[9].rect[2] - 1.0).abs() < 1e-4);

    let silence = vec![AudioPeak { min: 0.0, max: 0.0 }; 5];
    let silent_clip = Clip::new_media(ClipId::from("silent"), AssetId::from("asset"), 0, 0, 50_000);
    let silent_bars = encode_peak_bars(
        &silence,
        10_000,
        &silent_clip,
        0,
        50_000,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 40.0,
        },
        Color::WHITE,
    );
    assert_eq!(silent_bars.len(), 5);
    assert!(
        silent_bars
            .iter()
            .all(|bar| (bar.rect[1] - bar.rect[3]).abs() > 0.0)
    );
}

#[test]
fn freeze_frame_clips_render_no_waveform_bars() {
    let peaks = vec![
        AudioPeak {
            min: -0.5,
            max: 0.5,
        };
        20
    ];
    let mut clip = Clip::new_media(
        ClipId::from("frozen"),
        AssetId::from("asset"),
        0,
        0,
        1_000_000,
    );
    clip.time_remap = TimeRemap::FreezeFrame {
        source_time_us: 100_000,
    };
    let bars = encode_peak_bars(
        &peaks,
        10_000,
        &clip,
        0,
        1_000_000,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 500.0,
            height: 100.0,
        },
        Color::WHITE,
    );
    assert!(bars.is_empty());
    let blocks = vec![PeakBlock::new(-1000, 1000)];
    let bars = encode_peak_bars_i16(
        &blocks,
        10_000,
        &clip,
        0,
        1_000_000,
        800.0,
        300.0,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 100.0,
        },
        Color::WHITE,
    );
    assert!(bars.is_empty());
}

#[test]
fn peak_bars_compress_source_timeline_for_sped_up_clips() {
    let peaks = vec![
        AudioPeak {
            min: -0.3,
            max: 0.3
        };
        100
    ];
    let mut clip = Clip::new_media(ClipId::from("clip"), AssetId::from("asset"), 0, 0, 500_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    let bars = encode_peak_bars(
        &peaks,
        10_000,
        &clip,
        0,
        500_000,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 500.0,
            height: 100.0,
        },
        Color::WHITE,
    );
    assert_eq!(bars.len(), 100);
    assert!((bars[0].rect[0] + 1.0).abs() < 1e-4);
    assert!((bars[99].rect[2] - 1.0).abs() < 1e-4);
}

#[test]
fn thumbnail_atlas_evicts_lru_and_keeps_generation_on_hit() {
    let mut atlas = ThumbnailAtlas::new();
    assert_eq!(ATLAS_SIZE, 2048);
    assert_eq!(
        ThumbnailAtlas::texture_descriptor(),
        (2048, 2048, 16_777_216)
    );
    assert_eq!(ATLAS_TILE_WIDTH, 160);
    assert_eq!(ATLAS_TILE_HEIGHT, 90);
    assert_eq!(ATLAS_TILE_BYTES, 57_600);
    let capacity = atlas.capacity();
    assert_eq!(
        ThumbnailAtlas::columns() * ThumbnailAtlas::rows(),
        capacity as u32
    );
    let mut first = None;
    let mut third = None;
    for index in 0..capacity {
        let tile = atlas.allocate(TileKey {
            asset_fingerprint: 7,
            stream_index: 0,
            pts_us: index as i64,
        });
        if index == 0 {
            first = Some(tile);
        }
        if index == 2 {
            third = Some(tile);
        }
    }
    assert_eq!(atlas.len(), capacity);
    let Some(first) = first else {
        return;
    };
    let Some(third) = third else {
        return;
    };
    let first_key = TileKey {
        asset_fingerprint: 7,
        stream_index: 0,
        pts_us: 0,
    };
    let hit = atlas.allocate(first_key);
    assert_eq!(hit.generation, first.generation);
    let reused = atlas.allocate(TileKey {
        asset_fingerprint: 7,
        stream_index: 0,
        pts_us: 1,
    });
    assert_eq!(reused.generation, hit.generation.saturating_add(1));
    let evicted = atlas.allocate(TileKey {
        asset_fingerprint: 7,
        stream_index: 0,
        pts_us: 10_000,
    });
    assert_eq!(evicted.slot, third.slot);
    assert_ne!(evicted.generation, third.generation);
    assert_eq!(atlas.len(), capacity);
}

#[test]
fn filmstrip_tiles_clip_left_edge_and_map_dirty_tile_uploads() {
    let tiles = vec![
        (
            950_000,
            AtlasTile {
                slot: 0,
                x: 0,
                y: 0,
                generation: 1,
            },
        ),
        (
            1_000_000,
            AtlasTile {
                slot: 1,
                x: ATLAS_TILE_WIDTH,
                y: ATLAS_TILE_HEIGHT,
                generation: 1,
            },
        ),
    ];
    let instances = encode_filmstrip_tiles(&tiles, 1_000_000, 2_000_000, 1_000.0);
    assert_eq!(instances.len(), 2);
    assert!(
        instances
            .iter()
            .all(|tile| tile.rect[0] >= -1.0 && tile.rect[2] <= 1.0)
    );
    assert!(
        instances[0].uv[0] > 0.0,
        "left-clipped tile crops its atlas UV"
    );
    assert_eq!(instances[0].rect[1], 0.9);
    assert_eq!(instances[0].rect[3], -0.9);
    assert!(instances[0].uv[1] < instances[0].uv[3]);
    assert!(
        FilmstripTileUpdate::new(
            0,
            0,
            1,
            std::sync::Arc::from(vec![0u8; ATLAS_TILE_BYTES].into_boxed_slice())
        )
        .is_valid()
    );
    let atlas = FilmstripAtlas::new(
        1,
        vec![FilmstripTileUpdate::new(
            0,
            0,
            1,
            std::sync::Arc::from(vec![0u8; ATLAS_TILE_BYTES].into_boxed_slice()),
        )],
    );
    let primitive = FilmstripPrimitive::new(instances, Some(atlas));
    assert_eq!(primitive.tiles().len(), 2);
}

#[test]
fn filmstrip_atlas_generation_filters_skipped_frames_and_rejects_stale_primitive() {
    let tile_a = FilmstripTileUpdate::new(
        0,
        0,
        1,
        std::sync::Arc::from(vec![1u8; ATLAS_TILE_BYTES].into_boxed_slice()),
    );
    let tile_b = FilmstripTileUpdate::new(
        ATLAS_TILE_WIDTH,
        0,
        2,
        std::sync::Arc::from(vec![2u8; ATLAS_TILE_BYTES].into_boxed_slice()),
    );
    let frame_one = FilmstripAtlas::new(1, vec![tile_a.clone()]);
    let frame_two = FilmstripAtlas::new(2, vec![tile_a, tile_b]);

    // Pipeline missed generation 1; generation 2 snapshot still carries tile A (gen 1).
    assert!(frame_two.should_publish_to(0));
    let generations: Vec<u64> = frame_two
        .tiles_after(0)
        .map(|tile| tile.generation)
        .collect();
    assert_eq!(generations, vec![1, 2]);

    // Stale primitive with generation 1 must not overwrite applied generation 2.
    assert!(!frame_one.should_publish_to(2));
    assert_eq!(frame_one.tiles_after(2).count(), 0);
    assert_eq!(frame_two.tiles_after(1).count(), 1);
}

#[test]
fn i16_peak_encoder_maps_source_in_speed_scale_pan_and_clips_to_canvas() {
    let blocks: Vec<PeakBlock> = (0..120)
        .map(|index| PeakBlock::new(-(index % 7) * 1000, (index % 5 + 1) * 4000))
        .collect();
    let mut clip = Clip::new_media(
        ClipId::from("audio"),
        AssetId::from("asset"),
        1_000_000,
        100_000,
        500_000,
    );
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    let content_rect = Rectangle {
        x: 40.0,
        y: 20.0,
        width: 400.0,
        height: 100.0,
    };
    let bars = encode_peak_bars_i16(
        &blocks,
        10_000,
        &clip,
        1_000_000,
        1_500_000,
        800.0,
        300.0,
        content_rect,
        Color::WHITE,
    );
    assert_eq!(bars.len(), 100, "500ms at 2x covers 1s of 10ms blocks");
    let x_min = 40.0 / 800.0 * 2.0 - 1.0 - 1e-4;
    let x_max = 440.0 / 800.0 * 2.0 - 1.0 + 1e-4;
    let y_top = 1.0 - 20.0 / 300.0 * 2.0 + 1e-4;
    let y_bottom = 1.0 - 120.0 / 300.0 * 2.0 - 1e-4;
    assert!(bars.iter().all(|bar| bar.rect[0] >= x_min
        && bar.rect[2] <= x_max
        && bar.rect[3] >= y_bottom
        && bar.rect[1] <= y_top));
    assert!(
        bars.iter()
            .all(|bar| bar.rect[2] > bar.rect[0] && bar.rect[1] > bar.rect[3])
    );
    // Panning a narrower viewport keeps only bars in the visible time slice.
    let panned = encode_peak_bars_i16(
        &blocks,
        10_000,
        &clip,
        1_200_000,
        1_300_000,
        800.0,
        300.0,
        content_rect,
        Color::WHITE,
    );
    assert_eq!(panned.len(), 20);
    assert!(
        panned
            .iter()
            .all(|bar| bar.rect[0] >= x_min && bar.rect[2] <= x_max)
    );
    // Clip shorter than viewport clips bars at its own end and keeps silence visible.
    let silent = vec![PeakBlock::new(0, 0); 50];
    let short = Clip::new_media(
        ClipId::from("short"),
        AssetId::from("asset"),
        1_100_000,
        0,
        100_000,
    );
    let short_bars = encode_peak_bars_i16(
        &silent,
        10_000,
        &short,
        1_000_000,
        1_500_000,
        800.0,
        300.0,
        Rectangle {
            x: 120.0,
            y: 20.0,
            width: 80.0,
            height: 100.0,
        },
        Color::WHITE,
    );
    assert_eq!(short_bars.len(), 10);
    assert!(
        short_bars
            .iter()
            .all(|bar| (bar.rect[1] - bar.rect[3]).abs() > 0.0)
    );
}

#[test]
fn filmstrip_slots_clip_uv_and_map_content_rect_with_ui_scale() {
    let slots = vec![
        (
            950_000,
            1_050_000,
            AtlasTile {
                slot: 0,
                x: 0,
                y: 0,
                generation: 1,
            },
        ),
        (
            1_050_000,
            1_150_000,
            AtlasTile {
                slot: 1,
                x: ATLAS_TILE_WIDTH,
                y: ATLAS_TILE_HEIGHT,
                generation: 1,
            },
        ),
    ];
    let rect = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 300.0,
        height: 90.0,
    };
    let instances = encode_filmstrip_slots(&slots, 1_000_000, 1_100_000, 800.0, 400.0, rect);
    assert_eq!(instances.len(), 2);
    let x_min = 40.0 / 800.0 * 2.0 - 1.0 - 1e-4;
    let x_max = 340.0 / 800.0 * 2.0 - 1.0 + 1e-4;
    let y_top = 1.0 - 30.0 / 400.0 * 2.0;
    let y_bottom = 1.0 - 120.0 / 400.0 * 2.0;
    assert!(instances[0].uv[0] > 0.0, "clipped first tile crops U");
    assert!(instances[1].uv[2] <= (ATLAS_TILE_WIDTH * 2) as f32 / ATLAS_SIZE as f32);
    assert!(instances.iter().all(|tile| tile.rect[0] >= x_min
        && tile.rect[2] <= x_max
        && (tile.rect[1] - y_top).abs() < 1e-4
        && (tile.rect[3] - y_bottom).abs() < 1e-4));
}

#[test]
fn atlas_clear_keeps_generation_floor_monotonic_across_project_switch() {
    let mut atlas = ThumbnailAtlas::new();
    let first = atlas.allocate(TileKey {
        asset_fingerprint: 1,
        stream_index: 0,
        pts_us: 0,
    });
    let floor = atlas.clear();
    assert!(floor > first.generation);
    assert!(atlas.is_empty());
    let next = atlas.allocate(TileKey {
        asset_fingerprint: 2,
        stream_index: 0,
        pts_us: 0,
    });
    assert!(next.generation > floor);
    assert_eq!(next.slot, 0);
}

#[test]
fn browser_slot_rewrites_instances_and_clears_count() -> Result<(), Box<dyn std::error::Error>> {
    use super::{BrowserFilmstripPrimitive, FilmstripInstance, SlotBuffers};
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = kerframe_render::GpuContext::new() else {
        return Ok(());
    };
    let device = gpu.device();
    let queue = gpu.queue();
    let tile = |v| FilmstripInstance {
        rect: [v; 4],
        uv: [v; 4],
    };
    let mut slots = SlotBuffers::new();
    let mut primitive = BrowserFilmstripPrimitive::new(vec![], None);
    let id = primitive.slot_id();
    for (index, data) in [
        vec![tile(1.), tile(2.)],
        vec![tile(3.)],
        vec![tile(4.)],
        vec![tile(5.); 4],
        vec![],
    ]
    .into_iter()
    .enumerate()
    {
        if index == 2 {
            slots.trim();
        }
        primitive.replace_contents(BrowserFilmstripPrimitive::new(data, None));
        assert_eq!(id, primitive.slot_id());
        slots.write(
            device,
            queue,
            id,
            primitive.revision_for_test(),
            primitive.tiles(),
        );
        let count = primitive.tiles().len();
        assert_eq!(
            slots.current[&id],
            (0, count as u32, primitive.revision_for_test())
        );
        if count == 0 {
            assert!(slots.allocation(id).is_none());
            continue;
        }
        let (source, _) = slots.allocation(id).ok_or("missing slot")?;
        let expected: &[u8] = bytemuck::cast_slice(primitive.tiles());
        let size = expected.len() as u64;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(source, 0, &buffer, 0, size);
        let submission = queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let timeout = std::time::Duration::from_secs(10);
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(timeout),
        })?;
        rx.recv_timeout(timeout)??;
        assert_eq!(&*buffer.slice(..).get_mapped_range(), expected);
        buffer.unmap();
    }
    Ok(())
}

fn texture_target(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kerframe-test-target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

#[test]
fn peaks_primitive_prepares_draws_and_reuses_buffer_on_headless_device() {
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = kerframe_render::GpuContext::new() else {
        return;
    };
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let bounds = Rectangle {
        x: 40.0,
        y: 20.0,
        width: 160.0,
        height: 90.0,
    };
    let viewport = Viewport::with_physical_size(Size::new(160, 90), 1.0);
    let (_target, view) = texture_target(gpu.device(), format, 160, 90);
    let mut peaks_pipeline = PeaksPipeline::new(gpu.device(), gpu.queue(), format);
    let peaks = PeaksPrimitive::new(vec![PeakInstance::new(-0.5, 0.5, 0.5, -0.5, Color::WHITE)]);
    peaks.prepare(
        &mut peaks_pipeline,
        gpu.device(),
        gpu.queue(),
        &bounds,
        &viewport,
    );
    peaks.prepare(
        &mut peaks_pipeline,
        gpu.device(),
        gpu.queue(),
        &bounds,
        &viewport,
    );
    assert!(peaks_pipeline.slots.allocation(peaks.id).is_some());
    assert_eq!(
        peaks_pipeline.slots.buffers.len(),
        1,
        "duplicate prepare before trim must reuse the existing buffer"
    );
    let mut encoder = gpu
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kerframe-test-encoder"),
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kerframe-test-pass"),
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
        assert!(peaks.draw(&peaks_pipeline, &mut pass));
    }
    let _ = gpu.queue().submit(Some(encoder.finish()));
    let _ = gpu.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
}

#[test]
fn filmstrip_primitive_prepares_draws_and_uploads_atlas_on_headless_device() {
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = kerframe_render::GpuContext::new() else {
        return;
    };
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let bounds = Rectangle {
        x: 40.0,
        y: 20.0,
        width: 160.0,
        height: 90.0,
    };
    let viewport = Viewport::with_physical_size(Size::new(160, 90), 1.0);
    let (_target, view) = texture_target(gpu.device(), format, 160, 90);
    let tile_update = FilmstripTileUpdate::new(
        0,
        0,
        1,
        std::sync::Arc::from(vec![128u8; ATLAS_TILE_BYTES].into_boxed_slice()),
    );
    let mut filmstrip_pipeline = FilmstripPipeline::new(gpu.device(), gpu.queue(), format);
    let atlas_size = filmstrip_pipeline.atlas_texture.size();
    assert_eq!((atlas_size.width, atlas_size.height), (2048, 2048));
    let filmstrip = FilmstripPrimitive::new(
        vec![FilmstripInstance::new(
            -0.5,
            0.5,
            0.5,
            -0.5,
            [0.0, 0.0, 0.3, 0.3],
        )],
        Some(FilmstripAtlas::new(1, vec![tile_update])),
    );
    filmstrip.prepare(
        &mut filmstrip_pipeline,
        gpu.device(),
        gpu.queue(),
        &bounds,
        &viewport,
    );
    filmstrip.prepare(
        &mut filmstrip_pipeline,
        gpu.device(),
        gpu.queue(),
        &bounds,
        &viewport,
    );
    assert_eq!(filmstrip_pipeline.atlas_generation, 1);
    assert_eq!(
        filmstrip_pipeline.slots.buffers.len(),
        1,
        "duplicate prepare before trim must reuse the existing buffer"
    );
    let mut encoder = gpu
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kerframe-test-encoder"),
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kerframe-test-pass"),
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
        assert!(filmstrip.draw(&filmstrip_pipeline, &mut pass));
    }
    let _ = gpu.queue().submit(Some(encoder.finish()));
    let _ = gpu.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
}

fn render_filmstrip_pixel(
    gpu: &kerframe_render::GpuContext,
    tile_pixel: [u8; 4],
    target_format: wgpu::TextureFormat,
) -> Result<[u8; 4], Box<dyn std::error::Error>> {
    let device = gpu.device();
    let queue = gpu.queue();
    let tile = std::sync::Arc::from(
        tile_pixel
            .iter()
            .copied()
            .cycle()
            .take(ATLAS_TILE_BYTES)
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let atlas = FilmstripAtlas::new(1, vec![FilmstripTileUpdate::new(0, 0, 1, tile)]);
    let primitive = FilmstripPrimitive::new(
        vec![FilmstripInstance::new(
            -1.0,
            1.0,
            1.0,
            -1.0,
            [
                0.0,
                0.0,
                ATLAS_TILE_WIDTH as f32 / ATLAS_SIZE as f32,
                ATLAS_TILE_HEIGHT as f32 / ATLAS_SIZE as f32,
            ],
        )],
        Some(atlas),
    );
    let mut pipeline = FilmstripPipeline::new(device, queue, target_format);
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };
    let viewport = Viewport::with_physical_size(Size::new(1, 1), 1.0);
    primitive.prepare(&mut pipeline, device, queue, &bounds, &viewport);
    let (target, view) = texture_target(device, target_format, 1, 1);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("kerframe-filmstrip-encode-encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kerframe-filmstrip-encode-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        assert!(primitive.draw(&pipeline, &mut pass));
    }
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kerframe-filmstrip-encode-readback"),
        size: 256,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(1),
            },
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let submission = queue.submit(Some(encoder.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(std::time::Duration::from_secs(10)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(10))??;
    let mapped = buffer.slice(..).get_mapped_range();
    let pixel = [mapped[0], mapped[1], mapped[2], mapped[3]];
    drop(mapped);
    buffer.unmap();
    Ok(pixel)
}

fn render_peaks_pixel(
    gpu: &kerframe_render::GpuContext,
    color: [f32; 4],
    target_format: wgpu::TextureFormat,
) -> Result<[u8; 4], Box<dyn std::error::Error>> {
    use super::{PeakInstance, PeaksPipeline};
    use iced::Size;
    use iced::widget::shader::{Pipeline, Primitive, Viewport};
    let device = gpu.device();
    let queue = gpu.queue();
    let primitive = PeaksPrimitive::new(vec![PeakInstance {
        rect: [-1.0, -1.0, 1.0, 1.0],
        color,
    }]);
    let mut pipeline = PeaksPipeline::new(device, queue, target_format);
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };
    let viewport = Viewport::with_physical_size(Size::new(1, 1), 1.0);
    primitive.prepare(&mut pipeline, device, queue, &bounds, &viewport);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kerframe-peaks-decode-target"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: target_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("kerframe-peaks-decode-encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kerframe-peaks-decode-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        assert!(primitive.draw(&pipeline, &mut pass));
    }
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kerframe-peaks-decode-readback"),
        size: 256,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(1),
            },
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let submission = queue.submit(Some(encoder.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(std::time::Duration::from_secs(10)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(10))??;
    let mapped = buffer.slice(..).get_mapped_range();
    let pixel = [mapped[0], mapped[1], mapped[2], mapped[3]];
    drop(mapped);
    buffer.unmap();
    Ok(pixel)
}

#[test]
fn peaks_decode_clamps_zero_and_out_of_range_colors_without_nan()
-> Result<(), Box<dyn std::error::Error>> {
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = kerframe_render::GpuContext::new() else {
        return Ok(());
    };
    for format in [
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Rgba8Unorm,
    ] {
        let black = render_peaks_pixel(&gpu, [0.0, 0.0, 0.0, 1.0], format)?;
        assert_eq!(
            black,
            [0, 0, 0, 255],
            "{format:?}: zero peak color must stay black"
        );
        let negative = render_peaks_pixel(&gpu, [-1.0, -0.055, -0.25, 1.0], format)?;
        assert_eq!(
            negative,
            [0, 0, 0, 255],
            "{format:?}: negative peak color must clamp to black without NaN"
        );
        let high = render_peaks_pixel(&gpu, [1.5, 1.0, 2.0, 1.0], format)?;
        assert_eq!(
            high,
            [255, 255, 255, 255],
            "{format:?}: out-of-range peak color must clamp to white"
        );
        let mid = render_peaks_pixel(&gpu, [0.5, 0.25, 0.75, 1.0], format)?;
        for (actual, expected) in mid[..3].iter().zip([128_u8, 64, 191]) {
            assert!(
                actual.abs_diff(expected) <= 1,
                "{format:?}: midtone peak color expected ~{expected}, got {mid:?}"
            );
        }
        assert_eq!(mid[3], 255);
    }
    Ok(())
}

#[test]
fn filmstrip_encode_guards_zero_and_encodes_low_and_midtones_once()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_render::color::{linear_to_srgb, srgb_to_linear};
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = kerframe_render::GpuContext::new() else {
        return Ok(());
    };
    for format in [
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Rgba8Unorm,
    ] {
        // c == 0.0 must take the linear branch without NaN from pow/log2.
        let black = render_filmstrip_pixel(&gpu, [0, 0, 0, 255], format)?;
        assert_eq!(
            black,
            [0, 0, 0, 255],
            "{format:?}: black filmstrip pixel must stay zero without NaN"
        );
        let transparent = render_filmstrip_pixel(&gpu, [0, 0, 0, 0], format)?;
        assert_eq!(
            transparent,
            [0, 0, 0, 0],
            "{format:?}: transparent black filmstrip pixel must stay zero"
        );

        // Values below the 0.0031308 linear threshold use the linear branch; midtones use
        // the safe exp2/log2 form. Partial alpha exercises the premultiplied output.
        for source in [[1_u8, 1, 1, 128], [128, 128, 128, 128]] {
            let pixel = render_filmstrip_pixel(&gpu, source, format)?;
            if source[0] >= 128 {
                assert!(
                    pixel[0] > 0,
                    "{format:?}: midpoint must encode to a non-zero channel: {pixel:?}"
                );
            }
            let sample_linear = srgb_to_linear(f32::from(source[0]) / 255.0);
            let alpha = f32::from(source[3]) / 255.0;
            let expected_channel = if format.is_srgb() {
                linear_to_srgb(sample_linear * alpha)
            } else {
                linear_to_srgb(sample_linear) * alpha
            };
            let expected = (expected_channel * 255.0).round() as u8;
            assert!(
                pixel[0].abs_diff(expected) <= 1,
                "{format:?}: source={source:?} expected ~{expected}, got {pixel:?}"
            );
            assert_eq!(pixel[3], source[3]);
            assert_eq!(pixel[0], pixel[1]);
            assert_eq!(pixel[1], pixel[2]);
        }
    }
    Ok(())
}
#[test]
fn timeline_and_browser_filmstrip_atlases_are_independent() {
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = kerframe_render::GpuContext::new() else {
        return;
    };
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 160.0,
        height: 90.0,
    };
    let viewport = Viewport::with_physical_size(Size::new(160, 90), 1.0);
    let rgba: std::sync::Arc<[u8]> = vec![120u8; ATLAS_TILE_BYTES].into_boxed_slice().into();
    let mut timeline_pipeline = FilmstripPipeline::<0>::new(gpu.device(), gpu.queue(), format);
    let mut browser_pipeline = FilmstripPipeline::<1>::new(gpu.device(), gpu.queue(), format);
    let timeline = FilmstripPrimitive::new(
        vec![FilmstripInstance::new(
            -0.5,
            0.5,
            0.5,
            -0.5,
            [0.0, 0.0, 0.3, 0.3],
        )],
        Some(FilmstripAtlas::new(
            5,
            vec![FilmstripTileUpdate::new(
                0,
                0,
                5,
                std::sync::Arc::clone(&rgba),
            )],
        )),
    );
    let browser = BrowserFilmstripPrimitive::new(
        vec![FilmstripInstance::new(
            -0.5,
            0.5,
            0.5,
            -0.5,
            [0.0, 0.0, 0.3, 0.3],
        )],
        Some(FilmstripAtlas::new(
            2,
            vec![FilmstripTileUpdate::new(0, 0, 2, rgba)],
        )),
    );
    timeline.prepare(
        &mut timeline_pipeline,
        gpu.device(),
        gpu.queue(),
        &bounds,
        &viewport,
    );
    browser.prepare(
        &mut browser_pipeline,
        gpu.device(),
        gpu.queue(),
        &bounds,
        &viewport,
    );
    assert_eq!(timeline_pipeline.atlas_generation, 5);
    assert_eq!(browser_pipeline.atlas_generation, 2);
    assert_eq!(timeline_pipeline.slots.buffers.len(), 1);
    assert_eq!(browser_pipeline.slots.buffers.len(), 1);
    let stale_browser = BrowserFilmstripPrimitive::new(
        browser.tiles().to_vec(),
        Some(FilmstripAtlas::new(1, Vec::new())),
    );
    stale_browser.prepare(
        &mut browser_pipeline,
        gpu.device(),
        gpu.queue(),
        &bounds,
        &viewport,
    );
    assert_eq!(browser_pipeline.atlas_generation, 2);
    assert_eq!(timeline_pipeline.atlas_generation, 5);
}
