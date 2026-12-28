//! Isolated export helpers on [`GpuContext`].

use std::sync::PoisonError;

use wgpu::{Device, Queue};

use super::gpu_context::GpuContext;
use crate::Compositor;

impl GpuContext {
    /// Runs `f` with this context's compositor locked and clears pooled export buffers afterwards.
    pub fn with_export_compositor<R>(
        &self,
        f: impl FnOnce(&Device, &Queue, &Compositor) -> R,
    ) -> R {
        let compositor = self
            .compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let result = f(&self.device, &self.queue, &compositor);
        compositor.clear_output_buffer_pool();
        result
    }
}
