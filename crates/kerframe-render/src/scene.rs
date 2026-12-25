//! CPU-side scene preparation: walks the timeline at a given time, requests frames from the
//! [`FrameProvider`] contract, resolves placeholder fallbacks and computes each layer's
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

use std::time::{Duration, Instant};

use kerframe_core::{
    AssetId, AssetKind, AssetStatus, BlendMode, Clip, ClipId, ColorMatrix, ColorMetadata,
    ColorPrimaries, ColorRange, Crop, EffectKind, FitMode, PixelFormat, Project, Rational,
    SampledTransform, TimeUs, TrackId, TrackKind, TransferFunction, Vec2,
};

use kerframe_media::{FrameOffsets, FramePayload, FrameProvider, FrameRequest, VideoFrame};

use crate::color::linear_premultiplied;

/// Options controlling scene preparation independently of the project model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneRenderOptions {
    /// Temporarily disable all clip effects/color grading in preview scenes only.
    pub bypass_all_fx: bool,
    /// Interactive scrub bypass: heavy multi-pass FX will consume this once implemented; it
    /// must keep one-pass ColorGrade/LUT active in the Layer Uber-Shader to avoid color flicker.
    pub interactive_scrub: bool,
}

/// Sampled ColorGrade parameters applied by the layer shader.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampledColorGrade {
    pub exposure: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub temperature: f32,
    pub tint: f32,
    pub lift: [f32; 3],
    pub gamma: [f32; 3],
    pub gain: [f32; 3],
}

/// Transient placement/geometry of a clip for the preview compositor.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewOverride {
    pub trim: Option<(kerframe_core::TrimEdge, TimeUs)>,
    pub clip_id: ClipId,
    /// Original start in the immutable snapshot, for binary lookup while dragging.
    pub source_start: TimeUs,
    pub target_track_id: TrackId,
    pub timeline_start: TimeUs,
    /// Transient video fade edge override for live fade-handle previews.
    pub video_fade: Option<(kerframe_core::TrimEdge, TimeUs)>,
    /// Additional selected clips moved together with the primary placement.
    pub group: Vec<PreviewOverride>,
    /// Transient sampled transform overrides for on-canvas gizmo drags.
    pub position: Option<Vec2>,
    pub scale: Option<f32>,
    pub rotation: Option<f32>,
    pub crop: Option<Crop>,
    pub fit: Option<FitMode>,
}

impl PreviewOverride {
    /// Rounded frame timestamp sampled for a transient trim preview.
    ///
    /// The preview renderer quantizes `playhead_us` to `frame_to_us_round`, so the returned
    /// timestamp is already on that grid: the first frame at or after a start boundary and the
    /// last frame strictly before an end boundary.
    pub fn boundary_frame(&self, fps: Rational) -> Option<TimeUs> {
        self.trim.map(|(edge, t)| {
            if edge == kerframe_core::TrimEdge::End {
                let frame = fps.us_to_rounded_frame_floor(t.saturating_sub(1).max(0));
                fps.frame_to_us_round(frame).max(0)
            } else {
                let t = t.max(0);
                let frame = fps.us_to_rounded_frame_floor(t);
                let boundary = fps.frame_to_us_round(frame);
                if boundary >= t {
                    boundary
                } else {
                    fps.frame_to_us_round(frame.saturating_add(1))
                }
            }
        })
    }
    fn resolve<'a>(&self, project: &'a Project) -> Option<(&'a Clip, TrackKind, TrackKind)> {
        if self.timeline_start < 0 {
            return None;
        }
        let (_, target) = project.find_track(&self.target_track_id)?;
        project.timeline.tracks.iter().find_map(|track| {
            let index = track
                .clips
                .partition_point(|clip| clip.timeline_start < self.source_start);
            let clip = track.clips.get(index)?;
            (clip.timeline_start == self.source_start
                && clip.id == self.clip_id
                && self.timeline_start.checked_add(clip.duration).is_some())
            .then_some((clip.as_ref(), track.kind, target.kind))
        })
    }

    fn affects_preview_single(&self, project: &Project, paused_frame_us: Option<TimeUs>) -> bool {
        let Some((clip, source, target)) = self.resolve(project) else {
            return false;
        };
        let visible = |kind, start: TimeUs| {
            kind != TrackKind::Audio
                && paused_frame_us
                    .is_none_or(|time| (start..start.saturating_add(clip.duration)).contains(&time))
        };
        clip.enabled && (visible(source, self.source_start) || visible(target, self.timeline_start))
    }

    /// Returns the primary placement followed by every group placement in depth-first order.
    ///
    /// Group nesting is flattened once here so scene preparation, preview cache hashing and
    /// `affects_preview` all observe the same placement list.
    pub fn placements(&self) -> impl Iterator<Item = &PreviewOverride> {
        let mut stack = vec![self];
        std::iter::from_fn(move || {
            let next = stack.pop()?;
            stack.extend(next.group.iter().rev());
            Some(next)
        })
    }

    /// During playback the worker can reach either interval before the next UI event.
    /// A paused preview only needs the override for its quantized frame time.
    #[must_use]
    pub fn affects_preview(&self, project: &Project, paused_frame_us: Option<TimeUs>) -> bool {
        self.placements()
            .any(|placement| placement.affects_preview_single(project, paused_frame_us))
    }
}

#[cfg(test)]
fn video_fade_factor(clip: &Clip, local_time: TimeUs) -> f32 {
    video_fade_factor_with_override(clip, local_time, None)
}

fn video_fade_factor_with_override(
    clip: &Clip,
    local_time: TimeUs,
    fade_override: Option<(kerframe_core::TrimEdge, TimeUs)>,
) -> f32 {
    let (fade_in_us, fade_out_us) = match fade_override {
        Some((kerframe_core::TrimEdge::Start, duration)) => {
            (duration.max(0), clip.video_fade_out_us)
        }
        Some((kerframe_core::TrimEdge::End, duration)) => (clip.video_fade_in_us, duration.max(0)),
        None => (clip.video_fade_in_us, clip.video_fade_out_us),
    };
    let mut factor = 1.0_f32;
    if fade_in_us > 0 {
        let progress = (local_time.max(0) as f64 / fade_in_us as f64).clamp(0.0, 1.0) as f32;
        factor *= progress;
    }
    if fade_out_us > 0 {
        let remaining = clip.duration.saturating_sub(local_time).max(0);
        let progress = (remaining as f64 / fade_out_us as f64).clamp(0.0, 1.0) as f32;
        factor *= progress;
    }
    factor
}
/// Canvas-pixel screen geometry of one transformed layer (SSOT shared by the compositor and
/// on-canvas gizmos). Coordinates are logical canvas pixels with origin at top-left, `+x` right,
/// `+y` down. Corners are ordered `TL, TR, BR, BL` of the visible cropped quad after transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerScreenGeometry {
    pub corners: [Vec2; 4],
    pub uncropped_corners: [Vec2; 4],
    pub anchor_canvas: Vec2,
    pub local_x_axis: Vec2,
    pub local_y_axis: Vec2,
    pub pre_crop_size_px: Vec2,
}

