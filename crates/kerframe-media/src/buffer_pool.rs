//! Reusable host byte-buffer pool for planar repacking (`YUV420P10LE -> P010`) and `swscale` fallback.
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, Weak};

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
pub struct PooledPlane {
    pub data: PooledBuffer,
    pub stride: usize,
}

impl PooledPlane {
    /// Creates a pooled plane view from checked-out bytes and row stride.
    #[must_use]
    pub fn new(data: PooledBuffer, stride: usize) -> Self {
        Self { data, stride }
    }
}

#[cfg(test)]
mod tests {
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
