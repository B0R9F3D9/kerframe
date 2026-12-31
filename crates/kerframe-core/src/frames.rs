//! FFI-free decoded frame contract between `kerframe-media` and `kerframe-render`:
//! `FrameMeta`, `FramePayload`, `VideoFrame`, `CpuPlanes`, `ExternalSurface`,
//! `FrameOffsets`, `FrameRequest`, `FrameSet`, `FrameProvider` and `FrameError`.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{Asset, AssetId, ColorMetadata, PixelFormat, TimeUs, TrackId};
use thiserror::Error;

pub const MAX_FRAME_OFFSETS: usize = 3;

/// One 2D image plane allocated as a caller-owned byte buffer with positive byte row stride.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
}

impl Plane {
    /// Creates an owned byte plane with the given backing bytes and row stride.
    #[must_use]
    pub fn new(data: Vec<u8>, stride: usize) -> Self {
        Self { data, stride }
    }
}

/// Borrowed read-only view over one decoded plane (`data` bytes and positive byte `stride`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneRef<'a> {
    pub data: &'a [u8],
    pub stride: usize,
}

/// Backing storage for externally owned CPU planes (for example FFmpeg `AVFrame` buffers).
pub trait CpuPlaneBacking: fmt::Debug + Send + Sync {
    /// Number of planes in this frame.
    fn len(&self) -> usize;

    /// Returns `true` when zero planes are present.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrows plane `index` as a zero-copy [`PlaneRef`], or `None` if out of bounds.
    fn plane(&self, index: usize) -> Option<PlaneRef<'_>>;

    /// Total backing bytes across all planes.
    fn total_bytes(&self) -> usize;

    /// Whether the planes point directly into a zero-copy FFmpeg `AVFrame`.
    fn is_zero_copy_av_frame(&self) -> bool {
        false
    }
}

#[derive(Debug)]
enum CpuBacking {
    Backing(Arc<dyn CpuPlaneBacking>),
    Owned(Vec<Plane>),
}

/// System-memory plane storage for a [`VideoFrame`].
#[derive(Debug)]
pub struct CpuPlanes {
    backing: CpuBacking,
}

impl CpuPlanes {
    /// Builds [`CpuPlanes`] from caller-owned [`Plane`] buffers.
    #[must_use]
    pub(crate) fn from_planes(planes: Vec<Plane>) -> Self {
        Self {
            backing: CpuBacking::Owned(planes),
        }
    }

    /// Wraps an external zero-copy plane backing.
    #[must_use]
    pub fn from_backing(backing: Arc<dyn CpuPlaneBacking>) -> Self {
        Self {
            backing: CpuBacking::Backing(backing),
        }
    }

    /// Returns the number of planes carried by this frame.
    #[must_use]
    pub fn len(&self) -> usize {
        match &self.backing {
            CpuBacking::Backing(backing) => backing.len(),
            CpuBacking::Owned(planes) => planes.len(),
        }
    }

    /// Returns `true` when zero planes are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrows plane `index` as a zero-copy [`PlaneRef`], or `None` if out of bounds.
    #[must_use]
    pub fn plane(&self, index: usize) -> Option<PlaneRef<'_>> {
        match &self.backing {
            CpuBacking::Backing(backing) => backing.plane(index),
            CpuBacking::Owned(planes) => planes.get(index).map(|plane| PlaneRef {
                data: &plane.data,
                stride: plane.stride,
            }),
        }
    }

    /// Iterates over all planes as [`PlaneRef`] without allocating.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = PlaneRef<'_>> + '_ {
        PlaneIter {
            planes: self,
            index: 0,
            len: self.len(),
        }
    }

    /// Returns total backing bytes across all planes.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        match &self.backing {
            CpuBacking::Backing(backing) => backing.total_bytes(),
            CpuBacking::Owned(planes) => planes.iter().fold(0usize, |total, plane| {
                total.saturating_add(plane.data.len())
            }),
        }
    }

    /// Returns `true` when planes point directly into a zero-copy FFmpeg `AVFrame`.
    #[must_use]
    pub fn is_zero_copy_av_frame(&self) -> bool {
        match &self.backing {
            CpuBacking::Backing(backing) => backing.is_zero_copy_av_frame(),
            CpuBacking::Owned(_) => false,
        }
    }
}

