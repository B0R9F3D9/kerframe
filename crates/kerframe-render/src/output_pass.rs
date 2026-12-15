//! Output compute pass and dense GPU readback.
//!
//! One compute shader (`shaders/output.wgsl`) produces all delivery formats into a dense
//! little-endian storage buffer laid out exactly as the rawvideo frame expected by FFmpeg:
//! - RGBA8: straight-alpha sRGB bytes (`Rgba8` output, unpremultiply threshold `a > 1/512`);
//! - NV12: display-referred sRGB OETF + BT.709 luma matrix, limited range 16..235 / 16..240,
//!   dense Y plane followed by interleaved U/V;
//! - YUV420P10: same display-referred sRGB OETF and BT.709 luma matrix, limited range
//!   64..940 / 64..960, exact integer codes written directly as dense little-endian `u16`
//!   planes (Y, U, V) with no `Rgba16Float` round-trip or CPU re-quantization.
//!
//! The common `width % 4 == 0` YUV path and all RGBA8 outputs use `shaders/output.wgsl`,
//! which packs pairs through workgroup memory and performs plain coalesced u32 stores with no
//! atomics and no `clear_buffer`. Only the rare even-width `width % 4 == 2` fallback uses
//! `shaders/output_atomic.wgsl` (`atomicOr` into a pre-cleared buffer, since 2-byte samples
//! straddle 32-bit word boundaries). Buffer allocation and copy sizes are rounded up to a
//! 4-byte multiple for `copy_buffer_to_buffer`; the host truncates the mapped readback to the
//! exact frame byte length.
//!
//! Readback is a single `copy_buffer_to_buffer` from the dense output buffer into a pooled
//! `MAP_READ` staging buffer (2-3 buffers circulate through [`StagingPool`]), followed by
//! `map_async` and bounded poll/callback waits so timeouts and map failures surface as
//! [`RenderError::Readback`]. Every staging buffer is unmapped on all paths, including error
//! returns and `Drop` of an abandoned [`PendingReadback`] (export cancellation/failure). [`PendingReadback::finish`] first tries a non-blocking
//! `PollType::Poll` so pipelined callers (export) usually drain completed frames without
//! blocking, and only falls back to a submission-scoped `PollType::Wait` with timeout.

use std::sync::mpsc;
use std::time::Duration;

use crate::error::RenderError;
use crate::gpu::{GpuResources, KeepAlive, StagingPool, uniform_buffer};
use crate::shaders::OutputParams;

/// Maximum time to wait for the GPU submission to complete during blocking readback.
const READBACK_POLL_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum time to wait for a map callback after the device poll has completed.
const READBACK_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Horizontal chroma sample offset in luma pixels relative to the 2x2 block center.
///
/// `-0.5` places the chroma sample on the even luma column `2*bx`, matching the input
/// converter's `+0.25` chroma-texel `AVCHROMA_LOC_LEFT` sampling offset.
pub(crate) const CHROMA_OFFSET_X: f32 = -0.5;
/// Dither amplitude scale relative to one code LSB: `(ign - 0.5) * DITHER_SCALE` gives
/// +-0.495 LSB, keeping exact limited-range endpoints (16/235, 64/940, neutral chroma) exact.
pub(crate) const DITHER_SCALE: f32 = 0.99;
/// Compute workgroup edge in invocations (8x8).
const WORKGROUP_SIZE: u32 = 8;

/// Output pixel format produced by the compute shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    /// Straight-alpha sRGB RGBA8.
    Rgba8,
    /// 8-bit limited-range NV12 (dense semi-planar bytes).
    Nv12,
    /// 10-bit limited-range planar YUV420 (`yuv420p10le` dense bytes).
    Planar10,
}

