use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::{GpuContext, PlanarPixelFormat};
use crate::RenderError;

#[test]
fn gpu_context_is_shared_and_paces_background_jobs_when_foreground_active()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    assert!(!context.info().name.is_empty());
    assert!(context.device().limits().max_texture_dimension_2d >= 2048);
    let context = Arc::new(context);
    context.set_foreground_active(true);
    let ran = Arc::new(AtomicUsize::new(0));
    context.foreground_frame_completed();
    assert_eq!(
        context.run_background_job(|| {
            ran.fetch_add(1, Ordering::Relaxed);
        }),
        Some(())
    );
    assert_eq!(ran.load(Ordering::Relaxed), 1);

    let worker_context = Arc::clone(&context);
    let worker_ran = Arc::clone(&ran);
    let handle = std::thread::spawn(move || {
        worker_context.run_background_job(|| {
            worker_ran.fetch_add(1, Ordering::Relaxed);
        })
    });
    crate::test_support::pause(Duration::from_millis(20));
    assert_eq!(ran.load(Ordering::Relaxed), 1);
    context.foreground_frame_completed();
    assert_eq!(handle.join().map_err(|_| "worker panicked")?, Some(()));
    assert_eq!(ran.load(Ordering::Relaxed), 2);
    Ok(())
}

#[test]
fn background_jobs_do_not_block_on_foreground_credit_while_idle()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    assert_eq!(context.run_background_job(|| 1), Some(1));
    let (done_tx, done_rx) = mpsc::channel();
    let worker_context = Arc::clone(&context);
    let handle = std::thread::spawn(move || {
        worker_context.run_background_job(|| {
            let _ = done_tx.send(2);
        })
    });
    match done_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(value) => assert_eq!(value, 2),
        Err(_) => {
            context.close();
            let _ = handle.join();
            return Err("idle background job waited for foreground credit".into());
        }
    }
    assert_eq!(handle.join().map_err(|_| "worker panicked")?, Some(()));

    context.set_foreground_active(true);
    let (blocked_tx, blocked_rx) = mpsc::channel();
    let worker_context = Arc::clone(&context);
    let handle = std::thread::spawn(move || {
        worker_context.run_background_job(|| {
            let _ = blocked_tx.send(3);
        })
    });
    assert!(blocked_rx.recv_timeout(Duration::from_millis(20)).is_err());
    context.foreground_frame_completed();
    assert_eq!(blocked_rx.recv_timeout(Duration::from_secs(2)), Ok(3));
    assert_eq!(handle.join().map_err(|_| "worker panicked")?, Some(()));
    Ok(())
}

#[test]
fn close_unblocks_waiters_and_panicking_job_releases_running_flag()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    context.set_foreground_active(true);
    context.foreground_frame_completed();
    assert_eq!(context.run_background_job(|| 1), Some(1));
    let worker_context = Arc::clone(&context);
    let handle = std::thread::spawn(move || worker_context.run_background_job(|| 2));
    crate::test_support::pause(Duration::from_millis(20));
    context.close();
    assert_eq!(handle.join().map_err(|_| "worker panicked")?, None);

    let Ok(second) = GpuContext::new() else {
        return Ok(());
    };
    let second = Arc::new(second);
    second.set_foreground_active(true);
    second.foreground_frame_completed();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = second.run_background_job(|| panic!("background panic"));
    }));
    assert!(caught.is_err());
    second.foreground_frame_completed();
    assert_eq!(second.run_background_job(|| 3), Some(3));
    Ok(())
}

fn create_plane_texture(
    device: &wgpu::Device,
    label: &str,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn readback_plane(
    context: &GpuContext,
    texture: &wgpu::Texture,
    row_bytes: usize,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let aligned = row_bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    let height = texture.height() as usize;
    let buffer = context.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("tier2-test-readback"),
        size: (aligned * height) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = context
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("tier2-test-readback"),
        });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(aligned as u32),
                rows_per_image: Some(height as u32),
            },
        },
        wgpu::Extent3d {
            width: texture.width(),
            height: texture.height(),
            depth_or_array_layers: 1,
        },
    );
    let submission = context.queue().submit(Some(encoder.finish()));
    let (tx, rx) = mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    context.device().poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(10)),
    })?;
    rx.recv_timeout(Duration::from_secs(10))??;
    let mapped = buffer.slice(..).get_mapped_range();
    let mut out = Vec::with_capacity(row_bytes * height);
    for row in 0..height {
        let start = row * aligned;
        out.extend_from_slice(&mapped[start..start + row_bytes]);
    }
    drop(mapped);
    buffer.unmap();
    Ok(out)
}

