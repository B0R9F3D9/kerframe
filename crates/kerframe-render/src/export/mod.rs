//! Video export pipeline: GPU composite -> NV12 / 10-bit planar YUV -> staging readback ->
//! rawvideo pipe -> `ffmpeg` CLI.
//!
//! [`export_video`] is the synchronous, blocking entry point used by `kerframe-cli`'s
//! `ExportService` background task. It renders `ceil(project_duration * fps)` frames (at least
//! one) using the exact same [`Compositor`] as preview and MCP `render_frame`, converts each
//! frame on the GPU, reads it back asynchronously and streams it into an `ffmpeg` child process
//! built from [`ExportConfig`]. Phase 1 is video-only: passing an [`AudioSampleSource`] or
//! `include_audio = true` returns [`RenderError::AudioUnsupported`].
//!
//! Status reporting: [`ExportStatus`] callbacks are emitted for `Preparing`, `Rendering` (once
//! per frame, with progress, current FPS, speed, sliding ETA and bottleneck), `Finalizing`,
//! then `Completed` or `Failed` (or `Cancelled` when the cancellation flag is raised). The
//! `job_id` field is filled from [`ExportOptions::job_id`]; callers such as
//! `ExportService` can override it in their callback. `current_fps`, `speed` and `eta_us` are
//! computed from a sliding window of the most recent frame completion deltas (up to 30 frames)
//! so they respond to recent throughput changes; `ExportTimings` keeps cumulative stage totals
//! and averages (`Decode`, `Composite`, `Encode`) returned in [`ExportReport`] and logged with
//! `tracing::info!`. The reported bottleneck is based on those cumulative totals.
//!
//! Stage accounting per frame:
//! - `Decode` — time spent inside [`FrameProvider::frames`] calls for the frame's clips;
//! - `Composite` — GPU input conversion, layer compositing, output conversion and readback;
//! - `Encode` — writing the raw frame bytes into `ffmpeg` stdin (pipe backpressure naturally
//!   reflects encoder throughput; process finalization wait is excluded).
//!
//! ```
//! use kerframe_render::export::{ExportOptions, RawVideoFormat, format_command, plan_export};
//!
//! assert_eq!(RawVideoFormat::Nv12.as_str(), "nv12");
//! assert_eq!(RawVideoFormat::P010le.as_str(), "p010le");
//! assert_eq!(RawVideoFormat::Yuv420p.as_str(), "yuv420p");
//! assert_eq!(RawVideoFormat::Yuv420p10le.as_str(), "yuv420p10le");
//! let options = ExportOptions::default();
//! assert!(options.job_id.is_empty() && options.cancel.is_none());
//! let _ = format_command("ffmpeg", &["-y".to_owned()]);
//! # let _ = plan_export;
//! ```

mod args;
mod process;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kerframe_core::{ExportBottleneck, ExportConfig, ExportStage, ExportStatus, Project, Rational};
use kerframe_media::FrameProvider;

use crate::audio::AudioSampleSource;
use crate::compositor::{Compositor, PendingFrame};
use crate::device::RenderDevice;
use crate::error::RenderError;
use crate::output_pass::OutputFormat;

pub use self::args::{
    CodecFamily, EncoderFamily, ExportPlan, FFMPEG_PROGRAM, RawVideoFormat, available_encoders,
    build_ffmpeg_args, encoder_family, format_command, parse_encoder_list, plan_export,
    project_duration_us,
};

/// Aggregated per-stage timings of an export run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportTimings {
    /// Number of rendered frames included in the totals.
    pub frames: u64,
    /// Total time spent acquiring decoded frames from the provider.
    pub decode_total: Duration,
    /// Total time spent compositing, converting output and reading back on the GPU path.
    pub composite_total: Duration,
    /// Total time spent writing raw frames into `ffmpeg` stdin.
    pub encode_total: Duration,
}

impl ExportTimings {
    /// Average `Decode` time per frame.
    pub fn decode_average(&self) -> Duration {
        average(self.decode_total, self.frames)
    }