/// Output quantization range encoded into [`OutputParams`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputRange {
    /// Limited (TV) range: code values 16..235 / 16..240 (8-bit) or 64..940 / 64..960 (10-bit).
    Limited,
    /// Full (PC) range: code values 0..255 (8-bit) or 0..1023 (10-bit). Plumbed through
    /// [`OutputParams`] for future explicit full-range export; current public render paths
    /// always pass [`OutputRange::Limited`].
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "plumbed into OutputParams for future explicit full-range export"
        )
    )]
    Full,
}

impl OutputRange {
    /// Returns `[luma_offset, luma_range, chroma_center, chroma_range]`,
    /// `[chroma_clamp_min, chroma_clamp_max, 0, 0]` for `format`.
    pub(crate) fn params(self, format: OutputFormat) -> ([f32; 4], [f32; 4]) {
        let ten_bit = format == OutputFormat::Planar10;
        match (self, ten_bit) {
            (Self::Limited, false) => ([16.0, 219.0, 128.0, 224.0], [16.0, 240.0, 0.0, 0.0]),
            (Self::Limited, true) => ([64.0, 876.0, 512.0, 896.0], [64.0, 960.0, 0.0, 0.0]),
            (Self::Full, false) => ([0.0, 255.0, 128.0, 255.0], [0.0, 255.0, 0.0, 0.0]),
            (Self::Full, true) => ([0.0, 1023.0, 512.0, 1023.0], [0.0, 1023.0, 0.0, 0.0]),
        }
    }
}

impl OutputFormat {
    fn shader_code(self) -> u32 {
        match self {
            Self::Rgba8 => 0,
            Self::Nv12 => 1,
            Self::Planar10 => 2,
        }
    }

    /// Even YUV widths that are 2 mod 4 need the atomic fallback (row bytes are not 4-aligned).
    fn uses_atomic_fallback(self, width: u32) -> bool {
        matches!(self, Self::Nv12 | Self::Planar10) && !width.is_multiple_of(4)
    }

    fn pipeline(self, gpu: &GpuResources, width: u32) -> &wgpu::ComputePipeline {
        match (self, self.uses_atomic_fallback(width)) {
            (Self::Rgba8, _) => &gpu.output_rgba8_pipeline,
            (Self::Nv12, false) => &gpu.output_nv12_pipeline,
            (Self::Planar10, false) => &gpu.output_planar10_pipeline,
            (Self::Nv12, true) => &gpu.output_nv12_atomic_pipeline,
            (Self::Planar10, true) => &gpu.output_planar10_atomic_pipeline,
        }
    }

    fn validate_dimensions(self, width: u32, height: u32) -> Result<(), RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidConfig(format!(
                "render dimensions must be positive, got {width}x{height}"
            )));
        }
        if matches!(self, Self::Nv12 | Self::Planar10)
            && (!width.is_multiple_of(2) || !height.is_multiple_of(2))
        {
            return Err(RenderError::OddDimensions { width, height });
        }
        Ok(())
    }

    /// Exact byte length of the dense rawvideo frame.
    pub(crate) fn byte_len(self, width: u32, height: u32) -> Result<u64, RenderError> {
        self.validate_dimensions(width, height)?;
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or_else(|| RenderError::InvalidConfig("frame pixel count overflow".to_owned()))?;
        match self {
            // RGBA8: 4 bytes per pixel.
            Self::Rgba8 => pixels
                .checked_mul(4)
                .ok_or_else(|| RenderError::InvalidConfig("RGBA8 frame size overflow".to_owned())),
            // NV12: W*H luma bytes + W*H/2 interleaved chroma bytes.
            Self::Nv12 => pixels
                .checked_add(pixels / 2)
                .ok_or_else(|| RenderError::InvalidConfig("NV12 frame size overflow".to_owned())),
            // YUV420P10: 1.5 samples/pixel * 2 bytes/sample = 3 bytes per pixel.
            Self::Planar10 => pixels
                .checked_mul(3)
                .ok_or_else(|| RenderError::InvalidConfig("Y10 frame size overflow".to_owned())),
        }
    }

    fn workgroups(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::Rgba8 => (
                width.div_ceil(WORKGROUP_SIZE),
                height.div_ceil(WORKGROUP_SIZE),
            ),
            Self::Nv12 | Self::Planar10 => (
                (width / 2).div_ceil(WORKGROUP_SIZE),
                (height / 2).div_ceil(WORKGROUP_SIZE),
            ),
        }
    }
}