fn plane_copy_usage() -> wgpu::TextureUsages {
    wgpu::TextureUsages::COPY_SRC
        | wgpu::TextureUsages::COPY_DST
        | wgpu::TextureUsages::TEXTURE_BINDING
}

fn write_plane_texture(context: &GpuContext, texture: &wgpu::Texture, data: &[u8], row_bytes: u32) {
    context.queue().write_texture(
        texture.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row_bytes),
            rows_per_image: Some(texture.height()),
        },
        wgpu::Extent3d {
            width: texture.width(),
            height: texture.height(),
            depth_or_array_layers: 1,
        },
    );
}

#[test]
fn tier2_planar_copy_layout_rejects_invalid_dimensions_and_unsupported()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    // Validation must reject odd or zero dimensions before touching support.
    assert!(matches!(
        context.planar_copy_layout(PlanarPixelFormat::Nv12, 3, 2),
        Err(RenderError::OddDimensions { .. })
    ));
    assert!(matches!(
        context.planar_copy_layout(PlanarPixelFormat::Nv12, 0, 2),
        Err(RenderError::InvalidConfig(_))
    ));
    if !context.tier2_nv12_supported() {
        assert!(matches!(
            context.planar_copy_layout(PlanarPixelFormat::Nv12, 4, 2),
            Err(RenderError::InvalidConfig(_))
        ));
        return Ok(());
    }
    assert!(
        context
            .planar_copy_layout(PlanarPixelFormat::Nv12, 4, 2)
            .is_ok()
    );
    Ok(())
}

#[test]
fn tier2_nv12_planar_copy_round_trips_gpu_planes() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    if !context.tier2_nv12_supported() {
        return Ok(());
    }
    let layout = context.planar_copy_layout(PlanarPixelFormat::Nv12, 4, 2)?;
    let copy_usage = plane_copy_usage();
    let source_y = create_plane_texture(
        context.device(),
        "tier2-source-y",
        layout.y_format,
        layout.width,
        layout.height,
        copy_usage,
    );
    let source_uv = create_plane_texture(
        context.device(),
        "tier2-source-uv",
        layout.uv_format,
        layout.chroma_width,
        layout.chroma_height,
        copy_usage,
    );
    let destination_y = create_plane_texture(
        context.device(),
        "tier2-dest-y",
        layout.y_format,
        layout.width,
        layout.height,
        copy_usage,
    );
    let destination_uv = create_plane_texture(
        context.device(),
        "tier2-dest-uv",
        layout.uv_format,
        layout.chroma_width,
        layout.chroma_height,
        copy_usage,
    );
    let y_data = vec![16_u8, 32, 64, 128, 200, 235, 17, 18];
    let uv_data = vec![128_u8, 64, 200, 96];
    write_plane_texture(&context, &source_y, &y_data, layout.width);
    write_plane_texture(
        &context,
        &source_uv,
        &uv_data,
        layout.chroma_width * layout.uv_texel_bytes,
    );
    let mut encoder = context
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("tier2-copy-test"),
        });
    let report = context.encode_tier2_planar_copy(
        &mut encoder,
        layout,
        &source_y,
        &source_uv,
        &destination_y,
        &destination_uv,
    )?;
    assert_eq!(report.y_bytes_copied, 8);
    assert_eq!(report.uv_bytes_copied, 4);
    context.queue().submit(Some(encoder.finish()));
    assert_eq!(
        readback_plane(&context, &destination_y, layout.width as usize)?,
        y_data
    );
    assert_eq!(
        readback_plane(
            &context,
            &destination_uv,
            (layout.chroma_width * layout.uv_texel_bytes) as usize
        )?,
        uv_data
    );
    Ok(())
}