impl LayerScreenGeometry {
    /// Computes the complete screen-space layer geometry from canvas/source dimensions, SAR,
    /// sampled transform and crop using the canonical contract order: crop → flip (in local
    /// cropped bounds) → anchor → scale → clockwise rotation → normalized position.
    #[must_use]
    pub fn compute(
        canvas_w: f32,
        canvas_h: f32,
        source_w: f32,
        source_h: f32,
        sar: Rational,
        transform: &SampledTransform,
        crop: &Crop,
    ) -> Option<Self> {
        if !(canvas_w > 0.0 && canvas_h > 0.0 && source_w > 0.0 && source_h > 0.0) {
            return None;
        }
        if !canvas_w.is_finite()
            || !canvas_h.is_finite()
            || !source_w.is_finite()
            || !source_h.is_finite()
        {
            return None;
        }
        if !transform.position.is_finite()
            || !transform.scale.is_finite()
            || !transform.rotation.is_finite()
            || transform.scale <= 0.0
        {
            return None;
        }
        let left = crop.left.clamp(0.0, 1.0);
        let right = crop.right.clamp(0.0, 1.0);
        let top = crop.top.clamp(0.0, 1.0);
        let bottom = crop.bottom.clamp(0.0, 1.0);
        let visible_w = 1.0 - left - right;
        let visible_h = 1.0 - top - bottom;
        if visible_w <= 1.0e-6 || visible_h <= 1.0e-6 {
            return None;
        }
        let sar_x = if sar.is_valid() {
            sar.num as f32 / sar.den as f32
        } else {
            1.0
        };
        let display_w = source_w * sar_x;
        let display_h = source_h;
        let fit_x = canvas_w / display_w;
        let fit_y = canvas_h / display_h;
        let fit_scale = match transform.fit {
            FitMode::Contain => fit_x.min(fit_y),
            FitMode::Cover => fit_x.max(fit_y),
        };
        let layer_w = display_w * fit_scale;
        let layer_h = display_h * fit_scale;
        if !layer_w.is_finite() || !layer_h.is_finite() || layer_w <= 0.0 || layer_h <= 0.0 {
            return None;
        }
        let anchor_x = transform.anchor.x.clamp(0.0, 1.0) * layer_w;
        let anchor_y = transform.anchor.y.clamp(0.0, 1.0) * layer_h;
        let position_x = canvas_w * 0.5 + transform.position.x * canvas_w * 0.5;
        let position_y = canvas_h * 0.5 + transform.position.y * canvas_h * 0.5;
        let radians = transform.rotation.to_radians();
        let (sin_r, cos_r) = (radians.sin(), radians.cos());
        let to_canvas = |lx: f32, ly: f32| -> Vec2 {
            let dx = (lx - anchor_x) * transform.scale;
            let dy = (ly - anchor_y) * transform.scale;
            let rx = cos_r * dx - sin_r * dy;
            let ry = sin_r * dx + cos_r * dy;
            Vec2::new(position_x + rx, position_y + ry)
        };
        let x0 = left * layer_w;
        let y0 = top * layer_h;
        let x1 = (1.0 - right) * layer_w;
        let y1 = (1.0 - bottom) * layer_h;
        let corners = [
            to_canvas(x0, y0),
            to_canvas(x1, y0),
            to_canvas(x1, y1),
            to_canvas(x0, y1),
        ];
        let uncropped_corners = [
            to_canvas(0.0, 0.0),
            to_canvas(layer_w, 0.0),
            to_canvas(layer_w, layer_h),
            to_canvas(0.0, layer_h),
        ];
        Some(Self {
            corners,
            uncropped_corners,
            anchor_canvas: Vec2::new(position_x, position_y),
            local_x_axis: Vec2::new(cos_r, sin_r),
            local_y_axis: Vec2::new(-sin_r, cos_r),
            pre_crop_size_px: Vec2::new(layer_w, layer_h),
        })
    }
}

/// Computes the canonical canvas-pixel geometry for a layer. See [`LayerScreenGeometry`].
#[must_use]
pub fn compute_layer_screen_geometry(
    canvas_w: f32,
    canvas_h: f32,
    source_w: f32,
    source_h: f32,
    sar: Rational,
    transform: &SampledTransform,
    crop: &Crop,
) -> Option<LayerScreenGeometry> {
    LayerScreenGeometry::compute(canvas_w, canvas_h, source_w, source_h, sar, transform, crop)
}

/// CPU-computed clip-space affine and fragment parameters of one layer quad.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerGeometry {
    /// Clip-space position of the cropped quad corner `(u=0, v=0)` (top-left before rotation).
    pub origin: [f32; 2],
    /// Clip-space delta for one unit of quad `u`.
    pub x_axis: [f32; 2],
    /// Clip-space delta for one unit of quad `v`.
    pub y_axis: [f32; 2],
    /// Cropped quad size in logical canvas pixels (pre-scale, before the output mapping).
    pub quad_size: [f32; 2],
    /// Displayed layer UV at the cropped quad origin (`crop.left`, `crop.top`).
    pub uv_min: [f32; 2],
    /// Visible displayed-layer UV extent per axis (`1 - left - right`, `1 - top - bottom`).
    pub uv_size: [f32; 2],
}

impl LayerGeometry {
    /// Whether the unexpanded cropped quad contains the whole clip-space viewport
    /// `[-1, 1] x [-1, 1]`.
    ///
    /// Both the quad and the viewport are convex, so checking that all four viewport corners
    /// map inside quad UV `[0, 1]^2` proves full coverage (rotation/scale/position included).
    /// A tiny tolerance absorbs `f32` rounding for an exact full-canvas fit; a quad that is
    /// materially smaller than the viewport is rejected.
    pub fn covers_clip_viewport(&self) -> bool {
        const TOLERANCE: f64 = 1.0e-5;
        let origin_x = f64::from(self.origin[0]);
        let origin_y = f64::from(self.origin[1]);
        let ax = f64::from(self.x_axis[0]);
        let ay = f64::from(self.x_axis[1]);
        let bx = f64::from(self.y_axis[0]);
        let by = f64::from(self.y_axis[1]);
        let det = ax * by - bx * ay;
        if !det.is_finite() || det.abs() < 1.0e-12 {
            return false;
        }
        for (corner_x, corner_y) in [(-1.0_f64, -1.0_f64), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            let dx = corner_x - origin_x;
            let dy = corner_y - origin_y;
            let u = (dx * by - dy * bx) / det;
            let v = (ax * dy - ay * dx) / det;
            if !u.is_finite() || !v.is_finite() {
                return false;
            }
            if !(-TOLERANCE..=1.0 + TOLERANCE).contains(&u)
                || !(-TOLERANCE..=1.0 + TOLERANCE).contains(&v)
            {
                return false;
            }
        }
        true
    }
}

/// Hashable projection of a frame's [`ColorMetadata`] used by the layer texture cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayerFrameColor {
    matrix: u8,
    range: u8,
    primaries: u8,
    transfer: u8,
    bit_depth: u8,
}

impl LayerFrameColor {
    fn from_metadata(color: ColorMetadata) -> Self {
        let matrix = match color.matrix {
            ColorMatrix::Bt709 => 0,
            ColorMatrix::Bt601 => 1,
            ColorMatrix::Bt2020 => 2,
            ColorMatrix::Unknown => 3,
        };
        let range = match color.range {
            ColorRange::Limited => 0,
            ColorRange::Full => 1,
            ColorRange::Unknown => 2,
        };
        let primaries = match color.primaries {
            ColorPrimaries::Bt709 => 0,
            ColorPrimaries::Bt601 => 1,
            ColorPrimaries::Bt2020 => 2,
            ColorPrimaries::DisplayP3 => 3,
            ColorPrimaries::Unknown => 4,
        };
        let transfer = match color.transfer {
            TransferFunction::Bt709 => 0,
            TransferFunction::Srgb => 1,
            TransferFunction::Smpte2084 => 2,
            TransferFunction::Hlg => 3,
            TransferFunction::Unknown => 4,
        };
        Self {
            matrix,
            range,
            primaries,
            transfer,
            bit_depth: color.bit_depth,
        }
    }
}

/// Deterministic key identifying a decoded frame's converted layer texture in the VRAM cache.
///
/// The contract key is asset id + requested source time + frame metadata (dimensions, pixel
/// format, color metadata, returned PTS). A cheap content fingerprint (`content_hash`) guards
/// against a provider returning different pixels for the same key without scanning multi-megabyte
/// 4K frames on the CPU: small planes (up to 256 KiB) are hashed in full, larger planes hash
/// their head/tail bytes plus evenly spaced samples.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LayerFrameKey {
    /// Stable asset identifier that produced the frame.
    pub asset_id: AssetId,
    /// Requested source timestamp passed to the provider.
    pub source_time_us: TimeUs,
    /// Timestamp carried by the returned [`kerframe_media::FrameMeta::pts_us`].
    pub frame_pts_us: TimeUs,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Decoded pixel format.
    pub format: PixelFormat,
    /// Color metadata affecting the input conversion constants.
    pub color: LayerFrameColor,
    /// Cheap content fingerprint of the frame planes.
    pub content_hash: u64,
}

