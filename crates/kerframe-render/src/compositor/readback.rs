//! Pending frame readback completion and conversion into public frame containers.

use std::time::{Duration, Instant};

use crate::error::RenderError;
use crate::frames::{Nv12Frame, P010Frame, RgbaFrame, Yuv420p10Frame, Yuv420pFrame};
use crate::pipeline::output_pass::{
    OutputFormat, check_poll_result, unpack_p010le, unpack_planar10_le,
};

use super::{Compositor, FinishedOutput, FrameTimings, PendingFrame, gpu_elapsed, pixel_count};

impl Compositor {
    /// Completes a pending frame readback and passes the dense rawvideo bytes straight to `read`
    /// while the staging buffer stays mapped, avoiding a duplicate host allocation.
    pub fn finish_pending_with<R, F>(
        &self,
        device: &wgpu::Device,
        frame: PendingFrame,
        read: F,
    ) -> Result<(R, FrameTimings), RenderError>
    where
        F: FnOnce(&[u8]) -> Result<R, RenderError>,
    {
        self.validation.ensure_device(device)?;
        let PendingFrame {
            pending,
            width,
            height,
            format,
            mut timings,
            gpu_timer,
        } = frame;
        let expected = usize::try_from(format.byte_len(width, height)?).map_err(|_| {
            RenderError::InvalidConfig("output frame byte length exceeds usize".to_owned())
        })?;
        let mut host_copy = Duration::ZERO;
        let readback_started = Instant::now();
        let value =
            pending.finish_with(device, &self.staging_pool, &self.output_cache, |bytes| {
                if bytes.len() != expected {
                    return Err(RenderError::Readback(format!(
                        "dense output readback returned {} bytes, expected {expected}",
                        bytes.len()
                    )));
                }
                let copy_started = Instant::now();
                let result = read(bytes);
                host_copy = copy_started.elapsed();
                result
            })?;
        let wait_total = readback_started.elapsed();
        timings.composite = timings.composite.saturating_add(wait_total);
        timings.readback_copies = timings.readback_copies.saturating_add(1);
        timings.readback_bytes = timings.readback_bytes.saturating_add(expected as u64);
        timings.readback = host_copy;
        timings.gpu_wait = wait_total.saturating_sub(host_copy);
        if let Some(state) = gpu_timer {
            let mapped = match state.rx.try_recv() {
                Ok(result) => result,
                Err(_) => {
                    let _ = device.poll(wgpu::PollType::Poll);
                    match state.rx.try_recv() {
                        Ok(result) => result,
                        Err(_) => {
                            check_poll_result(device.poll(wgpu::PollType::Wait {
                                submission_index: Some(state.submission),
                                timeout: Some(Duration::from_secs(5)),
                            }))?;
                            state
                                .rx
                                .recv_timeout(Duration::from_secs(5))
                                .map_err(|error| RenderError::Validation(error.to_string()))?
                        }
                    }
                }
            };
            mapped.map_err(|error| RenderError::Validation(error.to_string()))?;
            let bytes = state.timer.read.slice(..).get_mapped_range();
            let ticks: &[u64] = bytemuck::cast_slice(&bytes);
            if let [t0, t1, t2, t3] = *ticks
                && let (Some(composite), Some(output)) = (
                    gpu_elapsed(t0, t1, state.period),
                    gpu_elapsed(t2, t3, state.period),
                )
            {
                timings.gpu_composite = Some(composite);
                timings.gpu_output = Some(output);
                timings.timing_source = "gpu-timestamps";
            }
            drop(bytes);
            state.timer.read.unmap();
            self.recycle_stage_timer(state.timer);
        }
        Ok((value, timings))
    }

    /// Completes a pending frame readback and converts it into its public frame container.
    pub(crate) fn finish_pending(
        &self,
        device: &wgpu::Device,
        frame: PendingFrame,
    ) -> Result<(FinishedOutput, FrameTimings), RenderError> {
        let width = frame.width;
        let height = frame.height;
        let format = frame.format;
        let (bytes, timings) =
            self.finish_pending_with(device, frame, |mapped| Ok(mapped.to_vec()))?;
        let pixels = pixel_count(width, height)?;
        match format {
            OutputFormat::Rgba8 => Ok((
                FinishedOutput::Rgba8(RgbaFrame {
                    width,
                    height,
                    data: bytes,
                }),
                timings,
            )),
            OutputFormat::Nv12 => {
                let mut y = bytes;
                if y.len() != pixels + pixels / 2 {
                    return Err(RenderError::Readback(format!(
                        "NV12 readback length {} does not match {width}x{height}",
                        y.len()
                    )));
                }
                let uv = y.split_off(pixels);
                Ok((
                    FinishedOutput::Nv12(Nv12Frame {
                        width,
                        height,
                        y,
                        uv,
                    }),
                    timings,
                ))
            }
            OutputFormat::P010le => {
                let (y, uv) = unpack_p010le(&bytes, pixels)?;
                Ok((
                    FinishedOutput::P010le(P010Frame {
                        width,
                        height,
                        y,
                        uv,
                    }),
                    timings,
                ))
            }
            OutputFormat::Yuv420p => {
                let chroma_pixels = pixels / 4;
                if bytes.len() != pixels + chroma_pixels * 2 {
                    return Err(RenderError::Readback(format!(
                        "YUV420P readback length {} does not match {width}x{height}",
                        bytes.len()
                    )));
                }
                let mut y = bytes;
                let mut u = y.split_off(pixels);
                let v = u.split_off(chroma_pixels);
                Ok((
                    FinishedOutput::Yuv420p(Yuv420pFrame {
                        width,
                        height,
                        y,
                        u,
                        v,
                    }),
                    timings,
                ))
            }
            OutputFormat::Yuv422p10le => Err(RenderError::InvalidConfig(
                "yuv422p10le uses dense export readback via finish_pending_with".to_owned(),
            )),
            OutputFormat::Planar10 => {
                let (y, u, v) = unpack_planar10_le(&bytes, pixels)?;
                Ok((
                    FinishedOutput::Planar10(Yuv420p10Frame {
                        width,
                        height,
                        y,
                        u,
                        v,
                    }),
                    timings,
                ))
            }
        }
    }
}