#[test]
fn tier2_planar_copy_rejects_bad_plane_format_usage_and_size()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    if !context.tier2_nv12_supported() {
        return Ok(());
    }
    let layout = context.planar_copy_layout(PlanarPixelFormat::Nv12, 4, 2)?;
    let copy_usage = plane_copy_usage();
    let source_y = create_plane_texture(
        context.device(),
        "tier2-source-y",
        layout.y_format,
        layout.width,
        layout.height,
        copy_usage,
    );
    let source_uv = create_plane_texture(
        context.device(),
        "tier2-source-uv",
        layout.uv_format,
        layout.chroma_width,
        layout.chroma_height,
        copy_usage,
    );
    let destination_y = create_plane_texture(
        context.device(),
        "tier2-dest-y",
        layout.y_format,
        layout.width,
        layout.height,
        copy_usage,
    );
    let destination_uv = create_plane_texture(
        context.device(),
        "tier2-dest-uv",
        layout.uv_format,
        layout.chroma_width,
        layout.chroma_height,
        copy_usage,
    );
    // Wrong plane format/usage/size must be rejected with typed errors.
    let wrong_format = create_plane_texture(
        context.device(),
        "tier2-wrong-format",
        wgpu::TextureFormat::Rgba8Unorm,
        layout.width,
        layout.height,
        copy_usage,
    );
    let mut encoder = context.device().create_command_encoder(&Default::default());
    assert!(matches!(
        context.encode_tier2_planar_copy(
            &mut encoder,
            layout,
            &wrong_format,
            &source_uv,
            &destination_y,
            &destination_uv,
        ),
        Err(RenderError::InvalidConfig(_))
    ));
    let missing_copy_dst = create_plane_texture(
        context.device(),
        "tier2-missing-usage",
        layout.y_format,
        layout.width,
        layout.height,
        wgpu::TextureUsages::TEXTURE_BINDING,
    );
    assert!(matches!(
        context.encode_tier2_planar_copy(
            &mut encoder,
            layout,
            &source_y,
            &source_uv,
            &missing_copy_dst,
            &destination_uv,
        ),
        Err(RenderError::InvalidConfig(_))
    ));
    let wrong_size = create_plane_texture(
        context.device(),
        "tier2-wrong-size",
        layout.y_format,
        layout.width * 2,
        layout.height,
        copy_usage,
    );
    assert!(matches!(
        context.encode_tier2_planar_copy(
            &mut encoder,
            layout,
            &source_y,
            &source_uv,
            &wrong_size,
            &destination_uv,
        ),
        Err(RenderError::InvalidConfig(_))
    ));
    Ok(())
}

use kerframe_core::frames::{FrameError, FrameProvider, FrameRequest, FrameSet, VideoFrame};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, ColorMetadata,
    PixelFormat, Project, Rational, Track, TrackId, TrackKind,
};

struct PreviewMediaProvider {
    frame: VideoFrame,
}

impl FrameProvider for PreviewMediaProvider {
    fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        Ok(FrameSet::single(self.frame.clone()))
    }
}

struct UnusedProvider;

impl FrameProvider for UnusedProvider {
    fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        Err(FrameError::Decode("unused provider".to_owned()))
    }
}

