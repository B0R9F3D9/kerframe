//! Native export: decode scene inputs, composite through the in-flight GPU
//! readback ring, then feed the linked FFmpeg codecs and muxer. Optional PCM
//! comes from an adapter owned by the caller, not from a render dependency.
//!
//! ```
//! use kerframe_session::export::{ExportOptions, RawVideoFormat, format_command, plan_export};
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
mod diagnostics;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kerframe_core::export::{
    ExportBottleneck, ExportConfig, ExportPixelFormat, ExportStage, ExportStatus, SmartCutStats,
};
use kerframe_core::frames::{CacheStats, DecodeStats, FrameProvider};
use kerframe_core::{Project, Rational, us_to_sample};
use kerframe_media::{
    AudioEncodeSpec, ChapterSpec, EncodeInputFrame, MediaEncoder, MoovPlacement, VideoEncodeSpec,
};

use kerframe_render::scene::{PreparedScene, prepare_scene};
use kerframe_render::{
    Compositor, FrameTimings, OutputFormat, PendingFrame, RenderDevice, RenderError,
};

use super::audio_source::AudioSampleSource;

pub use self::args::{
    CodecFamily, EncoderFamily, ExportPlan, FFMPEG_PROGRAM, RawVideoFormat, available_encoders,
    build_ffmpeg_args, encoder_family, export_range_us, format_command, native_video_spec,
    parse_encoder_list, plan_export, project_duration_us, resolve_export_config,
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
    /// Total time in the native video/audio codec submission/drain.
    pub encode_total: Duration,
    /// Total time flushing codecs, writing the trailer and finalizing the output file.
    pub finalize_total: Duration,
    /// Total time waiting for or reading PCM from the audio adapter.
    pub audio_total: Duration,
    /// Total host-to-device layer uploads across rendered frames.
    pub upload_copies: u64,
    /// Total device-to-host output readbacks across rendered frames.
    pub readback_copies: u64,
    /// Total host-to-device bytes uploaded across rendered frames.
    pub upload_bytes: u64,
    /// Total device-to-host dense bytes read back across rendered frames.
    pub readback_bytes: u64,
}