impl PartialEq for CpuPlanes {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

/// Non-allocating iterator over [`CpuPlanes`].
#[derive(Debug, Clone)]
struct PlaneIter<'a> {
    planes: &'a CpuPlanes,
    index: usize,
    len: usize,
}

impl<'a> Iterator for PlaneIter<'a> {
    type Item = PlaneRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        let plane = self.planes.plane(self.index);
        self.index += 1;
        plane
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.len.saturating_sub(self.index);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for PlaneIter<'_> {}

/// Descriptor of an external GPU video surface handed from a hardware decoder to the compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSurface {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    pub handle_id: u64,
}

/// Frame dimensions, normalized pixel layout, color tagging and presentation timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMeta {
    pub pts_us: TimeUs,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color: ColorMetadata,
}

impl FrameMeta {
    /// Creates metadata for one decoded frame.
    #[must_use]
    pub fn new(
        width: u32,
        height: u32,
        format: PixelFormat,
        color: ColorMetadata,
        pts_us: TimeUs,
    ) -> Self {
        Self {
            pts_us,
            width,
            height,
            format,
            color,
        }
    }

    /// Checks that `planes` conforms to the dimension, plane count, stride and alignment rules for
    /// [`Self::format`].
    pub(crate) fn validate_planes(&self, planes: &CpuPlanes) -> Result<(), FrameError> {
        if self.width == 0 || self.height == 0 {
            return Err(FrameError::InvalidData(
                "decoded frame must have positive dimensions".to_owned(),
            ));
        }
        let width = usize::try_from(self.width).unwrap_or(usize::MAX);
        let height = usize::try_from(self.height).unwrap_or(usize::MAX);
        match &self.format {
            PixelFormat::Nv12 => {
                self.expect_planes(planes, 2)?;
                let uv_width = width.div_ceil(2).saturating_mul(2);
                let uv_height = height.div_ceil(2);
                self.check_plane(planes, 0, width, height)?;
                self.check_plane(planes, 1, uv_width, uv_height)
            }
            PixelFormat::Yuv420p => {
                self.expect_planes(planes, 3)?;
                let chroma_width = width.div_ceil(2);
                let chroma_height = height.div_ceil(2);
                self.check_plane(planes, 0, width, height)?;
                self.check_plane(planes, 1, chroma_width, chroma_height)?;
                self.check_plane(planes, 2, chroma_width, chroma_height)
            }
            PixelFormat::P010 => {
                self.expect_planes(planes, 2)?;
                let chroma_width = width.div_ceil(2);
                let chroma_height = height.div_ceil(2);
                self.check_plane_exact(planes, 0, width.saturating_mul(2), height, 2)?;
                self.check_plane_exact(planes, 1, chroma_width.saturating_mul(4), chroma_height, 4)
            }
            PixelFormat::Yuva420p => {
                self.expect_planes(planes, 4)?;
                let chroma_width = width.div_ceil(2);
                let chroma_height = height.div_ceil(2);
                self.check_plane(planes, 0, width, height)?;
                self.check_plane(planes, 1, chroma_width, chroma_height)?;
                self.check_plane(planes, 2, chroma_width, chroma_height)?;
                self.check_plane(planes, 3, width, height)
            }
            PixelFormat::Rgba | PixelFormat::Bgra | PixelFormat::Argb | PixelFormat::Abgr => {
                self.expect_planes(planes, 1)?;
                self.check_plane(planes, 0, width.saturating_mul(4), height)
            }
            PixelFormat::Gray => {
                self.expect_planes(planes, 1)?;
                self.check_plane(planes, 0, width, height)
            }
            other => Err(FrameError::Unsupported(format!(
                "decoded frame format {other} is not accepted by the contract; normalize to NV12, YUV420P, P010, YUVA420P, RGBA8 or Gray"
            ))),
        }
    }