fn preview_media_project(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
) -> (Project, PreviewMediaProvider) {
    let asset = kerframe_core::online_asset(Asset::new(
        AssetId::from("media"),
        AssetKind::Image,
        "media.raw",
        "",
        AssetMetadata {
            width,
            height,
            pixel_format: PixelFormat::Rgba,
            ..AssetMetadata::default()
        },
    ));
    let mut project = Project::new(CanvasSettings {
        width,
        height,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "Video");
    track.clips.push(Arc::new(Clip::new_media(
        ClipId::from("clip"),
        AssetId::from("media"),
        0,
        0,
        1_000_000,
    )));
    project.push_track(track);
    let frame = VideoFrame::rgba8(width, height, pixels, ColorMetadata::default(), 0);
    (project, PreviewMediaProvider { frame })
}

fn create_preview_target(
    context: &GpuContext,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = context.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("preview-target-test"),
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
fn preview_output_bind_group_cache_reuses_on_same_work_and_clears_on_resize_clear()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let pixels = vec![255_u8; 4 * 4 * 4];
    let (project, mut provider) = preview_media_project(4, 4, pixels);
    let (_small_tex, small_view) =
        create_preview_target(&context, 4, 4, wgpu::TextureFormat::Rgba8UnormSrgb);
    let (_large_tex, large_view) =
        create_preview_target(&context, 8, 8, wgpu::TextureFormat::Rgba8UnormSrgb);
    assert_eq!(context.preview_output_cache_stats(), (0, 0));
    context.render_preview_to_view(
        &project,
        0,
        &mut provider,
        4,
        4,
        None,
        crate::SceneRenderOptions::default(),
        &small_view,
    )?;
    assert_eq!(context.preview_output_cache_stats(), (1, 1));
    context.render_preview_to_view(
        &project,
        0,
        &mut provider,
        4,
        4,
        None,
        crate::SceneRenderOptions::default(),
        &small_view,
    )?;
    assert_eq!(
        context.preview_output_cache_stats(),
        (1, 1),
        "stable work view must reuse the cached preview bind group"
    );
    // Resize recreates the work texture/view and invalidates the old bind group.
    context.render_preview_to_view(
        &project,
        0,
        &mut provider,
        8,
        8,
        None,
        crate::SceneRenderOptions::default(),
        &large_view,
    )?;
    assert_eq!(context.preview_output_cache_stats(), (2, 1));
    context
        .compositor
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear_output_buffer_pool();
    assert_eq!(context.preview_output_cache_stats(), (2, 0));
    context.render_preview_to_view(
        &project,
        0,
        &mut provider,
        8,
        8,
        None,
        crate::SceneRenderOptions::default(),
        &large_view,
    )?;
    assert_eq!(context.preview_output_cache_stats(), (3, 1));
    Ok(())
}

#[test]
fn preview_target_validation_runs_before_decode_and_checks_srgb_1to1()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let pixels = vec![0_u8; 4 * 4 * 4];
    let (project, mut provider) = preview_media_project(4, 4, pixels);
    let (_wrong_size_tex, wrong_size_view) =
        create_preview_target(&context, 2, 2, wgpu::TextureFormat::Rgba8UnormSrgb);
    assert!(matches!(
        context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            4,
            4,
            None,
            crate::SceneRenderOptions::default(),
            &wrong_size_view
        ),
        Err(RenderError::InvalidConfig(_))
    ));
    let (_wrong_format_tex, wrong_format_view) =
        create_preview_target(&context, 4, 4, wgpu::TextureFormat::Rgba8Unorm);
    assert!(matches!(
        context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            4,
            4,
            None,
            crate::SceneRenderOptions::default(),
            &wrong_format_view
        ),
        Err(RenderError::InvalidConfig(_))
    ));
    Ok(())
}

struct BlockingProvider {
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    frame: VideoFrame,
}

impl FrameProvider for BlockingProvider {
    fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        let _ = self.started.send(());
        let _ = self.release.recv_timeout(Duration::from_secs(5));
        Ok(FrameSet::single(self.frame.clone()))
    }
}

#[test]
fn preview_decode_does_not_hold_compositor_lock_or_validation_scope()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let (project, _) = preview_media_project(16, 16, vec![200_u8; 16 * 16 * 4]);
    let (_target_tex, target_view) =
        create_preview_target(&context, 16, 16, wgpu::TextureFormat::Rgba8UnormSrgb);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let frame = VideoFrame::rgba8(
        16,
        16,
        vec![200_u8; 16 * 16 * 4],
        ColorMetadata::default(),
        0,
    );
    let mut provider = BlockingProvider {
        started: started_tx,
        release: release_rx,
        frame,
    };
    let (preview_tx, preview_rx) = mpsc::channel();
    let preview_context = Arc::clone(&context);
    let preview_handle = std::thread::spawn(move || {
        let result = preview_context.render_preview_to_view(
            &project,
            0,
            &mut provider,
            16,
            16,
            None,
            crate::SceneRenderOptions::default(),
            &target_view,
        );
        let _ = preview_tx.send(result);
    });
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "blocking preview provider did not start")?;
    // While preview decode is blocked, another compositor render must proceed: the
    // provider is outside the compositor mutex and validation error scope.
    let (done_tx, done_rx) = mpsc::channel();
    let render_context = Arc::clone(&context);
    let render_handle = std::thread::spawn(move || {
        let mut empty = UnusedProvider;
        let empty_project = Project::new(CanvasSettings::default());
        let result =
            render_context.render_rgba8_with_override(&empty_project, 0, &mut empty, 16, 16, None);
        let _ = done_tx.send(result.map(|frame| frame.data.len()));
    });
    let Ok(other_result) = done_rx.recv_timeout(Duration::from_secs(2)) else {
        let _ = release_tx.send(());
        let _ = preview_handle.join();
        let _ = render_handle.join();
        return Err("compositor remained locked during preview provider decode".into());
    };
    assert!(
        other_result.is_ok(),
        "concurrent render failed: {other_result:?}"
    );
    let _ = release_tx.send(());
    let preview_result = preview_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "preview render did not finish after release")?;
    assert!(
        preview_result.is_ok(),
        "preview render failed: {preview_result:?}"
    );
    preview_handle
        .join()
        .map_err(|_| "preview thread panicked")?;
    render_handle.join().map_err(|_| "render thread panicked")?;
    Ok(())
}