/// Per-frame stage samples captured when [`ExportOptions::collect_frame_samples`] is enabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportFrameSample {
    /// Provider decode time.
    pub decode: Duration,
    /// Composite submission, GPU wait and readback wall time.
    pub composite: Duration,
    /// Host copy from the mapped staging buffer.
    pub readback: Duration,
    /// Wait through staging map completion, excluding the host copy.
    pub gpu_wait: Duration,
    /// GPU-only scene composite pass when timestamp queries are enabled.
    pub gpu_composite: Option<Duration>,
    /// GPU-only output pass when timestamp queries are enabled.
    pub gpu_output: Option<Duration>,
    /// Per-frame encoder submission time from the encode worker.
    pub encode: Duration,
    /// Host-to-device layer upload copies for this frame.
    pub upload_copies: u32,
    /// Device-to-host output readback copies for this frame.
    pub readback_copies: u32,
    /// Host-to-device layer upload bytes for this frame.
    pub upload_bytes: u64,
    /// Device-to-host output readback bytes for this frame.
    pub readback_bytes: u64,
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

    /// Average native encode/mux submission time per frame.
    pub fn encode_average(&self) -> Duration {
        average(self.encode_total, self.frames)
    }

    /// Average native encode time per frame including finalize amortized over frames.
    pub fn encode_with_finalize_average(&self) -> Duration {
        average(
            self.encode_total.saturating_add(self.finalize_total),
            self.frames,
        )
    }

    /// Stage with the largest cumulative time (`Composite` maps to [`ExportBottleneck::Gpu`]).
    ///
    /// ```
    /// use std::time::Duration;
    /// use kerframe_core::export::ExportBottleneck;
    /// use kerframe_session::export::ExportTimings;
    ///
    /// let timings = ExportTimings {
    ///     frames: 2,
    ///     decode_total: Duration::from_millis(4),
    ///     composite_total: Duration::from_millis(10),
    ///     encode_total: Duration::from_millis(6),
    ///     finalize_total: Duration::ZERO,
    ///     audio_total: Duration::ZERO,
    ///     upload_copies: 2,
    ///     readback_copies: 2,
    ///     upload_bytes: 0,
    ///     readback_bytes: 0,
    /// };
    /// assert_eq!(timings.bottleneck(), ExportBottleneck::Gpu);
    /// assert_eq!(timings.composite_average(), Duration::from_millis(5));
    /// ```
    pub fn bottleneck(&self) -> ExportBottleneck {
        let encode_total = self.encode_total.saturating_add(self.finalize_total);
        if self.audio_total
            > self
                .decode_total
                .max(self.composite_total)
                .max(encode_total)
        {
            ExportBottleneck::AudioMix
        } else if !self.decode_total.is_zero()
            && self.decode_total >= self.composite_total
            && self.decode_total >= encode_total
        {
            ExportBottleneck::Decode
        } else if self.composite_total >= encode_total {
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
static ENCODER_OPEN_CALLS: AtomicU64 = AtomicU64::new(0);

fn cancellation_requested(options: &ExportOptions) -> bool {
    options
        .cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// Summary returned by a successful [`export_video`] call.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportReport {
    /// Video transfer and compositing paths.
    pub paths: kerframe_render::FramePaths,
    /// Atomically published destination file path.
    pub output_path: String,
    /// Encoder id used (explicit or auto-selected).
    pub encoder: String,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Output frame rate used for native video timestamps.
    pub fps: Rational,
    /// Total number of frames planned for the export.
    pub total_frames: u64,
    /// Number of frames rendered and submitted to the native encoder.
    pub frames_rendered: u64,
    /// Legacy diagnostic command representation; this is never executed.
    pub ffmpeg_args: Vec<String>,
    /// Total wall-clock duration of the export call.
    pub elapsed: Duration,
    /// Aggregated stage timings.
    pub timings: ExportTimings,
    /// Wall-clock deltas between completed frames (first delta starts at export start).
    pub frame_intervals: Vec<Duration>,
    /// Per-frame stage samples when requested by [`ExportOptions::collect_frame_samples`].
    pub frame_samples: Vec<ExportFrameSample>,
    /// Optional decode/cache counters supplied by the owning provider.
    pub source_stats: Option<(CacheStats, DecodeStats)>,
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
    /// Cooperative cancellation. Unpublished output and spool files are dropped.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Collect per-frame decode/composite/readback/encode samples into the report.
    pub collect_frame_samples: bool,
    /// Attach GPU timestamp queries to each submitted frame (requires TIMESTAMP_QUERY).
    pub gpu_timestamps: bool,
}

/// Exports through the linked codecs and muxer, with cooperative status reporting.
/// The presence of `audio` must match `config.include_audio`.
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
    export_with_source(
        Some((&gpu.device, &gpu.queue)),
        Some(compositor),
        project,
        config,
        Some(DecodeInput::Inline(provider)),
        audio,
        options,
        on_status,
    )
}

/// Audio-only export path that needs no GPU device or compositor.
pub fn export_audio_only(
    project: &Project,
    config: &ExportConfig,
    audio: Option<Box<dyn AudioSampleSource>>,
    options: &ExportOptions,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<ExportReport, RenderError> {
    if config.include_video {
        return Err(RenderError::ExportConfig(
            "export_audio_only requires include_video = false".to_owned(),
        ));
    }
    export_with_source(None, None, project, config, None, audio, options, on_status)
}

/// Independent Decode, GPU and Encode/Mux stages. The factory constructs its
/// provider on the decode worker so decoder handles never cross threads.
pub fn export_video_prefetched<P: FrameProvider + 'static>(
    gpu: &RenderDevice,
    compositor: &Compositor,
    project: &Project,
    config: &ExportConfig,
    provider: impl FnOnce() -> P + Send + 'static,
    audio: Option<Box<dyn AudioSampleSource>>,
    options: &ExportOptions,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<ExportReport, RenderError> {
    let source = DecodeInput::Worker(Box::new(move || Box::new(provider())));
    export_with_source(
        Some((&gpu.device, &gpu.queue)),
        Some(compositor),
        project,
        config,
        Some(source),
        audio,
        options,
        on_status,
    )
}

/// Prefetched export using borrowed GPU device/queue and an owned compositor; used by
/// `GpuContext::export_prefetched` for isolated background contexts.
pub fn export_video_prefetched_device<P: FrameProvider + 'static>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    compositor: &Compositor,
    project: &Project,
    config: &ExportConfig,
    provider: impl FnOnce() -> P + Send + 'static,
    audio: Option<Box<dyn AudioSampleSource>>,
    options: &ExportOptions,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<ExportReport, RenderError> {
    let source = DecodeInput::Worker(Box::new(move || Box::new(provider())));
    export_with_source(
        Some((device, queue)),
        Some(compositor),
        project,
        config,
        Some(source),
        audio,
        options,
        on_status,
    )
}

fn attach_smart_cut(status: &mut ExportStatus, enabled: bool, total_frames: u64) {
    status.smart_cut = enabled.then(|| SmartCutStats {
        copied_gops: 0,
        reencoded_gops: 0,
        copied_frames: 0,
        total_frames: if total_frames > 0 {
            total_frames
        } else {
            status.total_frames
        },
        fallback_reason: Some("Smart Cut is scheduled for v1.1".to_owned()),
    });
}

fn export_with_source(
    gpu: Option<(&wgpu::Device, &wgpu::Queue)>,
    compositor: Option<&Compositor>,
    project: &Project,
    config: &ExportConfig,
    source: Option<DecodeInput<'_>>,
    audio: Option<Box<dyn AudioSampleSource>>,
    options: &ExportOptions,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<ExportReport, RenderError> {
    let mut last_status = ExportStatus {
        job_id: options.job_id.clone(),
        ..ExportStatus::default()
    };
    let result = {
        let mut pulse = Instant::now();
        let mut tracked = |mut status: ExportStatus| {
            status.job_id = options.job_id.clone();
            let total_frames = status.total_frames;
            attach_smart_cut(&mut status, config.smart_cut, total_frames);
            if last_status.stage != status.stage {
                tracing::info!(
                    stage = ?status.stage,
                    frames = status.frames_rendered,
                    total = status.total_frames,
                    "export_stage"
                );
            } else if pulse.elapsed() >= Duration::from_secs(5) {
                tracing::debug!(
                    stage = ?status.stage,
                    frames = status.frames_rendered,
                    total = status.total_frames,
                    fps = %format_args!("{:.1}",status.current_fps),
                    "export_progress"
                );
                pulse = Instant::now();
            }
            last_status = status.clone();
            on_status(status);
        };
        run_export(
            gpu,
            compositor,
            project,
            config,
            source,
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
            attach_smart_cut(&mut status, config.smart_cut, report.total_frames);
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
                tracing::error!(%error,"export_failed");
                status.error = Some(error.to_string());
            } else {
                tracing::info!("export_cancelled");
            }
            if status.output_path.is_none() && !config.output_path.is_empty() {
                status.output_path = Some(config.output_path.clone());
            }
            let total_frames = status.total_frames;
            attach_smart_cut(&mut status, config.smart_cut, total_frames);
            on_status(status);
            Err(error)
        }
    }
}

struct PreparedAudio {
    feed: Option<AudioFeed>,
    step: Option<AudioEncodeSpec>,
    pass: Option<u8>,
    normalizing: bool,
}

fn prepare_export_audio(
    config: &ExportConfig,
    audio: Option<Box<dyn AudioSampleSource>>,
    plan: &ExportPlan,
) -> Result<PreparedAudio, RenderError> {
    let feed = audio
        .map(|source| AudioFeed::new(source, plan))
        .transpose()?;
    let normalizing = feed.is_some() && config.target_lufs.is_some();
    let step = feed.as_ref().map(|feed| AudioEncodeSpec {
        codec: config.resolved_audio_codec(),
        bitrate_kbps: config.resolved_audio_bitrate_kbps(),
        sample_rate: feed.rate,
        channels: feed.channels,
        expected_frames: feed.total,
    });
    Ok(PreparedAudio {
        feed,
        step,
        pass: normalizing.then_some(1),
        normalizing,
    })
}

impl PreparedAudio {
    fn start_encoder(
        self,
        config: &ExportConfig,
        video: Option<&VideoEncodeSpec>,
        chapters: Vec<ChapterSpec>,
        options: &ExportOptions,
    ) -> Result<EncodeWorker, RenderError> {
        EncodeWorker::start(
            config,
            video.cloned(),
            self.feed,
            self.step,
            self.normalizing,
            chapters,
            options.clone(),
        )
    }
}

struct ExportVideoInputs<'a, 's> {
    gpu: Option<(&'a wgpu::Device, &'a wgpu::Queue)>,
    source: Option<DecodeInput<'s>>,
}

impl<'s> ExportVideoInputs<'_, 's> {
    fn start(
        self,
        project: &Project,
        config: &ExportConfig,
        plan: &ExportPlan,
        options: &ExportOptions,
    ) -> Result<Option<(VideoEncodeSpec, SceneDecode<'s>)>, RenderError> {
        if !config.include_video {
            return Ok(None);
        }
        let spec = native_video_spec(plan, config)?;
        let gpu = self.gpu.ok_or_else(|| {
            RenderError::ExportConfig("video export requires a GPU device".to_owned())
        })?;
        let source = self.source.ok_or_else(|| {
            RenderError::ExportConfig("video export requires a frame provider".to_owned())
        })?;
        let decode = source.start(
            project,
            plan,
            gpu.0.limits().max_texture_dimension_2d,
            options,
        )?;
        Ok(Some((spec, decode)))
    }
}

fn merge_encode_samples(
    options: &ExportOptions,
    mut frame_samples: Vec<ExportFrameSample>,
    encode_samples: Vec<Duration>,
) -> Vec<ExportFrameSample> {
    if !options.collect_frame_samples {
        return Vec::new();
    }
    if frame_samples.len() != encode_samples.len() {
        tracing::warn!(
            rendered = frame_samples.len(),
            encoded = encode_samples.len(),
            "export_sample_count_mismatch"
        );
    }
    for (sample, encode) in frame_samples.iter_mut().zip(encode_samples) {
        sample.encode = encode;
    }
    frame_samples
}

struct FinalizeProgress<'a> {
    encoder: &'a mut EncodeWorker,
    timings: &'a mut ExportTimings,
    rendered: u64,
    total_frames: u64,
    output_path: &'a str,
    options: &'a ExportOptions,
}

