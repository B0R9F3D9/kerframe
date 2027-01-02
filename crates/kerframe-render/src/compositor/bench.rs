//! Stage-isolated frame benchmark for `kerframe bench`.

use super::acquire_stage_timer_from;
use super::encode::encode_scene_with;
use super::recycle_stage_timer_to;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use kerframe_core::frames::FrameProvider;
use kerframe_core::{Project, TimeUs};

use crate::error::RenderError;
use crate::pipeline::common::KeepAlive;
use crate::pipeline::output_pass::{
    OutputFormat, OutputPassCache, OutputPassPipelines, OutputRange, PendingReadback,
    check_poll_result,
};
use crate::pipeline::staging::StagingPool;
use crate::scene::{PreparedLayer, PreparedScene, prepare_scene};

use super::{
    BenchFrameTimings, BenchOutputFormat, Compositor, FramePaths, StageTimer, gpu_elapsed,
    validate_dimensions, validate_even_dimensions, validate_output_resources,
    validate_project_canvas,
};

struct BenchTarget {
    width: u32,
    height: u32,
    format: OutputFormat,
}

impl BenchTarget {
    fn resolve(
        device: &wgpu::Device,
        project: &Project,
        width: u32,
        height: u32,
        bench_format: BenchOutputFormat,
    ) -> Result<Self, RenderError> {
        let format = match bench_format {
            BenchOutputFormat::Rgba8 => OutputFormat::Rgba8,
            BenchOutputFormat::Nv12 => OutputFormat::Nv12,
            BenchOutputFormat::P010le => OutputFormat::P010le,
            BenchOutputFormat::Yuv420p => OutputFormat::Yuv420p,
            BenchOutputFormat::Yuv420p10le => OutputFormat::Planar10,
            BenchOutputFormat::Yuv422p10le => OutputFormat::Yuv422p10le,
        };
        match format {
            OutputFormat::Rgba8 => validate_dimensions(width, height)?,
            OutputFormat::Nv12
            | OutputFormat::P010le
            | OutputFormat::Yuv420p
            | OutputFormat::Yuv422p10le
            | OutputFormat::Planar10 => validate_even_dimensions(width, height)?,
        }
        let limits = device.limits();
        validate_project_canvas(project, &limits)?;
        validate_output_resources(device, width, height, format)?;
        Ok(Self {
            width,
            height,
            format,
        })
    }
}

struct SceneStage {
    work_view: wgpu::TextureView,
    upload: Duration,
    upload_copies: u32,
    upload_bytes: u64,
    timer: Option<StageTimer>,
    out_encoder: wgpu::CommandEncoder,
    composite: Duration,
    _keep_scene: KeepAlive,
}

struct OutputStage {
    timer: Option<StageTimer>,
    mapped: Option<mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>>,
    out_sub: wgpu::SubmissionIndex,
    pending: PendingReadback,
    output_started: Instant,
    wait_started: Instant,
    _keep_out: KeepAlive,
}

struct ReadbackOutcome {
    timing_source: &'static str,
    gpu_wait: Duration,
    readback: Duration,
    invalid_gpu_sample: bool,
    composite: Duration,
    output: Duration,
    byte_len: usize,
}

struct BenchCapture<'a> {
    scene: super::encode::SceneResources<'a>,
    timers: &'a std::sync::Mutex<Vec<StageTimer>>,
    output: &'a OutputPassPipelines,
    output_cache: &'a OutputPassCache,
    staging_pool: &'a StagingPool,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    project: &'a Project,
    time_us: TimeUs,
    provider: &'a mut dyn FrameProvider,
    target: BenchTarget,
    gpu_timing: bool,
    data: Vec<u8>,
}

impl<'a> BenchCapture<'a> {
    fn capture(mut self) -> Result<BenchFrameTimings, RenderError> {
        let (layers, decode_time) = self.prepare_scene();
        let scene = self.encode_scene(&layers)?;
        let upload = scene.upload;
        let upload_copies = scene.upload_copies;
        let upload_bytes = scene.upload_bytes;
        let composite_start = scene.composite;
        let output_stage = self.submit_output(scene)?;
        let outcome = self.finish_readback(output_stage, composite_start)?;
        Ok(BenchFrameTimings {
            paths: FramePaths::default(),
            timing_source: outcome.timing_source,
            gpu_wait: outcome.gpu_wait,
            readback: outcome.readback,
            invalid_gpu_sample: outcome.invalid_gpu_sample,
            decode: decode_time,
            upload,
            composite: outcome.composite,
            output: outcome.output,
            byte_len: outcome.byte_len,
            upload_copies,
            readback_copies: 1,
            upload_bytes,
            readback_bytes: outcome.byte_len as u64,
            data: self.data,
        })
    }

    fn prepare_scene(&mut self) -> (Vec<PreparedLayer>, Duration) {
        let PreparedScene {
            layers,
            decode_time,
        } = prepare_scene(
            self.project,
            self.time_us,
            self.provider,
            self.target.width,
            self.target.height,
            self.device.limits().max_texture_dimension_2d,
        );
        (layers, decode_time)
    }