#[test]
fn preview_success_credits_background_once_per_rendered_frame()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let pixels = vec![100_u8; 8 * 8 * 4];
    let (project, mut provider) = preview_media_project(8, 8, pixels);
    let (_target_tex, target_view) =
        create_preview_target(&context, 8, 8, wgpu::TextureFormat::Rgba8UnormSrgb);
    context.set_foreground_active(true);
    context.render_preview_to_view(
        &project,
        0,
        &mut provider,
        8,
        8,
        None,
        crate::SceneRenderOptions::default(),
        &target_view,
    )?;

    let (first_tx, first_rx) = mpsc::channel();
    let first_context = Arc::clone(&context);
    let first = std::thread::spawn(move || {
        first_context.run_background_job(|| {
            let _ = first_tx.send(());
        })
    });
    first_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "successful foreground preview did not grant background credit")?;
    assert_eq!(first.join().map_err(|_| "first job panicked")?, Some(()));

    let (second_tx, second_rx) = mpsc::channel();
    let second_context = Arc::clone(&context);
    let second = std::thread::spawn(move || {
        second_context.run_background_job(|| {
            let _ = second_tx.send(());
        })
    });
    assert!(
        second_rx.recv_timeout(Duration::from_millis(30)).is_err(),
        "one foreground frame must not grant duplicate background credits"
    );
    context.render_preview_to_view(
        &project,
        0,
        &mut provider,
        8,
        8,
        None,
        crate::SceneRenderOptions::default(),
        &target_view,
    )?;
    second_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "second foreground frame did not grant credit")?;
    assert_eq!(second.join().map_err(|_| "second job panicked")?, Some(()));
    Ok(())
}

#[test]
fn preview_error_does_not_credit_and_close_releases_background_waiters()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let pixels = vec![100_u8; 8 * 8 * 4];
    let (project, mut provider) = preview_media_project(8, 8, pixels);
    let (_bad_tex, bad_view) =
        create_preview_target(&context, 4, 4, wgpu::TextureFormat::Rgba8UnormSrgb);
    context.set_foreground_active(true);

    let (third_tx, third_rx) = mpsc::channel();
    let third_context = Arc::clone(&context);
    let third = std::thread::spawn(move || {
        third_context.run_background_job(|| {
            let _ = third_tx.send(());
        })
    });
    assert!(
        third_rx.recv_timeout(Duration::from_millis(30)).is_err(),
        "active pacing should hold the next job before the error"
    );
    assert!(
        context
            .render_preview_to_view(
                &project,
                0,
                &mut provider,
                8,
                8,
                None,
                crate::SceneRenderOptions::default(),
                &bad_view
            )
            .is_err()
    );
    assert!(
        third_rx.recv_timeout(Duration::from_millis(30)).is_err(),
        "a failed render must not credit or release foreground activity by itself"
    );
    context.set_foreground_active(false);
    third_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "worker activity cleanup left background job blocked")?;
    assert_eq!(third.join().map_err(|_| "third job panicked")?, Some(()));

    // Closing the context releases waiters during active foreground pacing.
    context.set_foreground_active(true);
    let (fourth_tx, fourth_rx) = mpsc::channel();
    let fourth_context = Arc::clone(&context);
    let fourth = std::thread::spawn(move || {
        fourth_context
            .run_background_job(|| {
                let _ = fourth_tx.send(());
            })
            .is_some()
    });
    assert!(fourth_rx.recv_timeout(Duration::from_millis(30)).is_err());
    context.close();
    assert!(!fourth.join().map_err(|_| "fourth job panicked")?);
    Ok(())
}