impl FinalizeProgress<'_> {
    fn complete(self, on_status: &mut dyn FnMut(ExportStatus)) -> Result<(), RenderError> {
        let initial = (self.encoder.audio_pass(), self.encoder.waiting_for_audio());
        let initial_bottleneck = if initial.1 {
            ExportBottleneck::AudioMix
        } else {
            self.timings.bottleneck()
        };
        on_status(ExportStatus {
            stage: ExportStage::Finalizing,
            progress: 1.0,
            frames_rendered: self.rendered,
            total_frames: self.total_frames,
            audio_pass: initial.0,
            bottleneck: Some(self.timings.bottleneck()),
            output_path: Some(self.output_path.to_owned()),
            ..ExportStatus::default()
        });
        if cancellation_requested(self.options) {
            return Err(RenderError::ExportCancelled);
        }
        self.encoder.end_input();
        let mut previous_state = (initial.0, initial.1, initial_bottleneck);
        loop {
            if cancellation_requested(self.options) {
                return Err(RenderError::ExportCancelled);
            }
            self.timings.encode_total = self.encoder.encode_elapsed();
            self.timings.audio_total = self.encoder.audio_elapsed();
            let current = (self.encoder.audio_pass(), self.encoder.waiting_for_audio());
            let bottleneck = if current.1 {
                ExportBottleneck::AudioMix
            } else {
                self.timings.bottleneck()
            };
            let current_state = (current.0, current.1, bottleneck);
            if previous_state != current_state {
                previous_state = current_state;
                on_status(ExportStatus {
                    stage: ExportStage::Finalizing,
                    progress: 1.0,
                    frames_rendered: self.rendered,
                    total_frames: self.total_frames,
                    audio_pass: current.0,
                    bottleneck: Some(bottleneck),
                    output_path: Some(self.output_path.to_owned()),
                    ..ExportStatus::default()
                });
            }
            if self.encoder.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(6));
        }
        Ok(())
    }
}

fn validate_export_sources(
    config: &ExportConfig,
    gpu: Option<(&wgpu::Device, &wgpu::Queue)>,
    compositor: Option<&Compositor>,
    source: Option<&DecodeInput<'_>>,
    audio_present: bool,
) -> Result<(), RenderError> {
    if config.include_audio != audio_present {
        return Err(RenderError::AudioUnsupported(
            "include_audio requires a matching PCM source".to_owned(),
        ));
    }
    if config.include_video && (gpu.is_none() || compositor.is_none() || source.is_none()) {
        return Err(RenderError::ExportConfig(
            "video export requires a GPU device, compositor and frame provider".to_owned(),
        ));
    }
    Ok(())
}

