//! Zero-copy decoded frame contract between `MediaEngine` and `kerframe-render`:
//! [`FrameMeta`], [`FramePayload`], [`VideoFrame`], [`CpuPlanes`], [`ExternalSurface`],
//! [`FrameOffsets`], [`FrameRequest`], [`FrameSet`], [`FrameProvider`] and [`MediaError`].
//!
//! ```
//! use kerframe_core::{ColorMetadata, PixelFormat};
//! use kerframe_media::{Plane, VideoFrame};
//!
//! let frame = VideoFrame::new(
//!     4,
//!     2,
//!     PixelFormat::Nv12,
//!     vec![Plane::new(vec![0; 8], 4), Plane::new(vec![0; 4], 4)],
//!     ColorMetadata::default(),
//!     0,
//! );
//! assert!(frame.validate_layout().is_ok());
//! ```
#![expect(
    unsafe_code,
    reason = "FFmpeg AVFrame reference counting and verified AVBufferRef slice projection require unsafe FFI inside kerframe-media"
)]

use std::ops::Deref;
use std::sync::Arc;

use kerframe_core::{
    Asset, AssetId, ColorMetadata, CoreError, PixelFormat, Rational, TimeUs, TrackId,
};
use thiserror::Error;

/// Maximum number of relative frame offsets allowed in one [`FrameRequest`].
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

#[derive(Debug)]
enum CpuBacking {
    AvFrame(OwnedAvFrame),
    Pooled(Vec<PooledPlane>),
    Owned(Vec<Plane>),
}

/// System-memory plane storage for a [`VideoFrame`].
///
/// Native FFmpeg layouts (`NV12`, `YUV420P`, `P010`, `RGBA`, `BGRA`, `ARGB`, `ABGR`, `Gray`,
/// `YUVA420P`) wrap a reference-counted `OwnedAvFrame` directly without copying plane bytes;
/// planar 10-bit repacking (`YUV420P10LE -> P010`) and `swscale` conversions reuse pooled buffers.
#[derive(Debug)]
pub struct CpuPlanes {
    backing: CpuBacking,
}

impl CpuPlanes {
    /// Builds [`CpuPlanes`] from caller-owned [`Plane`] buffers.
    #[must_use]
    pub fn from_planes(planes: Vec<Plane>) -> Self {
        Self {
            backing: CpuBacking::Owned(planes),
        }
    }

    pub(crate) fn from_av_frame(frame: OwnedAvFrame) -> Self {
        Self {
            backing: CpuBacking::AvFrame(frame),
        }
    }

    pub(crate) fn from_pooled(planes: Vec<PooledPlane>) -> Self {
        Self {
            backing: CpuBacking::Pooled(planes),
        }
    }

    /// Returns the number of planes carried by this frame.
    #[must_use]
    pub fn len(&self) -> usize {
        match &self.backing {
            CpuBacking::AvFrame(frame) => frame.plane_count(),
            CpuBacking::Pooled(planes) => planes.len(),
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
            CpuBacking::AvFrame(frame) => frame
                .plane_slice(index)
                .map(|(data, stride)| PlaneRef { data, stride }),
            CpuBacking::Pooled(planes) => planes.get(index).map(|plane| PlaneRef {
                data: plane.data.as_slice(),
                stride: plane.stride,
            }),
            CpuBacking::Owned(planes) => planes.get(index).map(|plane| PlaneRef {
                data: &plane.data,
                stride: plane.stride,
            }),
        }
    }

    /// Iterates over all planes as [`PlaneRef`] without allocating.
    #[must_use]
    pub fn iter(&self) -> PlaneIter<'_> {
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
            CpuBacking::AvFrame(frame) => frame.total_bytes(),
            CpuBacking::Pooled(planes) => planes.iter().fold(0usize, |total, plane| {
                total.saturating_add(plane.data.len())
            }),
            CpuBacking::Owned(planes) => planes.iter().fold(0usize, |total, plane| {
                total.saturating_add(plane.data.len())
            }),
        }
    }

    /// Returns `true` when planes point directly into a zero-copy FFmpeg `AVFrame`.
    #[must_use]
    pub fn is_zero_copy_av_frame(&self) -> bool {
        matches!(self.backing, CpuBacking::AvFrame(_))
    }
}