    fn encode_scene(&self, layers: &[PreparedLayer]) -> Result<SceneStage, RenderError> {
        let timer = (self.gpu_timing
            && self
                .device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY))
        .then(|| acquire_stage_timer_from(self.timers, self.device));
        let upload_started = Instant::now();
        let mut keep_scene = KeepAlive::default();
        let mut scene_encoder =
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kerframe-bench-scene"),
                });
        let queries = timer.as_ref().map(|t| &t.queries);
        let (work_view, _work_generation, upload_copies, upload_bytes, _) = encode_scene_with(
            self.scene,
            self.device,
            self.queue,
            layers,
            self.target.width,
            self.target.height,
            &mut scene_encoder,
            queries,
            &mut keep_scene,
        )?;
        let upload = upload_started.elapsed();
        let composite_started = Instant::now();
        let out_encoder = if timer.is_some() {
            scene_encoder
        } else {
            let scene_sub = self.queue.submit(Some(scene_encoder.finish()));
            check_poll_result(self.device.poll(wgpu::PollType::Wait {
                submission_index: Some(scene_sub),
                timeout: Some(Duration::from_secs(30)),
            }))?;
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kerframe-bench-output"),
                })
        };
        let composite = composite_started.elapsed();
        Ok(SceneStage {
            work_view,
            upload,
            upload_copies,
            upload_bytes,
            timer,
            out_encoder,
            composite,
            _keep_scene: keep_scene,
        })
    }

    fn submit_output(&self, scene: SceneStage) -> Result<OutputStage, RenderError> {
        let SceneStage {
            work_view,
            timer,
            mut out_encoder,
            _keep_scene,
            ..
        } = scene;
        let output_started = Instant::now();
        let mut keep_out = KeepAlive::default();
        let mut pending = self.output.encode_output(
            self.device,
            self.queue,
            &mut out_encoder,
            self.output_cache,
            self.staging_pool,
            &work_view,
            self.target.width,
            self.target.height,
            self.target.format,
            OutputRange::Limited,
            timer.as_ref().map(|t| &t.queries),
            &mut keep_out,
        )?;
        let (out_sub, mapped) = if let Some(timer) = &timer {
            out_encoder.resolve_query_set(&timer.queries, 0..4, &timer.resolve, 0);
            out_encoder.copy_buffer_to_buffer(&timer.resolve, 0, &timer.read, 0, 32);
            let submission = self.queue.submit([out_encoder.finish()]);
            let (tx, rx) = mpsc::channel();
            timer
                .read
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |r| {
                    let _ = tx.send(r);
                });
            (submission, Some(rx))
        } else {
            (self.queue.submit(Some(out_encoder.finish())), None)
        };
        pending.arm(out_sub.clone());
        let wait_started = Instant::now();
        Ok(OutputStage {
            timer,
            mapped,
            out_sub,
            pending,
            output_started,
            wait_started,
            _keep_out: keep_out,
        })
    }

    fn finish_readback(
        &mut self,
        stage: OutputStage,
        mut composite: Duration,
    ) -> Result<ReadbackOutcome, RenderError> {
        let OutputStage {
            timer,
            mapped,
            out_sub,
            pending,
            output_started,
            wait_started,
            _keep_out,
        } = stage;
        let (mut output, gpu_wait, readback) =
            pending.finish_with(self.device, self.staging_pool, self.output_cache, |bytes| {
                let mapped_at = Instant::now();
                self.data.clear();
                self.data.extend_from_slice(bytes);
                Ok((
                    mapped_at.duration_since(output_started),
                    mapped_at.duration_since(wait_started),
                    mapped_at.elapsed(),
                ))
            })?;
        let byte_len = self.data.len();

        let mut invalid_gpu_sample = false;
        let timing_source = if let (Some(timer), Some(rx)) = (timer, mapped) {
            let mapped = match rx.try_recv() {
                Ok(result) => result,
                Err(_) => {
                    check_poll_result(self.device.poll(wgpu::PollType::Wait {
                        submission_index: Some(out_sub),
                        timeout: Some(Duration::from_secs(5)),
                    }))?;
                    rx.recv_timeout(Duration::from_secs(5))
                        .map_err(|e| RenderError::Validation(e.to_string()))?
                }
            };
            mapped.map_err(|e| RenderError::Validation(e.to_string()))?;
            let bytes = timer.read.slice(..).get_mapped_range();
            let ticks: &[u64] = bytemuck::cast_slice(&bytes);
            let period = self.queue.get_timestamp_period();
            if let [t0, t1, t2, t3] = *ticks
                && let (Some(c), Some(o)) =
                    (gpu_elapsed(t0, t1, period), gpu_elapsed(t2, t3, period))
            {
                composite = c;
                output = o;
            } else {
                invalid_gpu_sample = true;
            }
            drop(bytes);
            timer.read.unmap();
            recycle_stage_timer_to(self.timers, timer);
            "gpu-timestamps (upload CPU)"
        } else {
            "cpu-wall"
        };
        Ok(ReadbackOutcome {
            timing_source,
            gpu_wait,
            readback,
            invalid_gpu_sample,
            composite,
            output,
            byte_len,
        })
    }
}

impl Compositor {
    /// Renders one frame while separating GPU scene compositing from output conversion + readback
    /// so benchmarks (`kerframe bench`) can report exact per-stage percentiles.
    pub fn benchmark_frame_stages(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
        bench_format: BenchOutputFormat,
        gpu_timing: bool,
        data: Vec<u8>,
    ) -> Result<BenchFrameTimings, RenderError> {
        self.validation.ensure_device(device)?;
        let target = BenchTarget::resolve(device, project, width, height, bench_format)?;
        let scene = self.scene_resources();
        let timers = &self.stage_timers;
        let output = &self.output;
        let output_cache = &self.output_cache;
        let staging_pool = &self.staging_pool;

        self.validation.with_validation_scope(|device| {
            BenchCapture {
                scene,
                timers,
                output,
                output_cache,
                staging_pool,
                device,
                queue,
                project,
                time_us,
                provider,
                target,
                gpu_timing,
                data,
            }
            .capture()
        })
    }
}