fn run_export(
    gpu: Option<(&wgpu::Device, &wgpu::Queue)>,
    compositor: Option<&Compositor>,
    project: &Project,
    config: &ExportConfig,
    source: Option<DecodeInput<'_>>,
    audio: Option<Box<dyn AudioSampleSource>>,
    options: &ExportOptions,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<ExportReport, RenderError> {
    validate_export_sources(config, gpu, compositor, source.as_ref(), audio.is_some())?;
    let plan = plan_export(project, config)?;
    let total_frames = plan.total_frames;
    tracing::info!(encoder=%plan.encoder,width=plan.width,height=plan.height,total_frames,audio=config.include_audio,"export_started");
    let output_path = plan.output_path.clone();
    let started = Instant::now();
    let audio = prepare_export_audio(config, audio, &plan)?;
    on_status(ExportStatus {
        stage: ExportStage::Preparing,
        total_frames,
        audio_pass: audio.pass,
        output_path: Some(output_path.clone()),
        ..ExportStatus::default()
    });
    if cancellation_requested(options) {
        return Err(RenderError::ExportCancelled);
    }
    let video = ExportVideoInputs { gpu, source }.start(project, config, &plan, options)?;
    let chapters = collect_chapters(project, &plan, config.chapters_from_markers);
    #[cfg(test)]
    ENCODER_OPEN_CALLS.fetch_add(1, Ordering::Relaxed);
    let mut encoder = audio.start_encoder(
        config,
        video.as_ref().map(|(spec, _)| spec),
        chapters,
        options,
    )?;
    let mut timings = ExportTimings::default();
    let (source_stats, frame_intervals, mut frame_samples) = if let Some((spec, decode)) = video {
        let gpu = gpu.ok_or_else(|| {
            RenderError::ExportConfig("video export requires a GPU device".to_owned())
        })?;
        let compositor = compositor.ok_or_else(|| {
            RenderError::ExportConfig("video export requires a compositor".to_owned())
        })?;
        render_frames(
            gpu.0,
            gpu.1,
            compositor,
            project,
            &plan,
            &spec,
            decode,
            started,
            &mut encoder,
            &mut timings,
            options,
            on_status,
        )?
    } else {
        (None, Vec::new(), Vec::new())
    };
    let rendered = timings.frames;
    timings.encode_total = encoder.encode_elapsed();
    timings.audio_total = encoder.audio_elapsed();
    FinalizeProgress {
        encoder: &mut encoder,
        timings: &mut timings,
        rendered,
        total_frames,
        output_path: &output_path,
        options,
    }
    .complete(on_status)?;
    let EncodeOutput {
        timings: encoded,
        encode_samples,
    } = encoder.join()?;
    timings.encode_total = encoded.encode_total;
    timings.finalize_total = encoded.finalize_total;
    timings.audio_total = encoded.audio_total;
    let elapsed = started.elapsed();

    diagnostics::completed(
        &plan,
        &timings,
        elapsed,
        &frame_samples,
        &encode_samples,
        source_stats.as_ref(),
    );
    frame_samples = merge_encode_samples(options, frame_samples, encode_samples);

    Ok(ExportReport {
        paths: kerframe_render::FramePaths::default(),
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
        frame_intervals,
        frame_samples,
        source_stats,
    })
}

fn output_format_for(video: &VideoEncodeSpec) -> OutputFormat {
    if video.requires_rgba_input() {
        OutputFormat::Rgba8
    } else {
        match video.pixel_format {
            ExportPixelFormat::Nv12 => OutputFormat::Nv12,
            ExportPixelFormat::P010le => OutputFormat::P010le,
            ExportPixelFormat::Yuv420p => OutputFormat::Yuv420p,
            ExportPixelFormat::Yuv420p10le => OutputFormat::Planar10,
        }
    }
}

struct RenderPipeline<'a, 'b> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    compositor: &'a Compositor,
    project: &'a Project,
    plan: &'a ExportPlan,
    encoder: &'a mut EncodeWorker,
    timings: &'a mut ExportTimings,
    options: &'a ExportOptions,
    on_status: &'a mut dyn FnMut(ExportStatus),
    decode: SceneDecode<'b>,
    total_frames: u64,
    sample_stride: u64,
    project_fps: f64,
    output_format: OutputFormat,
    slots: Vec<EncodeInputFrame>,
    frame_intervals: Vec<Duration>,
    frame_samples: Vec<ExportFrameSample>,
    rate_window: RateWindow,
    last_frame_mark: Instant,
    in_flight: VecDeque<PendingFrame>,
    next_submit: u64,
}

impl RenderPipeline<'_, '_> {
    fn run(
        mut self,
    ) -> Result<(Option<SourceStats>, Vec<Duration>, Vec<ExportFrameSample>), RenderError> {
        while self.timings.frames < self.total_frames {
            if cancellation_requested(self.options) {
                return Err(RenderError::ExportCancelled);
            }
            self.fill_in_flight()?;
            let Some(pending) = self.in_flight.pop_front() else {
                break;
            };
            self.complete_frame(pending)?;
        }
        let decode = self.decode;
        let stats = decode.finish()?;
        Ok((stats, self.frame_intervals, self.frame_samples))
    }

    fn fill_in_flight(&mut self) -> Result<(), RenderError> {
        while self.next_submit < self.total_frames && self.in_flight.len() < EXPORT_PIPELINE_DEPTH {
            if cancellation_requested(self.options) {
                return Err(RenderError::ExportCancelled);
            }
            let pending = match &mut self.decode {
                SceneDecode::Inline(provider) => self.compositor.submit_output_timed_export(
                    self.device,
                    self.queue,
                    self.project,
                    frame_time(self.plan, self.next_submit),
                    *provider,
                    self.plan.width,
                    self.plan.height,
                    self.output_format,
                    self.options.gpu_timestamps,
                )?,
                SceneDecode::Worker(worker) => {
                    let scene = worker.next(self.next_submit).map_err(|error| {
                        if cancellation_requested(self.options) {
                            RenderError::ExportCancelled
                        } else {
                            error
                        }
                    })?;
                    self.compositor.submit_prepared_timed_export(
                        self.device,
                        self.queue,
                        self.project,
                        scene,
                        self.plan.width,
                        self.plan.height,
                        self.output_format,
                        self.options.gpu_timestamps,
                    )?
                }
            };
            self.in_flight.push_back(pending);
            self.next_submit += 1;
        }
        Ok(())
    }

    fn complete_frame(&mut self, pending: PendingFrame) -> Result<(), RenderError> {
        let mut slot = match self.slots.pop() {
            Some(slot) => slot,
            None => self.encoder.acquire_recycled()?,
        };
        let ((), stage) = self
            .compositor
            .finish_pending_with(self.device, pending, |bytes| {
                slot.copy_from(bytes)
                    .map_err(|error| RenderError::NativeEncode(error.to_string()))
            })?;
        self.encoder.submit(slot)?;
        self.accumulate(&stage);
        self.timings.encode_total = self.encoder.encode_elapsed();
        self.timings.audio_total = self.encoder.audio_elapsed();
        self.timings.frames += 1;
        let audio_pass = self.encoder.audio_pass();
        let now = Instant::now();
        let delta = now.saturating_duration_since(self.last_frame_mark);
        self.frame_intervals.push(delta);
        self.rate_window.record(delta);
        self.last_frame_mark = now;
        let sample = self.rate_window.sample(
            self.total_frames.saturating_sub(self.timings.frames),
            self.project_fps,
        );
        (self.on_status)(ExportStatus {
            stage: ExportStage::Rendering,
            progress: (self.timings.frames as f32 / self.total_frames as f32).clamp(0.0, 1.0),
            current_fps: sample.current_fps as f32,
            speed: sample.speed as f32,
            eta_us: sample.eta_us,
            bottleneck: Some(self.timings.bottleneck()),
            frames_rendered: self.timings.frames,
            total_frames: self.total_frames,
            audio_pass,
            output_path: Some(self.plan.output_path.clone()),
            ..ExportStatus::default()
        });
        Ok(())
    }

