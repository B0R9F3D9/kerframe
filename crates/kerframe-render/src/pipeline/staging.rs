//! Reusable `MAP_READ` staging buffer pool for dense output readback.

use std::sync::Mutex;

use crate::error::RenderError;

/// Reusable pool of `MAP_READ` staging buffers for dense output readback.
///
/// `Compositor` is documented to be constructed once per `wgpu::Device`, so pooled buffers are
/// always reused on the same device. Buffers are checked out for one render, mapped/read,
/// unmapped and returned to the pool; the pool keeps at most [`MAX_IDLE_STAGING`] buffers to
/// bound peak memory.
pub(crate) struct StagingPool {
    idle: Mutex<Vec<PooledStaging>>,
}

struct PooledStaging {
    buffer: wgpu::Buffer,
    capacity: u64,
}

/// Maximum number of idle staging buffers retained for reuse.
const MAX_IDLE_STAGING: usize = 4;

impl StagingPool {
    pub(crate) fn new() -> Self {
        Self {
            idle: Mutex::new(Vec::new()),
        }
    }

    /// Checks out a `MAP_READ` staging buffer with at least `size` bytes, reusing the smallest
    /// idle buffer that fits or allocating a new one.
    pub(crate) fn acquire(
        &self,
        device: &wgpu::Device,
        size: u64,
        label: &str,
    ) -> Result<(wgpu::Buffer, u64), RenderError> {
        if size == 0 {
            return Err(RenderError::Readback(
                "staging buffer size must be positive".to_owned(),
            ));
        }
        if size > device.limits().max_buffer_size {
            return Err(RenderError::InvalidConfig(format!(
                "{label} staging buffer requires {size} bytes, exceeding device max_buffer_size {}",
                device.limits().max_buffer_size
            )));
        }
        if let Ok(mut idle) = self.idle.lock() {
            let best = idle
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.capacity >= size)
                .min_by_key(|(_, entry)| entry.capacity)
                .map(|(index, _)| index);
            if let Some(index) = best {
                let entry = idle.swap_remove(index);
                return Ok((entry.buffer, entry.capacity));
            }
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok((buffer, size))
    }

    /// Returns an unmapped staging buffer to the idle pool (or drops it when the pool is full).
    pub(crate) fn release(&self, buffer: wgpu::Buffer, capacity: u64) {
        if let Ok(mut idle) = self.idle.lock()
            && idle.len() < MAX_IDLE_STAGING
        {
            idle.push(PooledStaging { buffer, capacity });
        }
    }

    /// Releases all idle staging buffers that are not currently checked out for a readback.
    pub(crate) fn clear_idle(&self) {
        if let Ok(mut idle) = self.idle.lock() {
            idle.clear();
        }
    }
}