    fn expect_planes(&self, planes: &CpuPlanes, expected: usize) -> Result<(), FrameError> {
        if planes.len() != expected {
            return Err(FrameError::InvalidData(format!(
                "frame format {} requires {expected} plane(s), got {}",
                self.format,
                planes.len()
            )));
        }
        Ok(())
    }

    fn check_plane_exact(
        &self,
        planes: &CpuPlanes,
        index: usize,
        min_row_bytes: usize,
        rows: usize,
        stride_alignment: usize,
    ) -> Result<(), FrameError> {
        self.check_plane(planes, index, min_row_bytes, rows)?;
        let Some(plane) = planes.plane(index) else {
            return Err(FrameError::InvalidData(format!(
                "frame format {} requires plane {index}",
                self.format
            )));
        };
        if !plane.stride.is_multiple_of(stride_alignment) {
            return Err(FrameError::InvalidData(format!(
                "plane {index} stride {} must be a multiple of {stride_alignment}",
                plane.stride
            )));
        }
        Ok(())
    }

    fn check_plane(
        &self,
        planes: &CpuPlanes,
        index: usize,
        min_row_bytes: usize,
        rows: usize,
    ) -> Result<(), FrameError> {
        let Some(plane) = planes.plane(index) else {
            return Err(FrameError::InvalidData(format!(
                "frame format {} requires plane {index}",
                self.format
            )));
        };
        if plane.stride < min_row_bytes {
            return Err(FrameError::InvalidData(format!(
                "plane {index} stride {} is smaller than required {min_row_bytes}",
                plane.stride
            )));
        }
        let required = plane.stride.saturating_mul(rows);
        if plane.data.len() < required {
            return Err(FrameError::InvalidData(format!(
                "plane {index} has {} bytes, expected at least {required}",
                plane.data.len()
            )));
        }
        Ok(())
    }
}

/// Backing storage of a [`VideoFrame`]: either shared read-only CPU planes or an external GPU surface.
#[derive(Debug, Clone, PartialEq)]
pub enum FramePayload {
    Cpu(Arc<CpuPlanes>),
    Gpu(ExternalSurface),
}

/// Single decoded video or image frame emitted by a [`FrameProvider`].
///
/// Cloning a [`VideoFrame`] increments a single `Arc` reference count when CPU-backed, performing
/// zero plane copies and avoiding nested `Arc` indirection.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFrame {
    pub meta: FrameMeta,
    pub payload: FramePayload,
}

impl VideoFrame {
    /// Builds a CPU-backed [`VideoFrame`] from owned [`Plane`]s.
    #[must_use]
    pub fn new(
        width: u32,
        height: u32,
        format: PixelFormat,
        planes: Vec<Plane>,
        color: ColorMetadata,
        pts_us: TimeUs,
    ) -> Self {
        Self::from_cpu_planes(
            FrameMeta::new(width, height, format, color, pts_us),
            CpuPlanes::from_planes(planes),
        )
    }

    /// Wraps already-constructed [`CpuPlanes`] into a shared [`VideoFrame`].
    #[must_use]
    pub fn from_cpu_planes(meta: FrameMeta, planes: CpuPlanes) -> Self {
        Self {
            meta,
            payload: FramePayload::Cpu(Arc::new(planes)),
        }
    }

    /// Wraps a hardware [`ExternalSurface`] into a [`VideoFrame`].
    #[must_use]
    #[cfg(test)]
    pub(crate) fn from_gpu_surface(meta: FrameMeta, surface: ExternalSurface) -> Self {
        Self {
            meta,
            payload: FramePayload::Gpu(surface),
        }
    }

