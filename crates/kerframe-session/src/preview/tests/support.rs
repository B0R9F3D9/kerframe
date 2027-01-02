use crate::test_support::deadline;
pub(crate) use std::collections::VecDeque;
pub(crate) use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
pub(crate) use std::sync::{Arc, Condvar, Mutex};
pub(crate) use std::time::Duration;

pub(crate) use kerframe_core::frames::{
    FrameError, FrameProvider, FrameRequest, FrameSet, VideoFrame,
};
pub(crate) use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, ColorMetadata,
    PixelFormat, Project, ProjectSnapshot, Rational, TextClipData, Track, TrackId, TrackKind,
};

pub(crate) use super::super::{
    ClockSample, MasterClock, PREVIEW_GPU_QUEUE_DEPTH, PREVIEW_QUEUE_DEPTH, PREVIEW_RING_SLOTS,
    PreviewImage, PreviewRenderer, PreviewRendererConfig, PreviewRequest, PreviewScale,
};
pub(crate) use kerframe_render::color::{linear_to_srgb, srgb_to_linear};
pub(crate) use kerframe_render::{GpuContext, PreviewOverride, RenderError, RgbaFrame};

pub(super) fn project_with_canvas(width: u32, height: u32) -> Project {
    Project::new(CanvasSettings {
        width,
        height,
        ..CanvasSettings::default()
    })
}

pub(super) fn snapshot(project: Project) -> Arc<ProjectSnapshot> {
    Arc::new(ProjectSnapshot::new(1, project))
}

pub(super) fn request(
    snapshot: &Arc<ProjectSnapshot>,
    playhead_us: i64,
    preview_scale: PreviewScale,
) -> PreviewRequest {
    PreviewRequest {
        snapshot: Arc::clone(snapshot),
        playhead_us,
        preview_scale,
        viewport_width: 16,
        viewport_height: 16,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    }
}

pub(super) fn raster(request: &PreviewRequest) -> Result<RgbaFrame, RenderError> {
    let (width, height) = request.render_dimensions();
    Ok(RgbaFrame {
        width,
        height,
        data: vec![0; (width * height * 4) as usize],
    })
}

pub(super) struct StaticFrameProvider {
    frame: VideoFrame,
}

impl FrameProvider for StaticFrameProvider {
    fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        Ok(FrameSet::single(self.frame.clone()))
    }
}

pub(super) fn rgba_media_project(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
) -> (Project, StaticFrameProvider) {
    let asset = kerframe_core::online_asset(Asset::new(
        AssetId::from("rgba"),
        AssetKind::Image,
        "rgba.raw",
        "",
        AssetMetadata {
            width,
            height,
            duration_us: 0,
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
        AssetId::from("rgba"),
        0,
        0,
        1_000_000,
    )));
    project.push_track(track);
    let frame = VideoFrame::rgba8(width, height, pixels, ColorMetadata::default(), 0);
    (project, StaticFrameProvider { frame })
}

pub(super) fn expected_premultiplied_srgb_from_straight(pixel: &[u8]) -> [u8; 4] {
    let alpha = f32::from(pixel[3]) / 255.0;
    let encode = |channel: u8| {
        let linear = srgb_to_linear(f32::from(channel) / 255.0) * alpha;
        ((linear_to_srgb(linear).clamp(0.0, 1.0) * 255.0) + 0.5).floor() as u8
    };
    [
        encode(pixel[0]),
        encode(pixel[1]),
        encode(pixel[2]),
        pixel[3],
    ]
}

