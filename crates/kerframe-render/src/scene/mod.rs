//! CPU-side scene preparation: walks the timeline at a given time, requests frames from the
//! [`kerframe_core::frames::FrameProvider`] contract, resolves placeholder fallbacks and computes each layer's
//! transform/crop affine geometry.
//!
//! This module is GPU-free so transform math, timing semantics and placeholder decisions can be
//! unit-tested without a device. The GPU compositor turns each [`PreparedLayer`] into a layer
//! texture (input convert or direct opaque RGBA/BGRA sRGB upload, cached by [`LayerFrameKey`])
//! plus a layer draw.
//!
//! Timeline rules implemented here:
//! - tracks are visited in `Timeline.tracks` order (bottom to top); `Audio` tracks are skipped;
//! - only enabled clips with `timeline_start <= time_us < timeline_end` are rendered;
//! - clip-local time is `time_us - timeline_start`; static images always request `t = 0`,
//!   other media request `source_in + round(local_time * speed)` via `kerframe_core::scale_time_us`;
//! - missing/offline assets, provider errors, invalid frames, unsupported formats and text
//!   clips (text rasterization arrives in a later phase) become deterministic placeholders.
//!
//! Geometry contract (`docs/ARCHITECTURE.md` 5.3):
//! - Geometry is computed from the project canvas logical dimensions (not the rounded output
//!   dimensions); clip-space coordinates are then rasterized into the requested output
//!   resolution with a uniform scale factor `output_scale` (geometric mean of the horizontal
//!   and vertical output/canvas ratios) used for screen-pixel SDF anti-aliasing.
//! - Display rotation: `asset.metadata.rotation_deg` follows FFmpeg's display-matrix convention
//!   (positive values rotate counter-clockwise for upright display, normalized modulo 360 and
//!   snapped to the nearest quarter turn). 90/270-degree rotations swap the displayed logical
//!   source dimensions; crop/anchor/transform apply to the upright displayed layer, and the
//!   layer shader remaps displayed UVs to the coded texture orientation.
//! - Logical layer bounds are the `contain` fit of the displayed source dimensions into the
//!   logical canvas;
//! - `crop` selects the visible sub-rectangle `[left, 1-right] x [top, 1-bottom]` of those
//!   untransformed logical bounds (content is trimmed, never stretched);
//! - `anchor` is a fraction of the full local layer bounds; the anchor point lands at canvas
//!   center plus `position * (canvas_w/2, canvas_h/2)` (`+x` right, `+y` down, unclamped);
//! - `scale` and clockwise `rotation` (degrees) are applied around the anchor.
//! - Missing/offline/oversized decoded frames and provider errors degrade to the deterministic
//!   placeholder instead of creating GPU resources beyond `device.limits()`.
//!
//! ```
//! use kerframe_core::{Crop, SampledTransform, Vec2};
//! use kerframe_render::scene::compute_geometry;
//!
//! let transform = SampledTransform {
//!     position: Vec2::ZERO,
//!     scale: 1.0,
//!     rotation: 0.0,
//!     anchor: Vec2::new(0.5, 0.5),
//!     opacity: 1.0,
//!     blend_mode: kerframe_core::BlendMode::Normal,
//!     fit: kerframe_core::FitMode::Contain,
//!     flip_x: false,
//!     flip_y: false,
//! };
//! let geometry = compute_geometry(320.0, 180.0, 320.0, 180.0, &transform, &Crop::NONE).unwrap();
//! assert!((geometry.quad_size[0] - 320.0).abs() < 1e-4);
//! assert!((geometry.quad_size[1] - 180.0).abs() < 1e-4);
//! // Full-canvas quad covers clip space [-1, 1] on both axes.
//! assert!((geometry.origin[0] + 1.0).abs() < 1e-5);
//! assert!((geometry.origin[1] - 1.0).abs() < 1e-5);
//! assert!((geometry.x_axis[0] - 2.0).abs() < 1e-5);
//! assert!((geometry.y_axis[1] + 2.0).abs() < 1e-5);
//! ```

mod frame_key;
mod geometry;
mod occlusion;
mod options;
mod prepare;
mod preview;
#[cfg(test)]
mod tests;

pub use frame_key::{LayerFrameColor, LayerFrameKey};
pub use geometry::{
    LayerGeometry, LayerScreenGeometry, compute_geometry, compute_geometry_with_sar,
    compute_layer_screen_geometry, displayed_source_dimensions, is_supported_input_format,
};
pub use options::{LayerEffect, SampledColorGrade, SampledEffect, SampledMask, SceneRenderOptions};
pub use prepare::{
    LayerContent, PreparedLayer, PreparedScene, prepare_scene, prepare_scene_with_override,
    prepare_scene_with_override_and_options,
};
pub use preview::PreviewOverride;