/// Rounds a byte size up to the 4-byte alignment required by `copy_buffer_to_buffer`.
pub(crate) fn align_up_4(bytes: u64) -> Result<u64, RenderError> {
    bytes
        .checked_add(3)
        .map(|value| value / 4 * 4)
        .ok_or_else(|| RenderError::Readback("output frame byte size overflow".to_owned()))
}

/// A staging buffer recorded for GPU-to-host copy and returned ready for mapping.
pub(crate) struct PendingReadback {
    buffer: Option<wgpu::Buffer>,
    capacity: u64,
    exact_bytes: usize,
    submission: Option<wgpu::SubmissionIndex>,
    map_rx: Option<mpsc::Receiver<Result<(), String>>>,
    map_result: Option<Result<(), String>>,
}

impl Drop for PendingReadback {
    fn drop(&mut self) {
        // Error returns, cancellation and dropped export queues must never leave a mapped/
        // mapping staging buffer behind: unmap defensively before dropping (no-op if unmapped).
        if let Some(buffer) = self.buffer.take() {
            buffer.unmap();
        }
    }
}

impl PendingReadback {
    fn new(buffer: wgpu::Buffer, capacity: u64, exact_bytes: usize) -> Self {
        Self {
            buffer: Some(buffer),
            capacity,
            exact_bytes,
            submission: None,
            map_rx: None,
            map_result: None,
        }
    }

    /// Registers the asynchronous map callback for this staging buffer after queue submission.
    pub(crate) fn arm(&mut self, submission: wgpu::SubmissionIndex) {
        let Some(buffer) = self.buffer.as_ref() else {
            return;
        };
        let (sender, receiver) = mpsc::channel::<Result<(), String>>();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result.map_err(|error| error.to_string()));
            });
        self.submission = Some(submission);
        self.map_rx = Some(receiver);
    }

    fn collect_callback_nonblocking(&mut self) -> bool {
        if self.map_result.is_some() {
            return true;
        }
        let Some(receiver) = self.map_rx.as_ref() else {
            return false;
        };
        match receiver.try_recv() {
            Ok(result) => {
                self.map_result = Some(result);
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.map_result =
                    Some(Err("staging buffer map callback channel dropped".to_owned()));
                true
            }
        }
    }

    fn collect_callback_blocking(&mut self) -> Result<(), RenderError> {
        if self.map_result.is_some() {
            return Ok(());
        }
        let Some(receiver) = self.map_rx.take() else {
            return Err(RenderError::Readback(
                "staging buffer map callback was never armed".to_owned(),
            ));
        };
        match receiver.recv_timeout(READBACK_CALLBACK_TIMEOUT) {
            Ok(result) => {
                self.map_result = Some(result);
                Ok(())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(RenderError::Readback(format!(
                "staging buffer map callback timed out after {READBACK_CALLBACK_TIMEOUT:?}"
            ))),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(RenderError::Readback(
                "staging buffer map callback channel dropped".to_owned(),
            )),
        }
    }

    /// Completes readback, returning the exact frame bytes (truncated from the 4-byte-aligned
    /// copy) and recycling the staging buffer into `pool`.
    ///
    /// A non-blocking poll is attempted first; if the async queue has already completed this
    /// frame the callback is collected without blocking. Otherwise the wait is scoped to this
    /// frame's submission with bounded timeouts.
    pub(crate) fn finish(
        mut self,
        device: &wgpu::Device,
        pool: &StagingPool,
    ) -> Result<Vec<u8>, RenderError> {
        if self.map_result.is_none() {
            // Ignore a non-blocking poll error here; the submission-scoped Wait below reports
            // the detailed failure if the readback cannot complete.
            let _ = device.poll(wgpu::PollType::Poll);
            self.collect_callback_nonblocking();
        }
        if self.map_result.is_none() {
            let submission = self.submission.take();
            let poll_result = device.poll(wgpu::PollType::Wait {
                submission_index: submission,
                timeout: Some(READBACK_POLL_TIMEOUT),
            });
            check_poll_result(poll_result)?;
            self.collect_callback_nonblocking();
            self.collect_callback_blocking()?;
        }
        match self.map_result.take() {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                return Err(RenderError::Readback(format!(
                    "staging buffer map failed: {error}"
                )));
            }
            None => {
                return Err(RenderError::Readback(
                    "staging buffer map callback never completed".to_owned(),
                ));
            }
        }

        let copy_result = {
            let Some(buffer) = self.buffer.as_ref() else {
                return Err(RenderError::Readback(
                    "staging buffer was already released".to_owned(),
                ));
            };
            let view = buffer.slice(..).get_mapped_range();
            view.get(..self.exact_bytes).map(<[u8]>::to_vec)
        };
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.unmap();
        }
        match copy_result {
            Some(bytes) => {
                if let Some(buffer) = self.buffer.take() {
                    pool.release(buffer, self.capacity);
                }
                Ok(bytes)
            }
            None => Err(RenderError::Readback(format!(
                "mapped staging buffer is shorter than {} bytes",
                self.exact_bytes
            ))),
        }
    }
}