impl LayerFrameKey {
    fn new(asset_id: AssetId, source_time_us: TimeUs, frame: &VideoFrame) -> Self {
        Self {
            asset_id,
            source_time_us,
            frame_pts_us: frame.meta.pts_us,
            width: frame.meta.width,
            height: frame.meta.height,
            format: frame.meta.format.clone(),
            color: LayerFrameColor::from_metadata(frame.meta.color),
            content_hash: frame_content_hash(frame),
        }
    }
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const CONTENT_FULL_SCAN_LIMIT: usize = 256 * 1024;
const CONTENT_SAMPLE_BYTES: usize = 64;

fn hash_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn frame_content_hash(frame: &VideoFrame) -> u64 {
    match &frame.payload {
        FramePayload::Cpu(planes) => {
            let mut hash = hash_bytes(FNV_OFFSET_BASIS, &(planes.len() as u64).to_le_bytes());
            for plane in planes.iter() {
                hash = hash_bytes(hash, &(plane.data.len() as u64).to_le_bytes());
                hash = hash_bytes(hash, &(plane.stride as u64).to_le_bytes());
                if plane.data.len() <= CONTENT_FULL_SCAN_LIMIT {
                    hash = hash_bytes(hash, plane.data);
                    continue;
                }
                let len = plane.data.len();
                if let Some(head) = plane.data.get(..CONTENT_SAMPLE_BYTES) {
                    hash = hash_bytes(hash, head);
                }
                if let Some(tail) = plane.data.get(len - CONTENT_SAMPLE_BYTES..) {
                    hash = hash_bytes(hash, tail);
                }
                let denominator = (CONTENT_SAMPLE_BYTES as u128) - 1;
                for index in 0..CONTENT_SAMPLE_BYTES {
                    let sample = (len as u128 * index as u128 / denominator) as usize;
                    if let Some(&byte) = plane.data.get(sample) {
                        hash ^= u64::from(byte);
                        hash = hash.wrapping_mul(FNV_PRIME);
                    }
                }
            }
            hash
        }
        FramePayload::Gpu(surface) => {
            let mut hash = hash_bytes(FNV_OFFSET_BASIS, &surface.width.to_le_bytes());
            hash = hash_bytes(hash, &surface.height.to_le_bytes());
            hash_bytes(hash, &surface.handle_id.to_le_bytes())
        }
    }
}

/// Source content of a prepared layer.
pub enum LayerContent {
    /// A validated decoded frame rendered through the input path (Input Convert Pass, or a
    /// direct sRGB upload for fully opaque RGBA/BGRA).
    Frame(VideoFrame),
    /// Deterministic diagonal-stripe placeholder (MissingMedia, decode failure, text clip).
    Placeholder,
}

/// One layer ready for GPU draw: content, geometry, sampled layer parameters and blend mode.
pub struct PreparedLayer {
    /// Decoded frame or placeholder.
    pub content: LayerContent,
    /// Transform/crop affine geometry.
    pub geometry: LayerGeometry,
    /// Corner radius fraction of the cropped quad's minimum dimension (`0..=0.5`).
    pub corner_radius: f32,
    /// Border width fraction of the cropped quad's minimum dimension (`0..=0.5`).
    pub border_width: f32,
    /// Border color in linear-light premultiplied RGBA.
    pub border_color: [f32; 4],
    /// Layer opacity multiplier (`0..=1`).
    pub opacity: f32,
    /// Blend mode selecting the cached layer pipeline / Multiply path.
    pub blend_mode: BlendMode,
    /// Pixels in output space per logical local layer pixel: `transform.scale * output_scale`.
    /// Used by the layer shader to evaluate SDF anti-aliasing in output-pixel units.
    pub local_to_output_scale: f32,
    /// Counter-clockwise quarter turns (`0..=3`) mapping displayed crop UVs to coded-texture UVs.
    pub uv_rotation: u32,
    /// VRAM cache key for converted layer textures; `None` for placeholders (no input texture).
    pub cache_key: Option<LayerFrameKey>,
    /// Sampled first enabled ColorGrade effect, or `None` when absent/bypassed.
    pub color_grade: Option<SampledColorGrade>,
}

/// Result of CPU scene preparation: draw-ordered layers plus total provider decode time.
pub struct PreparedScene {
    /// Layers in draw order (bottom to top).
    pub layers: Vec<PreparedLayer>,
    /// Total wall time spent inside [`FrameProvider::frames`] calls.
    pub decode_time: Duration,
}

/// Computes clip-space affine geometry for a layer from sampled transform and crop.
///
/// Returns `None` when the layer cannot be drawn (non-positive scale/opacity handled by caller,
/// degenerate crop, non-finite values or zero canvas/source dimensions).
pub fn compute_geometry(
    canvas_w: f32,
    canvas_h: f32,
    source_w: f32,
    source_h: f32,
    transform: &SampledTransform,
    crop: &Crop,
) -> Option<LayerGeometry> {
    compute_geometry_with_sar(
        canvas_w,
        canvas_h,
        source_w,
        source_h,
        Rational::new(1, 1),
        transform,
        crop,
    )
}

/// Computes clip-space layer affine geometry with explicit source sample aspect ratio.
pub fn compute_geometry_with_sar(
    canvas_w: f32,
    canvas_h: f32,
    source_w: f32,
    source_h: f32,
    sar: Rational,
    transform: &SampledTransform,
    crop: &Crop,
) -> Option<LayerGeometry> {
    let screen =
        LayerScreenGeometry::compute(canvas_w, canvas_h, source_w, source_h, sar, transform, crop)?;
    let to_clip = |point: Vec2| -> [f32; 2] {
        [
            point.x / canvas_w * 2.0 - 1.0,
            1.0 - point.y / canvas_h * 2.0,
        ]
    };
    let origin = to_clip(screen.corners[0]);
    let right_corner = to_clip(screen.corners[1]);
    let bottom_corner = to_clip(screen.corners[3]);
    let left = crop.left.clamp(0.0, 1.0);
    let right = crop.right.clamp(0.0, 1.0);
    let top = crop.top.clamp(0.0, 1.0);
    let bottom = crop.bottom.clamp(0.0, 1.0);
    let visible_w = 1.0 - left - right;
    let visible_h = 1.0 - top - bottom;
    if visible_w <= 1.0e-6 || visible_h <= 1.0e-6 {
        return None;
    }
    let quad_w = visible_w * screen.pre_crop_size_px.x;
    let quad_h = visible_h * screen.pre_crop_size_px.y;
    // Flip mirrors the selected crop rectangle inside its own local bounds before anchor/
    // rotation/scale; represent it by reversing the displayed UV direction.
    let (uv_min_x, uv_size_x) = if transform.flip_x {
        (1.0 - right, -visible_w)
    } else {
        (left, visible_w)
    };
    let (uv_min_y, uv_size_y) = if transform.flip_y {
        (1.0 - bottom, -visible_h)
    } else {
        (top, visible_h)
    };
    Some(LayerGeometry {
        origin,
        x_axis: [right_corner[0] - origin[0], right_corner[1] - origin[1]],
        y_axis: [bottom_corner[0] - origin[0], bottom_corner[1] - origin[1]],
        quad_size: [quad_w, quad_h],
        uv_min: [uv_min_x, uv_min_y],
        uv_size: [uv_size_x, uv_size_y],
    })
}

/// Whether a pixel format is accepted by the frozen input convert contract.
pub fn is_supported_input_format(format: &PixelFormat) -> bool {
    matches!(
        format,
        PixelFormat::Nv12
            | PixelFormat::Yuv420p
            | PixelFormat::Yuva420p
            | PixelFormat::P010
            | PixelFormat::Rgba
            | PixelFormat::Bgra
            | PixelFormat::Argb
            | PixelFormat::Abgr
            | PixelFormat::Gray
    )
}

/// Prepares every visible layer of `project` at `time_us` in bottom-to-top draw order.
///
/// `output_w` / `output_h` are the target framebuffer dimensions used to derive the uniform
/// `output_scale`; geometry itself is always computed from `project.canvas` logical dimensions
/// so preview/`max_width` rounding never shifts contain-fit or normalized positions.
/// `max_texture_dimension_2d` is the active device limit: decoded frames larger than this are
/// rejected and degrade to the deterministic placeholder before any GPU texture is created.
///
/// Calls [`FrameProvider::frames`] synchronously for each online media clip and accumulates the
/// elapsed time in [`PreparedScene::decode_time`]. All decode/validation/limit failures degrade
/// to a placeholder instead of returning an error, guaranteeing deterministic output and no
/// panics.
pub fn prepare_scene(
    project: &Project,
    time_us: TimeUs,
    provider: &mut dyn FrameProvider,
    output_w: u32,
    output_h: u32,
    max_texture_dimension_2d: u32,
) -> PreparedScene {
    prepare_scene_with_override(
        project,
        time_us,
        provider,
        output_w,
        output_h,
        max_texture_dimension_2d,
        None,
    )
}

/// Prepares visible layers like [`prepare_scene`], optionally applying a transient
/// [`PreviewOverride`] (clip move/group placements, trim or video fade) without mutating the
/// project. Invalid placements are ignored and leave the base scene intact.
pub fn prepare_scene_with_override(
    project: &Project,
    time_us: TimeUs,
    provider: &mut dyn FrameProvider,
    output_w: u32,
    output_h: u32,
    max_texture_dimension_2d: u32,
    preview_override: Option<&PreviewOverride>,
) -> PreparedScene {
    prepare_scene_with_override_and_options(
        project,
        time_us,
        provider,
        output_w,
        output_h,
        max_texture_dimension_2d,
        preview_override,
        SceneRenderOptions::default(),
    )
}

/// Prepares visible layers with both a transient preview override and scene render options
/// (preview-only `bypass_all_fx`). Export/MCP/still paths keep options at their defaults.
pub fn prepare_scene_with_override_and_options(
    project: &Project,
    time_us: TimeUs,
    provider: &mut dyn FrameProvider,
    output_w: u32,
    output_h: u32,
    max_texture_dimension_2d: u32,
    preview_override: Option<&PreviewOverride>,
    options: SceneRenderOptions,
) -> PreparedScene {
    let placements: Vec<(&PreviewOverride, &Clip, Option<std::sync::Arc<Clip>>)> = preview_override
        .into_iter()
        .flat_map(PreviewOverride::placements)
        .filter_map(|placement| {
            let (clip, _, _) = placement.resolve(project)?;
            let trimmed = placement
                .trim
                .and_then(|(edge, t)| project.preview_trim(&placement.clip_id, edge, t).ok());
            Some((placement, clip, trimmed))
        })
        .collect();
    let mut layers = Vec::new();
    let mut requests = Vec::new();
    let mut visible = Vec::new();
    let logical_w = if project.canvas.width > 0 {
        project.canvas.width
    } else {
        output_w.max(1)
    };
    let logical_h = if project.canvas.height > 0 {
        project.canvas.height
    } else {
        output_h.max(1)
    };
    let scale_x = output_w.max(1) as f32 / logical_w as f32;
    let scale_y = output_h.max(1) as f32 / logical_h as f32;
    let output_scale = (scale_x * scale_y).sqrt();
    let canvas_wf = logical_w as f32;
    let canvas_hf = logical_h as f32;
    for track in &project.timeline.tracks {
        if track.hidden || track.kind == TrackKind::Audio {
            continue;
        }
        let first = track
            .clips
            .partition_point(|clip| clip.timeline_end() <= time_us);
        let original = track.clips[first..]
            .iter()
            .take_while(|clip| clip.timeline_start <= time_us)
            .filter(|clip| {
                !placements.iter().any(|(_, source, _)| {
                    source.id == clip.id && source.timeline_start == clip.timeline_start
                })
            })
            .map(|clip| (clip.as_ref(), clip.timeline_start, None::<&PreviewOverride>));
        let inserted = placements
            .iter()
            .filter(|(placement, _, _)| placement.target_track_id == track.id)
            .map(|(placement, source, trimmed)| {
                (
                    trimmed.as_deref().unwrap_or(source),
                    placement.timeline_start,
                    Some(*placement),
                )
            });
        let mut active_slot: u8 = 0;
        for (clip, timeline_start, placement_override) in original.chain(inserted) {
            if !clip.enabled {
                continue;
            }
            let timeline_end = timeline_start.saturating_add(clip.duration);
            if time_us < timeline_start || time_us >= timeline_end {
                continue;
            }
            let lane_slot = active_slot;
            active_slot = active_slot.saturating_add(1);
            let local_time = time_us.saturating_sub(timeline_start);
            let mut sampled = clip.transform.sample(local_time);
            let mut crop = clip.crop;
            if let Some(placement) = placement_override {
                if let Some(position) = placement.position {
                    sampled.position = position;
                }
                if let Some(scale) = placement.scale {
                    sampled.scale = scale;
                }
                if let Some(rotation) = placement.rotation {
                    sampled.rotation = rotation;
                }
                if let Some(override_crop) = placement.crop {
                    crop = override_crop;
                }
                if let Some(fit) = placement.fit {
                    sampled.fit = fit;
                }
            }
            let fade = video_fade_factor_with_override(
                clip,
                local_time,
                placement_override.and_then(|placement| placement.video_fade),
            );
            let opacity = (sampled.opacity.clamp(0.0, 1.0) * fade).clamp(0.0, 1.0);
            if opacity <= 0.0 || !opacity.is_finite() {
                continue;
            }
            let source_time = clip
                .asset_id()
                .and_then(|id| project.assets.get(id))
                .filter(|asset| asset.status == AssetStatus::Online)
                .and_then(|asset| {
                    let time = if asset.kind == AssetKind::Image {
                        0
                    } else {
                        clip.source_time_at(local_time)?
                    };
                    requests
                        .push(FrameRequest::new(asset, time).in_lane_slot(&track.id, lane_slot));
                    Some(time)
                });
            visible.push((clip, local_time, sampled, crop, opacity, source_time));
        }
    }

    let (decode_time, frames) = if requests.is_empty() {
        (Duration::ZERO, Vec::new())
    } else {
        let started = Instant::now();
        let frames = provider.frames_batch(&requests);
        (started.elapsed(), frames)
    };
    let mut results = frames.into_iter();
    for (clip, local_time, sampled, crop, opacity, source_time) in visible {
        let sampled_layer = clip.layer_params.sample(local_time);
        let decoded = source_time.and_then(|time| {
            results.next().map(|set| {
                (
                    time,
                    set.and_then(|set| set.into_current(FrameOffsets::current())),
                )
            })
        });
        let (content, source_w, source_h, sar, uv_rotation, cache_key) = resolve_content(
            project,
            clip,
            decoded,
            canvas_wf,
            canvas_hf,
            max_texture_dimension_2d,
        );
        let color_grade = if options.bypass_all_fx || matches!(content, LayerContent::Placeholder) {
            None
        } else {
            sample_color_grade(clip, local_time)
        };
        let Some(geometry) = compute_geometry_with_sar(
            canvas_wf, canvas_hf, source_w, source_h, sar, &sampled, &crop,
        ) else {
            continue;
        };
        let local_to_output_scale = sampled.scale * output_scale;
        if !local_to_output_scale.is_finite() || local_to_output_scale <= 0.0 {
            continue;
        }
        layers.push(PreparedLayer {
            content,
            geometry,
            corner_radius: sampled_layer.corner_radius.clamp(0.0, 0.5),
            border_width: sampled_layer.border_width.clamp(0.0, 0.5),
            border_color: linear_premultiplied(sampled_layer.border_color),
            opacity,
            blend_mode: sampled.blend_mode,
            local_to_output_scale,
            uv_rotation,
            cache_key,
            color_grade,
        });
    }

    PreparedScene {
        layers,
        decode_time,
    }
}

fn sample_color_grade(clip: &Clip, local_time: TimeUs) -> Option<SampledColorGrade> {
    clip.effects
        .iter()
        .filter(|effect| effect.enabled)
        .find_map(|effect| match &effect.kind {
            EffectKind::ColorGrade {
                exposure,
                contrast,
                saturation,
                temperature,
                tint,
                lift,
                gamma,
                gain,
                ..
            } => Some(SampledColorGrade {
                exposure: exposure.sample(local_time),
                contrast: contrast.sample(local_time),
                saturation: saturation.sample(local_time),
                temperature: temperature.sample(local_time),
                tint: tint.sample(local_time),
                lift: lift.sample(local_time),
                gamma: gamma.sample(local_time),
                gain: gain.sample(local_time),
            }),
            _ => None,
        })
}

/// Normalizes `rotation_deg` modulo 360 into counter-clockwise quarter turns (`0..=3`).
///
/// FFmpeg display-matrix metadata stores positive rotation as counter-clockwise rotation of the
/// coded image for upright display. Arbitrary angles snap to the nearest quarter turn.
fn rotation_quarters(rotation_deg: i32) -> u32 {
    let degrees = rotation_deg.rem_euclid(360);
    match degrees {
        45..=134 => 1,
        135..=224 => 2,
        225..=315 => 3,
        _ => 0,
    }
}

fn displayed_dimensions(width: u32, height: u32, quarters: u32) -> (u32, u32) {
    if quarters.is_multiple_of(2) {
        (width, height)
    } else {
        (height, width)
    }
}

/// Returns the upright displayed logical dimensions (in pixels) after applying the asset's
/// display rotation and sample aspect ratio. SAR scales coded width, which maps to upright
/// displayed height for 90/270° quarter turns. Shared SSOT between compositor and gizmos.
#[must_use]
pub fn displayed_source_dimensions(
    width: u32,
    height: u32,
    rotation_deg: i32,
    sar: Rational,
) -> (f32, f32) {
    let quarters = rotation_quarters(rotation_deg);
    let sar_x = if sar.is_valid() {
        sar.num as f32 / sar.den as f32
    } else {
        1.0
    };
    let (display_w, display_h) = displayed_dimensions(width, height, quarters);
    if quarters.is_multiple_of(2) {
        (display_w as f32 * sar_x, display_h as f32)
    } else {
        (display_w as f32, display_h as f32 * sar_x)
    }
}

fn resolve_content(
    project: &Project,
    clip: &Clip,
    decoded: Option<(TimeUs, Result<VideoFrame, kerframe_media::MediaError>)>,
    canvas_w: f32,
    canvas_h: f32,
    max_texture_dimension_2d: u32,
) -> (LayerContent, f32, f32, Rational, u32, Option<LayerFrameKey>) {
    let sar_default = Rational::new(1, 1);
    let Some(asset_id) = clip.asset_id() else {
        // Text clips are rasterized in a later phase; Phase 1 draws the deterministic placeholder.
        return (
            LayerContent::Placeholder,
            canvas_w,
            canvas_h,
            sar_default,
            0,
            None,
        );
    };
    let Some(asset) = project.assets.get(asset_id) else {
        return (
            LayerContent::Placeholder,
            canvas_w,
            canvas_h,
            sar_default,
            0,
            None,
        );
    };
    // SAR is baked into the upright displayed dimensions here (including the swapped axis for
    // 90/270° display rotation), so geometry receives already-aspect-correct source dimensions.
    let sar_unit = Rational::new(1, 1);
    let asset_sar = asset.metadata.sar;
    let quarters = rotation_quarters(asset.metadata.rotation_deg);
    let meta_dims = (asset.metadata.width, asset.metadata.height);
    let has_meta_dims = meta_dims.0 > 0 && meta_dims.1 > 0;
    let fallback_dims = if has_meta_dims {
        displayed_source_dimensions(
            meta_dims.0,
            meta_dims.1,
            asset.metadata.rotation_deg,
            asset_sar,
        )
    } else {
        (canvas_w, canvas_h)
    };

    let Some((source_time, decoded)) = decoded else {
        return (
            LayerContent::Placeholder,
            fallback_dims.0,
            fallback_dims.1,
            sar_unit,
            quarters,
            None,
        );
    };

    match decoded {
        Ok(frame) if frame_is_usable(&frame, max_texture_dimension_2d) => {
            let dims = if has_meta_dims {
                fallback_dims
            } else {
                displayed_source_dimensions(
                    frame.meta.width,
                    frame.meta.height,
                    asset.metadata.rotation_deg,
                    asset_sar,
                )
            };
            let cache_key = Some(LayerFrameKey::new(asset.id.clone(), source_time, &frame));
            (
                LayerContent::Frame(frame),
                dims.0,
                dims.1,
                sar_unit,
                quarters,
                cache_key,
            )
        }
        Ok(frame) => {
            tracing::debug!(
                asset = %asset.id,
                format = %frame.meta.format,
                width = frame.meta.width,
                height = frame.meta.height,
                max_texture_dimension_2d,
                "frame rejected by renderer; drawing MissingMedia placeholder"
            );
            (
                LayerContent::Placeholder,
                fallback_dims.0,
                fallback_dims.1,
                sar_unit,
                quarters,
                None,
            )
        }
        Err(error) => {
            tracing::debug!(
                asset = %asset.id,
                error = %error,
                "frame provider failed; drawing MissingMedia placeholder"
            );
            (
                LayerContent::Placeholder,
                fallback_dims.0,
                fallback_dims.1,
                sar_unit,
                quarters,
                None,
            )
        }
    }
}

fn frame_is_usable(frame: &VideoFrame, max_texture_dimension_2d: u32) -> bool {
    frame.meta.width > 0
        && frame.meta.height > 0
        && frame.meta.width <= max_texture_dimension_2d
        && frame.meta.height <= max_texture_dimension_2d
        && frame.cpu_planes().is_some()
        && is_supported_input_format(&frame.meta.format)
        && frame.validate_layout().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_core::{Track, Vec2};
    use kerframe_media::{FrameSet, MediaError};
    use std::sync::Arc;

    fn identity_transform() -> SampledTransform {
        SampledTransform {
            position: Vec2::ZERO,
            scale: 1.0,
            rotation: 0.0,
            anchor: Vec2::new(0.5, 0.5),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            fit: FitMode::Contain,
            flip_x: false,
            flip_y: false,
        }
    }

    struct FailingProvider;

    impl FrameProvider for FailingProvider {
        fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
            Err(MediaError::Decode("boom".to_owned()))
        }
    }