    /// Average `Composite` (GPU) time per frame.
    pub fn composite_average(&self) -> Duration {
        average(self.composite_total, self.frames)
    }

    /// Average `Encode` (pipe write) time per frame.
    pub fn encode_average(&self) -> Duration {
        average(self.encode_total, self.frames)
    }

    /// Stage with the largest cumulative time (`Composite` maps to [`ExportBottleneck::Gpu`]).
    ///
    /// ```
    /// use std::time::Duration;
    /// use kerframe_core::ExportBottleneck;
    /// use kerframe_render::export::ExportTimings;
    ///
    /// let timings = ExportTimings {
    ///     frames: 2,
    ///     decode_total: Duration::from_millis(4),
    ///     composite_total: Duration::from_millis(10),
    ///     encode_total: Duration::from_millis(6),
    /// };
    /// assert_eq!(timings.bottleneck(), ExportBottleneck::Gpu);
    /// assert_eq!(timings.composite_average(), Duration::from_millis(5));
    /// ```
    pub fn bottleneck(&self) -> ExportBottleneck {
        if !self.decode_total.is_zero()
            && self.decode_total >= self.composite_total
            && self.decode_total >= self.encode_total
        {
            ExportBottleneck::Decode
        } else if self.composite_total >= self.encode_total {
            ExportBottleneck::Gpu
        } else {
            ExportBottleneck::Encode
        }
    }
}

fn average(total: Duration, frames: u64) -> Duration {
    if frames == 0 {
        return Duration::ZERO;
    }
    let divisor = u32::try_from(frames).unwrap_or(u32::MAX);
    total / divisor
}

/// Number of recent frame-completion deltas used for current FPS / speed / ETA telemetry.
const RATE_WINDOW_FRAMES: usize = 30;
/// Maximum number of GPU frames kept in flight by the async export readback pipeline
/// (the oldest frame is drained while up to two newer frames are still queued/executing).
const EXPORT_PIPELINE_DEPTH: usize = 3;

/// Sliding-window throughput telemetry (`current_fps`, `speed`, `eta_us`).
///
/// Tracks the last [`RATE_WINDOW_FRAMES`] frame completion deltas so the reported values react
/// to recent slowdowns/speedups instead of only reflecting the average since export start.
#[derive(Debug, Default)]
struct RateWindow {
    deltas: VecDeque<Duration>,
}

/// Sliding-window status sample derived from [`RateWindow`].
#[derive(Debug, Clone, Copy, PartialEq)]
struct RateSample {
    current_fps: f64,
    speed: f64,
    eta_us: Option<i64>,
}

impl RateWindow {
    /// Records the wall-clock time spent on the most recently completed frame.
    fn record(&mut self, delta: Duration) {
        while self.deltas.len() >= RATE_WINDOW_FRAMES {
            self.deltas.pop_front();
        }
        self.deltas.push_back(delta);
    }

    /// Frames per second over the current window (`0.0` when no elapsed time is available).
    fn current_fps(&self) -> f64 {
        if self.deltas.is_empty() {
            return 0.0;
        }
        let total = self
            .deltas
            .iter()
            .copied()
            .fold(Duration::ZERO, Duration::saturating_add);
        let seconds = total.as_secs_f64();
        if seconds <= 0.0 {
            0.0
        } else {
            self.deltas.len() as f64 / seconds
        }
    }

    /// Builds the current status fields for `remaining` frames at `project_fps`.
    fn sample(&self, remaining: u64, project_fps: f64) -> RateSample {
        let current_fps = self.current_fps();
        let speed = if project_fps > 0.0 {
            current_fps / project_fps
        } else {
            0.0
        };
        let eta_us = if current_fps > 0.0 && remaining > 0 {
            let eta = (remaining as f64 / current_fps * 1.0e6).round();
            Some(if eta >= i64::MAX as f64 {
                i64::MAX
            } else {
                eta as i64
            })
        } else {
            None
        };
        RateSample {
            current_fps,
            speed,
            eta_us,
        }
    }
}

