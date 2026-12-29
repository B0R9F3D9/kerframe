use super::support::*;

#[test]
fn real_gpu_preview_applies_override_without_mutating_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    let readback_gpu = Arc::clone(&gpu);
    let mut project = project_with_canvas(64, 36);
    let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("preview"),
        0,
        1_000_000,
    )));
    project.timeline.tracks.push(Arc::new(track));
    let snapshot = Arc::new(ProjectSnapshot::new(1, project));
    let renderer = PreviewRenderer::spawn_gpu(
        &gpu,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let base = PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        playhead_us: 0,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    renderer.request(base.clone());
    let base_frame = renderer
        .wait_for_request(&base, Duration::from_secs(5))
        .ok_or("base GPU preview frame")?;
    let base_pixels = readback_view(&readback_gpu, &base_frame.image.texture_view)?;
    assert_eq!(base_pixels.len(), 64 * 36 * 4);
    assert!(
        base_pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] == 255)
    );

    let moved = PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        preview_override: Some(PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("title"),
            source_start: 0,
            target_track_id: TrackId::from("text"),
            timeline_start: 1_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        }),
        ..base
    };
    renderer.request(moved.clone());
    let moved_frame = renderer
        .wait_for_request(&moved, Duration::from_secs(5))
        .ok_or("overridden GPU preview frame")?;
    assert_ne!(moved_frame.root_node_hash, base_frame.root_node_hash);
    let moved_pixels = readback_view(&readback_gpu, &moved_frame.image.texture_view)?;
    assert!(
        moved_pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 0),
        "moved-away clip must disappear from the transient preview"
    );
    let original = snapshot
        .project()
        .find_clip(&ClipId::from("title"))
        .ok_or("original clip")?
        .2;
    assert_eq!(original.timeline_start, 0);
    assert_eq!(snapshot.revision(), 1);
    Ok(())
}

#[test]
fn render_errors_complete_the_request_and_worker_recovers() -> Result<(), Box<dyn std::error::Error>>
{
    let project = snapshot(project_with_canvas(16, 16));
    let fail = Arc::new(AtomicBool::new(true));
    let fail_worker = Arc::clone(&fail);
    let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
        if fail_worker.load(Ordering::Acquire) {
            return Err(RenderError::Validation(
                "injected preview failure".to_owned(),
            ));
        }
        raster(request)
    })?;
    let failing = request(&project, 0, PreviewScale::Full);
    renderer.request(failing);
    let deadline = crate::test_support::deadline(Duration::from_secs(2));
    while !renderer.is_current_complete() {
        if deadline.expired() {
            return Err("failed preview request never completed".into());
        }
        crate::test_support::pause(Duration::from_millis(5));
    }
    assert!(
        renderer
            .current_error()
            .is_some_and(|error| error.contains("injected preview failure"))
    );
    assert!(renderer.frame_for_current(0).is_none());
    fail.store(false, Ordering::Release);
    let recovered = request(&project, 500_000, PreviewScale::Full);
    renderer.request(recovered.clone());
    assert!(
        renderer
            .wait_for_request(&recovered, Duration::from_secs(2))
            .is_some()
    );
    assert!(renderer.current_error().is_none());
    Ok(())
}