    fn accumulate(&mut self, stage: &FrameTimings) {
        self.timings.decode_total = self.timings.decode_total.saturating_add(stage.decode);
        self.timings.composite_total = self.timings.composite_total.saturating_add(stage.composite);
        self.timings.upload_copies = self
            .timings
            .upload_copies
            .saturating_add(u64::from(stage.upload_copies));
        self.timings.readback_copies = self
            .timings
            .readback_copies
            .saturating_add(u64::from(stage.readback_copies));
        self.timings.upload_bytes = self.timings.upload_bytes.saturating_add(stage.upload_bytes);
        self.timings.readback_bytes = self
            .timings
            .readback_bytes
            .saturating_add(stage.readback_bytes);
        if self.timings.frames.is_multiple_of(self.sample_stride) {
            self.frame_samples.push(ExportFrameSample {
                decode: stage.decode,
                composite: stage.composite,
                readback: stage.readback,
                gpu_wait: stage.gpu_wait,
                gpu_composite: stage.gpu_composite,
                gpu_output: stage.gpu_output,
                encode: Duration::ZERO,
                upload_copies: stage.upload_copies,
                readback_copies: stage.readback_copies,
                upload_bytes: stage.upload_bytes,
                readback_bytes: stage.readback_bytes,
            });
        }
    }
}

fn render_frames(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    compositor: &Compositor,
    project: &Project,
    plan: &ExportPlan,
    video: &VideoEncodeSpec,
    decode: SceneDecode<'_>,
    started: Instant,
    encoder: &mut EncodeWorker,
    timings: &mut ExportTimings,
    options: &ExportOptions,
    on_status: &mut dyn FnMut(ExportStatus),
) -> Result<(Option<SourceStats>, Vec<Duration>, Vec<ExportFrameSample>), RenderError> {
    let total_frames = plan.total_frames;
    let sample_stride = diagnostics::stride(total_frames, options.collect_frame_samples);
    let frame_samples = if options.collect_frame_samples {
        Vec::with_capacity(usize::try_from(total_frames).unwrap_or(0))
    } else {
        Vec::new()
    };
    let slots = (0..EXPORT_PIPELINE_DEPTH)
        .map(|_| EncodeInputFrame::new(video))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
    let pipeline = RenderPipeline {
        device,
        queue,
        compositor,
        project,
        plan,
        encoder,
        timings,
        options,
        on_status,
        decode,
        total_frames,
        sample_stride,
        project_fps: plan.fps.as_f64(),
        output_format: output_format_for(video),
        slots,
        frame_intervals: Vec::with_capacity(usize::try_from(total_frames).unwrap_or(0)),
        frame_samples,
        rate_window: RateWindow::default(),
        last_frame_mark: started,
        in_flight: VecDeque::new(),
        next_submit: 0,
    };
    pipeline.run()
}
type ProviderFactory = Box<dyn FnOnce() -> Box<dyn FrameProvider> + Send>;
type SourceStats = (CacheStats, DecodeStats);

enum DecodeInput<'a> {
    Inline(&'a mut dyn FrameProvider),
    Worker(ProviderFactory),
}

enum SceneDecode<'a> {
    Inline(&'a mut dyn FrameProvider),
    Worker(DecodeWorker),
}

impl<'a> DecodeInput<'a> {
    fn start(
        self,
        project: &Project,
        plan: &ExportPlan,
        texture_limit: u32,
        options: &ExportOptions,
    ) -> Result<SceneDecode<'a>, RenderError> {
        Ok(match self {
            Self::Inline(provider) => SceneDecode::Inline(provider),
            Self::Worker(factory) => {
                let (send, receive) = mpsc::sync_channel(EXPORT_PIPELINE_DEPTH);
                let project = project.clone();
                let plan = plan.clone();
                let options = options.clone();
                let task = std::thread::Builder::new()
                    .name("kerframe-export-decode".to_owned())
                    .spawn(move || {
                        let mut provider = factory();
                        for seq in 0..plan.total_frames {
                            if cancellation_requested(&options) {
                                break;
                            }
                            let scene = prepare_scene(
                                &project,
                                frame_time(&plan, seq),
                                provider.as_mut(),
                                plan.width,
                                plan.height,
                                texture_limit,
                            );
                            if send.send((seq, scene)).is_err() {
                                break;
                            }
                        }
                        provider.export_stats()
                    })?;
                SceneDecode::Worker(DecodeWorker {
                    receive: Some(receive),
                    task: Some(task),
                })
            }
        })
    }
}

impl SceneDecode<'_> {
    fn finish(self) -> Result<Option<SourceStats>, RenderError> {
        match self {
            Self::Inline(provider) => Ok(provider.export_stats()),
            Self::Worker(mut worker) => worker.join(),
        }
    }
}

struct DecodeWorker {
    receive: Option<Receiver<(u64, PreparedScene)>>,
    task: Option<JoinHandle<Option<SourceStats>>>,
}

impl DecodeWorker {
    fn next(&self, index: u64) -> Result<PreparedScene, RenderError> {
        let (seq, scene) = self
            .receive
            .as_ref()
            .and_then(|queue| queue.recv().ok())
            .ok_or_else(|| RenderError::InvalidFrame("decode worker stopped".to_owned()))?;
        if seq != index {
            return Err(RenderError::InvalidFrame(
                "decode worker returned an out-of-order frame".to_owned(),
            ));
        }
        Ok(scene)
    }

