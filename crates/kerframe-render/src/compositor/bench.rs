//! Stage-isolated frame benchmark for `kerframe bench`.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use kerframe_core::{Project, TimeUs};
use kerframe_media::FrameProvider;

use crate::error::RenderError;
use crate::pipeline::common::KeepAlive;
use crate::pipeline::output_pass::{OutputFormat, OutputRange, check_poll_result};
use crate::scene::{PreparedScene, prepare_scene};

use super::{
    BenchFrameTimings, BenchOutputFormat, Compositor, FramePaths, gpu_elapsed, validate_dimensions,
    validate_even_dimensions, validate_output_resources, validate_project_canvas,
};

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
        mut data: Vec<u8>,
    ) -> Result<BenchFrameTimings, RenderError> {
        self.validation.ensure_device(device)?;
        let format = match bench_format {
            BenchOutputFormat::Rgba8 => OutputFormat::Rgba8,
            BenchOutputFormat::Nv12 => OutputFormat::Nv12,
            BenchOutputFormat::P010le => OutputFormat::P010le,
            BenchOutputFormat::Yuv420p => OutputFormat::Yuv420p,
            BenchOutputFormat::Yuv420p10le => OutputFormat::Planar10,
        };
        match format {
            OutputFormat::Rgba8 => validate_dimensions(width, height)?,
            OutputFormat::Nv12
            | OutputFormat::P010le
            | OutputFormat::Yuv420p
            | OutputFormat::Planar10 => validate_even_dimensions(width, height)?,
        }
        let limits = device.limits();
        validate_project_canvas(project, &limits)?;
        validate_output_resources(device, width, height, format)?;

        self.validation.with_validation_scope(|device| {
            let PreparedScene {
                layers,
                decode_time,
            } = prepare_scene(
                project,
                time_us,
                provider,
                width,
                height,
                limits.max_texture_dimension_2d,
            );

            let timer = (gpu_timing && device.features().contains(wgpu::Features::TIMESTAMP_QUERY))
                .then(|| self.acquire_stage_timer(device));
            let upload_started = Instant::now();
            let mut keep_scene = KeepAlive::default();
            let mut scene_encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kerframe-bench-scene"),
                });
            let queries = timer.as_ref().map(|t| &t.queries);
            let (work_view, _work_generation, upload_copies, upload_bytes, _) = self.encode_scene(
                device,
                queue,
                &layers,
                width,
                height,
                &mut scene_encoder,
                queries,
                &mut keep_scene,
            )?;
            let upload = upload_started.elapsed();
            let composite_started = Instant::now();
            let mut out_encoder = if timer.is_some() {
                scene_encoder
            } else {
                let scene_sub = queue.submit(Some(scene_encoder.finish()));
                check_poll_result(device.poll(wgpu::PollType::Wait {
                    submission_index: Some(scene_sub),
                    timeout: Some(Duration::from_secs(30)),
                }))?;
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kerframe-bench-output"),
                })
            };
            let mut composite = composite_started.elapsed();
            let output_started = Instant::now();
            let mut keep_out = KeepAlive::default();
            let mut pending = self.output.encode_output(
                device,
                queue,
                &mut out_encoder,
                &self.output_cache,
                &self.staging_pool,
                &work_view,
                width,
                height,
                format,
                OutputRange::Limited,
                queries,
                &mut keep_out,
            )?;
            let (out_sub, mapped) = if let Some(timer) = &timer {
                out_encoder.resolve_query_set(&timer.queries, 0..4, &timer.resolve, 0);
                out_encoder.copy_buffer_to_buffer(&timer.resolve, 0, &timer.read, 0, 32);
                let submission = queue.submit([out_encoder.finish()]);
                let (tx, rx) = mpsc::channel();
                timer
                    .read
                    .slice(..)
                    .map_async(wgpu::MapMode::Read, move |r| {
                        let _ = tx.send(r);
                    });
                (submission, Some(rx))
            } else {
                (queue.submit(Some(out_encoder.finish())), None)
            };
            pending.arm(out_sub.clone());
            let wait_started = Instant::now();
            let (mut output, gpu_wait, readback) =
                pending.finish_with(device, &self.staging_pool, &self.output_cache, |bytes| {
                    let mapped_at = Instant::now();
                    data.clear();
                    data.extend_from_slice(bytes);
                    Ok((
                        mapped_at.duration_since(output_started),
                        mapped_at.duration_since(wait_started),
                        mapped_at.elapsed(),
                    ))
                })?;
            let byte_len = data.len();

            let mut invalid_gpu_sample = false;
            let timing_source = if let (Some(timer), Some(rx)) = (timer, mapped) {
                let mapped = match rx.try_recv() {
                    Ok(result) => result,
                    Err(_) => {
                        check_poll_result(device.poll(wgpu::PollType::Wait {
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
                let period = queue.get_timestamp_period();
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
                self.recycle_stage_timer(timer);
                "gpu-timestamps (upload CPU)"
            } else {
                "cpu-wall"
            };
            Ok(BenchFrameTimings {
                paths: FramePaths::default(),
                timing_source,
                gpu_wait,
                readback,
                invalid_gpu_sample,
                decode: decode_time,
                upload,
                composite,
                output,
                byte_len,
                upload_copies,
                readback_copies: 1,
                upload_bytes,
                readback_bytes: byte_len as u64,
                data,
            })
        })
    }
}
