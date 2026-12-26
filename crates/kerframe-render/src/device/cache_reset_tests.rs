//! Pipeline/L1 cache reset and live preview hardware update coverage.

use std::sync::Arc;
use std::time::Duration;

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, ColorMetadata,
    HardwareSettings, PixelFormat, Project, ProjectSnapshot, Rational, ThreadLimit, Track, TrackId,
    TrackKind,
};
use kerframe_media::{FrameProvider, FrameRequest, FrameSet, MediaError, VideoFrame};

use crate::{GpuContext, PreviewScale};

struct StaticRgbaProvider {
    frame: VideoFrame,
}

impl FrameProvider for StaticRgbaProvider {
    fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
        Ok(FrameSet::single(self.frame.clone()))
    }
}

fn rgba_project_and_provider() -> (Project, StaticRgbaProvider) {
    let asset = kerframe_core::online_asset(Asset::new(
        AssetId::from("rgba"),
        AssetKind::Image,
        "rgba.raw",
        "",
        AssetMetadata {
            width: 16,
            height: 8,
            duration_us: 0,
            pixel_format: PixelFormat::Rgba,
            ..AssetMetadata::default()
        },
    ));
    let mut project = Project::new(CanvasSettings {
        width: 16,
        height: 8,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "Video");
    track.clips.push(Arc::new(Clip::new_media(
        ClipId::from("clip"),
        AssetId::from("rgba"),
        0,
        0,
        1_000_000,
    )));
    project.push_track(track);
    let pixels = vec![200u8; 16 * 8 * 4];
    let frame = VideoFrame::rgba8(16, 8, pixels, ColorMetadata::default(), 0);
    (project, StaticRgbaProvider { frame })
}

#[test]
fn gpu_context_reset_pipeline_cache_and_l1_purge_keep_rendering()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let (project, mut provider) = rgba_project_and_provider();
    let first = context.render_rgba8(&project, 0, &mut provider, 16, 8)?;
    assert_eq!(first.data.len(), 16 * 8 * 4);
    let layer_bytes = context.purge_l1_cache();
    assert!(layer_bytes > 0, "rendered media layer is retained in L1");
    assert_eq!(
        context.purge_l1_cache(),
        0,
        "second purge has nothing to evict"
    );
    context.reset_pipeline_cache()?;
    let second = context.render_rgba8(&project, 0, &mut provider, 16, 8)?;
    assert_eq!(
        first.data, second.data,
        "pipeline reset preserves rendered pixels"
    );
    Ok(())
}

#[test]
fn preview_backend_update_hardware_rebuilds_worker_scheduler_without_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let Ok(context) = GpuContext::new() else {
        return Ok(());
    };
    let context = Arc::new(context);
    let project = Project::new(CanvasSettings {
        width: 16,
        height: 8,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let snapshot = Arc::new(ProjectSnapshot::new(1, project));
    let renderer = crate::PreviewRenderer::spawn_gpu_with_resources(
        &context,
        None,
        crate::PreviewRendererConfig {
            clock: None,
            vsync_interval: Duration::from_millis(16),
        },
        HardwareSettings::default(),
    )?;
    let request = crate::PreviewRequest {
        snapshot: Arc::clone(&snapshot),
        playhead_us: 0,
        preview_scale: PreviewScale::Full,
        viewport_width: 16,
        viewport_height: 8,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    renderer.request(request.clone());
    if renderer.wait_rendered(1, Duration::from_secs(5)).is_none() {
        return Err("initial preview did not render".into());
    }
    renderer.update_hardware(HardwareSettings {
        cpu_decode_threads: ThreadLimit::Manual(2),
        ..HardwareSettings::default()
    });
    let mut second = request;
    second.snapshot = Arc::new(ProjectSnapshot::new(2, snapshot.project().clone()));
    second.playhead_us = 1;
    renderer.request(second);
    if renderer.wait_rendered(2, Duration::from_secs(5)).is_none() {
        return Err("preview did not render after hardware update".into());
    }
    Ok(())
}