#[test]
fn tier2_p010_planar_copy_round_trips_gpu_planes() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    if !context.tier2_p010_supported() {
        assert!(matches!(
            context.planar_copy_layout(PlanarPixelFormat::P010, 4, 2),
            Err(RenderError::InvalidConfig(_))
        ));
        return Ok(());
    }
    let layout = context.planar_copy_layout(PlanarPixelFormat::P010, 4, 2)?;
    let copy_usage = plane_copy_usage();
    let source_y = create_plane_texture(
        context.device(),
        "p010-source-y",
        layout.y_format,
        layout.width,
        layout.height,
        copy_usage,
    );
    let source_uv = create_plane_texture(
        context.device(),
        "p010-source-uv",
        layout.uv_format,
        layout.chroma_width,
        layout.chroma_height,
        copy_usage,
    );
    let destination_y = create_plane_texture(
        context.device(),
        "p010-dest-y",
        layout.y_format,
        layout.width,
        layout.height,
        copy_usage,
    );
    let destination_uv = create_plane_texture(
        context.device(),
        "p010-dest-uv",
        layout.uv_format,
        layout.chroma_width,
        layout.chroma_height,
        copy_usage,
    );
    let y_words: Vec<u16> = vec![64, 512, 940, 256, 128, 400, 700, 900];
    let uv_words: Vec<u16> = vec![512, 512, 600, 400];
    let y_bytes: Vec<u8> = y_words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let uv_bytes: Vec<u8> = uv_words.iter().flat_map(|w| w.to_le_bytes()).collect();
    write_plane_texture(
        &context,
        &source_y,
        &y_bytes,
        layout.width * layout.y_texel_bytes,
    );
    write_plane_texture(
        &context,
        &source_uv,
        &uv_bytes,
        layout.chroma_width * layout.uv_texel_bytes,
    );
    let mut encoder = context
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("p010-copy-test"),
        });
    let report = context.encode_tier2_planar_copy(
        &mut encoder,
        layout,
        &source_y,
        &source_uv,
        &destination_y,
        &destination_uv,
    )?;
    assert_eq!(report.y_bytes_copied, 16);
    assert_eq!(report.uv_bytes_copied, 8);
    context.queue().submit(Some(encoder.finish()));
    assert_eq!(
        readback_plane(
            &context,
            &destination_y,
            (layout.width * layout.y_texel_bytes) as usize
        )?,
        y_bytes
    );
    assert_eq!(
        readback_plane(
            &context,
            &destination_uv,
            (layout.chroma_width * layout.uv_texel_bytes) as usize
        )?,
        uv_bytes
    );
    Ok(())
}

#[test]
fn planar_texture_validation_rejects_arrays_volumes_and_multisampled()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    // Texture shape validation rejects arrays, 3D textures and multisampled planes.
    let array = context.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("tier2-array"),
        size: wgpu::Extent3d {
            width: 4,
            height: 2,
            depth_or_array_layers: 2,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    assert!(matches!(
        super::validate_planar_texture(
            "array",
            &array,
            wgpu::TextureFormat::R8Unorm,
            4,
            2,
            wgpu::TextureUsages::COPY_SRC,
        ),
        Err(RenderError::InvalidConfig(_))
    ));
    let volume = context.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("tier2-d3"),
        size: wgpu::Extent3d {
            width: 4,
            height: 2,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    assert!(matches!(
        super::validate_planar_texture(
            "volume",
            &volume,
            wgpu::TextureFormat::R8Unorm,
            4,
            2,
            wgpu::TextureUsages::COPY_SRC,
        ),
        Err(RenderError::InvalidConfig(_))
    ));
    let multisampled = context.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("tier2-msaa"),
        size: wgpu::Extent3d {
            width: 4,
            height: 2,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 2,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    assert!(matches!(
        super::validate_planar_texture(
            "msaa",
            &multisampled,
            wgpu::TextureFormat::R8Unorm,
            4,
            2,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        ),
        Err(RenderError::InvalidConfig(_))
    ));
    Ok(())
}

#[test]
fn explicit_shutdown_ignores_teardown_destroyed_and_releases_background_waiters()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    context.set_foreground_active(true);
    let (tx, rx) = mpsc::channel();
    let worker_context = Arc::clone(&context);
    let handle = std::thread::spawn(move || {
        worker_context
            .run_background_job(|| {
                let _ = tx.send(());
            })
            .is_some()
    });
    assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
    context.begin_shutdown();
    assert!(!handle.join().map_err(|_| "background worker panicked")?);
    assert!(!context.is_lost());
    // Destroying after explicit shutdown must not report a false device-lost event.
    context.device().destroy();
    for _ in 0..10 {
        let _ = context.device().poll(wgpu::PollType::Poll);
    }
    assert!(
        !context.is_lost(),
        "explicit teardown must not set the lost flag for Destroyed"
    );
    Ok(())
}