    fn join(&mut self) -> Result<Option<SourceStats>, RenderError> {
        self.receive = None;
        self.task
            .take()
            .map(JoinHandle::join)
            .transpose()
            .map(Option::flatten)
            .map_err(|_| RenderError::InvalidFrame("decode worker stopped unexpectedly".to_owned()))
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

fn frame_time(plan: &ExportPlan, seq: u64) -> kerframe_core::TimeUs {
    plan.start_us.saturating_add(
        plan.fps
            .frame_to_us_round(i64::try_from(seq).unwrap_or(i64::MAX)),
    )
}

fn collect_chapters(project: &Project, plan: &ExportPlan, enabled: bool) -> Vec<ChapterSpec> {
    if !enabled || plan.duration_us <= 0 {
        return Vec::new();
    }
    let end_us = plan.start_us.saturating_add(plan.duration_us);
    let mut markers: Vec<(i64, &str)> = project
        .timeline
        .markers
        .iter()
        .filter(|marker| marker.time_us >= plan.start_us && marker.time_us < end_us)
        .map(|marker| (marker.time_us, marker.name.as_str()))
        .collect();
    markers.sort_by_key(|(time, _)| *time);
    let mut chapters = Vec::with_capacity(markers.len());
    for (index, (time_us, title)) in markers.iter().enumerate() {
        let start_us = time_us.saturating_sub(plan.start_us);
        let next = markers
            .iter()
            .skip(index + 1)
            .find(|(next_time, _)| *next_time > *time_us)
            .map_or(plan.duration_us, |(next_time, _)| {
                next_time.saturating_sub(plan.start_us)
            });
        render_chapter_push(&mut chapters, title, start_us, next);
    }
    chapters
}

fn render_chapter_push(chapters: &mut Vec<ChapterSpec>, title: &str, start_us: i64, end_us: i64) {
    if end_us > start_us {
        chapters.push(ChapterSpec {
            title: title.to_owned(),
            start_us,
            end_us,
        });
    }
}

#[derive(Default)]
struct EncodeProgress {
    stop: AtomicBool,
    audio_pass: AtomicU8,
    waiting: AtomicBool,
    encode_ns: AtomicU64,
    audio_ns: AtomicU64,
}

impl EncodeProgress {
    fn encode_elapsed(&self) -> Duration {
        Duration::from_nanos(self.encode_ns.load(Ordering::Relaxed))
    }

    fn audio_elapsed(&self) -> Duration {
        Duration::from_nanos(self.audio_ns.load(Ordering::Relaxed))
    }
}

fn add_progress_ns(counter: &AtomicU64, elapsed: Duration) {
    let ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        let next = current.saturating_add(ns);
        match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => current = actual,
        }
    }
}

struct EncodeOutput {
    timings: ExportTimings,
    encode_samples: Vec<Duration>,
}

struct EncodeWorker {
    input: Option<SyncSender<EncodeInputFrame>>,
    recycled: Receiver<EncodeInputFrame>,
    progress: Arc<EncodeProgress>,
    task: Option<JoinHandle<Result<EncodeOutput, RenderError>>>,
}

impl EncodeWorker {
    fn start(
        config: &ExportConfig,
        video: Option<VideoEncodeSpec>,
        audio: Option<AudioFeed>,
        audio_spec: Option<AudioEncodeSpec>,
        normalize: bool,
        chapters: Vec<ChapterSpec>,
        options: ExportOptions,
    ) -> Result<Self, RenderError> {
        let path = Path::new(&config.output_path).to_owned();
        let moov = if config.progressive_download {
            MoovPlacement::Front
        } else {
            MoovPlacement::End
        };
        let (input, frames) = mpsc::sync_channel(EXPORT_PIPELINE_DEPTH);
        let (reuse, recycled) = mpsc::sync_channel(EXPORT_PIPELINE_DEPTH);
        let (started, opened) = mpsc::sync_channel(0);
        let progress = Arc::new(EncodeProgress::default());
        if normalize {
            progress.audio_pass.store(1, Ordering::Relaxed);
        }
        let has_audio = audio.is_some();
        let state = Arc::clone(&progress);
        let task = std::thread::Builder::new()
            .name("kerframe-export-encode".to_owned())
            .spawn(move || {
                // The thread that owns the codecs also opens them, receives every
                // packet, interleaves audio and finalizes. Only owned AVFrame slots cross.
                let mut encoder = MediaEncoder::create_with_streams_and_chapters(
                    &path,
                    video.as_ref(),
                    audio_spec,
                    moov,
                    &chapters,
                )
                .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
                if has_audio && video.is_some() {
                    encoder.defer_video_packets();
                }
                started.send(()).map_err(|_| RenderError::ExportCancelled)?;
                encode_loop(
                    encoder, &frames, &reuse, audio, video, normalize, &options, &state,
                )
            })?;
        let mut worker = Self {
            input: Some(input),
            recycled,
            progress,
            task: Some(task),
        };
        if opened.recv().is_err() {
            return worker.join().and_then(|_| Err(worker_disappeared()));
        }
        Ok(worker)
    }

    fn acquire_recycled(&mut self) -> Result<EncodeInputFrame, RenderError> {
        match self.recycled.recv() {
            Ok(slot) => Ok(slot),
            Err(_) => self.join().and_then(|_| Err(worker_disappeared())),
        }
    }

    fn submit(&mut self, slot: EncodeInputFrame) -> Result<(), RenderError> {
        if self
            .input
            .as_ref()
            .is_some_and(|input| input.send(slot).is_ok())
        {
            Ok(())
        } else {
            self.join().and_then(|_| Err(worker_disappeared()))
        }
    }

    fn audio_pass(&self) -> Option<u8> {
        match self.progress.audio_pass.load(Ordering::Acquire) {
            0 => None,
            stage => Some(stage),
        }
    }

    fn waiting_for_audio(&self) -> bool {
        self.progress.waiting.load(Ordering::Acquire)
    }

    fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn encode_elapsed(&self) -> Duration {
        self.progress.encode_elapsed()
    }

    fn audio_elapsed(&self) -> Duration {
        self.progress.audio_elapsed()
    }