#[test]
fn gpu_preview_ring_reuses_slots_only_after_lease_release_and_resizes()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    let mut project = project_with_canvas(32, 18);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let renderer = PreviewRenderer::spawn_gpu(
        &gpu,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let mut frames = Vec::new();
    let mut seen_slots = std::collections::BTreeSet::new();
    for playhead_us in [0_i64, 40_000, 80_000, 120_000] {
        let req = request(&project, playhead_us, PreviewScale::Full);
        renderer.request(req.clone());
        let frame = renderer
            .wait_for_request(&req, Duration::from_secs(5))
            .ok_or("ring slot frame")?;
        seen_slots.insert(frame.slot);
        frames.push(frame);
    }
    assert_eq!(seen_slots.len(), PREVIEW_RING_SLOTS);
    let first_slot = frames[0].slot;
    let first_before = readback_view(&gpu, &frames[0].image.texture_view)?;

    let fifth_request = request(&project, 160_000, PreviewScale::Full);
    renderer.request(fifth_request.clone());
    crate::test_support::pause(Duration::from_millis(40));
    assert_eq!(
        renderer.rendered_count(),
        4,
        "worker must wait for a lease release instead of overwriting a leased slot"
    );
    assert_eq!(
        readback_view(&gpu, &frames[0].image.texture_view)?,
        first_before,
        "held slot contents must not be overwritten"
    );

    let released = frames.remove(0);
    assert_eq!(released.slot, first_slot);
    drop(released);
    let fifth = renderer
        .wait_for_request(&fifth_request, Duration::from_secs(5))
        .ok_or("worker did not reclaim released slot")?;
    assert_eq!(fifth.slot, first_slot);
    assert_eq!(fifth.dimensions(), (16, 16));
    assert_eq!(fifth.root_node_hash, fifth_request.root_node_hash());

    drop(fifth);
    drop(frames);
    let half_request = request(&project, 0, PreviewScale::Half);
    renderer.request(half_request.clone());
    let half = renderer
        .wait_for_request(&half_request, Duration::from_secs(5))
        .ok_or("resized preview frame")?;
    assert_eq!(half.dimensions(), (8, 8));
    let half_pixels = readback_view(&gpu, &half.image.texture_view)?;
    assert_eq!(half_pixels.len(), 8 * 8 * 4);
    Ok(())
}

#[test]
fn gpu_preview_slot_stays_reserved_while_ui_bind_group_lease_is_held()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let renderer = PreviewRenderer::spawn_gpu(
        &gpu,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let req0 = request(&project, 0, PreviewScale::Full);
    renderer.request(req0.clone());
    let frame0 = renderer
        .wait_for_request(&req0, Duration::from_secs(5))
        .ok_or("frame 0")?;
    let slot0 = frame0.slot;
    let bind_group_lease = frame0
        .image
        .lease()
        .ok_or("frame 0 must own a slot lease")?;
    let req1 = request(&project, 40_000, PreviewScale::Full);
    renderer.request(req1.clone());
    let frame1 = renderer
        .wait_for_request(&req1, Duration::from_secs(5))
        .ok_or("frame 1")?;
    let req2 = request(&project, 80_000, PreviewScale::Full);
    renderer.request(req2.clone());
    let frame2 = renderer
        .wait_for_request(&req2, Duration::from_secs(5))
        .ok_or("frame 2")?;
    let req3 = request(&project, 120_000, PreviewScale::Full);
    renderer.request(req3.clone());
    let frame3 = renderer
        .wait_for_request(&req3, Duration::from_secs(5))
        .ok_or("frame 3")?;
    // Drop the frame objects but keep the UI bind-group lease for slot 0 alive.
    drop(frame0);
    let req4 = request(&project, 160_000, PreviewScale::Full);
    renderer.request(req4.clone());
    crate::test_support::pause(Duration::from_millis(40));
    assert_eq!(
        renderer.rendered_count(),
        4,
        "a bind group holding a slot lease must keep that slot reserved"
    );
    drop(bind_group_lease);
    let frame4 = renderer
        .wait_for_request(&req4, Duration::from_secs(5))
        .ok_or("frame 4 after bind-group lease release")?;
    assert_eq!(frame4.slot, slot0);
    drop(frame1);
    drop(frame2);
    drop(frame3);
    drop(frame4);
    Ok(())
}