#[cfg(test)]
static SPAWN_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn cancellation_requested(options: &ExportOptions) -> bool {
    options
        .cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// Summary returned by a successful [`export_video`] call.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportReport {
    /// Destination file path that `ffmpeg` wrote.
    pub output_path: String,
    /// Encoder id used (explicit or auto-selected).
    pub encoder: String,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Project frame rate used for timestamps and `ffmpeg -r`.
    pub fps: Rational,
    /// Total number of frames planned for the export.
    pub total_frames: u64,
    /// Number of frames rendered and written to `ffmpeg`.
    pub frames_rendered: u64,
    /// Complete `ffmpeg` argument vector used for the export.
    pub ffmpeg_args: Vec<String>,
    /// Total wall-clock duration of the export call.
    pub elapsed: Duration,
    /// Aggregated stage timings.
    pub timings: ExportTimings,
}

impl ExportReport {
    /// Overall average rendering throughput in frames per second.
    pub fn average_fps(&self) -> f32 {
        let seconds = self.elapsed.as_secs_f32();
        if seconds <= 0.0 {
            0.0
        } else {
            self.frames_rendered as f32 / seconds
        }
    }
}

/// Optional execution controls for [`export_video_with_options`].
#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    /// Identifier copied into every emitted [`ExportStatus::job_id`].
    pub job_id: String,
    /// Cooperative cancellation flag checked before each frame; when set, the `ffmpeg` child
    /// is killed and [`RenderError::ExportCancelled`] is returned.
    pub cancel: Option<Arc<AtomicBool>>,
}