impl PartialEq for CpuPlanes {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

/// Non-allocating iterator over [`CpuPlanes`].
#[derive(Debug, Clone)]
pub struct PlaneIter<'a> {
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
    pub fn validate_planes(&self, planes: &CpuPlanes) -> Result<(), MediaError> {
        if self.width == 0 || self.height == 0 {
            return Err(MediaError::InvalidData(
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
            other => Err(MediaError::Unsupported(format!(
                "decoded frame format {other} is not accepted by the contract; normalize to NV12, YUV420P, P010, YUVA420P, RGBA8 or Gray"
            ))),
        }
    }

    fn expect_planes(&self, planes: &CpuPlanes, expected: usize) -> Result<(), MediaError> {
        if planes.len() != expected {
            return Err(MediaError::InvalidData(format!(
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
    ) -> Result<(), MediaError> {
        self.check_plane(planes, index, min_row_bytes, rows)?;
        let Some(plane) = planes.plane(index) else {
            return Err(MediaError::InvalidData(format!(
                "frame format {} requires plane {index}",
                self.format
            )));
        };
        if !plane.stride.is_multiple_of(stride_alignment) {
            return Err(MediaError::InvalidData(format!(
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
    ) -> Result<(), MediaError> {
        let Some(plane) = planes.plane(index) else {
            return Err(MediaError::InvalidData(format!(
                "frame format {} requires plane {index}",
                self.format
            )));
        };
        if plane.stride < min_row_bytes {
            return Err(MediaError::InvalidData(format!(
                "plane {index} stride {} is smaller than required {min_row_bytes}",
                plane.stride
            )));
        }
        let required = plane.stride.saturating_mul(rows);
        if plane.data.len() < required {
            return Err(MediaError::InvalidData(format!(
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
    pub fn from_gpu_surface(meta: FrameMeta, surface: ExternalSurface) -> Self {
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
    pub fn validate_layout(&self) -> Result<(), MediaError> {
        match &self.payload {
            FramePayload::Cpu(planes) => self.meta.validate_planes(planes),
            FramePayload::Gpu(surface) => {
                if self.meta.width == 0 || self.meta.height == 0 {
                    return Err(MediaError::InvalidData(
                        "decoded frame must have positive dimensions".to_owned(),
                    ));
                }
                if surface.width != self.meta.width
                    || surface.height != self.meta.height
                    || surface.format != self.meta.format
                {
                    return Err(MediaError::InvalidData(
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
    pub fn try_new(offsets: &[i32]) -> Result<Self, MediaError> {
        if offsets.is_empty() || offsets.len() > MAX_FRAME_OFFSETS {
            return Err(MediaError::InvalidData(format!(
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
    pub fn frame_for_offset(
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
    pub fn into_current(mut self, offsets: FrameOffsets) -> Result<VideoFrame, MediaError> {
        if let Some(idx) = offsets.as_slice().iter().position(|&offset| offset == 0)
            && idx < self.frames.len()
        {
            return Ok(self.frames.swap_remove(idx));
        }
        self.frames
            .drain(..)
            .next()
            .ok_or_else(|| MediaError::Decode("frame set returned zero frames".to_owned()))
    }
}

pub(crate) const DEFAULT_L2_BYTES: usize = 512 * 1024 * 1024;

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
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError>;

    /// One result per request, in layer order. Asynchronous providers can submit before waiting.
    fn frames_batch(&mut self, requests: &[FrameRequest<'_>]) -> Vec<Result<FrameSet, MediaError>> {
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

/// Errors returned by the media crate.
#[derive(Debug, Error)]
pub enum MediaError {
    #[error("media probe failed for {path}: {message}")]
    Probe { path: String, message: String },

    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),

    #[error("decode failed: {0}")]
    Decode(String),

    #[error("unsupported media: {0}")]
    Unsupported(String),

    #[error("invalid media data: {0}")]
    InvalidData(String),

    #[error("asset not found: {0}")]
    AssetNotFound(AssetId),

    #[error("asset is offline/missing: {0}")]
    AssetOffline(AssetId),

    #[error("audio stream_index {0} not found")]
    AudioStreamNotFound(u32),

    #[error("executable not found: {0}")]
    ExecutableNotFound(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(String),

    #[error("request cancelled: {0}")]
    Cancelled(String),

    #[error("shared packet ring cursor stale: {0}")]
    PacketRingStale(String),

    #[error("core error: {0}")]
    Core(#[from] CoreError),

    #[error("media error: {0}")]
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::{
        ExternalSurface, FrameMeta, FrameOffsets, FramePayload, FrameSet, MAX_FRAME_OFFSETS,
        MediaError, Plane, VideoFrame,
    };
    use kerframe_core::{ColorMetadata, PixelFormat};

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
            Err(MediaError::InvalidData(_))
        ));

        let short_buffer = frame(2, 2, PixelFormat::Rgba, vec![Plane::new(vec![0; 12], 8)]);
        assert!(matches!(
            short_buffer.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let zero_size = frame(0, 2, PixelFormat::Rgba, vec![plane(2, 8)]);
        assert!(matches!(
            zero_size.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let missing_uv = frame(4, 4, PixelFormat::Nv12, vec![plane(4, 4)]);
        assert!(matches!(
            missing_uv.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let bad_p010_y_stride = frame(
            4,
            4,
            PixelFormat::P010,
            vec![Plane::new(vec![0; 4 * 9], 9), plane(2, 8)],
        );
        assert!(matches!(
            bad_p010_y_stride.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let bad_p010_uv_stride = frame(
            4,
            4,
            PixelFormat::P010,
            vec![plane(4, 8), Plane::new(vec![0; 2 * 10], 10)],
        );
        assert!(matches!(
            bad_p010_uv_stride.validate_layout(),
            Err(MediaError::InvalidData(_))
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
            Err(MediaError::InvalidData(_))
        ));

        let unsupported = frame(2, 2, PixelFormat::Other("yuv411p".to_owned()), vec![]);
        assert!(matches!(
            unsupported.validate_layout(),
            Err(MediaError::Unsupported(_))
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
            Err(MediaError::InvalidData(_))
        ));
    }

    #[test]
    fn frame_offsets_and_frame_set_preserve_index_order() -> Result<(), MediaError> {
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

/// Default frame rate assigned to probed image sequences without explicit fps metadata.
pub const DEFAULT_IMAGE_SEQUENCE_FPS: Rational = Rational::new(30, 1);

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

use std::ops::DerefMut;
use std::sync::{Mutex, Weak};

const DEFAULT_MAX_POOLED_BUFFERS: usize = 24;
const DEFAULT_MAX_POOLED_BYTES: usize = 64 * 1024 * 1024;

/// Allocation and reuse statistics for a [`ByteBufferPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BufferPoolStats {
    pub allocations: u64,
    pub reuses: u64,
    pub pooled_buffers: usize,
    pub pooled_bytes: usize,
}

#[derive(Debug)]
struct PoolInner {
    max_buffers: usize,
    max_bytes: usize,
    buffers: Vec<Vec<u8>>,
    pooled_bytes: usize,
    allocations: u64,
    reuses: u64,
}

impl PoolInner {
    fn new(max_buffers: usize, max_bytes: usize) -> Self {
        Self {
            max_buffers,
            max_bytes,
            buffers: Vec::new(),
            pooled_bytes: 0,
            allocations: 0,
            reuses: 0,
        }
    }

    fn take_best_fit(&mut self, min_cap: usize) -> Option<Vec<u8>> {
        // Bound max reused capacity so tiny allocations never pin multi-megabyte 4K plane buffers.
        let max_cap = min_cap
            .saturating_mul(2)
            .max(min_cap.saturating_add(65_536));
        if let Some((best_idx, _)) = self
            .buffers
            .iter()
            .enumerate()
            .filter(|(_, buf)| buf.capacity() >= min_cap && buf.capacity() <= max_cap)
            .min_by_key(|(_, buf)| buf.capacity())
        {
            let mut buf = self.buffers.swap_remove(best_idx);
            self.pooled_bytes = self.pooled_bytes.saturating_sub(buf.capacity());
            self.reuses = self.reuses.saturating_add(1);
            buf.clear();
            return Some(buf);
        }
        self.allocations = self.allocations.saturating_add(1);
        None
    }

    fn stats(&self) -> BufferPoolStats {
        BufferPoolStats {
            allocations: self.allocations,
            reuses: self.reuses,
            pooled_buffers: self.buffers.len(),
            pooled_bytes: self.pooled_bytes,
        }
    }

    fn return_buffer(&mut self, mut buf: Vec<u8>) {
        let cap = buf.capacity();
        if cap == 0
            || self.max_buffers == 0
            || self.max_bytes == 0
            || self.buffers.len() >= self.max_buffers
            || self.pooled_bytes.saturating_add(cap) > self.max_bytes
        {
            return;
        }
        buf.clear();
        self.pooled_bytes = self.pooled_bytes.saturating_add(cap);
        self.buffers.push(buf);
    }
}

/// Bounded thread-safe pool of reusable `Vec<u8>` scratch/plane buffers.
#[derive(Debug, Clone)]
pub struct ByteBufferPool {
    inner: Arc<Mutex<PoolInner>>,
}

impl Default for ByteBufferPool {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_POOLED_BUFFERS, DEFAULT_MAX_POOLED_BYTES)
    }
}

impl ByteBufferPool {
    /// Creates a buffer pool retaining at most `max_buffers` buffers and `max_bytes` total capacity.
    #[must_use]
    pub fn new(max_buffers: usize, max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PoolInner::new(max_buffers, max_bytes))),
        }
    }

    fn checkout_with(
        &self,
        min_cap: usize,
        fill_reused: impl FnOnce(&mut Vec<u8>),
        allocate_new: impl FnOnce() -> Vec<u8>,
    ) -> PooledBuffer {
        let reused = self
            .inner
            .lock()
            .ok()
            .and_then(|mut guard| guard.take_best_fit(min_cap))
            .map(|mut buf| {
                fill_reused(&mut buf);
                buf
            });
        PooledBuffer {
            data: Some(reused.unwrap_or_else(allocate_new)),
            pool: Some(Arc::downgrade(&self.inner)),
        }
    }

    /// Checks out a zeroed buffer of exact logical length `len`, reusing a pooled allocation when one fits.
    #[must_use]
    pub fn checkout(&self, len: usize) -> PooledBuffer {
        self.checkout_with(len, |buf| buf.resize(len, 0), || vec![0u8; len])
    }

    /// Checks out a buffer of exact length `len` initialized in-place without pre-zeroing;
    /// on error, length remains `0` so no uninitialized bytes are exposed or retained.
    ///
    /// # Safety
    ///
    /// If `fill` returns `Ok(())`, it must have initialized every byte of the passed
    /// `&mut [MaybeUninit<u8>]` slice.
    #[expect(
        unsafe_code,
        reason = "sets Vec length to `len` only after caller upholds the `fill` initialization contract"
    )]
    pub(crate) unsafe fn checkout_init<E>(
        &self,
        len: usize,
        fill: impl FnOnce(&mut [std::mem::MaybeUninit<u8>]) -> Result<(), E>,
    ) -> Result<PooledBuffer, E> {
        let buf = self
            .inner
            .lock()
            .ok()
            .and_then(|mut guard| guard.take_best_fit(len))
            .unwrap_or_else(|| Vec::with_capacity(len));
        let mut pooled = PooledBuffer {
            data: Some(buf),
            pool: Some(Arc::downgrade(&self.inner)),
        };
        if let Some(vec) = pooled.data.as_mut() {
            vec.clear();
            vec.reserve(len);
            let spare = &mut vec.spare_capacity_mut()[..len];
            fill(spare)?;
            // SAFETY: `fill` succeeded and initialized all `len` bytes of `spare`.
            unsafe {
                vec.set_len(len);
            }
        }
        Ok(pooled)
    }

    /// Checks out an empty buffer with capacity at least `min_cap` (reusing a bounded pooled
    /// allocation when available) and lets `fill` write directly without pre-zeroing bytes.
    pub fn checkout_fill<E>(
        &self,
        min_cap: usize,
        fill: impl FnOnce(&mut Vec<u8>) -> Result<(), E>,
    ) -> Result<PooledBuffer, E> {
        let buf = self
            .inner
            .lock()
            .ok()
            .and_then(|mut guard| guard.take_best_fit(min_cap))
            .unwrap_or_else(|| Vec::with_capacity(min_cap));
        let mut pooled = PooledBuffer {
            data: Some(buf),
            pool: Some(Arc::downgrade(&self.inner)),
        };
        if let Some(vec) = pooled.data.as_mut() {
            vec.clear();
            fill(vec)?;
        }
        Ok(pooled)
    }

    /// Checks out a buffer and fills it by copying `slice` without redundant zero-initialization.
    #[must_use]
    pub fn checkout_copy(&self, slice: &[u8]) -> PooledBuffer {
        let buf = self
            .inner
            .lock()
            .ok()
            .and_then(|mut guard| guard.take_best_fit(slice.len()))
            .map_or_else(
                || slice.to_vec(),
                |mut reused| {
                    reused.extend_from_slice(slice);
                    reused
                },
            );
        PooledBuffer {
            data: Some(buf),
            pool: Some(Arc::downgrade(&self.inner)),
        }
    }

    /// Returns current allocation, reuse and free-list statistics.
    #[must_use]
    pub fn stats(&self) -> BufferPoolStats {
        self.inner
            .lock()
            .map_or_else(|_| BufferPoolStats::default(), |guard| guard.stats())
    }
}

/// Checked-out buffer that returns its backing capacity to the originating [`ByteBufferPool`] on drop.
#[derive(Debug)]
pub struct PooledBuffer {
    data: Option<Vec<u8>>,
    pool: Option<Weak<Mutex<PoolInner>>>,
}

impl PooledBuffer {
    /// Returns the raw byte slice.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        self.data.as_deref().unwrap_or(&[])
    }

    /// Returns the mutable raw byte slice.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.data.as_deref_mut().unwrap_or(&mut [])
    }

    /// Returns the current buffer capacity in bytes.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.data.as_ref().map_or(0, Vec::capacity)
    }
}

impl Deref for PooledBuffer {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for PooledBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

impl PartialEq for PooledBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for PooledBuffer {}

impl Drop for PooledBuffer {
    fn drop(&mut self) {
        let Some(buf) = self.data.take() else {
            return;
        };
        let Some(pool) = self.pool.take().and_then(|weak| weak.upgrade()) else {
            return;
        };
        if let Ok(mut guard) = pool.lock() {
            guard.return_buffer(buf);
        }
    }
}

/// One planar buffer paired with its row stride in bytes, backed by [`ByteBufferPool`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PooledPlane {
    pub(crate) data: PooledBuffer,
    pub(crate) stride: usize,
}

impl PooledPlane {
    /// Creates a pooled plane view from checked-out bytes and row stride.
    #[must_use]
    pub(crate) fn new(data: PooledBuffer, stride: usize) -> Self {
        Self { data, stride }
    }
}

#[cfg(test)]
mod buffer_pool_tests {
    use super::ByteBufferPool;

    #[test]
    fn buffer_pool_reuses_dropped_buffers_and_bounds_capacity() {
        let pool = ByteBufferPool::new(2, 128);
        {
            let _a = pool.checkout(32);
            let _b = pool.checkout(64);
            assert_eq!(pool.stats().allocations, 2);
            assert_eq!(pool.stats().reuses, 0);
        }
        assert_eq!(pool.stats().pooled_buffers, 2);

        let reused = pool.checkout(48);
        assert_eq!(reused.len(), 48);
        assert!(reused.capacity() >= 64);
        assert_eq!(pool.stats().allocations, 2);
        assert_eq!(pool.stats().reuses, 1);
    }

    #[test]
    fn buffer_pool_drops_oversized_buffers_on_return() {
        let pool = ByteBufferPool::new(2, 64);
        {
            let _oversized = pool.checkout(256);
        }
        assert_eq!(pool.stats().pooled_buffers, 0);
        assert_eq!(pool.stats().pooled_bytes, 0);
    }

    #[test]
    fn buffer_pool_rejects_huge_mismatch_and_handles_dropped_pool() {
        let pool = ByteBufferPool::new(4, 16 * 1024 * 1024);
        {
            let _large = pool.checkout(4 * 1024 * 1024);
        }
        assert_eq!(pool.stats().pooled_buffers, 1);

        // Small 64-byte request must not hijack the pooled 4 MiB buffer.
        let small = pool.checkout(64);
        assert!(small.capacity() < 4 * 1024 * 1024);
        assert_eq!(pool.stats().allocations, 2);
        assert_eq!(pool.stats().reuses, 0);
        assert_eq!(pool.stats().pooled_buffers, 1);

        // Weak pool drop before PooledBuffer drop must not panic or corrupt memory.
        drop(pool);
        drop(small);
    }

    #[test]
    #[expect(
        unsafe_code,
        reason = "verifies unsafe `checkout_init` contract for both error abort and full init"
    )]
    fn checkout_init_populates_exact_len_and_keeps_error_buffers_empty() {
        let pool = ByteBufferPool::new(2, 4096);
        // SAFETY: closure returns `Err`, so `checkout_init` leaves length at `0`.
        let err = unsafe {
            pool.checkout_init(16, |dst| {
                dst[0].write(0xaa);
                Err::<(), &str>("boom")
            })
        };
        assert_eq!(err.unwrap_err(), "boom");
        // Failed fill returned an empty buffer that is reused without exposing partial bytes.
        assert_eq!(pool.stats().pooled_buffers, 1);

        // SAFETY: loop writes every element in `dst` before returning `Ok(())`.
        let ok = unsafe {
            pool.checkout_init(16, |dst| {
                for (i, slot) in dst.iter_mut().enumerate() {
                    slot.write(u8::try_from(i).unwrap_or(0));
                }
                Ok::<(), &str>(())
            })
        }
        .unwrap();
        assert_eq!(pool.stats().reuses, 1);
        assert_eq!(ok.len(), 16);
        assert_eq!(&ok[..4], &[0, 1, 2, 3]);
    }
}

use std::os::raw::c_int;
use std::ptr::NonNull;
use std::slice;

use rsmpeg::avutil::AVFrame;
use rsmpeg::ffi;

pub(crate) enum FrameOwnerError {
    InvalidData(String),
    Decode(String),
}

pub(crate) const MAX_FRAME_PLANES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PlaneSpan {
    pub stride: usize,
    pub byte_len: usize,
}

/// Reference-counted read-only FFmpeg `AVFrame` keeping decoded plane buffers alive without copying.
pub(crate) struct OwnedAvFrame {
    raw: NonNull<ffi::AVFrame>,
    spans: [PlaneSpan; MAX_FRAME_PLANES],
    plane_count: usize,
}

impl std::fmt::Debug for OwnedAvFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedAvFrame")
            .field("plane_count", &self.plane_count)
            .field("spans", &&self.spans[..self.plane_count])
            .finish()
    }
}

// SAFETY: `OwnedAvFrame` uniquely owns an `AVFrame` whose pixel storage uses FFmpeg's thread-safe
// atomic `AVBufferRef` reference counters (`av_buffer_ref`/`av_buffer_unref`) and is never mutated
// after `try_from_av_frame` validates non-null, positive-stride bounds.
unsafe impl Send for OwnedAvFrame {}
// SAFETY: After construction, `OwnedAvFrame` grants strictly shared read-only `&[u8]` views over
// validated immutable plane regions and has no interior mutability.
unsafe impl Sync for OwnedAvFrame {}

impl Drop for OwnedAvFrame {
    fn drop(&mut self) {
        let mut ptr = self.raw.as_ptr();
        // SAFETY: `self.raw` was returned by `av_frame_alloc` and is owned exclusively by this wrapper.
        unsafe {
            ffi::av_frame_free(&mut ptr);
        }
    }
}

impl OwnedAvFrame {
    /// Captures a read-only zero-copy reference to `src` when all planes satisfy stride, alignment
    /// and `AVBufferRef` bounds; returns `Ok(None)` when copying via `ByteBufferPool` is required.
    pub(crate) fn try_from_av_frame(
        src: &AVFrame,
        layout: &[(usize, usize, usize)],
    ) -> Result<Option<Self>, FrameOwnerError> {
        if layout.is_empty() || layout.len() > MAX_FRAME_PLANES {
            return Err(FrameOwnerError::InvalidData(format!(
                "unsupported plane count {} for OwnedAvFrame",
                layout.len()
            )));
        }
        if !validate_av_frame_planes(src.as_ptr(), layout)? {
            return Ok(None);
        }

        // SAFETY: `av_frame_alloc` takes no pointers and returns either NULL or an initialized `AVFrame`.
        let allocated = unsafe { ffi::av_frame_alloc() };
        let Some(raw) = NonNull::new(allocated) else {
            return Err(FrameOwnerError::Decode(
                "av_frame_alloc returned NULL".to_owned(),
            ));
        };
        let mut owned = Self {
            raw,
            spans: [PlaneSpan::default(); MAX_FRAME_PLANES],
            plane_count: 0,
        };

        // SAFETY: `owned.raw` is a fresh allocated `AVFrame` and `src.as_ptr()` is valid for reading.
        let ret = unsafe { ffi::av_frame_ref(owned.raw.as_ptr(), src.as_ptr()) };
        if ret < 0 {
            return Err(FrameOwnerError::Decode(format!(
                "av_frame_ref failed with code {ret}"
            )));
        }

        if !populate_spans(&mut owned, layout)? {
            return Ok(None);
        }
        Ok(Some(owned))
    }

    pub(crate) fn plane_count(&self) -> usize {
        self.plane_count
    }

    pub(crate) fn plane_slice(&self, index: usize) -> Option<(&[u8], usize)> {
        if index >= self.plane_count {
            return None;
        }
        let span = self.spans[index];
        // SAFETY: `populate_spans` verified `raw.data[index]` is non-null and points to at least
        // `span.byte_len` readable bytes inside its `AVBufferRef`, kept alive by `self.raw`.
        let ptr = unsafe { (*self.raw.as_ptr()).data[index] };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` points within the active immutable `AVBufferRef` for `span.byte_len` bytes.
        let data = unsafe { slice::from_raw_parts(ptr, span.byte_len) };
        Some((data, span.stride))
    }

    pub(crate) fn total_bytes(&self) -> usize {
        let mut total = size_of::<ffi::AVFrame>();
        let mut seen_buffers = [0usize; MAX_FRAME_PLANES];
        let mut seen_count = 0usize;
        for index in 0..self.plane_count {
            let Ok(plane_idx) = c_int::try_from(index) else {
                total = total.saturating_add(self.spans[index].byte_len);
                continue;
            };
            // SAFETY: `self.raw` owns an initialized `AVFrame` and `plane_idx < MAX_FRAME_PLANES`.
            let buf_ptr = unsafe { ffi::av_frame_get_plane_buffer(self.raw.as_ptr(), plane_idx) };
            if buf_ptr.is_null() {
                total = total.saturating_add(self.spans[index].byte_len);
                continue;
            }
            // SAFETY: `av_frame_get_plane_buffer` returned a valid non-null `AVBufferRef*`.
            let buf = unsafe { &*buf_ptr };
            let addr = buf.data as usize;
            if !seen_buffers[..seen_count].contains(&addr) {
                if seen_count < MAX_FRAME_PLANES {
                    seen_buffers[seen_count] = addr;
                    seen_count += 1;
                }
                total = total.saturating_add(buf.size.max(self.spans[index].byte_len));
            }
        }
        total
    }
}

fn populate_spans(
    owned: &mut OwnedAvFrame,
    layout: &[(usize, usize, usize)],
) -> Result<bool, FrameOwnerError> {
    if !validate_av_frame_planes(owned.raw.as_ptr(), layout)? {
        return Ok(false);
    }
    for (index, &(_, rows, _)) in layout.iter().enumerate() {
        // SAFETY: `validate_av_frame_planes` verified non-null `raw` and positive `linesize[index]`.
        let linesize = unsafe { (*owned.raw.as_ptr()).linesize[index] };
        let stride = usize::try_from(linesize)
            .map_err(|_| FrameOwnerError::InvalidData(format!("plane {index} negative stride")))?;
        let byte_len = stride
            .checked_mul(rows)
            .ok_or_else(|| FrameOwnerError::InvalidData("plane byte length overflow".to_owned()))?;
        owned.spans[index] = PlaneSpan { stride, byte_len };
    }
    owned.plane_count = layout.len();
    Ok(true)
}

fn validate_av_frame_planes(
    frame_ptr: *const ffi::AVFrame,
    layout: &[(usize, usize, usize)],
) -> Result<bool, FrameOwnerError> {
    for (index, &(min_row_bytes, rows, stride_alignment)) in layout.iter().enumerate() {
        if rows == 0 {
            return Err(FrameOwnerError::InvalidData(format!(
                "plane {index} row count must be positive"
            )));
        }
        // SAFETY: Caller passes a valid non-null `*const AVFrame`.
        let frame_ref = unsafe { &*frame_ptr };
        let ptr = frame_ref.data[index];
        if ptr.is_null() {
            return Err(FrameOwnerError::InvalidData(format!(
                "missing plane {index} pointer on decoded AVFrame"
            )));
        }
        let linesize = frame_ref.linesize[index];
        if linesize <= 0 {
            return Ok(false);
        }
        let Ok(stride) = usize::try_from(linesize) else {
            return Ok(false);
        };
        if stride < min_row_bytes
            || (stride_alignment > 1 && !stride.is_multiple_of(stride_alignment))
        {
            return Ok(false);
        }
        let Some(required_bytes) = stride.checked_mul(rows) else {
            return Err(FrameOwnerError::InvalidData(
                "plane byte size overflows usize".to_owned(),
            ));
        };

        let Ok(plane_idx) = c_int::try_from(index) else {
            return Ok(false);
        };
        // SAFETY: `frame_ptr` is valid and `plane_idx` is a valid non-negative plane index.
        let buf_ptr = unsafe { ffi::av_frame_get_plane_buffer(frame_ptr, plane_idx) };
        if buf_ptr.is_null() {
            return Ok(false);
        }
        // SAFETY: `av_frame_get_plane_buffer` returned a non-null `AVBufferRef*` belonging to `frame_ptr`.
        let buf = unsafe { &*buf_ptr };
        let buf_start = buf.data as usize;
        let plane_start = ptr as usize;
        let Some(buf_end) = buf_start.checked_add(buf.size) else {
            return Ok(false);
        };
        let Some(plane_end) = plane_start.checked_add(required_bytes) else {
            return Ok(false);
        };
        if buf_start == 0 || plane_start < buf_start || plane_end > buf_end {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod frame_owner_tests {
    use super::OwnedAvFrame;
    use rsmpeg::avutil::AVFrame;
    use rsmpeg::ffi;

    #[test]
    fn negative_linesize_and_missing_av_buffer_trigger_fallback_and_total_bytes_includes_frame_overhead()
     {
        let mut backed = AVFrame::new();
        backed.set_format(ffi::AV_PIX_FMT_RGBA);
        backed.set_width(8);
        backed.set_height(4);
        assert!(backed.alloc_buffer().is_ok());

        // Real backed AVFrame succeeds and accounts for AVFrame struct + AVBufferRef size.
        let owned = OwnedAvFrame::try_from_av_frame(&backed, &[(32, 4, 1)])
            .ok()
            .flatten()
            .expect("backed RGBA AVFrame must wrap zero-copy");
        assert!(owned.total_bytes() >= size_of::<ffi::AVFrame>() + backed.linesize[0] as usize * 4);
        assert_eq!(owned.plane_count(), 1);
        assert!(owned.plane_slice(0).is_some());

        // Negative linesize falls back cleanly (`Ok(None)`).
        let mut neg = AVFrame::new();
        let mut scratch = [0u8; 64];
        // SAFETY: Setting synthetic negative linesize in unit test to verify `validate_av_frame_planes`.
        let neg_raw = unsafe { &mut *neg.as_mut_ptr() };
        // SAFETY: `scratch` is 64 bytes, so offset 32 remains inside the test array.
        let scratch_data = unsafe { scratch.as_mut_ptr().add(32) };
        neg_raw.data[0] = scratch_data;
        neg_raw.linesize[0] = -16;
        assert!(matches!(
            OwnedAvFrame::try_from_av_frame(&neg, &[(16, 2, 1)]),
            Ok(None)
        ));
        // Prevent av_frame_free from reading non-AVBufferRef pointer; it only frees buf[], not data[].

        // Positive linesize without AVBufferRef (`buf[0] == null`) also triggers fallback (`Ok(None)`).
        let mut unbacked = AVFrame::new();
        // SAFETY: Non-null data[0] + positive linesize with null `buf[0]` simulates unmanaged FFmpeg buffers.
        let unbacked_raw = unsafe { &mut *unbacked.as_mut_ptr() };
        unbacked_raw.data[0] = scratch.as_mut_ptr();
        unbacked_raw.linesize[0] = 16;
        assert!(matches!(
            OwnedAvFrame::try_from_av_frame(&unbacked, &[(16, 2, 1)]),
            Ok(None)
        ));
    }
}