pub(super) fn readback_view(
    gpu: &GpuContext,
    view: &wgpu::TextureView,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let texture = view.texture();
    let width = texture.width();
    let height = texture.height();
    let row_bytes = width as usize * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    let padded = row_bytes.div_ceil(align) * align;
    let buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("preview-test-readback"),
        size: (padded * height as usize) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("preview-test-readback-encoder"),
        });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded as u32),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let submission = gpu.queue().submit(Some(encoder.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    gpu.device().poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(10)),
    })?;
    rx.recv_timeout(Duration::from_secs(10))??;
    let mapped = buffer.slice(..).get_mapped_range();
    let mut out = Vec::with_capacity(row_bytes * height as usize);
    for row in 0..height as usize {
        let start = row * padded;
        out.extend_from_slice(&mapped[start..start + row_bytes]);
    }
    drop(mapped);
    buffer.unmap();
    Ok(out)
}

pub(super) struct TestClock {
    state: Mutex<ClockSample>,
    changed: Condvar,
}

impl TestClock {
    pub(super) fn new(playhead_us: i64, playing: bool) -> Self {
        Self {
            state: Mutex::new(ClockSample {
                playhead_us,
                playing,
                speed_num: 1,
                speed_den: 1,
            }),
            changed: Condvar::new(),
        }
    }

    pub(super) fn set(&self, playhead_us: i64, playing: bool) {
        self.set_with_speed(playhead_us, playing, 1, 1);
    }

    pub(super) fn set_with_speed(
        &self,
        playhead_us: i64,
        playing: bool,
        speed_num: i32,
        speed_den: u32,
    ) {
        if let Ok(mut state) = self.state.lock() {
            *state = ClockSample {
                playhead_us,
                playing,
                speed_num,
                speed_den,
            };
            self.changed.notify_all();
        }
    }
}

impl MasterClock for TestClock {
    fn snapshot(&self) -> Option<ClockSample> {
        self.state.lock().ok().map(|state| *state)
    }
}

pub(super) struct GateClockState {
    sample: ClockSample,
    calls: usize,
    gated_calls: Vec<usize>,
    entered: Option<usize>,
    released: Vec<usize>,
}

pub(super) struct GateClock {
    state: Mutex<GateClockState>,
    changed: Condvar,
}

impl GateClock {
    pub(super) fn new(sample: ClockSample, gated_calls: &[usize]) -> Self {
        Self {
            state: Mutex::new(GateClockState {
                sample,
                calls: 0,
                gated_calls: gated_calls.to_vec(),
                entered: None,
                released: Vec::new(),
            }),
            changed: Condvar::new(),
        }
    }

    pub(super) fn wait_entered(&self, call: usize, timeout: Duration) -> bool {
        let budget = deadline(timeout);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if state.entered == Some(call) {
                return true;
            }
            if budget.expired() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, Duration::from_millis(1))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    pub(super) fn release(&self, call: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.released.push(call);
        self.changed.notify_all();
    }
}

impl MasterClock for GateClock {
    fn snapshot(&self) -> Option<ClockSample> {
        let mut state = self.state.lock().ok()?;
        state.calls += 1;
        let call = state.calls;
        if state.gated_calls.contains(&call) {
            state.entered = Some(call);
            self.changed.notify_all();
            while !state.released.contains(&call) {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if state.entered == Some(call) {
                state.entered = None;
            }
        }
        Some(state.sample)
    }
}

pub(super) struct CountingClock {
    pub(super) sample: Mutex<ClockSample>,
    pub(super) calls: AtomicUsize,
}

impl MasterClock for CountingClock {
    fn snapshot(&self) -> Option<ClockSample> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        self.sample.lock().ok().map(|sample| *sample)
    }
}

pub(super) struct RingTestImage {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) slot: usize,
}

impl PreviewImage for RingTestImage {
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn preferred_slot(&self) -> Option<usize> {
        Some(self.slot)
    }

    const USES_RING_SLOT: bool = true;
    const MAX_QUEUED_FRAMES: usize = 2;
}

pub(super) fn recording_activity() -> (Arc<Mutex<Vec<bool>>>, Arc<dyn Fn(bool) + Send + Sync>) {
    let transitions = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&transitions);
    let hook: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |active| {
        let mut transitions = recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if transitions.last().copied() != Some(active) {
            transitions.push(active);
        }
    });
    (transitions, hook)
}
