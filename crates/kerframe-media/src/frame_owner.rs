//! RAII read-only FFmpeg `AVFrame` wrapper for zero-copy CPU plane sharing.
#![expect(
    unsafe_code,
    reason = "FFmpeg AVFrame reference counting and verified AVBufferRef slice projection require unsafe FFI inside kerframe-media"
)]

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
mod tests {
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
        unsafe {
            let ptr = neg.as_mut_ptr();
            (*ptr).data[0] = scratch.as_mut_ptr().add(32);
            (*ptr).linesize[0] = -16;
        }
        assert!(matches!(
            OwnedAvFrame::try_from_av_frame(&neg, &[(16, 2, 1)]),
            Ok(None)
        ));
        // Prevent av_frame_free from reading non-AVBufferRef pointer; it only frees buf[], not data[].

        // Positive linesize without AVBufferRef (`buf[0] == null`) also triggers fallback (`Ok(None)`).
        let mut unbacked = AVFrame::new();
        // SAFETY: Non-null data[0] + positive linesize with null `buf[0]` simulates unmanaged FFmpeg buffers.
        unsafe {
            let ptr = unbacked.as_mut_ptr();
            (*ptr).data[0] = scratch.as_mut_ptr();
            (*ptr).linesize[0] = 16;
        }
        assert!(matches!(
            OwnedAvFrame::try_from_av_frame(&unbacked, &[(16, 2, 1)]),
            Ok(None)
        ));
    }
}