    /// Builds a tightly packed `RGBA8` frame from `width * height * 4` bytes.
    #[must_use]
    pub fn rgba8(
        width: u32,
        height: u32,
        data: Vec<u8>,
        color: ColorMetadata,
        pts_us: TimeUs,
    ) -> Self {
        let stride = usize::try_from(width)
            .unwrap_or(usize::MAX)
            .saturating_mul(4);
        Self::new(
            width,
            height,
            PixelFormat::Rgba,
            vec![Plane::new(data, stride)],
            color,
            pts_us,
        )
    }

    /// Returns `true` when [`Self::meta`] carries an alpha-capable pixel format.
    #[must_use]
    pub fn is_alpha(&self) -> bool {
        matches!(
            self.meta.format,
            PixelFormat::Rgba
                | PixelFormat::Bgra
                | PixelFormat::Argb
                | PixelFormat::Abgr
                | PixelFormat::Yuva420p
        )
    }

    /// Returns borrowed CPU planes when this frame holds [`FramePayload::Cpu`].
    #[must_use]
    pub fn cpu_planes(&self) -> Option<&CpuPlanes> {
        match &self.payload {
            FramePayload::Cpu(planes) => Some(planes),
            FramePayload::Gpu(_) => None,
        }
    }

    /// Borrows plane `index` when CPU-backed.
    #[must_use]
    pub fn plane(&self, index: usize) -> Option<PlaneRef<'_>> {
        self.cpu_planes().and_then(|planes| planes.plane(index))
    }

    /// Returns system-memory payload size in bytes (`0` for GPU surfaces tracked in L1 VRAM).
    #[must_use]
    pub fn payload_bytes(&self) -> usize {
        self.cpu_planes().map_or(0, CpuPlanes::total_bytes)
    }

    /// Validates dimensions, format support and plane geometry against the frame contract.
    pub fn validate_layout(&self) -> Result<(), FrameError> {
        match &self.payload {
            FramePayload::Cpu(planes) => self.meta.validate_planes(planes),
            FramePayload::Gpu(surface) => {
                if self.meta.width == 0 || self.meta.height == 0 {
                    return Err(FrameError::InvalidData(
                        "decoded frame must have positive dimensions".to_owned(),
                    ));
                }
                if surface.width != self.meta.width
                    || surface.height != self.meta.height
                    || surface.format != self.meta.format
                {
                    return Err(FrameError::InvalidData(
                        "GPU surface descriptor does not match frame metadata".to_owned(),
                    ));
                }
                Ok(())
            }
        }
    }
}

/// Relative frame-index offsets requested in a [`FrameRequest`] (up to [`MAX_FRAME_OFFSETS`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameOffsets {
    values: [i32; MAX_FRAME_OFFSETS],
    len: u8,
}

impl FrameOffsets {
    /// Single-frame offset `[0]`.
    #[must_use]
    pub const fn current() -> Self {
        Self {
            values: [0; MAX_FRAME_OFFSETS],
            len: 1,
        }
    }

    /// Validates 1 to [`MAX_FRAME_OFFSETS`] integer frame offsets.
    pub fn try_new(offsets: &[i32]) -> Result<Self, FrameError> {
        if offsets.is_empty() || offsets.len() > MAX_FRAME_OFFSETS {
            return Err(FrameError::InvalidData(format!(
                "frame offsets count must be within 1..={MAX_FRAME_OFFSETS}, got {}",
                offsets.len()
            )));
        }
        let mut values = [0i32; MAX_FRAME_OFFSETS];
        for (idx, &offset) in offsets.iter().enumerate() {
            values[idx] = offset;
        }
        Ok(Self {
            values,
            len: u8::try_from(offsets.len()).unwrap_or(1),
        })
    }

    /// Returns the active offset slice.
    #[must_use]
    pub fn as_slice(&self) -> &[i32] {
        &self.values[..usize::from(self.len)]
    }
}

impl Default for FrameOffsets {
    fn default() -> Self {
        Self::current()
    }
}