    fn end_input(&mut self) {
        self.input = None;
    }

    fn join(&mut self) -> Result<EncodeOutput, RenderError> {
        self.end_input();
        self.task
            .take()
            .ok_or_else(worker_disappeared)?
            .join()
            .map_err(|_| worker_disappeared())?
    }
}

impl Drop for EncodeWorker {
    fn drop(&mut self) {
        self.progress.stop.store(true, Ordering::Release);
        self.end_input();
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

fn worker_disappeared() -> RenderError {
    RenderError::NativeEncode("native encode worker stopped unexpectedly".to_owned())
}

fn cancel_encode(options: &ExportOptions, stop: &AtomicBool) -> bool {
    stop.load(Ordering::Acquire) || cancellation_requested(options)
}

struct VideoEncodeRun<'a> {
    encoder: MediaEncoder,
    frames: &'a Receiver<EncodeInputFrame>,
    reused: &'a SyncSender<EncodeInputFrame>,
    audio: Option<AudioFeed>,
    video: Option<VideoEncodeSpec>,
    normalize: bool,
    options: &'a ExportOptions,
    state: &'a EncodeProgress,
    timings: ExportTimings,
    encode_samples: Vec<Duration>,
    sample_stride: u64,
    audio_started: bool,
    deferred_flushed: bool,
}

impl VideoEncodeRun<'_> {
    fn run(mut self) -> Result<EncodeOutput, RenderError> {
        while self.video.is_some() {
            let Ok(frame) = self.frames.recv() else {
                break;
            };
            self.encode_frame(frame)?;
        }
        if cancel_encode(self.options, &self.state.stop) {
            return Err(RenderError::ExportCancelled);
        }
        if self
            .video
            .as_ref()
            .is_some_and(|spec| self.timings.frames != spec.expected_frames)
        {
            return Err(worker_disappeared());
        }
        self.drain_audio()?;
        if cancel_encode(self.options, &self.state.stop) {
            return Err(RenderError::ExportCancelled);
        }
        tracing::debug!("mux_finalize");
        let finalize_started = Instant::now();
        self.encoder
            .finish()
            .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
        self.timings.finalize_total = self
            .timings
            .finalize_total
            .saturating_add(finalize_started.elapsed());
        Ok(EncodeOutput {
            timings: self.timings,
            encode_samples: self.encode_samples,
        })
    }

    fn encode_frame(&mut self, mut frame: EncodeInputFrame) -> Result<(), RenderError> {
        if cancel_encode(self.options, &self.state.stop) {
            return Err(RenderError::ExportCancelled);
        }
        let begin = Instant::now();
        self.encoder
            .write_prepared_video(&mut frame)
            .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
        let encode_elapsed = begin.elapsed();
        self.timings.encode_total += encode_elapsed;
        add_progress_ns(&self.state.encode_ns, encode_elapsed);
        if self.timings.frames.is_multiple_of(self.sample_stride) {
            self.encode_samples.push(encode_elapsed);
        }
        self.timings.frames += 1;
        self.reused
            .send(frame)
            .map_err(|_| RenderError::ExportCancelled)?;
        self.feed_audio_for_frame()
    }

    fn feed_audio_for_frame(&mut self) -> Result<(), RenderError> {
        let Some(video) = self.video.as_ref() else {
            return Ok(());
        };
        let fps = video.fps;
        let Some(feed) = self.audio.as_mut() else {
            return Ok(());
        };
        if !self.audio_started && feed.is_ready()? {
            self.audio_started = true;
            if self.normalize {
                self.state.audio_pass.store(2, Ordering::Release);
            }
            self.encoder
                .begin_muxing_audio()
                .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
        }
        if self.audio_started {
            let time =
                fps.frame_to_us_round(i64::try_from(self.timings.frames).unwrap_or(i64::MAX));
            let goal = u64::try_from(us_to_sample(time, feed.rate))
                .unwrap_or(u64::MAX)
                .min(feed.total);
            feed.feed_until(
                &mut self.encoder,
                goal,
                false,
                self.options,
                &self.state.stop,
                &mut self.timings,
                self.state,
            )?;
            if !self.deferred_flushed {
                self.encoder
                    .finish_deferred_video()
                    .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
                self.deferred_flushed = true;
            }
        }
        Ok(())
    }

    fn drain_audio(&mut self) -> Result<(), RenderError> {
        let Some(feed) = self.audio.as_mut() else {
            return Ok(());
        };
        if !self.audio_started {
            let began = Instant::now();
            while !feed.is_ready()? {
                if cancel_encode(self.options, &self.state.stop) {
                    return Err(RenderError::ExportCancelled);
                }
                self.state.waiting.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(3));
            }
            self.state.waiting.store(false, Ordering::Release);
            let waited = began.elapsed();
            self.timings.audio_total += waited;
            add_progress_ns(&self.state.audio_ns, waited);
            if self.normalize {
                self.state.audio_pass.store(2, Ordering::Release);
            }
            self.encoder
                .begin_muxing_audio()
                .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
        }
        feed.feed_until(
            &mut self.encoder,
            feed.total,
            true,
            self.options,
            &self.state.stop,
            &mut self.timings,
            self.state,
        )?;
        if !self.deferred_flushed {
            self.encoder
                .finish_deferred_video()
                .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
        }
        Ok(())
    }
}

fn encode_loop(
    encoder: MediaEncoder,
    frames: &Receiver<EncodeInputFrame>,
    reused: &SyncSender<EncodeInputFrame>,
    audio: Option<AudioFeed>,
    video: Option<VideoEncodeSpec>,
    normalize: bool,
    options: &ExportOptions,
    state: &EncodeProgress,
) -> Result<EncodeOutput, RenderError> {
    let sample_stride = diagnostics::stride(
        video.as_ref().map_or(0, |v| v.expected_frames),
        options.collect_frame_samples,
    );
    let encode_samples = if options.collect_frame_samples {
        Vec::with_capacity(
            video
                .as_ref()
                .and_then(|spec| usize::try_from(spec.expected_frames).ok())
                .unwrap_or(0),
        )
    } else {
        Vec::new()
    };
    VideoEncodeRun {
        encoder,
        frames,
        reused,
        audio,
        video,
        normalize,
        options,
        state,
        timings: ExportTimings::default(),
        encode_samples,
        sample_stride,
        audio_started: false,
        deferred_flushed: false,
    }
    .run()
}
struct AudioFeed {
    source: Box<dyn AudioSampleSource>,
    rate: u32,
    channels: u16,
    next: u64,
    total: u64,
}