/// Checks a `device.poll(Wait)` result, treating only actual completion statuses as success.
pub(crate) fn check_poll_result(
    result: Result<wgpu::PollStatus, wgpu::PollError>,
) -> Result<(), RenderError> {
    match result {
        Ok(wgpu::PollStatus::WaitSucceeded | wgpu::PollStatus::QueueEmpty) => Ok(()),
        Ok(other) => Err(RenderError::Readback(format!(
            "device poll did not complete readback: {other:?}"
        ))),
        Err(error) => Err(RenderError::Readback(format!(
            "device poll failed while waiting for readback: {error}"
        ))),
    }
}

/// Encodes the unified output compute pass for `format` into `encoder`.
///
/// Returns the staging buffer pending readback; the caller must submit the command encoder,
/// call [`PendingReadback::arm`] with the resulting submission index, and later call
/// [`PendingReadback::finish`].
pub(crate) fn encode_output(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    gpu: &GpuResources,
    work_view: &wgpu::TextureView,
    width: u32,
    height: u32,
    format: OutputFormat,
    range: OutputRange,
    keep: &mut KeepAlive,
) -> Result<PendingReadback, RenderError> {
    let exact_bytes = format.byte_len(width, height)?;
    let aligned_bytes = align_up_4(exact_bytes)?;
    let frame_bytes = u32::try_from(exact_bytes).map_err(|_| {
        RenderError::InvalidConfig(format!("frame byte size {exact_bytes} exceeds u32"))
    })?;
    let limits = device.limits();
    if aligned_bytes > limits.max_buffer_size {
        return Err(RenderError::InvalidConfig(format!(
            "dense output buffer requires {aligned_bytes} bytes, exceeding device max_buffer_size {}",
            limits.max_buffer_size
        )));
    }
    if aligned_bytes > u64::from(limits.max_storage_buffer_binding_size) {
        return Err(RenderError::InvalidConfig(format!(
            "dense output buffer requires {aligned_bytes} bytes, exceeding device max_storage_buffer_binding_size {}",
            limits.max_storage_buffer_binding_size
        )));
    }

    let atomic_fallback = format.uses_atomic_fallback(width);
    let output_usage = if atomic_fallback {
        wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST
    } else {
        wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC
    };
    let output_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kerframe-output-dense"),
        size: aligned_bytes,
        usage: output_usage,
        mapped_at_creation: false,
    });
    let (staging_buffer, staging_capacity) =
        gpu.staging_pool
            .acquire(device, aligned_bytes, "kerframe-readback-staging")?;

    let (range_row, chroma_clamp_row) = range.params(format);
    let params = OutputParams {
        row0: [width, height, format.shader_code(), frame_bytes],
        row1: range_row,
        row2: [CHROMA_OFFSET_X, 0.0, DITHER_SCALE, 0.0],
        row3: chroma_clamp_row,
    };
    let params_buffer = uniform_buffer(device, queue, "kerframe-output-params", &params);
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kerframe-output-bind-group"),
        layout: &gpu.output_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(work_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: params_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: output_buffer.as_entire_binding(),
            },
        ],
    });

    if atomic_fallback {
        encoder.clear_buffer(&output_buffer, 0, None);
    }
    {
        let (groups_x, groups_y) = format.workgroups(width, height);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("kerframe-output-compute-pass"),
            timestamp_writes: None,
        });
        pass.set_pipeline(format.pipeline(gpu, width));
        pass.set_bind_group(0, &bind_group, &[]);
        pass.dispatch_workgroups(groups_x, groups_y, 1);
    }
    encoder.copy_buffer_to_buffer(&output_buffer, 0, &staging_buffer, 0, aligned_bytes);

    keep.store_buffer(output_buffer);
    keep.store_buffer(params_buffer);
    keep.store_bind_group(bind_group);
    Ok(PendingReadback::new(
        staging_buffer,
        staging_capacity,
        exact_bytes as usize,
    ))
}