impl Deref for FrameOffsets {
    type Target = [i32];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[i32]> for FrameOffsets {
    fn as_ref(&self) -> &[i32] {
        self.as_slice()
    }
}

/// Request passed to a [`FrameProvider`] for one target timestamp and up to [`MAX_FRAME_OFFSETS`] frames.
#[derive(Debug, Clone, Copy)]
pub struct FrameRequest<'a> {
    pub asset: &'a Asset,
    pub target_pts_us: TimeUs,
    pub offsets: FrameOffsets,
    /// Optional container video stream; None selects the primary visual stream.
    pub stream_index: Option<u32>,
    /// Independent decode cursor for concurrent virtual timeline lanes.
    pub virtual_lane: Option<&'a TrackId>,
    /// Slot within a virtual lane for overlapping clips on the same track.
    pub virtual_lane_slot: u8,
}

impl<'a> FrameRequest<'a> {
    /// Requests the current frame (`offsets = [0]`) at `target_pts_us`.
    #[must_use]
    pub fn new(asset: &'a Asset, target_pts_us: TimeUs) -> Self {
        Self {
            asset,
            target_pts_us,
            offsets: FrameOffsets::current(),
            stream_index: None,
            virtual_lane: None,
            virtual_lane_slot: 0,
        }
    }

    /// Requests one or more relative frames specified by `offsets` around `target_pts_us`.
    #[must_use]
    pub fn with_offsets(asset: &'a Asset, target_pts_us: TimeUs, offsets: FrameOffsets) -> Self {
        Self {
            asset,
            target_pts_us,
            offsets,
            stream_index: None,
            virtual_lane: None,
            virtual_lane_slot: 0,
        }
    }

    #[must_use]
    pub const fn in_lane(mut self, lane: &'a TrackId) -> Self {
        self.virtual_lane = Some(lane);
        self.virtual_lane_slot = 0;
        self
    }

    #[must_use]
    pub const fn in_lane_slot(mut self, lane: &'a TrackId, slot: u8) -> Self {
        self.virtual_lane = Some(lane);
        self.virtual_lane_slot = slot;
        self
    }

    #[must_use]
    pub const fn from_stream(mut self, stream_index: u32) -> Self {
        self.stream_index = Some(stream_index);
        self
    }
}

/// Decoded frames returned index-for-index matching [`FrameRequest::offsets`].
#[derive(Debug, Clone, PartialEq)]
pub struct FrameSet {
    pub frames: Vec<VideoFrame>,
}

impl FrameSet {
    /// Wraps a single current frame.
    #[must_use]
    pub fn single(frame: VideoFrame) -> Self {
        Self {
            frames: vec![frame],
        }
    }

    /// Returns the frame matching `offset` given the request's `offsets`, or the first frame for `[0]`.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn frame_for_offset(
        &self,
        offsets: FrameOffsets,
        target_offset: i32,
    ) -> Option<&VideoFrame> {
        offsets
            .as_slice()
            .iter()
            .position(|&offset| offset == target_offset)
            .and_then(|idx| self.frames.get(idx))
    }

    /// Extracts the current (`0`-offset or sole) frame from the set.
    pub fn into_current(mut self, offsets: FrameOffsets) -> Result<VideoFrame, FrameError> {
        if let Some(idx) = offsets.as_slice().iter().position(|&offset| offset == 0)
            && idx < self.frames.len()
        {
            return Ok(self.frames.swap_remove(idx));
        }
        self.frames
            .drain(..)
            .next()
            .ok_or_else(|| FrameError::Decode("frame set returned zero frames".to_owned()))
    }
}

/// Runtime cache counters exposed to telemetry and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub frames: usize,
    pub bytes: usize,
}

/// Synchronous frame source used by the renderer (engine, cache and cache-free mocks alike).
///
/// Returning `Err` lets the renderer draw its deterministic MissingMedia/corrupt placeholder.
pub trait FrameProvider {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, FrameError>;