#[test]
fn gpu_preview_progresses_during_playback_while_ui_holds_one_slot_and_present_epoch_is_pending()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    let mut project = project_with_canvas(16, 16);
    project.canvas.fps = Rational::new(30, 1);
    let project = snapshot(project);
    let clock = Arc::new(TestClock::new(0, true));
    let clock_trait: Arc<dyn MasterClock> = Arc::<TestClock>::clone(&clock);
    let renderer = PreviewRenderer::spawn_gpu(
        &gpu,
        None,
        PreviewRendererConfig {
            clock: Some(clock_trait),
            vsync_interval: Duration::from_millis(5),
        },
    )?;
    let initial = request(&project, 0, PreviewScale::Full);
    renderer.request(initial.clone());
    let initial_frame = renderer
        .wait_for_request(&initial, Duration::from_secs(5))
        .ok_or("initial GPU playback frame")?;
    let held_lease = initial_frame
        .image
        .lease()
        .ok_or("GPU preview frame must carry a slot lease")?;
    // Simulate the UI bind group holding the slot while a present is emitted through the
    // post-present hook.
    held_lease.mark_used_upcoming();
    let _ = gpu.queue().submit(std::iter::empty());
    gpu.record_presented();
    drop(initial_frame);

    // A playback worker can coalesce clock ticks. Advance only after it has
    // published the current tick so scheduler latency cannot skip slot reuse.
    for time_us in [100_000, 200_000, 300_000, 400_000, 500_000] {
        let next = renderer.rendered_count() + 1;
        clock.set(time_us, true);
        renderer.wake();
        renderer
            .wait_rendered(next, Duration::from_secs(4))
            .ok_or("GPU playback stalled with held slot lease")?;
        let frame = renderer
            .frame_for_current(time_us)
            .ok_or("missing playback frame with held slot lease")?;
        assert_eq!(frame.pts_us, time_us);
    }
    assert!(
        renderer.rendered_count() >= 4,
        "worker must keep cycling through free slots"
    );
    // Release the held UI lease; the slot's present epoch completed, so it is reusable.
    drop(held_lease);
    Ok(())
}

fn text_preview_project() -> Project {
    let mut project = project_with_canvas(64, 36);
    let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("preview"),
        0,
        1_000_000,
    )));
    project.timeline.tracks.push(Arc::new(track));
    project
}

#[test]
fn gpu_preview_texture_matches_reference_render_colors_on_metal()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    let snapshot = snapshot(text_preview_project());
    let renderer = PreviewRenderer::spawn_gpu(
        &gpu,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let base = PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        playhead_us: 0,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    renderer.request(base.clone());
    let frame = renderer
        .wait_for_request(&base, Duration::from_secs(5))
        .ok_or("GPU preview frame for color comparison")?;
    let preview = readback_view(&gpu, &frame.image.texture_view)?;
    let mut engine = kerframe_media::MediaEngine::new();
    let reference = gpu.render_rgba8_with_override(
        snapshot.project(),
        base.render_playhead_us(),
        &mut engine,
        64,
        36,
        None,
    )?;
    assert_eq!(preview.len(), reference.data.len());
    let mut max_diff = 0_i32;
    let mut opaque_pixels = 0_usize;
    for (preview_pixel, reference_pixel) in preview
        .as_chunks::<4>()
        .0
        .iter()
        .zip(reference.data.as_chunks::<4>().0)
    {
        if preview_pixel[3] == 255 {
            opaque_pixels += 1;
        }
        for channel in 0..4 {
            let diff = i32::from(preview_pixel[channel]) - i32::from(reference_pixel[channel]);
            max_diff = max_diff.max(diff.abs());
        }
    }
    assert!(
        opaque_pixels > 0,
        "text placeholder must produce opaque pixels"
    );
    assert!(
        max_diff <= 1,
        "GPU preview texture must match reference RGBA8 render within 1 LSB, max diff {max_diff}"
    );
    Ok(())
}

#[test]
fn gpu_preview_texture_matches_reference_override_render_colors_on_metal()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    let snapshot = snapshot(text_preview_project());
    let renderer = PreviewRenderer::spawn_gpu(
        &gpu,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let base = PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        playhead_us: 0,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let moved = PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        preview_override: Some(PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("title"),
            source_start: 0,
            target_track_id: TrackId::from("text"),
            timeline_start: 2_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        }),
        ..base
    };
    renderer.request(moved.clone());
    let moved_frame = renderer
        .wait_for_request(&moved, Duration::from_secs(5))
        .ok_or("overridden GPU preview frame for color comparison")?;
    let moved_preview = readback_view(&gpu, &moved_frame.image.texture_view)?;
    let mut engine = kerframe_media::MediaEngine::new();
    let moved_reference = gpu.render_rgba8_with_override(
        snapshot.project(),
        moved.render_playhead_us(),
        &mut engine,
        64,
        36,
        moved.preview_override.as_ref(),
    )?;
    assert_eq!(moved_preview, moved_reference.data);
    Ok(())
}

