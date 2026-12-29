//! Layer geometry, display rotation and input-format contracts.

use kerframe_core::{Crop, FitMode, PixelFormat, Rational, SampledTransform, Vec2};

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

/// Normalizes `rotation_deg` modulo 360 into counter-clockwise quarter turns (`0..=3`).
///
/// FFmpeg display-matrix metadata stores positive rotation as counter-clockwise rotation of the
/// coded image for upright display. Arbitrary angles snap to the nearest quarter turn.
pub(super) fn rotation_quarters(rotation_deg: i32) -> u32 {
    let degrees = rotation_deg.rem_euclid(360);
    match degrees {
        45..=134 => 1,
        135..=224 => 2,
        225..=315 => 3,
        _ => 0,
    }
}

pub(super) fn displayed_dimensions(width: u32, height: u32, quarters: u32) -> (u32, u32) {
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