    /// One result per request, in layer order. Asynchronous providers can submit before waiting.
    fn frames_batch(&mut self, requests: &[FrameRequest<'_>]) -> Vec<Result<FrameSet, FrameError>> {
        requests
            .iter()
            .map(|request| self.frames(request))
            .collect()
    }

    /// Optional decoder/cache diagnostics collected on the provider's owner.
    fn export_stats(&self) -> Option<(CacheStats, DecodeStats)> {
        None
    }
}

/// Compact FFI-free error returned by [`FrameProvider`] implementations.
#[derive(Debug, Error)]
pub enum FrameError {
    #[error("asset is offline/missing: {0}")]
    Offline(AssetId),

    #[error("decode failed: {0}")]
    Decode(String),

    #[error("unsupported color matrix: BT.2020 constant luminance")]
    UnsupportedConstantLuminance,

    #[error("unsupported media: {0}")]
    Unsupported(String),

    #[error("invalid media data: {0}")]
    InvalidData(String),

    #[error("request cancelled: {0}")]
    Cancelled(String),

    #[error("media error: {0}")]
    Other(String),
}

/// Decode diagnostics for one `MediaEngine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeStats {
    /// Number of AV seek calls issued by video and audio decoding.
    pub seeks: u64,
    /// Number of decoded video frames produced by FFmpeg decoders.
    pub frames_decoded: u64,
    /// Decoded frames dropped while advancing to the requested timestamp.
    pub frames_skipped: u64,
    /// Actual video decoder path last used (`cuda`, `vulkan`, `vaapi`, `cpu`, or `none`).
    pub video_decoder: &'static str,
    /// Why the CPU decoder was used instead of a requested hardware decoder.
    pub decoder_fallback_reason: Option<&'static str>,
}

impl Default for DecodeStats {
    fn default() -> Self {
        Self {
            seeks: 0,
            frames_decoded: 0,
            frames_skipped: 0,
            video_decoder: "none",
            decoder_fallback_reason: None,
        }
    }
}

/// Decoded planar `f32` PCM block of one audio stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub sample_rate: u32,
    pub channels: u16,
    /// Contiguous channel planes; the total length is `channels * channel_stride`.
    pub samples: Arc<[f32]>,
    /// Number of frames per channel.
    pub channel_stride: usize,
    /// Requested chunk start timestamp in microseconds (normalized to the container timeline,
    /// clamped to `>= 0`). Returned samples are aligned to this timestamp.
    pub start_us: TimeUs,
}

impl AudioChunk {
    /// Returns the samples of one zero-based channel, or `None` if it is out of range.
    #[must_use]
    pub fn channel(&self, index: usize) -> Option<&[f32]> {
        if index >= usize::from(self.channels) {
            return None;
        }
        let start = index.checked_mul(self.channel_stride)?;
        self.samples
            .get(start..start.checked_add(self.channel_stride)?)
    }
}

/// Min/max amplitude of one waveform block.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AudioPeak {
    pub min: f32,
    pub max: f32,
}

/// L3 disk-cache category (`MEDIA_AND_RENDER.md` 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum L3Category {
    AudioConform,
    Proxies,
    Thumbnails,
    RenderCache,
}

/// Cache level targeted by cache purge maintenance operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheScope {
    L1,
    L2,
    L3(L3Category),
    AllL3,
}

/// Result of a cache purge request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CachePurgeReport {
    pub freed_bytes: u64,
    pub evicted_entries: u64,
    pub deferred_entries: u64,
}

/// Measurement used to detect quiet intervals in source audio.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SilenceMode {
    #[default]
    Peak,
    Rms,
}

/// Waveform peaks of an asset with a fixed `step_ms` resolution (`.peaks` cache DTO).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioPeaks {
    pub asset_id: AssetId,
    pub step_ms: u32,
    #[serde(default)]
    pub duration_us: TimeUs,
    #[serde(default)]
    pub peaks: Vec<AudioPeak>,
}