    #[test]
    fn video_fade_factor_ramps_linearly_and_multiplies_overlapping_fades() {
        let mut clip = Clip::new_media(ClipId::from("c1"), AssetId::from("a1"), 0, 0, 2_000_000);
        assert_eq!(video_fade_factor(&clip, 0), 1.0);
        clip.video_fade_in_us = 1_000_000;
        clip.video_fade_out_us = 500_000;
        assert_eq!(video_fade_factor(&clip, 0), 0.0);
        assert!((video_fade_factor(&clip, 500_000) - 0.5).abs() < 1e-6);
        assert!((video_fade_factor(&clip, 1_000_000) - 1.0).abs() < 1e-6);
        assert!((video_fade_factor(&clip, 1_500_000) - 1.0).abs() < 1e-6);
        assert!((video_fade_factor(&clip, 1_750_000) - 0.5).abs() < 1e-6);
        // Fades longer than the clip simply do not reach full intensity.
        clip.video_fade_in_us = 4_000_000;
        assert!((video_fade_factor(&clip, 1_000_000) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn contain_fit_pillarboxes_and_letterboxes() {
        let transform = identity_transform();
        // 16:9 source into 1:1 canvas -> width-limited contain fit.
        let geom = compute_geometry(200.0, 200.0, 320.0, 180.0, &transform, &Crop::NONE).unwrap();
        assert!((geom.quad_size[0] - 200.0).abs() < 1e-4);
        assert!((geom.quad_size[1] - 112.5).abs() < 1e-4);
        assert!((geom.origin[0] + 1.0).abs() < 1e-5);
        assert!((geom.origin[1] - 0.5625).abs() < 1e-4);
        assert!((geom.y_axis[1] + 1.125).abs() < 1e-4);

        // 9:16 source into 16:9 canvas -> height-limited contain fit.
        let geom = compute_geometry(320.0, 180.0, 90.0, 160.0, &transform, &Crop::NONE).unwrap();
        assert!((geom.quad_size[0] - 101.25).abs() < 1e-4);
        assert!((geom.quad_size[1] - 180.0).abs() < 1e-4);
    }

    #[test]
    fn crop_trims_quad_without_stretching() {
        let transform = identity_transform();
        let crop = Crop {
            left: 0.25,
            right: 0.25,
            top: 0.0,
            bottom: 0.5,
        };
        let geom = compute_geometry(320.0, 180.0, 160.0, 90.0, &transform, &crop).unwrap();
        // Logical bounds 320x180 centered; visible local rect x 80..240, y 0..90.
        assert!((geom.quad_size[0] - 160.0).abs() < 1e-4);
        assert!((geom.quad_size[1] - 90.0).abs() < 1e-4);
        assert!((geom.uv_min[0] - 0.25).abs() < 1e-6);
        assert!((geom.uv_min[1] - 0.0).abs() < 1e-6);
        assert!((geom.uv_size[0] - 0.5).abs() < 1e-6);
        assert!((geom.uv_size[1] - 0.5).abs() < 1e-6);
        // Top-left of cropped quad lands at logical (80, 0) -> canvas pixel (80, 0).
        // clip x = 80/320*2 - 1 = -0.5; clip y = 1 - 0/180*2 = 1.
        assert!((geom.origin[0] + 0.5).abs() < 1e-5);
        assert!((geom.origin[1] - 1.0).abs() < 1e-5);
        assert!((geom.x_axis[0] - 1.0).abs() < 1e-5);
        assert!((geom.y_axis[1] + 1.0).abs() < 1e-5);
    }

    #[test]
    fn position_scale_rotation_and_anchor_follow_contract() {
        let mut transform = identity_transform();
        transform.position = Vec2::new(0.5, -0.5);
        let geom = compute_geometry(200.0, 100.0, 200.0, 100.0, &transform, &Crop::NONE).unwrap();
        // Position (0.5, -0.5) -> canvas pixel (150, 25); layer 200x100 centered there.
        // origin canvas = (50, -25) -> clip x = 50/200*2 - 1 = -0.5; clip y = 1 - (-25/100)*2 = 1.5.
        assert!((geom.origin[0] + 0.5).abs() < 1e-5);
        assert!((geom.origin[1] - 1.5).abs() < 1e-5);

        // Scale 0.5 about center keeps center fixed at canvas center.
        transform = identity_transform();
        transform.scale = 0.5;
        let geom = compute_geometry(200.0, 100.0, 200.0, 100.0, &transform, &Crop::NONE).unwrap();
        assert!((geom.origin[0] + 0.5).abs() < 1e-5);
        assert!((geom.origin[1] - 0.5).abs() < 1e-5);
        assert!((geom.x_axis[0] - 1.0).abs() < 1e-5);
        assert!((geom.y_axis[1] + 1.0).abs() < 1e-5);

        // Anchor (0,0) puts the top-left corner at `position` (0,0) -> canvas center.
        transform = identity_transform();
        transform.anchor = Vec2::new(0.0, 0.0);
        let geom = compute_geometry(200.0, 100.0, 200.0, 100.0, &transform, &Crop::NONE).unwrap();
        assert!((geom.origin[0] - 0.0).abs() < 1e-5);
        assert!((geom.origin[1] - 0.0).abs() < 1e-5);

        // 90 degrees clockwise maps local +x to canvas +y (down). Unit 100x100 at center.
        transform = identity_transform();
        transform.rotation = 90.0;
        let geom = compute_geometry(100.0, 100.0, 100.0, 100.0, &transform, &Crop::NONE).unwrap();
        // Unrotated corner (u=0,v=0) lands at canvas top-right (100, 0) -> clip (1, 1).
        assert!((geom.origin[0] - 1.0).abs() < 1e-4);
        assert!((geom.origin[1] - 1.0).abs() < 1e-4);
        // Corner (u=1,v=0) lands at canvas bottom-right (100, 100) -> clip (1, -1).
        let right = [
            geom.origin[0] + geom.x_axis[0],
            geom.origin[1] + geom.x_axis[1],
        ];
        assert!((right[0] - 1.0).abs() < 1e-4);
        assert!((right[1] + 1.0).abs() < 1e-4);
        // Corner (u=0,v=1) lands at canvas top-left (0, 0) -> clip (-1, 1).
        let bottom = [
            geom.origin[0] + geom.y_axis[0],
            geom.origin[1] + geom.y_axis[1],
        ];
        assert!((bottom[0] + 1.0).abs() < 1e-4);
        assert!((bottom[1] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn unsupported_layouts_and_provider_errors_become_placeholders() {
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        let asset = kerframe_core::online_asset(kerframe_core::Asset::new(
            AssetId::from("a1"),
            AssetKind::Image,
            "img.png",
            "",
            kerframe_core::AssetMetadata {
                width: 100,
                height: 50,
                ..kerframe_core::AssetMetadata::default()
            },
        ));
        project.assets.insert(asset.id.clone(), Arc::new(asset));
        let track = Arc::new(Track {
            id: TrackId::from("t1"),
            kind: TrackKind::Video,
            name: "Video".to_owned(),
            clips: vec![Arc::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("a1"),
                0,
                0,
                1_000_000,
            ))],
            mute: false,
            solo: false,
            locked: false,
            hidden: false,
            gain_db: 0.,
            color: None,
            audio_effects: Vec::new(),
            ducking: None,
            transitions: Vec::new(),
        });
        project.timeline.tracks.push(track);

        let mut provider = FailingProvider;
        let scene = prepare_scene(&project, 500_000, &mut provider, 1920, 1080, 16_384);
        assert_eq!(scene.layers.len(), 1);
        assert!(matches!(scene.layers[0].content, LayerContent::Placeholder));
        assert!((scene.layers[0].geometry.quad_size[0] - 1920.0).abs() < 1e-3);
        // Decode time measurement includes the failing provider call.
        assert!(scene.decode_time <= Duration::from_secs(5));
    }

    struct SlowProvider {
        delay: Duration,
    }

    impl FrameProvider for SlowProvider {
        fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
            crate::test_support::pause(self.delay);
            Err(MediaError::Decode("slow failure".to_owned()))
        }
    }

    #[test]
    fn decode_time_measures_actual_provider_elapsed_time() {
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        let asset = kerframe_core::online_asset(kerframe_core::Asset::new(
            AssetId::from("a1"),
            AssetKind::Image,
            "img.png",
            "",
            kerframe_core::AssetMetadata {
                width: 100,
                height: 50,
                ..kerframe_core::AssetMetadata::default()
            },
        ));
        project.assets.insert(asset.id.clone(), Arc::new(asset));
        project.timeline.tracks.push(Arc::new(Track {
            id: TrackId::from("t1"),
            kind: TrackKind::Video,
            name: "Video".to_owned(),
            clips: vec![Arc::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("a1"),
                0,
                0,
                1_000_000,
            ))],
            mute: false,
            solo: false,
            locked: false,
            hidden: false,
            gain_db: 0.,
            color: None,
            audio_effects: Vec::new(),
            ducking: None,
            transitions: Vec::new(),
        }));
        let mut provider = SlowProvider {
            delay: Duration::from_millis(8),
        };
        let scene = prepare_scene(&project, 0, &mut provider, 320, 180, 16_384);
        assert_eq!(scene.layers.len(), 1);
        assert!(
            scene.decode_time >= Duration::from_millis(4),
            "decode_time {:?} must reflect the 8ms provider delay",
            scene.decode_time
        );
        assert!(scene.decode_time <= Duration::from_secs(5));
    }

    #[test]
    fn rotation_normalization_and_dimension_swap() {
        assert_eq!(rotation_quarters(0), 0);
        assert_eq!(rotation_quarters(90), 1);
        assert_eq!(rotation_quarters(180), 2);
        assert_eq!(rotation_quarters(270), 3);
        assert_eq!(rotation_quarters(-90), 3);
        assert_eq!(rotation_quarters(450), 1);
        assert_eq!(rotation_quarters(360), 0);
        assert_eq!(displayed_dimensions(160, 90, 1), (90, 160));
        assert_eq!(displayed_dimensions(160, 90, 2), (160, 90));
        assert_eq!(displayed_dimensions(160, 90, 3), (90, 160));
    }

    #[test]
    fn move_across_another_clip_preserves_half_open_visibility() {
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        let mut track = Track::new(TrackId::from("titles"), TrackKind::OverlayText, "Titles");
        for (id, start) in [("a", 0), ("b", 1_000_000)] {
            track.push_clip(Clip::new_text(
                ClipId::from(id),
                kerframe_core::TextClipData::plain(id),
                start,
                1_000_000,
            ));
        }
        project.push_track(track);
        let placement = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 0,
            target_track_id: TrackId::from("titles"),
            timeline_start: 2_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        };
        Arc::make_mut(&mut project.timeline.tracks[0]).hidden = true;
        let mut provider = FailingProvider;
        assert!(
            prepare_scene_with_override(&project, 0, &mut provider, 640, 360, 8192, None)
                .layers
                .is_empty()
        );
        Arc::make_mut(&mut project.timeline.tracks[0]).hidden = false;
        for (time, count) in [
            (0, 0),
            (999_999, 0),
            (1_000_000, 1),
            (2_000_000, 1),
            (2_999_999, 1),
            (3_000_000, 0),
        ] {
            let frame = prepare_scene_with_override(
                &project,
                time,
                &mut provider,
                64,
                36,
                4096,
                Some(&placement),
            );
            assert_eq!(frame.layers.len(), count, "at {time} us");
        }
    }

