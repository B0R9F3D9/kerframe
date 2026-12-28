//! `wgpu` offscreen compositor, WGSL shaders and video export pipeline for Kerframe.
//!
//! The renderer is shared by GUI preview, MCP `render_frame`, background export and headless
//! golden tests (100% WYSIWYG): every path composites the same way into a linear-light,
//! premultiplied `Rgba16Float` work texture using pure WGSL shaders from the workspace
//! `shaders/` directory (`include_str!`, no WESL), driven by the caller's `wgpu::Device` and
//! `wgpu::Queue`.
//!
//! # Quick start
//!
//! ```
//! use kerframe_core::{CanvasSettings, Project, Rational};
//! use kerframe_media::{FrameProvider, FrameRequest, FrameSet, MediaError};
//! use kerframe_render::{Compositor, RenderDevice};
//!
//! struct NoFrames;
//! impl FrameProvider for NoFrames {
//!     fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
//!         Err(MediaError::Other("no media".to_owned()))
//!     }
//! }
//!
//! if let Ok(gpu) = RenderDevice::new_headless() {
//!     let compositor = Compositor::new(&gpu.device)?;
//!     let project = Project::new(CanvasSettings {
//!         width: 320,
//!         height: 180,
//!         fps: Rational::new(30, 1),
//!         sample_rate: 48_000,
//!         color_space: kerframe_core::ColorSpace::Bt709,
//!     });
//!     let mut provider = NoFrames;
//!     // Empty timeline: transparent canvas -> opaque black NV12 (Y=16, UV=128).
//!     let nv12 = compositor.render_nv12_on(&gpu, &project, 0, &mut provider, 320, 180)?;
//!     assert_eq!(nv12.y.len(), 320 * 180);
//!     assert_eq!(nv12.y[0], 16);
//!     assert_eq!(nv12.uv[0], 128);
//! }
//! # Ok::<(), kerframe_render::RenderError>(())
//! ```
//!
//! # Public API overview
//!
//! - [`RenderDevice`] — owns a headless `wgpu::Device`/`Queue`/`AdapterInfo` for export, MCP
//!   `render_frame` and tests.
//! - [`Compositor`] — builds cached pipelines on a borrowed `Device` and renders RGBA8 sRGB,
//!   NV12 or 10-bit planar YUV420 frames (`render_rgba8`, `render_nv12`, `render_yuv420p10`,
//!   plus `_on(&RenderDevice, ..)` conveniences and `render_frame_rgba8` for MCP `max_width`).
//! - [`scene`] — GPU-free scene preparation, placeholder fallback and transform/crop geometry.
//! - [`color`] — CPU color math: matrix/range fallback rules, transfer functions, premultiply.
//! - [`frames`] — [`RgbaFrame`], [`Nv12Frame`], [`Yuv420p10Frame`] output containers.
//! - [`export`] — [`export_video`], [`export_video_with_options`], [`plan_export`],
//!   [`ExportPlan`], [`ExportReport`], [`ExportTimings`], [`ExportOptions`].
//! - [`AudioSampleSource`] — object-safe timeline PCM contract for native export.
//! - [`RenderError`] — `thiserror` error enum for every failure path.
//!
//! # Coordinate, color and layer semantics
//!
//! - Positions are normalized to the canvas center (`(0, 0)` center, `(-1, -1)` top-left,
//!   `(+1, +1)` bottom-right, `+x` right, `+y` down, unclamped). Scale `1.0` is a `contain`
//!   fit of the source dimensions (asset metadata, never proxy resolution) into the canvas.
//! - Anchor is a fraction of the local logical layer bounds; the anchor point lands at the
//!   canvas position and scale/clockwise-rotation degrees act around it.
//! - Crop fractions trim the untransformed logical layer (`[left, 1-right] x [top, 1-bottom]`
//!   geometry and matching texture UVs) without stretching. The layer shader clamps display UVs
//!   to the crop rectangle inset by half a displayed-orientation texel (swapping texture axes for
//!   90/270-degree display rotation) so bilinear/mip sampling never bleeds pixels outside the
//!   crop across the layer edge.
//! - Rounded corners and borders are SDF shapes sized as fractions of the cropped quad's
//!   minimum dimension. Screen-pixel anti-aliasing derives the local-to-output scale from screen
//!   derivatives (robust to rotation and non-uniform scale/PAR). The border is composited over
//!   the layer source (`border_over + source * (1 - border_over.a)`), then multiplied by outer
//!   coverage, so a semi-transparent border reveals the source instead of punching a hole and
//!   fades smoothly to zero as border width approaches zero. Opacity is clamped to `[0, 1]`
//!   before multiplying premultiplied RGB and alpha.
//! - The layer shader is specialized through WGSL `override` constants into a `FAST_PATH`
//!   pipeline for `radius == 0 && border_width == 0 && !placeholder`, a general SDF/border
//!   pipeline and a placeholder pipeline (no texture fetch) for every draw path, using a
//!   4-vertex triangle strip and layer parameters packed into one per-frame read-only storage
//!   buffer indexed by `instance_index`. Downscaled layer textures (including PiP and high
//!   resolution sources) get a scale-limited mip chain generated on the GPU (linear 2x2), and the shared
//!   sampler uses linear min/mip filtering with 8x anisotropic clamping.
//! - Blend modes Normal / Add / Screen use cached specialized premultiplied blend-state
//!   pipelines. Multiply
//!   over a guaranteed-opaque full-canvas backdrop (`Da == 1`, tracked per scene) uses a
//!   fixed-function pipeline (`color src_factor = Dst`, `dst_factor = OneMinusSrcAlpha`;
//!   `alpha One / OneMinusSrcAlpha`) with no extra passes or textures. Multiply over a
//!   non-opaque backdrop (`Da < 1`) copies only the layer's screen-space AABB from the work
//!   texture into a small scratch texture and evaluates the W3C premultiplied formula
//!   (`Co = S*(1-Da) + S*D + D*(1-Sa)`, `Ao = Sa + Da*(1-Sa)`) directly in the Layer
//!   Uber-Shader with blending disabled; there is no full-resolution intermediate, ping-pong
//!   work texture or composite pass. Tracks are composited bottom-to-top; only enabled clips
//!   active at `timeline_start <= time_us < timeline_end` are drawn. Asset display rotation
//!   metadata (`rotation_deg`, normalized modulo 360) swaps displayed dimensions and remaps UVs
//!   so rotated sources render upright.
//! - Input conversion produces linear premultiplied `Rgba16Float` layer textures for YUV/P010/
//!   Gray/YUVA and semi-transparent RGBA-family frames. Fully opaque RGBA/BGRA frames bypass the
//!   convert pass and upload directly to `Rgba8UnormSrgb` / `Bgra8UnormSrgb` textures (hardware
//!   sRGB decode; premultiply is the identity). Converted layer textures are kept in a bounded
//!   per-compositor VRAM LRU cache keyed by asset id, requested/returned timestamps, dimensions,
//!   pixel format, color metadata and a cheap content fingerprint. The single `Rgba16Float` work
//!   texture is cleared by folding `LoadOp::Clear` into the first layer draw (a standalone clear
//!   pass runs only for empty/skipped frames; `wgpu` 27 has no `DontCare`). The work texture
//!   and Multiply backdrop scratch texture are reused across frames inside the `Compositor`
//!   (recreated only on canvas resize / AABB growth), cached layer textures drop their
//!   texture views on LRU eviction, and pending staging readbacks unmap their buffers on every
//!   error/cancel/drop path.
//! - Output color contract: every SDR delivery format uses the exact display-referred sRGB
//!   OETF (`RGBA8` straight alpha with unpremultiply threshold `a > 1/512`; `NV12` and 10-bit
//!   planar YUV use sRGB-encoded R'G'B' with BT.709 luma-matrix coefficients and limited-range
//!   codes 16..235/16..240 and 64..940/64..960). One compute shader (`shaders/output.wgsl`)
//!   reads the work texture once per pixel, applies left-sited (`AVCHROMA_LOC_LEFT`) chroma
//!   filtering, deterministic IGN dithering (+-0.495 code LSB with decorrelated U/V) and packs exact FFmpeg
//!   rawvideo bytes directly into a dense little-endian storage buffer (4x2-pixel threads in
//!   16x4 workgroups with a single f32 SoA halo exchange and one barrier, coalesced u32/vec2
//!   stores, no atomics/clear on aligned widths; atomic fallback only for `width % 4 == 2`). A single
//!   `copy_buffer_to_buffer` into a pooled `MAP_READ` staging buffer feeds readback; 10-bit
//!   codes are exact integers produced on the GPU (no half-float round-trip or CPU
//!   quantization).
//! - Missing media, provider/decode errors, invalid frames, frames exceeding device texture
//!   limits and Phase 1 text clips render a deterministic anti-aliased diagonal-stripe
//!   placeholder through the same layer shader. Requested output/project dimensions and dense
//!   output/staging buffer sizes are validated against `device.limits()` before resource
//!   creation, and render operations run inside a validation error scope returning
//!   [`RenderError::Validation`] instead of panicking.
//! - Current compositor limitations: clip effects/text are not fully rendered,
//!   and unsupported color spaces use the renderer's documented fallbacks.