#[cfg(test)]
mod tests {
    use super::{
        ExternalSurface, FrameError, FrameMeta, FrameOffsets, FramePayload, FrameSet,
        MAX_FRAME_OFFSETS, Plane, VideoFrame,
    };
    use crate::{ColorMetadata, PixelFormat};

    fn frame(width: u32, height: u32, format: PixelFormat, planes: Vec<Plane>) -> VideoFrame {
        VideoFrame::new(width, height, format, planes, ColorMetadata::default(), 0)
    }

    fn plane(rows: usize, row_bytes: usize) -> Plane {
        Plane::new(vec![0; rows * row_bytes], row_bytes)
    }

    #[test]
    fn validates_expected_plane_layouts() {
        let nv12 = frame(4, 4, PixelFormat::Nv12, vec![plane(4, 4), plane(2, 4)]);
        assert!(nv12.validate_layout().is_ok());

        let yuv420p = frame(
            4,
            4,
            PixelFormat::Yuv420p,
            vec![plane(4, 4), plane(2, 2), plane(2, 2)],
        );
        assert!(yuv420p.validate_layout().is_ok());

        let p010 = frame(4, 4, PixelFormat::P010, vec![plane(4, 8), plane(2, 8)]);
        assert!(p010.validate_layout().is_ok());

        let yuva = frame(
            4,
            4,
            PixelFormat::Yuva420p,
            vec![plane(4, 4), plane(2, 2), plane(2, 2), plane(4, 4)],
        );
        assert!(yuva.validate_layout().is_ok());

        let rgba = frame(2, 2, PixelFormat::Rgba, vec![plane(2, 8)]);
        assert!(rgba.validate_layout().is_ok());

        let gray = frame(3, 3, PixelFormat::Gray, vec![plane(3, 3)]);
        assert!(gray.validate_layout().is_ok());
    }

    #[test]
    fn rejects_invalid_layouts_and_short_buffers() {
        let bad_stride = frame(2, 2, PixelFormat::Rgba, vec![plane(2, 4)]);
        assert!(matches!(
            bad_stride.validate_layout(),
            Err(FrameError::InvalidData(_))
        ));

        let short_buffer = frame(2, 2, PixelFormat::Rgba, vec![Plane::new(vec![0; 12], 8)]);
        assert!(matches!(
            short_buffer.validate_layout(),
            Err(FrameError::InvalidData(_))
        ));

        let zero_size = frame(0, 2, PixelFormat::Rgba, vec![plane(2, 8)]);
        assert!(matches!(
            zero_size.validate_layout(),
            Err(FrameError::InvalidData(_))
        ));

        let missing_uv = frame(4, 4, PixelFormat::Nv12, vec![plane(4, 4)]);
        assert!(matches!(
            missing_uv.validate_layout(),
            Err(FrameError::InvalidData(_))
        ));

        let bad_p010_y_stride = frame(
            4,
            4,
            PixelFormat::P010,
            vec![Plane::new(vec![0; 4 * 9], 9), plane(2, 8)],
        );
        assert!(matches!(
            bad_p010_y_stride.validate_layout(),
            Err(FrameError::InvalidData(_))
        ));

        let bad_p010_uv_stride = frame(
            4,
            4,
            PixelFormat::P010,
            vec![plane(4, 8), Plane::new(vec![0; 2 * 10], 10)],
        );
        assert!(matches!(
            bad_p010_uv_stride.validate_layout(),
            Err(FrameError::InvalidData(_))
        ));

        let valid_aligned_p010 = frame(
            4,
            4,
            PixelFormat::P010,
            vec![plane(4, 8), Plane::new(vec![0; 2 * 12], 12)],
        );
        assert!(valid_aligned_p010.validate_layout().is_ok());

        let extra_plane = frame(2, 2, PixelFormat::Rgba, vec![plane(2, 8), plane(2, 8)]);
        assert!(matches!(
            extra_plane.validate_layout(),
            Err(FrameError::InvalidData(_))
        ));

        let unsupported = frame(2, 2, PixelFormat::Other("yuv411p".to_owned()), vec![]);
        assert!(matches!(
            unsupported.validate_layout(),
            Err(FrameError::Unsupported(_))
        ));
    }