#[test]
fn real_gpu_compositor_preview_connects_when_device_is_available()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    let readback_gpu = Arc::clone(&gpu);
    let mut project = project_with_canvas(64, 36);
    let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("preview"),
        0,
        1_000_000,
    )));
    project.timeline.tracks.push(Arc::new(track));
    let snapshot = snapshot(project);
    let renderer = PreviewRenderer::spawn_gpu(
        &gpu,
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let full = PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        playhead_us: 0,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    renderer.request(full.clone());
    let frame = renderer
        .wait_for_request(&full, Duration::from_secs(5))
        .ok_or("GPU compositor did not publish a preview frame")?;
    assert_eq!(frame.dimensions(), (64, 36));
    assert_eq!(frame.root_node_hash, full.root_node_hash());
    let pixels = readback_view(&readback_gpu, &frame.image.texture_view)?;
    assert_eq!(pixels.len(), 64 * 36 * 4);
    assert!(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] == 255),
        "placeholder text clip must produce opaque pixels through the real compositor"
    );
    assert!(renderer.is_current_complete());
    let rendered = renderer.rendered_count();
    renderer.request(full);
    crate::test_support::pause(Duration::from_millis(40));
    assert_eq!(renderer.rendered_count(), rendered);

    let half = PreviewRequest {
        snapshot,
        playhead_us: 0,
        preview_scale: PreviewScale::Half,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    renderer.request(half.clone());
    assert!(
        renderer
            .frame_for_current(0)
            .is_none_or(|frame| frame.dimensions() == (32, 18))
    );
    let frame = renderer
        .wait_for_request(&half, Duration::from_secs(5))
        .ok_or("GPU compositor half-scale frame")?;
    assert_eq!(frame.dimensions(), (32, 18));
    Ok(())
}

#[test]
fn gpu_preview_stores_premultiplied_srgb_and_matches_reference_golden()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    // white opaque, transparent black, white at 50% alpha.
    let pixels = vec![255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 128];
    let (project, mut provider) = rgba_media_project(3, 1, pixels);
    let target = gpu.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("preview-golden-target"),
        size: wgpu::Extent3d {
            width: 3,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    gpu.render_preview_to_view(
        &project,
        0,
        &mut provider,
        3,
        1,
        None,
        kerframe_render::SceneRenderOptions::default(),
        &view,
    )?;
    gpu.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: Some(Duration::from_secs(10)),
    })?;
    let preview = readback_view(&gpu, &view)?;
    let reference = gpu.render_rgba8_with_override(&project, 0, &mut provider, 3, 1, None)?;
    assert_eq!(preview.len(), 12);
    assert_eq!(reference.data.len(), 12);
    for (index, (preview_px, reference_px)) in preview
        .as_chunks::<4>()
        .0
        .iter()
        .zip(reference.data.as_chunks::<4>().0)
        .enumerate()
    {
        let expected = expected_premultiplied_srgb_from_straight(reference_px);
        for channel in 0..4 {
            let diff = i32::from(preview_px[channel]) - i32::from(expected[channel]);
            assert!(
                diff.abs() <= 1,
                "pixel {index} channel {channel}: preview {preview_px:?} expected premultiplied sRGB {expected:?} (reference straight {reference_px:?})"
            );
        }
    }
    let pixels = preview.as_chunks::<4>().0;
    assert_eq!(pixels[1], [0, 0, 0, 0]);
    assert_eq!(pixels[0], [255, 255, 255, 255]);
    assert_eq!(pixels[2][3], 128);
    assert!(
        (186..=189).contains(&pixels[2][0]),
        "50% white premultiplied sRGB byte was {}",
        pixels[2][0]
    );
    Ok(())
}