impl AudioFeed {
    fn new(source: Box<dyn AudioSampleSource>, plan: &ExportPlan) -> Result<Self, RenderError> {
        let rate = source.sample_rate();
        let channels = source.channels();
        if !(8_000..=192_000).contains(&rate) || !(1..=2).contains(&channels) {
            return Err(RenderError::AudioUnsupported(
                "PCM must have a supported sample rate and be mono or stereo".to_owned(),
            ));
        }
        let start = us_to_sample(plan.start_us, rate);
        let end = us_to_sample(plan.start_us.saturating_add(plan.duration_us), rate);
        let total = u64::try_from(end - start).unwrap_or(0);
        Ok(Self {
            source,
            rate,
            channels,
            next: 0,
            total,
        })
    }

    fn is_ready(&mut self) -> Result<bool, RenderError> {
        self.source.is_ready()
    }

    fn feed_until(
        &mut self,
        encoder: &mut MediaEncoder,
        goal: u64,
        final_block: bool,
        options: &ExportOptions,
        stop: &AtomicBool,
        timings: &mut ExportTimings,
        state: &EncodeProgress,
    ) -> Result<(), RenderError> {
        let block = encoder.audio_block_frames().ok_or_else(|| {
            RenderError::AudioUnsupported("output encoder has no audio stream".to_owned())
        })?;
        loop {
            let remaining = goal.saturating_sub(self.next);
            if remaining == 0 || (!final_block && remaining < block as u64) {
                break;
            }
            if cancel_encode(options, stop) {
                return Err(RenderError::ExportCancelled);
            }
            let count = usize::try_from(remaining.min(block as u64)).unwrap_or(block);
            let started = Instant::now();
            let data = self.source.next_samples(count)?;
            let audio_elapsed = started.elapsed();
            timings.audio_total += audio_elapsed;
            add_progress_ns(&state.audio_ns, audio_elapsed);
            if data.len() != count * usize::from(self.channels) {
                return Err(RenderError::AudioUnsupported(
                    "source returned an incorrect PCM block length".to_owned(),
                ));
            }
            let started = Instant::now();
            encoder
                .write_audio(&data)
                .map_err(|error| RenderError::NativeEncode(error.to_string()))?;
            let encode_elapsed = started.elapsed();
            timings.encode_total += encode_elapsed;
            add_progress_ns(&state.encode_ns, encode_elapsed);
            self.next += count as u64;
        }
        Ok(())
    }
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
            finalize_total: Duration::ZERO,
            audio_total: Duration::ZERO,
            upload_copies: 0,
            readback_copies: 0,
            upload_bytes: 0,
            readback_bytes: 0,
        };
        assert_eq!(encode_bound.bottleneck(), ExportBottleneck::Encode);
        assert_eq!(encode_bound.encode_average(), Duration::from_millis(5));

        let decode_bound = ExportTimings {
            frames: 1,
            decode_total: Duration::from_millis(9),
            composite_total: Duration::from_millis(4),
            encode_total: Duration::from_millis(2),
            finalize_total: Duration::ZERO,
            audio_total: Duration::ZERO,
            upload_copies: 0,
            readback_copies: 0,
            upload_bytes: 0,
            readback_bytes: 0,
        };
        assert_eq!(decode_bound.bottleneck(), ExportBottleneck::Decode);
    }

    #[test]
    fn atomic_encode_and_audio_progress_feed_live_bottleneck() {
        let progress = EncodeProgress::default();
        add_progress_ns(&progress.encode_ns, Duration::from_millis(25));
        add_progress_ns(&progress.encode_ns, Duration::from_millis(15));
        add_progress_ns(&progress.audio_ns, Duration::from_millis(5));
        assert_eq!(progress.encode_elapsed(), Duration::from_millis(40));
        assert_eq!(progress.audio_elapsed(), Duration::from_millis(5));
        let timings = ExportTimings {
            frames: 2,
            decode_total: Duration::from_millis(8),
            composite_total: Duration::from_millis(12),
            encode_total: progress.encode_elapsed(),
            finalize_total: Duration::ZERO,
            audio_total: progress.audio_elapsed(),
            upload_copies: 0,
            readback_copies: 0,
            upload_bytes: 0,
            readback_bytes: 0,
        };
        assert_eq!(timings.bottleneck(), ExportBottleneck::Encode);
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
    fn pre_cancelled_export_never_opens_native_encoder() {
        struct NoFrames;
        impl FrameProvider for NoFrames {
            fn frames(
                &mut self,
                _request: &kerframe_media::FrameRequest<'_>,
            ) -> Result<kerframe_core::frames::FrameSet, kerframe_core::frames::FrameError>
            {
                Err(kerframe_core::frames::FrameError::Decode(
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
            encoder_id: kerframe_core::export::EncoderSelection::Specific("libx264".to_owned()),
            ..ExportConfig::default()
        };
        let options = ExportOptions {
            job_id: "pre-cancel".to_owned(),
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..ExportOptions::default()
        };
        let mut provider = NoFrames;
        let mut statuses = Vec::new();
        let before = ENCODER_OPEN_CALLS.load(Ordering::Relaxed);
        let result = run_export(
            Some((&gpu.device, &gpu.queue)),
            Some(&compositor),
            &project,
            &config,
            Some(DecodeInput::Inline(&mut provider)),
            None,
            &options,
            &mut |status| statuses.push(status),
        );
        assert!(matches!(result, Err(RenderError::ExportCancelled)));
        assert_eq!(
            ENCODER_OPEN_CALLS.load(Ordering::Relaxed),
            before,
            "pre-cancelled export must return before spawning ffmpeg"
        );
        assert_eq!(
            statuses.first().map(|status| status.stage),
            Some(ExportStage::Preparing)
        );
    }
}