    #[test]
    fn video_frame_clones_share_cpu_planes_without_nested_arc() {
        let original = VideoFrame::rgba8(2, 2, vec![7; 16], ColorMetadata::default(), 42);
        let cloned = original.clone();
        let (FramePayload::Cpu(arc_a), FramePayload::Cpu(arc_b)) =
            (&original.payload, &cloned.payload)
        else {
            panic!("expected CPU payload");
        };
        assert!(std::sync::Arc::ptr_eq(arc_a, arc_b));
        assert_eq!(original.meta.pts_us, 42);
        assert_eq!(original.plane(0).map(|p| p.data.len()), Some(16));
    }

    #[test]
    fn gpu_surface_validation_checks_dimensions_and_format() {
        let meta = FrameMeta::new(1920, 1080, PixelFormat::Nv12, ColorMetadata::default(), 0);
        let ok = VideoFrame::from_gpu_surface(
            meta.clone(),
            ExternalSurface {
                format: PixelFormat::Nv12,
                width: 1920,
                height: 1080,
                handle_id: 99,
            },
        );
        assert!(ok.validate_layout().is_ok());
        assert_eq!(ok.payload_bytes(), 0);

        let mismatch = VideoFrame::from_gpu_surface(
            meta,
            ExternalSurface {
                format: PixelFormat::P010,
                width: 1920,
                height: 1080,
                handle_id: 99,
            },
        );
        assert!(matches!(
            mismatch.validate_layout(),
            Err(FrameError::InvalidData(_))
        ));
    }

    #[test]
    fn frame_offsets_and_frame_set_preserve_index_order() -> Result<(), FrameError> {
        assert_eq!(FrameOffsets::current().as_slice(), &[0]);
        assert!(FrameOffsets::try_new(&[]).is_err());
        assert!(FrameOffsets::try_new(&[0; MAX_FRAME_OFFSETS + 1]).is_err());

        let offsets = FrameOffsets::try_new(&[-1, 0, 1])?;
        let set = FrameSet {
            frames: vec![
                VideoFrame::rgba8(1, 1, vec![1; 4], ColorMetadata::default(), 100),
                VideoFrame::rgba8(1, 1, vec![2; 4], ColorMetadata::default(), 200),
                VideoFrame::rgba8(1, 1, vec![3; 4], ColorMetadata::default(), 300),
            ],
        };
        assert_eq!(
            set.frame_for_offset(offsets, -1).map(|f| f.meta.pts_us),
            Some(100)
        );
        assert_eq!(
            set.frame_for_offset(offsets, 0).map(|f| f.meta.pts_us),
            Some(200)
        );
        assert_eq!(
            set.frame_for_offset(offsets, 1).map(|f| f.meta.pts_us),
            Some(300)
        );
        let cur = set.into_current(offsets)?;
        assert_eq!(cur.meta.pts_us, 200);
        Ok(())
    }
}

#[cfg(test)]
mod media_tests {
    use super::{CachePurgeReport, CacheScope, L3Category};

    #[test]
    fn cache_scope_and_purge_report_roundtrip() {
        for scope in [
            CacheScope::L1,
            CacheScope::L2,
            CacheScope::L3(L3Category::AudioConform),
            CacheScope::L3(L3Category::Thumbnails),
            CacheScope::AllL3,
        ] {
            let json = serde_json::to_string(&scope).unwrap();
            assert_eq!(serde_json::from_str::<CacheScope>(&json).unwrap(), scope);
        }
        let report = CachePurgeReport {
            freed_bytes: 4096,
            evicted_entries: 3,
            deferred_entries: 1,
        };
        let json = serde_json::to_string(&report).unwrap();
        assert_eq!(
            serde_json::from_str::<CachePurgeReport>(&json).unwrap(),
            report
        );
    }
}