pub mod audio;
pub mod color;
mod compositor;
pub mod device;
pub mod error;
pub mod export;
pub mod frames;
mod pipeline;
mod preview;
pub mod scene;
pub use pipeline::shaders;
pub mod still;
#[cfg(test)]
mod test_support;

pub use audio::AudioSampleSource;
pub use compositor::{BenchFrameTimings, BenchOutputFormat, Compositor, FramePaths, FrameTimings};
pub use device::RenderDevice;
pub use device::gpu_context::GpuContext;
pub use device::present::{PreviewPresentTracker, PreviewSlotLease};
pub use error::RenderError;
pub use export::{
    ExportOptions, ExportPlan, ExportReport, ExportTimings, RawVideoFormat, export_audio_only,
    export_video, export_video_prefetched, export_video_with_options, plan_export,
};
pub use frames::{Nv12Frame, P010Frame, RgbaFrame, Yuv420p10Frame, Yuv420pFrame};
pub use preview::{
    ClockSample, DEFAULT_VSYNC_INTERVAL, GpuPreviewImage, MasterClock, PREVIEW_QUEUE_DEPTH,
    PREVIEW_RING_SLOTS, PreviewBackend, PreviewFrame, PreviewImage, PreviewRenderer,
    PreviewRendererConfig, PreviewRequest, PreviewScale,
};
pub use scene::{
    LayerScreenGeometry, PreviewOverride, SampledColorGrade, SceneRenderOptions,
    compute_layer_screen_geometry, displayed_source_dimensions,
};
pub use still::{
    StillFormat, StillFrameResult, encode_still, export_still_frame, resolve_still_format,
};
pub use wgpu;