#[test]
fn real_gpu_preview_renders_all_scales_and_scrub_sizes_including_odd_rgba()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let gpu = Arc::new(gpu);
    for (canvas_w, canvas_h) in [(1920_u32, 1080_u32), (16, 9)] {
        let mut project = project_with_canvas(canvas_w, canvas_h);
        let mut track = Track::new(TrackId::from("text"), TrackKind::OverlayText, "Text");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            TextClipData::plain("size"),
            0,
            1_000_000,
        )));
        project.push_track(track);
        let snapshot = Arc::new(ProjectSnapshot::new(1, project));
        let renderer = PreviewRenderer::spawn_gpu(
            &gpu,
            None,
            PreviewRendererConfig {
                clock: None,
                vsync_interval: Duration::from_millis(16),
            },
        )?;
        for scale in [
            PreviewScale::Full,
            PreviewScale::Half,
            PreviewScale::Quarter,
            PreviewScale::Eighth,
        ] {
            for interactive_scrub in [false, true] {
                let request = PreviewRequest {
                    snapshot: Arc::clone(&snapshot),
                    playhead_us: 0,
                    preview_scale: scale,
                    viewport_width: canvas_w,
                    viewport_height: canvas_h,
                    preview_override: None,
                    interactive_scrub,
                    bypass_all_fx: false,
                    scrub_min_scale: PreviewScale::Eighth,
                };
                let expected = if interactive_scrub {
                    match scale {
                        PreviewScale::Full | PreviewScale::Half => {
                            PreviewScale::Quarter.scaled(canvas_w, canvas_h)
                        }
                        PreviewScale::Quarter | PreviewScale::Eighth => {
                            PreviewScale::Eighth.scaled(canvas_w, canvas_h)
                        }
                    }
                } else {
                    scale.scaled(canvas_w, canvas_h)
                };
                renderer.request(request.clone());
                let frame = renderer
                    .wait_for_request(&request, Duration::from_secs(15))
                    .ok_or_else(|| {
                        format!(
                            "GPU preview failed for {canvas_w}x{canvas_h} {scale:?} scrub={interactive_scrub}"
                        )
                    })?;
                assert_eq!(
                    frame.dimensions(),
                    expected,
                    "GPU preview dimensions for {canvas_w}x{canvas_h} {scale:?} scrub={interactive_scrub}"
                );
                if expected == (240, 135) || expected == (2, 1) || expected == (4, 2) {
                    let bytes = readback_view(&gpu, &frame.image.texture_view)?;
                    assert_eq!(bytes.len(), (expected.0 * expected.1 * 4) as usize);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn update_hardware_rebinds_telemetry_and_purge_to_current_scheduler()
-> Result<(), Box<dyn std::error::Error>> {
    use super::super::PreviewBackend;
    use kerframe_core::settings::{HardwareSettings, MemoryLimit};
    use kerframe_core::telemetry::TelemetryStore;

    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };

    let renderer = PreviewRenderer::spawn_gpu(
        &Arc::new(gpu),
        None,
        PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
    )?;
    let store = Arc::new(TelemetryStore::default());
    renderer.attach_telemetry(Arc::clone(&store));

    let snapshot = Arc::new(ProjectSnapshot::new(1, project_with_canvas(16, 16)));
    let render = |time| {
        let frame = request(&snapshot, time, PreviewScale::Full);
        renderer.request(frame.clone());
        renderer.wait_for_request(&frame, Duration::from_secs(5))
    };

    render(0).ok_or("initial preview")?;
    let scheduler = || {
        renderer
            .metrics
            .scheduler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    };
    let old = scheduler().ok_or("initial scheduler")?;
    let previous_limit = store.snapshot().caches.l2.limit_bytes;

    let hardware = HardwareSettings {
        l2_ram_limit: MemoryLimit::MiB(128),
        ..Default::default()
    };
    renderer.update_hardware(hardware.clone());
    render(200_000).ok_or("updated preview")?;

    let current = scheduler().ok_or("updated scheduler")?;
    assert_eq!(current.config().hardware, hardware);
    let current_limit = store.snapshot().caches.l2.limit_bytes;
    assert_ne!(previous_limit, current_limit);

    let _ = old.clear_frame_cache();
    assert_eq!(store.snapshot().caches.l2.limit_bytes, previous_limit);

    let _ = renderer.purge_l2();
    assert_eq!(store.snapshot().caches.l2.limit_bytes, current_limit);
    Ok(())
}
