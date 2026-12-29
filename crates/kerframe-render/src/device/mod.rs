//! Render device creation, shared GPU context and preview present scheduling.

mod diagnostics;
mod export;
pub use diagnostics::GpuDiagnosticDetails;
mod background;
#[cfg(test)]
mod cache_reset_tests;
pub mod gpu_context;
mod init;
pub mod present;

pub use init::DeviceLostHandler;
pub use init::RenderDevice;

use kerframe_core::frames::FrameProvider;
use kerframe_core::{Project, TimeUs};

use crate::compositor::{Compositor, le_bytes_to_u16, scaled_dimensions};
use crate::error::RenderError;
use crate::frames::{Nv12Frame, P010Frame, RgbaFrame, Yuv420p10Frame, Yuv420pFrame};
use crate::pipeline::output_pass::SurfaceOutputFormat;

impl Compositor {
    /// Convenience wrapper for [`Compositor::render_rgba8`] using a [`RenderDevice`].
    pub fn render_rgba8_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<RgbaFrame, RenderError> {
        self.render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Convenience wrapper for [`Compositor::render_nv12`] using a [`RenderDevice`].
    pub fn render_nv12_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Nv12Frame, RenderError> {
        self.render_nv12(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Convenience wrapper for [`Compositor::render_yuv420p`] using a [`RenderDevice`].
    pub fn render_yuv420p_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Yuv420pFrame, RenderError> {
        self.render_yuv420p(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Convenience wrapper for [`Compositor::render_p010le`] using a [`RenderDevice`].
    pub fn render_p010le_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<P010Frame, RenderError> {
        self.render_p010le(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Convenience wrapper for [`Compositor::render_yuv420p10`] using a [`RenderDevice`].
    pub fn render_yuv420p10_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Yuv420p10Frame, RenderError> {
        self.render_yuv420p10(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }

    /// Renders directly into Tier-1 NV12 GPU storage plane textures (`R8Unorm` + `Rg8Unorm`) and
    /// reads them back to validate hardware surface output against [`Compositor::render_nv12_on`].
    pub fn render_nv12_surface_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<Nv12Frame, RenderError> {
        let [y, uv] = self.render_surface_planes(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
            SurfaceOutputFormat::Nv12,
        )?;
        Ok(Nv12Frame {
            width,
            height,
            y,
            uv,
        })
    }

    /// Renders directly into Tier-1 P010 GPU storage plane textures (`R16Unorm` + `Rg16Unorm`) and
    /// reads them back to validate hardware surface output against [`Compositor::render_p010le_on`].
    pub fn render_p010_surface_on(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        width: u32,
        height: u32,
    ) -> Result<P010Frame, RenderError> {
        let [y_bytes, uv_bytes] = self.render_surface_planes(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
            SurfaceOutputFormat::P010,
        )?;
        Ok(P010Frame {
            width,
            height,
            y: le_bytes_to_u16(&y_bytes),
            uv: le_bytes_to_u16(&uv_bytes),
        })
    }

    /// Renders the frame for MCP/CLI with the canvas aspect ratio limited to `max_width`.
    ///
    /// `max_width = None` or `Some(0)` renders at the full project canvas resolution. Otherwise
    /// the width is clamped to `max_width` (never upscaled) and the height is rounded from the
    /// canvas aspect ratio (at least 1 pixel). RGBA8 output does not require even dimensions.
    pub fn render_frame_rgba8(
        &self,
        gpu: &RenderDevice,
        project: &Project,
        time_us: TimeUs,
        provider: &mut dyn FrameProvider,
        max_width: Option<u32>,
    ) -> Result<RgbaFrame, RenderError> {
        let (width, height) = scaled_dimensions(project, max_width)?;
        self.render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            project,
            time_us,
            provider,
            width,
            height,
        )
    }
}