    #[test]
    fn preview_override_trims_clip_visibility_without_mutating_project() {
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("c1"),
            kerframe_core::TextClipData::plain("title"),
            1_000_000,
            2_000_000,
        )));
        project.timeline.tracks.push(Arc::new(track));
        let mut provider = FailingProvider;
        let trim_start = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: Some((kerframe_core::TrimEdge::Start, 2_000_000)),
            clip_id: ClipId::from("c1"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t1"),
            timeline_start: 2_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        };
        assert_eq!(
            trim_start.boundary_frame(Rational::new(30, 1)),
            Some(2_000_000)
        );
        assert!(
            prepare_scene_with_override(
                &project,
                1_500_000,
                &mut provider,
                64,
                36,
                4096,
                Some(&trim_start),
            )
            .layers
            .is_empty()
        );
        assert_eq!(
            prepare_scene_with_override(
                &project,
                2_500_000,
                &mut provider,
                64,
                36,
                4096,
                Some(&trim_start),
            )
            .layers
            .len(),
            1
        );
        let trim_end = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: Some((kerframe_core::TrimEdge::End, 2_500_000)),
            clip_id: ClipId::from("c1"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t1"),
            timeline_start: 1_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        };
        let fps = Rational::new(30, 1);
        let end_boundary = trim_end.boundary_frame(fps);
        assert_eq!(end_boundary, Some(2_466_667));
        assert_eq!(
            fps.frame_to_us_round(fps.us_to_rounded_frame_floor(2_466_667)),
            2_466_667,
            "trim-end preview timestamp must be idempotent under renderer quantization"
        );
        assert_eq!(
            prepare_scene_with_override(
                &project,
                2_466_667,
                &mut provider,
                64,
                36,
                4096,
                Some(&trim_end),
            )
            .layers
            .len(),
            1,
            "the last frame before the end boundary must not be black"
        );
        assert!(
            prepare_scene_with_override(
                &project,
                2_500_000,
                &mut provider,
                64,
                36,
                4096,
                Some(&trim_end),
            )
            .layers
            .is_empty()
        );
        let original = project.find_clip(&ClipId::from("c1")).unwrap().2;
        assert_eq!(original.timeline_start, 1_000_000);
        assert_eq!(original.duration, 2_000_000);
        assert!(project.validate().is_ok());
    }

    #[test]
    fn preview_override_moves_clip_for_render_without_mutating_project() {
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        let mut first = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
        first.clips.push(Arc::new(Clip::new_text(
            ClipId::from("c1"),
            kerframe_core::TextClipData::plain("title"),
            0,
            1_000_000,
        )));
        project.timeline.tracks.push(Arc::new(first));
        project.timeline.tracks.push(Arc::new(Track::new(
            TrackId::from("t2"),
            TrackKind::OverlayText,
            "T2",
        )));
        let mut provider = FailingProvider;
        let base_early = prepare_scene(&project, 0, &mut provider, 64, 36, 4096);
        assert_eq!(base_early.layers.len(), 1);
        let base_late = prepare_scene(&project, 1_500_000, &mut provider, 64, 36, 4096);
        assert!(base_late.layers.is_empty());

        let moved = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("c1"),
            source_start: 0,
            target_track_id: TrackId::from("t2"),
            timeline_start: 1_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        };
        let scene = prepare_scene_with_override(
            &project,
            1_500_000,
            &mut provider,
            64,
            36,
            4096,
            Some(&moved),
        );
        assert_eq!(
            scene.layers.len(),
            1,
            "override clip is active on target track"
        );
        let scene_early =
            prepare_scene_with_override(&project, 0, &mut provider, 64, 36, 4096, Some(&moved));
        assert!(scene_early.layers.is_empty(), "source slot is skipped");

        let original = project.find_clip(&ClipId::from("c1")).unwrap().2;
        assert_eq!(original.timeline_start, 0);
        assert!(project.validate().is_ok());
        for invalid_start in [-1_000_000, TimeUs::MAX] {
            let invalid = PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                timeline_start: invalid_start,
                ..moved.clone()
            };
            let fallback = prepare_scene_with_override(
                &project,
                0,
                &mut provider,
                64,
                36,
                4096,
                Some(&invalid),
            );
            assert_eq!(fallback.layers.len(), 1);
            assert!(!invalid.affects_preview(&project, None));
        }
        let unknown = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("missing"),
            source_start: 0,
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        };
        let fallback =
            prepare_scene_with_override(&project, 0, &mut provider, 64, 36, 4096, Some(&unknown));
        assert_eq!(
            fallback.layers.len(),
            1,
            "unknown override falls back to base scene"
        );
    }
    #[test]
    fn preview_video_fade_override_is_live_and_clip_is_not_mutated() {
        let mut clip = Clip::new_media(ClipId::from("c1"), AssetId::from("a1"), 0, 0, 2_000_000);
        clip.video_fade_in_us = 0;
        assert!(
            (video_fade_factor_with_override(
                &clip,
                500_000,
                Some((kerframe_core::TrimEdge::Start, 1_000_000)),
            ) - 0.5)
                .abs()
                < 1e-6
        );
        assert!(
            (video_fade_factor_with_override(
                &clip,
                1_500_000,
                Some((kerframe_core::TrimEdge::End, 1_000_000)),
            ) - 0.5)
                .abs()
                < 1e-6
        );
        assert_eq!(clip.video_fade_in_us, 0);
        assert_eq!(clip.video_fade_out_us, 0);
    }

    #[test]
    fn preview_override_flattens_nested_groups_for_scene_visibility_and_siblings() {
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        for (track_id, clip_id) in [("t1", "p"), ("t2", "s"), ("t3", "n")] {
            let mut track = Track::new(TrackId::from(track_id), TrackKind::OverlayText, track_id);
            track.push_clip(Clip::new_text(
                ClipId::from(clip_id),
                kerframe_core::TextClipData::plain(clip_id),
                0,
                1_000_000,
            ));
            project.push_track(track);
        }
        let placement = |clip_id: &str, track_id: &str, start: TimeUs, group| PreviewOverride {
            video_fade: None,
            group,
            trim: None,
            clip_id: ClipId::from(clip_id),
            source_start: 0,
            target_track_id: TrackId::from(track_id),
            timeline_start: start,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        };
        let nested = placement("n", "t3", 5_000_000, Vec::new());
        let sibling = placement("s", "t2", 5_000_000, vec![nested]);
        let root = placement("p", "t1", 5_000_000, vec![sibling]);
        assert_eq!(
            root.placements()
                .map(|placement| placement.clip_id.as_str())
                .collect::<Vec<_>>(),
            vec!["p", "s", "n"]
        );
        let mut provider = FailingProvider;
        let scene = prepare_scene_with_override(
            &project,
            5_500_000,
            &mut provider,
            64,
            36,
            4096,
            Some(&root),
        );
        assert_eq!(
            scene.layers.len(),
            3,
            "primary, sibling and nested group placements all render"
        );
        assert!(root.affects_preview(&project, Some(5_500_000)));

        // Only the nested placement intersects the paused frame; primary and sibling moved away.
        let nested = placement("n", "t3", 5_000_000, Vec::new());
        let sibling = placement("s", "t2", 20_000_000, vec![nested]);
        let nested_only = placement("p", "t1", 20_000_000, vec![sibling]);
        assert!(nested_only.affects_preview(&project, Some(5_500_000)));
        let scene = prepare_scene_with_override(
            &project,
            5_500_000,
            &mut provider,
            64,
            36,
            4096,
            Some(&nested_only),
        );
        assert_eq!(
            scene.layers.len(),
            1,
            "nested placement renders even when primary and sibling are outside the frame"
        );
    }

    #[test]
    fn layer_screen_geometry_matches_fit_sar_crop_flip_rotation_and_compositor_quad() {
        let mut transform = identity_transform();
        // 16:9 source into 9:16 canvas: Contain letterboxes vertically.
        let contain = LayerScreenGeometry::compute(
            180.0,
            320.0,
            320.0,
            180.0,
            Rational::new(1, 1),
            &transform,
            &Crop::NONE,
        )
        .expect("contain geometry");
        assert!((contain.pre_crop_size_px.x - 180.0).abs() < 1e-4);
        assert!((contain.pre_crop_size_px.y - 101.25).abs() < 1e-4);
        assert!((contain.corners[0].x - 0.0).abs() < 1e-4);
        assert!((contain.corners[0].y - 109.375).abs() < 1e-4);
        assert!((contain.corners[2].x - 180.0).abs() < 1e-4);
        assert!((contain.corners[2].y - 210.625).abs() < 1e-4);

        // Cover fills the height and crops horizontally.
        transform.fit = FitMode::Cover;
        let cover = LayerScreenGeometry::compute(
            180.0,
            320.0,
            320.0,
            180.0,
            Rational::new(1, 1),
            &transform,
            &Crop::NONE,
        )
        .expect("cover geometry");
        assert!((cover.pre_crop_size_px.y - 320.0).abs() < 1e-3);
        assert!((cover.pre_crop_size_px.x - 568.8889).abs() < 1e-2);
        assert!((cover.corners[0].x - (-194.4444)).abs() < 1e-2);
        assert!((cover.corners[1].x - 374.4444).abs() < 1e-2);

        // SAR scales the displayed source width before fitting.
        transform = identity_transform();
        let sar_geom = LayerScreenGeometry::compute(
            320.0,
            180.0,
            160.0,
            90.0,
            Rational::new(2, 1),
            &transform,
            &Crop::NONE,
        )
        .expect("sar geometry");
        assert!((sar_geom.pre_crop_size_px.x - 320.0).abs() < 1e-4);
        assert!((sar_geom.pre_crop_size_px.y - 90.0).abs() < 1e-4);
        assert!((sar_geom.corners[0].y - 45.0).abs() < 1e-4);

        // 16:9 source into 16:9 canvas, 9:16 source into 16:9 canvas.
        let vertical_contain = LayerScreenGeometry::compute(
            320.0,
            180.0,
            90.0,
            160.0,
            Rational::new(1, 1),
            &identity_transform(),
            &Crop::NONE,
        )
        .expect("vertical contain");
        assert!((vertical_contain.pre_crop_size_px.x - 101.25).abs() < 1e-4);
        assert!((vertical_contain.pre_crop_size_px.y - 180.0).abs() < 1e-4);

        // Rotation, non-center anchor and crop keep the anchor fixed and respect order.
        transform = identity_transform();
        transform.anchor = Vec2::new(0.25, 0.75);
        transform.rotation = 90.0;
        transform.scale = 0.5;
        transform.position = Vec2::new(0.25, -0.5);
        let crop = Crop {
            left: 0.1,
            right: 0.2,
            top: 0.05,
            bottom: 0.15,
        };
        let rotated = LayerScreenGeometry::compute(
            320.0,
            180.0,
            320.0,
            180.0,
            Rational::new(1, 1),
            &transform,
            &crop,
        )
        .expect("rotated geometry");
        let expected_anchor = Vec2::new(320.0 * 0.5 + 0.25 * 160.0, 180.0 * 0.5 - 0.5 * 90.0);
        assert!((rotated.anchor_canvas.x - expected_anchor.x).abs() < 1e-4);
        assert!((rotated.anchor_canvas.y - expected_anchor.y).abs() < 1e-4);
        assert!((rotated.local_x_axis.x - 0.0).abs() < 1e-6);
        assert!((rotated.local_x_axis.y - 1.0).abs() < 1e-6);
        assert!((rotated.local_y_axis.x + 1.0).abs() < 1e-6);
        // Visible quad dimensions: 0.7 * 320 = 224 wide, 0.8 * 180 = 144 tall before scale.
        let quad_geom = compute_geometry_with_sar(
            320.0,
            180.0,
            320.0,
            180.0,
            Rational::new(1, 1),
            &transform,
            &crop,
        )
        .expect("clip geometry");
        assert!((quad_geom.quad_size[0] - 224.0).abs() < 1e-4);
        assert!((quad_geom.quad_size[1] - 144.0).abs() < 1e-4);
        // Failed corners map back to canvas pixels matching the compositor affine quad.
        for (index, clip_corner) in [
            quad_geom.origin,
            [
                quad_geom.origin[0] + quad_geom.x_axis[0],
                quad_geom.origin[1] + quad_geom.x_axis[1],
            ],
            [
                quad_geom.origin[0] + quad_geom.x_axis[0] + quad_geom.y_axis[0],
                quad_geom.origin[1] + quad_geom.x_axis[1] + quad_geom.y_axis[1],
            ],
            [
                quad_geom.origin[0] + quad_geom.y_axis[0],
                quad_geom.origin[1] + quad_geom.y_axis[1],
            ],
        ]
        .into_iter()
        .enumerate()
        {
            let canvas_x = (clip_corner[0] + 1.0) * 0.5 * 320.0;
            let canvas_y = (1.0 - clip_corner[1]) * 0.5 * 180.0;
            assert!((rotated.corners[index].x - canvas_x).abs() < 1e-3);
            assert!((rotated.corners[index].y - canvas_y).abs() < 1e-3);
        }

        // Flips reverse the displayed UV direction without moving cropped corners.
        transform = identity_transform();
        transform.flip_x = true;
        transform.flip_y = true;
        let flipped = compute_geometry_with_sar(
            320.0,
            180.0,
            320.0,
            180.0,
            Rational::new(1, 1),
            &transform,
            &crop,
        )
        .expect("flipped geometry");
        assert!((flipped.uv_min[0] - 0.8).abs() < 1e-6);
        assert!((flipped.uv_size[0] + 0.7).abs() < 1e-6);
        assert!((flipped.uv_min[1] - 0.85).abs() < 1e-6);
        assert!((flipped.uv_size[1] + 0.8).abs() < 1e-6);
    }

    #[test]
    fn sar_is_applied_before_display_rotation_swap() {
        let (width, height) = displayed_source_dimensions(160, 90, 90, Rational::new(2, 1));
        assert!((width - 90.0).abs() < 1e-6);
        assert!((height - 320.0).abs() < 1e-6);
        let (width, height) = displayed_source_dimensions(160, 90, 270, Rational::new(2, 1));
        assert!((width - 90.0).abs() < 1e-6);
        assert!((height - 320.0).abs() < 1e-6);
        let (width, height) = displayed_source_dimensions(160, 90, 0, Rational::new(2, 1));
        assert!((width - 320.0).abs() < 1e-6);
        assert!((height - 90.0).abs() < 1e-6);
        let (width, height) = displayed_source_dimensions(160, 90, 180, Rational::new(2, 1));
        assert!((width - 320.0).abs() < 1e-6);
        assert!((height - 90.0).abs() < 1e-6);

        let mut project = Project::new(kerframe_core::CanvasSettings {
            width: 180,
            height: 320,
            ..kerframe_core::CanvasSettings::default()
        });
        let asset = kerframe_core::online_asset(kerframe_core::Asset::new(
            AssetId::from("a1"),
            AssetKind::Image,
            "img.png",
            "",
            kerframe_core::AssetMetadata {
                width: 160,
                height: 90,
                rotation_deg: 90,
                sar: Rational::new(2, 1),
                ..kerframe_core::AssetMetadata::default()
            },
        ));
        project.assets.insert(asset.id.clone(), Arc::new(asset));
        let mut track = Track::new(TrackId::from("t1"), TrackKind::Video, "Video");
        track.clips.push(Arc::new(Clip::new_media(
            ClipId::from("c1"),
            AssetId::from("a1"),
            0,
            0,
            1_000_000,
        )));
        project.push_track(track);
        let mut provider = FailingProvider;
        let scene = prepare_scene(&project, 0, &mut provider, 180, 320, 4096);
        assert_eq!(scene.layers.len(), 1);
        assert!((scene.layers[0].geometry.quad_size[0] - 90.0).abs() < 1e-3);
        assert!((scene.layers[0].geometry.quad_size[1] - 320.0).abs() < 1e-3);
    }

    #[test]
    fn ripple_trim_start_preview_keeps_original_start_and_shortened_end() {
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("c1"),
            kerframe_core::TextClipData::plain("title"),
            1_000_000,
            2_000_000,
        )));
        project.timeline.tracks.push(Arc::new(track));
        let placement = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: Some((kerframe_core::TrimEdge::Start, 2_000_000)),
            clip_id: ClipId::from("c1"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t1"),
            timeline_start: 1_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        };
        let mut provider = FailingProvider;
        let mut visible = |time_us| {
            prepare_scene_with_override(
                &project,
                time_us,
                &mut provider,
                64,
                36,
                4096,
                Some(&placement),
            )
            .layers
            .len()
        };
        assert_eq!(visible(500_000), 0);
        assert_eq!(
            visible(1_500_000),
            1,
            "ripple start preview must keep the clip at the original timeline start"
        );
        assert_eq!(
            visible(2_500_000),
            0,
            "ripple start preview ends at old_start + new_duration"
        );
    }
}
