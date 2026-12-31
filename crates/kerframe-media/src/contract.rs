//! Media-owned FFI frame backing and buffer pool on top of the FFI-free frame contract
//! (`kerframe_core::frames`).

#![expect(
    unsafe_code,
    reason = "FFmpeg AVFrame reference counting and verified AVBufferRef slice projection require unsafe FFI inside kerframe-media"
)]

use std::fmt;
use std::ops::Deref;
use std::os::raw::c_int;
use std::ptr::NonNull;
use std::slice;
use std::sync::Arc;

use rsmpeg::avutil::AVFrame;
use rsmpeg::ffi;

use kerframe_core::frames::CpuPlaneBacking;
pub use kerframe_core::frames::{
    CacheStats, CpuPlanes, DecodeStats, ExternalSurface, FrameError, FrameMeta, FrameOffsets,
    FramePayload, FrameProvider, FrameRequest, FrameSet, MAX_FRAME_OFFSETS, Plane, PlaneRef,
    VideoFrame,
};
use kerframe_core::{AssetId, CoreError, Rational};
use thiserror::Error;

pub(crate) const DEFAULT_L2_BYTES: usize = 512 * 1024 * 1024;

/// Default frame rate assigned to probed image sequences without explicit fps metadata.
pub const DEFAULT_IMAGE_SEQUENCE_FPS: Rational = Rational::new(30, 1);

/// Errors returned by the media crate.
#[derive(Debug, Error)]
pub enum MediaError {
    #[error("media probe failed for {path}: {message}")]
    Probe { path: String, message: String },

    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),

    #[error("decode failed: {0}")]
    Decode(String),

    #[error("unsupported color matrix: BT.2020 constant luminance")]
    UnsupportedConstantLuminance,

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

impl From<MediaError> for FrameError {
    fn from(error: MediaError) -> Self {
        match error {
            MediaError::AssetOffline(id) | MediaError::AssetNotFound(id) => Self::Offline(id),
            MediaError::Decode(message) => Self::Decode(message),
            MediaError::UnsupportedConstantLuminance => Self::UnsupportedConstantLuminance,
            MediaError::Unsupported(message) => Self::Unsupported(message),
            MediaError::InvalidData(message) => Self::InvalidData(message),
            MediaError::Cancelled(message) => Self::Cancelled(message),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<FrameError> for MediaError {
    fn from(error: FrameError) -> Self {
        match error {
            FrameError::Offline(id) => Self::AssetOffline(id),
            FrameError::Decode(message) => Self::Decode(message),
            FrameError::UnsupportedConstantLuminance => Self::UnsupportedConstantLuminance,
            FrameError::Unsupported(message) => Self::Unsupported(message),
            FrameError::InvalidData(message) => Self::InvalidData(message),
            FrameError::Cancelled(message) => Self::Cancelled(message),
            FrameError::Other(message) => Self::Other(message),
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

impl CpuPlaneBacking for PooledPlanes {
    fn len(&self) -> usize {
        self.planes.len()
    }

    fn plane(&self, index: usize) -> Option<PlaneRef<'_>> {
        self.planes.get(index).map(|plane| PlaneRef {
            data: plane.data.as_slice(),
            stride: plane.stride,
        })
    }

    fn total_bytes(&self) -> usize {
        self.planes.iter().fold(0usize, |total, plane| {
            total.saturating_add(plane.data.len())
        })
    }
}

#[derive(Debug)]
pub(crate) struct PooledPlanes {
    planes: Vec<PooledPlane>,
}

/// Wraps pooled planes into shared frame storage.
pub(crate) fn cpu_planes_from_pooled(planes: Vec<PooledPlane>) -> CpuPlanes {
    CpuPlanes::from_backing(Arc::new(PooledPlanes { planes }))
}

/// Wraps a reference-counted FFmpeg frame into shared frame storage.
pub(crate) fn cpu_planes_from_av_frame(frame: OwnedAvFrame) -> CpuPlanes {
    CpuPlanes::from_backing(Arc::new(frame))
}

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

impl fmt::Debug for OwnedAvFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

impl CpuPlaneBacking for OwnedAvFrame {
    fn len(&self) -> usize {
        self.plane_count()
    }

    fn plane(&self, index: usize) -> Option<PlaneRef<'_>> {
        self.plane_slice(index)
            .map(|(data, stride)| PlaneRef { data, stride })
    }

    fn total_bytes(&self) -> usize {
        OwnedAvFrame::total_bytes(self)
    }

    fn is_zero_copy_av_frame(&self) -> bool {
        true
    }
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