/// Splits dense `yuv420p10le` little-endian bytes into `u16` planar samples in `0..=1023`.
///
/// The GPU writes exact integer 10-bit codes directly, so this is a pure byte unpack with no
/// quantization; it also validates that samples stay within `0..=1023`.
pub(crate) fn unpack_planar10_le(
    bytes: &[u8],
    pixels: usize,
) -> Result<(Vec<u16>, Vec<u16>, Vec<u16>), RenderError> {
    let chroma_pixels = pixels / 4;
    let expected = pixels
        .checked_mul(3)
        .ok_or_else(|| RenderError::Readback("10-bit frame size overflow".to_owned()))?;
    if bytes.len() != expected {
        return Err(RenderError::Readback(format!(
            "dense yuv420p10le frame returned {} bytes, expected {expected}",
            bytes.len()
        )));
    }
    let mut samples = Vec::with_capacity(pixels + 2 * chroma_pixels);
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(RenderError::Readback(
            "dense yuv420p10le frame has an odd byte length".to_owned(),
        ));
    }
    for chunk in chunks {
        let sample = u16::from_le_bytes(*chunk);
        if sample > 1023 {
            return Err(RenderError::Readback(format!(
                "10-bit sample {sample} out of range 0..=1023"
            )));
        }
        samples.push(sample);
    }
    let y_end = pixels;
    let u_end = y_end + chroma_pixels;
    let v_end = u_end + chroma_pixels;
    let y = samples
        .get(..y_end)
        .ok_or_else(|| RenderError::Readback("Y10 plane out of bounds".to_owned()))?
        .to_vec();
    let u = samples
        .get(y_end..u_end)
        .ok_or_else(|| RenderError::Readback("U10 plane out of bounds".to_owned()))?
        .to_vec();
    let v = samples
        .get(u_end..v_end)
        .ok_or_else(|| RenderError::Readback("V10 plane out of bounds".to_owned()))?
        .to_vec();
    Ok((y, u, v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_output_sizes_match_ffmpeg_rawvideo_layouts() {
        assert_eq!(OutputFormat::Rgba8.byte_len(2, 2).unwrap(), 16);
        assert_eq!(OutputFormat::Rgba8.byte_len(322, 182).unwrap(), 234_416);
        assert_eq!(OutputFormat::Nv12.byte_len(2, 2).unwrap(), 6);
        assert_eq!(align_up_4(6).unwrap(), 8);
        assert_eq!(OutputFormat::Nv12.byte_len(320, 180).unwrap(), 86_400);
        assert_eq!(OutputFormat::Nv12.byte_len(322, 182).unwrap(), 87_906);
        assert_eq!(align_up_4(87_906).unwrap(), 87_908);
        assert_eq!(OutputFormat::Planar10.byte_len(2, 2).unwrap(), 12);
        assert_eq!(OutputFormat::Planar10.byte_len(322, 182).unwrap(), 175_812);
        assert_eq!(align_up_4(175_812).unwrap(), 175_812);
        assert!(matches!(
            OutputFormat::Nv12.byte_len(321, 180),
            Err(RenderError::OddDimensions { .. })
        ));
        assert!(matches!(
            OutputFormat::Planar10.byte_len(0, 180),
            Err(RenderError::InvalidConfig(_))
        ));
    }

    #[test]
    fn atomic_fallback_selection_and_range_params() {
        assert!(!OutputFormat::Rgba8.uses_atomic_fallback(322));
        assert!(!OutputFormat::Nv12.uses_atomic_fallback(320));
        assert!(OutputFormat::Nv12.uses_atomic_fallback(322));
        assert!(!OutputFormat::Planar10.uses_atomic_fallback(3840));
        assert!(OutputFormat::Planar10.uses_atomic_fallback(322));
        let (limited, clamp) = OutputRange::Limited.params(OutputFormat::Nv12);
        assert_eq!(limited, [16.0, 219.0, 128.0, 224.0]);
        assert_eq!(clamp, [16.0, 240.0, 0.0, 0.0]);
        let (full, clamp) = OutputRange::Full.params(OutputFormat::Planar10);
        assert_eq!(full, [0.0, 1023.0, 512.0, 1023.0]);
        assert_eq!(clamp, [0.0, 1023.0, 0.0, 0.0]);
    }

    #[test]
    fn align_up_4_rounds_to_copy_alignment() {
        assert_eq!(align_up_4(0).unwrap(), 0);
        assert_eq!(align_up_4(1).unwrap(), 4);
        assert_eq!(align_up_4(4).unwrap(), 4);
        assert_eq!(align_up_4(5).unwrap(), 8);
        assert!(align_up_4(u64::MAX).is_err());
    }

    #[test]
    fn poll_result_requires_completion_and_reports_errors() {
        assert!(check_poll_result(Ok(wgpu::PollStatus::WaitSucceeded)).is_ok());
        assert!(check_poll_result(Ok(wgpu::PollStatus::QueueEmpty)).is_ok());
        assert!(matches!(
            check_poll_result(Ok(wgpu::PollStatus::Poll)),
            Err(RenderError::Readback(_))
        ));
        assert!(matches!(
            check_poll_result(Err(wgpu::PollError::Timeout)),
            Err(RenderError::Readback(_))
        ));
        assert!(matches!(
            check_poll_result(Err(wgpu::PollError::WrongSubmissionIndex(1, 0))),
            Err(RenderError::Readback(_))
        ));
    }

    #[test]
    fn unpack_planar10_le_preserves_exact_codes_and_rejects_out_of_range() {
        let pixels = 4;
        let mut bytes = Vec::new();
        for sample in [64_u16, 100, 200, 940] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        // 4 Y samples + 1 U + 1 V = 6 samples = 12 bytes.
        bytes.extend_from_slice(&512_u16.to_le_bytes());
        bytes.extend_from_slice(&960_u16.to_le_bytes());
        let (y, u, v) = unpack_planar10_le(&bytes, pixels).unwrap();
        assert_eq!(y, vec![64, 100, 200, 940]);
        assert_eq!(u, vec![512]);
        assert_eq!(v, vec![960]);

        bytes[0..2].copy_from_slice(&1024_u16.to_le_bytes());
        assert!(matches!(
            unpack_planar10_le(&bytes, pixels),
            Err(RenderError::Readback(_))
        ));
        assert!(matches!(
            unpack_planar10_le(&bytes[..10], pixels),
            Err(RenderError::Readback(_))
        ));
    }
}