/// Exports `project` to `config.output_path` through `ffmpeg`, reporting status via callback.
///
/// See the module documentation for stage definitions, status lifecycle and Phase 1 audio rules.
/// `audio` must be `None` and `config.include_audio` must be `false` in Phase 1; otherwise
/// [`RenderError::AudioUnsupported`] is returned.
pub fn export_video(
    gpu: &RenderDevice,
    compositor: &Compositor,
    project: &Project,
    config: &ExportConfig,
    provider: &mut dyn FrameProvider,
    audio: Option<Box<dyn AudioSampleSource>>,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<ExportReport, RenderError> {
    export_video_with_options(
        gpu,
        compositor,
        project,
        config,
        provider,
        audio,
        &ExportOptions::default(),
        on_status,
    )
}

/// Same as [`export_video`] with explicit [`ExportOptions`] (`job_id`, cancellation flag).
pub fn export_video_with_options(
    gpu: &RenderDevice,
    compositor: &Compositor,
    project: &Project,
    config: &ExportConfig,
    provider: &mut dyn FrameProvider,
    audio: Option<Box<dyn AudioSampleSource>>,
    options: &ExportOptions,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<ExportReport, RenderError> {
    let mut last_status = ExportStatus {
        job_id: options.job_id.clone(),
        ..ExportStatus::default()
    };
    let result = {
        let mut tracked = |mut status: ExportStatus| {
            status.job_id = options.job_id.clone();
            last_status = status.clone();
            on_status(status);
        };
        run_export(
            gpu,
            compositor,
            project,
            config,
            provider,
            audio,
            options,
            &mut tracked,
        )
    };
    match result {
        Ok(report) => {
            let average_fps = report.average_fps();
            let project_fps = report.fps.as_f64();
            let speed = if project_fps > 0.0 {
                f64::from(average_fps) / project_fps
            } else {
                0.0
            };
            let mut status = last_status;
            status.job_id = options.job_id.clone();
            status.stage = ExportStage::Completed;
            status.progress = 1.0;
            status.frames_rendered = report.frames_rendered;
            status.total_frames = report.total_frames;
            status.current_fps = average_fps;
            status.speed = speed as f32;
            status.eta_us = None;
            status.bottleneck = Some(report.timings.bottleneck());
            status.error = None;
            status.output_path = Some(report.output_path.clone());
            on_status(status);
            Ok(report)
        }
        Err(error) => {
            let mut status = last_status;
            status.job_id = options.job_id.clone();
            let cancelled = matches!(error, RenderError::ExportCancelled);
            status.stage = if cancelled {
                ExportStage::Cancelled
            } else {
                ExportStage::Failed
            };
            if !cancelled {
                status.error = Some(error.to_string());
            }
            if status.output_path.is_none() && !config.output_path.is_empty() {
                status.output_path = Some(config.output_path.clone());
            }
            on_status(status);
            Err(error)
        }
    }
}

fn run_export(
    gpu: &RenderDevice,
    compositor: &Compositor,
    project: &Project,
    config: &ExportConfig,
    provider: &mut dyn FrameProvider,
    audio: Option<Box<dyn AudioSampleSource>>,
    options: &ExportOptions,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<ExportReport, RenderError> {
    if audio.is_some() {
        return Err(RenderError::AudioUnsupported(
            "an AudioSampleSource was provided, but Phase 1 export is video-only".to_owned(),
        ));
    }
    if config.include_audio {
        return Err(RenderError::AudioUnsupported(
            "include_audio=true, but Phase 1 audio mixing is not implemented".to_owned(),
        ));
    }

    let plan = plan_export(project, config)?;
    let total_frames = plan.total_frames;
    let output_path = plan.output_path.clone();
    let started = Instant::now();

    on_status(ExportStatus {
        stage: ExportStage::Preparing,
        total_frames,
        output_path: Some(output_path.clone()),
        ..ExportStatus::default()
    });

    if cancellation_requested(options) {
        return Err(RenderError::ExportCancelled);
    }

    #[cfg(test)]
    SPAWN_CALLS.fetch_add(1, Ordering::Relaxed);
    let mut process = process::FfmpegProcess::spawn(&plan.ffmpeg_args)?;
    let mut timings = ExportTimings::default();
    let mut rate_window = RateWindow::default();
    let mut last_frame_mark = started;
    let mut rendered: u64 = 0;
    let project_fps = plan.fps.as_f64();
    let output_format = match plan.raw_pixel_format {
        RawVideoFormat::Nv12 => OutputFormat::Nv12,
        RawVideoFormat::P010le => OutputFormat::P010le,
        RawVideoFormat::Yuv420p => OutputFormat::Yuv420p,
        RawVideoFormat::Yuv420p10le => OutputFormat::Planar10,
    };

    // Async readback pipeline: keep up to `EXPORT_PIPELINE_DEPTH` GPU frames in flight while the
    // host drains the oldest completed staging buffer and writes it to ffmpeg stdin. The staging
    // buffer pool circulates 2-3 MAP_READ buffers; readback polling is non-blocking when the
    // oldest frame has already completed.
    let mut in_flight: VecDeque<PendingFrame> = VecDeque::new();
    let mut next_submit: u64 = 0;
    while rendered < total_frames {
        if cancellation_requested(options) {
            process.abort();
            return Err(RenderError::ExportCancelled);
        }
        while next_submit < total_frames && in_flight.len() < EXPORT_PIPELINE_DEPTH {
            if cancellation_requested(options) {
                process.abort();
                return Err(RenderError::ExportCancelled);
            }
            let frame_i64 = i64::try_from(next_submit).unwrap_or(i64::MAX);
            let time_us = plan
                .start_us
                .saturating_add(plan.fps.frame_to_us_round(frame_i64));
            match compositor.submit_output_timed(
                &gpu.device,
                &gpu.queue,
                project,
                time_us,
                provider,
                plan.width,
                plan.height,
                output_format,
            ) {
                Ok(pending) => {
                    in_flight.push_back(pending);
                    next_submit += 1;
                }
                Err(error) => {
                    process.abort();
                    return Err(error);
                }
            }
        }
        let Some(pending) = in_flight.pop_front() else {
            break;
        };
        let mut write_elapsed = Duration::ZERO;
        let (write_result, mut stage) =
            match compositor.finish_pending_with(&gpu.device, pending, |bytes| {
                let encode_started = Instant::now();
                let res = process.write_all(bytes);
                write_elapsed = encode_started.elapsed();
                Ok(res)
            }) {
                Ok(result) => result,
                Err(error) => {
                    process.abort();
                    return Err(error);
                }
            };
        stage.composite = stage.composite.saturating_sub(write_elapsed);

        timings.decode_total = timings.decode_total.saturating_add(stage.decode);
        timings.composite_total = timings.composite_total.saturating_add(stage.composite);
        timings.encode_total = timings.encode_total.saturating_add(write_elapsed);
        timings.frames += 1;

        if let Err(write_error) = write_result {
            return match process.finish() {
                Err(fatal @ RenderError::FfmpegFailed { .. }) => Err(fatal),
                _ => Err(write_error),
            };
        }

        rendered += 1;
        let now = Instant::now();
        rate_window.record(now.saturating_duration_since(last_frame_mark));
        last_frame_mark = now;
        let remaining = total_frames.saturating_sub(rendered);
        let sample = rate_window.sample(remaining, project_fps);
        on_status(ExportStatus {
            stage: ExportStage::Rendering,
            progress: (rendered as f32 / total_frames as f32).clamp(0.0, 1.0),
            current_fps: sample.current_fps as f32,
            speed: sample.speed as f32,
            eta_us: sample.eta_us,
            bottleneck: Some(timings.bottleneck()),
            error: None,
            frames_rendered: rendered,
            total_frames,
            output_path: Some(output_path.clone()),
            ..ExportStatus::default()
        });
    }

    on_status(ExportStatus {
        stage: ExportStage::Finalizing,
        progress: 1.0,
        frames_rendered: rendered,
        total_frames,
        bottleneck: Some(timings.bottleneck()),
        output_path: Some(output_path.clone()),
        ..ExportStatus::default()
    });

    process.finish()?;
    let elapsed = started.elapsed();

    tracing::info!(
        output = %output_path,
        encoder = %plan.encoder,
        width = plan.width,
        height = plan.height,
        frames = timings.frames,
        elapsed_ms = elapsed.as_secs_f64() * 1000.0,
        decode_total_ms = timings.decode_total.as_secs_f64() * 1000.0,
        decode_avg_ms = timings.decode_average().as_secs_f64() * 1000.0,
        composite_total_ms = timings.composite_total.as_secs_f64() * 1000.0,
        composite_avg_ms = timings.composite_average().as_secs_f64() * 1000.0,
        encode_total_ms = timings.encode_total.as_secs_f64() * 1000.0,
        encode_avg_ms = timings.encode_average().as_secs_f64() * 1000.0,
        bottleneck = ?timings.bottleneck(),
        "export completed"
    );

    Ok(ExportReport {
        output_path,
        encoder: plan.encoder,
        width: plan.width,
        height: plan.height,
        fps: plan.fps,
        total_frames,
        frames_rendered: rendered,
        ffmpeg_args: plan.ffmpeg_args,
        elapsed,
        timings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn average_and_bottleneck_handle_zero_frames() {
        let zero = ExportTimings::default();
        assert_eq!(zero.decode_average(), Duration::ZERO);
        assert_eq!(zero.composite_average(), Duration::ZERO);
        assert_eq!(zero.encode_average(), Duration::ZERO);

        let encode_bound = ExportTimings {
            frames: 4,
            decode_total: Duration::from_millis(2),
            composite_total: Duration::from_millis(4),
            encode_total: Duration::from_millis(20),
        };
        assert_eq!(encode_bound.bottleneck(), ExportBottleneck::Encode);
        assert_eq!(encode_bound.encode_average(), Duration::from_millis(5));

        let decode_bound = ExportTimings {
            frames: 1,
            decode_total: Duration::from_millis(9),
            composite_total: Duration::from_millis(4),
            encode_total: Duration::from_millis(2),
        };
        assert_eq!(decode_bound.bottleneck(), ExportBottleneck::Decode);
    }

    #[test]
    fn sliding_rate_window_responds_to_recent_frame_times() {
        let mut window = RateWindow::default();
        for _ in 0..5 {
            window.record(Duration::from_millis(100));
        }
        let slow = window.sample(90, 30.0);
        assert!((slow.current_fps - 10.0).abs() < 1.0e-6);
        assert!((slow.speed - (10.0 / 30.0)).abs() < 1.0e-6);
        assert_eq!(slow.eta_us, Some(9_000_000));

        for _ in 0..20 {
            window.record(Duration::from_millis(10));
        }
        let faster = window.sample(90, 30.0);
        assert!(
            faster.current_fps > slow.current_fps * 2.0,
            "recent fast frames must raise FPS: {} vs {}",
            faster.current_fps,
            slow.current_fps
        );
        assert!(
            faster
                .eta_us
                .is_some_and(|eta| eta < slow.eta_us.unwrap_or(i64::MAX) / 2),
            "ETA must shrink with recent fast frames: {:?}",
            faster.eta_us
        );

        // Once the window holds only fast frames, old slow samples are evicted.
        for _ in 0..30 {
            window.record(Duration::from_millis(10));
        }
        let steady = window.sample(90, 30.0);
        assert!((steady.current_fps - 100.0).abs() < 1.0e-3);
        assert_eq!(steady.eta_us, Some(900_000));
        assert!((steady.speed - (100.0 / 30.0)).abs() < 1.0e-3);

        let no_remaining = window.sample(0, 30.0);
        assert_eq!(no_remaining.eta_us, None);
        let no_time = RateWindow::default().sample(10, 30.0);
        assert_eq!(no_time.current_fps, 0.0);
        assert_eq!(no_time.eta_us, None);
    }

    #[test]
    fn pre_cancelled_export_never_reaches_ffmpeg_spawn() {
        struct NoFrames;
        impl FrameProvider for NoFrames {
            fn frames(
                &mut self,
                _request: &kerframe_media::FrameRequest<'_>,
            ) -> Result<kerframe_media::FrameSet, kerframe_media::MediaError> {
                Err(kerframe_media::MediaError::Other(
                    "must not decode".to_owned(),
                ))
            }
        }
        let gpu = match RenderDevice::new_headless() {
            Ok(gpu) => gpu,
            Err(error) => panic!("headless GPU unavailable: {error}"),
        };
        let compositor = match Compositor::new(&gpu.device) {
            Ok(compositor) => compositor,
            Err(error) => panic!("compositor creation failed: {error}"),
        };
        let project = Project::new(kerframe_core::CanvasSettings {
            width: 160,
            height: 90,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: kerframe_core::ColorSpace::Bt709,
        });
        let output_path = std::env::temp_dir()
            .join(format!("kerframe_pre_cancel_{}.mp4", std::process::id()))
            .to_string_lossy()
            .into_owned();
        let config = ExportConfig {
            output_path,
            codec: "h264".to_owned(),
            encoder: Some("libx264".to_owned()),
            ..ExportConfig::default()
        };
        let options = ExportOptions {
            job_id: "pre-cancel".to_owned(),
            cancel: Some(Arc::new(AtomicBool::new(true))),
        };
        let mut provider = NoFrames;
        let mut statuses = Vec::new();
        let before = SPAWN_CALLS.load(Ordering::Relaxed);
        let result = run_export(
            &gpu,
            &compositor,
            &project,
            &config,
            &mut provider,
            None,
            &options,
            &mut |status| statuses.push(status),
        );
        assert!(matches!(result, Err(RenderError::ExportCancelled)));
        assert_eq!(
            SPAWN_CALLS.load(Ordering::Relaxed),
            before,
            "pre-cancelled export must return before spawning ffmpeg"
        );
        assert_eq!(
            statuses.first().map(|status| status.stage),
            Some(ExportStage::Preparing)
        );
    }
}
