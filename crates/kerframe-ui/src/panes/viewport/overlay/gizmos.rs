//! On-canvas gizmo target selection, hit-testing and gesture math (pure, GPU-free).

use std::collections::BTreeSet;

use kerframe_core::{
    ClipId, Crop, FitMode, Project, Rational, SampledTransform, TimeUs, TrackId, TrackKind, Vec2,
};
use kerframe_render::LayerScreenGeometry;

use super::CanvasMapping;

const MAX_CROP_SUM: f32 = 0.99;
const MIN_SCALE: f32 = 0.01;
const HANDLE_VIEW_INSET_PX: f32 = 10.0;
const HANDLE_BOUNDARY_INSET_PX: f32 = 5.0;
const ROTATE_HANDLE_OFFSET_PX: f32 = 22.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CropEdge {
    Top,
    Right,
    Bottom,
    Left,
}

impl CropEdge {
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Top => 0,
            Self::Right => 1,
            Self::Bottom => 2,
            Self::Left => 3,
        }
    }

    #[must_use]
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Top),
            1 => Some(Self::Right),
            2 => Some(Self::Bottom),
            3 => Some(Self::Left),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GizmoHandle {
    Move,
    Rotate,
    ScaleCorner(usize),
    CropEdge(CropEdge),
}

impl GizmoHandle {
    #[must_use]
    pub const fn interaction(self, active: bool) -> iced::mouse::Interaction {
        use iced::mouse::Interaction;
        if active {
            return match self {
                Self::Move => Interaction::Grabbing,
                Self::Rotate => Interaction::Grabbing,
                Self::ScaleCorner(0 | 2) => Interaction::ResizingDiagonallyDown,
                Self::ScaleCorner(_) => Interaction::ResizingDiagonallyUp,
                Self::CropEdge(CropEdge::Top | CropEdge::Bottom) => Interaction::ResizingVertically,
                Self::CropEdge(CropEdge::Left | CropEdge::Right) => {
                    Interaction::ResizingHorizontally
                }
            };
        }
        match self {
            Self::Move => Interaction::Grab,
            Self::Rotate => Interaction::Crosshair,
            Self::ScaleCorner(0 | 2) => Interaction::ResizingDiagonallyDown,
            Self::ScaleCorner(_) => Interaction::ResizingDiagonallyUp,
            Self::CropEdge(CropEdge::Top | CropEdge::Bottom) => Interaction::ResizingVertically,
            Self::CropEdge(CropEdge::Left | CropEdge::Right) => Interaction::ResizingHorizontally,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GizmoModifiers {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub ui_scale: f32,
    pub canvas_to_screen_scale: f32,
}

impl Default for GizmoModifiers {
    fn default() -> Self {
        Self {
            alt: false,
            ctrl: false,
            shift: false,
            ui_scale: 1.0,
            canvas_to_screen_scale: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapAxis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapGuide {
    pub axis: SnapAxis,
    /// Canvas pixel coordinate of the guide line (x for vertical, y for horizontal).
    pub position_px: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GizmoDragStart {
    pub handle: GizmoHandle,
    pub start_cursor_canvas: Vec2,
    pub start_transform: SampledTransform,
    pub start_crop: Crop,
    pub geometry: LayerScreenGeometry,
    pub canvas_size: Vec2,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GizmoDragUpdate {
    pub transform: SampledTransform,
    pub crop: Crop,
    pub snap_guides: Vec<SnapGuide>,
}

impl GizmoDragStart {
    #[must_use]
    pub fn update(&self, cursor_canvas: Vec2, modifiers: GizmoModifiers) -> GizmoDragUpdate {
        compute_drag_update(self, cursor_canvas, modifiers)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum GizmoEditValue {
    Position(Vec2),
    Scale(f32),
    Rotation(f32),
    Crop(Crop),
}

#[derive(Clone, Debug, PartialEq)]
pub struct GizmoEdit {
    pub snapshot_id: u64,
    pub revision: u64,
    pub clip_id: ClipId,
    pub local_time_us: TimeUs,
    pub value: GizmoEditValue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GizmoTarget {
    pub clip_id: ClipId,
    pub track_id: TrackId,
    pub source_start: TimeUs,
    pub local_time_us: TimeUs,
    pub locked: bool,
    pub transform: SampledTransform,
    pub crop: Crop,
    pub geometry: LayerScreenGeometry,
}

fn clip_geometry_inputs(
    project: &Project,
    clip: &kerframe_core::Clip,
    canvas_w: f32,
    canvas_h: f32,
) -> (f32, f32, Rational) {
    let Some(asset_id) = clip.asset_id() else {
        return (canvas_w, canvas_h, Rational::new(1, 1));
    };
    let Some(asset) = project.assets.get(asset_id) else {
        return (canvas_w, canvas_h, Rational::new(1, 1));
    };
    if asset.metadata.width == 0 || asset.metadata.height == 0 {
        return (canvas_w, canvas_h, Rational::new(1, 1));
    }
    let (width, height) = kerframe_render::displayed_source_dimensions(
        asset.metadata.width,
        asset.metadata.height,
        asset.metadata.rotation_deg,
        asset.metadata.sar,
    );
    // SAR is already folded into the upright dimensions by the shared SSOT helper.
    (width, height, Rational::new(1, 1))
}

/// Computes screen geometry for a clip with explicit sampled transform/crop (used while a
/// gizmo drag temporarily overrides the clip values).
#[must_use]
pub fn geometry_for_clip(
    project: &Project,
    clip: &kerframe_core::Clip,
    canvas_w: f32,
    canvas_h: f32,
    transform: &SampledTransform,
    crop: &Crop,
) -> Option<LayerScreenGeometry> {
    let (source_w, source_h, sar) = clip_geometry_inputs(project, clip, canvas_w, canvas_h);
    LayerScreenGeometry::compute(canvas_w, canvas_h, source_w, source_h, sar, transform, crop)
}

/// Quantizes a timeline playhead to the same rounded frame boundary used by
/// `PreviewRequest::render_playhead_us`, so gizmo sampling and keyframes match rendered frames.
#[must_use]
pub fn canonical_playhead_us(project: &Project, playhead_us: TimeUs) -> TimeUs {
    let playhead = playhead_us.max(0);
    let fps = project.canvas.fps;
    let frame = fps.us_to_rounded_frame_floor(playhead);
    fps.frame_to_us_round(frame)
}

/// Selects the top-most selected visual clip active at `playhead_us`.
#[must_use]
pub fn find_gizmo_target(
    project: &Project,
    selected: &BTreeSet<ClipId>,
    playhead_us: TimeUs,
    canvas_w: f32,
    canvas_h: f32,
) -> Option<GizmoTarget> {
    if selected.is_empty() {
        return None;
    }
    let playhead_us = canonical_playhead_us(project, playhead_us);
    for track in project.timeline.tracks.iter().rev() {
        if track.hidden || track.kind == TrackKind::Audio {
            continue;
        }
        for clip in track.clips.iter().rev() {
            let before_start: TimeUs = track
                .transitions
                .iter()
                .filter(|transition| transition.right_clip_id == clip.id)
                .map(kerframe_core::Transition::overlap_before_start)
                .sum();
            let after_end: TimeUs = track
                .transitions
                .iter()
                .filter(|transition| transition.left_clip_id == clip.id)
                .map(kerframe_core::Transition::overlap_after_end)
                .sum();
            let window_start = clip.timeline_start.saturating_sub(before_start);
            let window_end = clip.timeline_end().saturating_add(after_end);
            if !selected.contains(&clip.id)
                || !clip.enabled
                || playhead_us < window_start
                || playhead_us >= window_end
            {
                continue;
            }
            let local_time_us = (playhead_us - clip.timeline_start).clamp(0, clip.duration);
            let transform = clip.transform.sample(local_time_us);
            let crop = clip.crop;
            let (source_w, source_h, sar) = clip_geometry_inputs(project, clip, canvas_w, canvas_h);
            let Some(geometry) = LayerScreenGeometry::compute(
                canvas_w, canvas_h, source_w, source_h, sar, &transform, &crop,
            ) else {
                continue;
            };
            return Some(GizmoTarget {
                clip_id: clip.id.clone(),
                track_id: track.id.clone(),
                source_start: clip.timeline_start,
                local_time_us,
                locked: track.locked,
                transform,
                crop,
                geometry,
            });
        }
    }
    None
}

/// Target of the header `Contain | Cover` control: primary selected visual clip on an unlocked
/// track, disabled in Source mode.
#[must_use]
pub fn fit_control_target(
    project: &Project,
    selected: &BTreeSet<ClipId>,
    primary: Option<&ClipId>,
    source_active: bool,
) -> Option<(ClipId, FitMode)> {
    if source_active {
        return None;
    }
    let order = primary
        .into_iter()
        .chain(selected.iter())
        .collect::<Vec<&ClipId>>();
    for clip_id in order {
        let Some((track, _, clip)) = project.find_clip(clip_id) else {
            continue;
        };
        if track.kind == TrackKind::Audio || track.locked {
            continue;
        }
        return Some((clip.id.clone(), clip.transform.fit));
    }
    None
}

fn screen_corners(geometry: &LayerScreenGeometry, mapping: &CanvasMapping) -> [Vec2; 4] {
    geometry
        .corners
        .map(|corner| mapping.canvas_to_screen(corner))
}

fn midpoint(a: Vec2, b: Vec2) -> Vec2 {
    Vec2::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5)
}

fn sub(a: Vec2, b: Vec2) -> Vec2 {
    Vec2::new(a.x - b.x, a.y - b.y)
}

fn dot(a: Vec2, b: Vec2) -> f32 {
    a.x * b.x + a.y * b.y
}

fn length(v: Vec2) -> f32 {
    (v.x * v.x + v.y * v.y).sqrt()
}

fn positive_scale(ui_scale: f32) -> f32 {
    if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    }
}

/// Clamps `point` into the given axis-aligned rectangle.
fn clamp_point(point: Vec2, min: Vec2, max: Vec2) -> Vec2 {
    Vec2::new(point.x.clamp(min.x, max.x), point.y.clamp(min.y, max.y))
}

fn point_in_rect(point: Vec2, min: Vec2, max: Vec2) -> bool {
    point.x >= min.x && point.x <= max.x && point.y >= min.y && point.y <= max.y
}

/// Visible pixels of the current canvas inside the overlay widget.
fn canvas_view_bounds(mapping: &CanvasMapping) -> (Vec2, Vec2) {
    let canvas = mapping.canvas_rect();
    let left = canvas.x.max(0.0);
    let right = (canvas.x + canvas.width).min(mapping.widget.x);
    let top = canvas.y.max(0.0);
    let bottom = (canvas.y + canvas.height).min(mapping.widget.y);
    if right >= left && bottom >= top {
        (Vec2::new(left, top), Vec2::new(right, bottom))
    } else {
        (
            Vec2::new(canvas.x, canvas.y),
            Vec2::new(canvas.x + canvas.width, canvas.y + canvas.height),
        )
    }
}

/// Clips `p0 -> p1` to an axis-aligned rectangle (Liang-Barsky), preserving endpoint order.
fn clip_segment_to_rect(mut p0: Vec2, mut p1: Vec2, min: Vec2, max: Vec2) -> Option<(Vec2, Vec2)> {
    let dx = p1.x - p0.x;
    let dy = p1.y - p0.y;
    if !(dx.is_finite() && dy.is_finite() && p0.x.is_finite() && p0.y.is_finite()) {
        return None;
    }
    let mut t0 = 0.0_f32;
    let mut t1 = 1.0_f32;
    let edges = [
        (-dx, p0.x - min.x),
        (dx, max.x - p0.x),
        (-dy, p0.y - min.y),
        (dy, max.y - p0.y),
    ];
    for (p, q) in edges {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    if t0 > t1 {
        return None;
    }
    let a = Vec2::new(p0.x + dx * t0, p0.y + dy * t0);
    let b = Vec2::new(p0.x + dx * t1, p0.y + dy * t1);
    p0 = clamp_point(a, min, max);
    p1 = clamp_point(b, min, max);
    Some((p0, p1))
}

fn segment_is_visible(segment: &(Vec2, Vec2)) -> bool {
    length(sub(segment.1, segment.0)) > 1.0e-3
}

fn quad_intersects_rect(corners: &[Vec2; 4], min: Vec2, max: Vec2) -> bool {
    if corners.iter().any(|point| point_in_rect(*point, min, max)) {
        return true;
    }
    let view_corners = [min, Vec2::new(max.x, min.y), max, Vec2::new(min.x, max.y)];
    if view_corners
        .iter()
        .any(|point| point_in_obb(corners, *point))
    {
        return true;
    }
    (0..4).any(|index| {
        clip_segment_to_rect(corners[index], corners[(index + 1) % 4], min, max)
            .is_some_and(|segment| segment_is_visible(&segment))
    })
}

fn inset_bounds(min: Vec2, max: Vec2, inset: f32) -> (Vec2, Vec2) {
    let center = midpoint(min, max);
    let safe_min = Vec2::new((min.x + inset).min(center.x), (min.y + inset).min(center.y));
    let safe_max = Vec2::new((max.x - inset).max(center.x), (max.y - inset).max(center.y));
    (safe_min, safe_max)
}

fn normalized(vector: Vec2) -> Option<Vec2> {
    let len = length(vector);
    if len.is_finite() && len > 1.0e-6 {
        Some(Vec2::new(vector.x / len, vector.y / len))
    } else {
        None
    }
}

/// Screen-space gizmo geometry: the frame and `uncropped` contour stay at true layer pixels;
/// edge/corner/rotate handles sit on the visible intersection with the canvas viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GizmoScreenLayout {
    /// Whether the cropped layer quad intersects the visible canvas pixels at all.
    pub visible: bool,
    /// True screen-space corners of the cropped layer quad.
    pub corners: [Vec2; 4],
    /// True screen-space corners of the uncropped layer quad.
    pub uncropped: [Vec2; 4],
    /// Cropped frame edges clipped to the visible canvas; indexed by edge (`Top`, `Right`,
    /// `Bottom`, `Left`).
    pub frame_segments: [Option<(Vec2, Vec2)>; 4],
    /// Uncropped contour edges clipped to the visible canvas.
    pub uncropped_segments: [Option<(Vec2, Vec2)>; 4],
    /// Visible crop-edge handle at the midpoint of each visible frame edge.
    pub crop_centers: [Option<Vec2>; 4],
    /// Visible scale-corner handles: true corners when visible, otherwise the nearest visible
    /// intersection of an incident edge with the viewport.
    pub scale_centers: [Option<Vec2>; 4],
    /// Visible point on the top edge from which the rotate handle is offset.
    pub rotate_anchor: Option<Vec2>,
    /// Rotate handle position, flipped inward when the outward offset would leave the viewport.
    pub rotate_center: Option<Vec2>,
}

/// Builds the drawable/hit-testable screen layout used by both the overlay program and hit
/// testing. Layer geometry is never compressed or clamped: the frame always matches rendered
/// pixels. Handles are derived from the visible edge intersections; fully offscreen layers
/// expose no handles.
#[must_use]
pub fn screen_layout(
    geometry: &LayerScreenGeometry,
    mapping: &CanvasMapping,
    ui_scale: f32,
) -> GizmoScreenLayout {
    let scale = positive_scale(ui_scale);
    let (view_min, view_max) = canvas_view_bounds(mapping);
    let corners = screen_corners(geometry, mapping);
    let uncropped = geometry
        .uncropped_corners
        .map(|corner| mapping.canvas_to_screen(corner));
    if !quad_intersects_rect(&corners, view_min, view_max) {
        return GizmoScreenLayout {
            visible: false,
            corners,
            uncropped,
            frame_segments: [None; 4],
            uncropped_segments: [None; 4],
            crop_centers: [None; 4],
            scale_centers: [None; 4],
            rotate_anchor: None,
            rotate_center: None,
        };
    }

    let raw_segment = |points: &[Vec2; 4], index: usize| {
        let segment =
            clip_segment_to_rect(points[index], points[(index + 1) % 4], view_min, view_max);
        segment.filter(segment_is_visible)
    };
    let frame_segments = std::array::from_fn(|index| raw_segment(&corners, index));
    let uncropped_segments = std::array::from_fn(|index| raw_segment(&uncropped, index));
    let (handle_min, handle_max) =
        inset_bounds(view_min, view_max, HANDLE_BOUNDARY_INSET_PX * scale);
    let clamp_handle = |point: Vec2| clamp_point(point, handle_min, handle_max);
    let crop_centers =
        frame_segments.map(|segment| segment.map(|(a, b)| clamp_handle(midpoint(a, b))));

    let view_corners = [
        view_min,
        Vec2::new(view_max.x, view_min.y),
        view_max,
        Vec2::new(view_min.x, view_max.y),
    ];
    let covers_view = view_corners
        .iter()
        .all(|point| point_in_obb(&corners, *point));
    let (safe_min, safe_max) = inset_bounds(view_min, view_max, HANDLE_VIEW_INSET_PX * scale);
    let mut scale_centers = [None; 4];
    for index in 0..4 {
        let corner = corners[index];
        if point_in_rect(corner, view_min, view_max) {
            scale_centers[index] = Some(clamp_handle(corner));
            continue;
        }
        let mut best: Option<(f32, Vec2)> = None;
        for edge in [(index + 3) % 4, index] {
            let Some((a, b)) = frame_segments[edge] else {
                continue;
            };
            for endpoint in [a, b] {
                let delta = sub(corner, endpoint);
                let dist_sq = dot(delta, delta);
                if dist_sq.is_finite() && best.is_none_or(|(previous, _)| dist_sq < previous) {
                    best = Some((dist_sq, endpoint));
                }
            }
        }
        if let Some((_, point)) = best {
            scale_centers[index] = Some(clamp_handle(point));
        } else if covers_view {
            scale_centers[index] = Some(clamp_point(corner, safe_min, safe_max));
        }
    }

    let top_anchor = frame_segments[CropEdge::Top.index()]
        .map(|(a, b)| midpoint(a, b))
        .or_else(|| {
            let top_mid = midpoint(corners[0], corners[1]);
            Some(clamp_point(top_mid, safe_min, safe_max))
        });
    let tangent = normalized(sub(corners[1], corners[0]))
        .or_else(|| normalized(geometry.local_x_axis))
        .unwrap_or(Vec2::new(1.0, 0.0));
    let inward = Vec2::new(-tangent.y, tangent.x);
    let offset = ROTATE_HANDLE_OFFSET_PX * scale;
    let rotate_center = top_anchor.map(|anchor| {
        let outward = Vec2::new(anchor.x - inward.x * offset, anchor.y - inward.y * offset);
        if point_in_rect(outward, safe_min, safe_max) {
            return outward;
        }
        let inward_center = Vec2::new(anchor.x + inward.x * offset, anchor.y + inward.y * offset);
        clamp_point(inward_center, safe_min, safe_max)
    });

    GizmoScreenLayout {
        visible: true,
        corners,
        uncropped,
        frame_segments,
        uncropped_segments,
        crop_centers,
        scale_centers,
        rotate_anchor: top_anchor,
        rotate_center,
    }
}

fn crop_handle_hit(layout: &GizmoScreenLayout, cursor: Vec2, ui_scale: f32) -> Option<CropEdge> {
    for (index, center) in layout.crop_centers.iter().enumerate() {
        let Some(center) = center else {
            continue;
        };
        let edge = CropEdge::from_index(index)?;
        let next = (index + 1) % 4;
        let Some(tangent) = normalized(sub(layout.corners[next], layout.corners[index])) else {
            continue;
        };
        let normal = Vec2::new(-tangent.y, tangent.x);
        let d = sub(cursor, *center);
        if dot(d, tangent).abs() <= 8.0 * ui_scale && dot(d, normal).abs() <= 5.0 * ui_scale {
            return Some(edge);
        }
    }
    None
}

fn point_in_obb(corners: &[Vec2; 4], point: Vec2) -> bool {
    let tl = corners[0];
    let edge_x = sub(corners[1], tl);
    let edge_y = sub(corners[3], tl);
    let det = edge_x.x * edge_y.y - edge_x.y * edge_y.x;
    if !det.is_finite() || det.abs() < 1.0e-8 {
        return false;
    }
    let d = sub(point, tl);
    let u = (d.x * edge_y.y - d.y * edge_y.x) / det;
    let v = (edge_x.x * d.y - edge_x.y * d.x) / det;
    (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)
}

/// Priority: rotate handle, scale corners, crop side handles, clip body.
#[must_use]
pub fn hit_test_gizmo(
    geometry: &LayerScreenGeometry,
    mapping: &CanvasMapping,
    cursor_screen: Vec2,
    ui_scale: f32,
) -> Option<GizmoHandle> {
    let scale = positive_scale(ui_scale);
    let hit_radius = 8.0 * scale;
    let layout = screen_layout(geometry, mapping, scale);
    if !layout.visible {
        return None;
    }
    if let Some(center) = layout.rotate_center
        && length(sub(cursor_screen, center)) <= hit_radius
    {
        return Some(GizmoHandle::Rotate);
    }
    for (index, center) in layout.scale_centers.iter().enumerate() {
        if let Some(center) = center
            && length(sub(cursor_screen, *center)) <= hit_radius
        {
            return Some(GizmoHandle::ScaleCorner(index));
        }
    }
    if let Some(edge) = crop_handle_hit(&layout, cursor_screen, scale) {
        return Some(GizmoHandle::CropEdge(edge));
    }
    if point_in_obb(&layout.corners, cursor_screen) {
        return Some(GizmoHandle::Move);
    }
    None
}

fn clamp_crop_side(value: f32, opposite: f32) -> f32 {
    let max = (MAX_CROP_SUM - opposite.max(0.0)).max(0.0);
    value.clamp(0.0, max)
}

/// Applies one crop edge drag using the visible geometry axes so crop sides always map to
/// `crop.left`/`right`/`top`/`bottom` directly; flips only mirror UVs inside the crop rectangle
/// in `LayerScreenGeometry` and never swap handles.
#[must_use]
pub fn compute_crop_update(
    start_crop: Crop,
    geometry: &LayerScreenGeometry,
    edge: CropEdge,
    delta_canvas: Vec2,
    start_scale: f32,
) -> Crop {
    let delta_local_x = dot(delta_canvas, geometry.local_x_axis);
    let delta_local_y = dot(delta_canvas, geometry.local_y_axis);
    let scale = start_scale.max(1.0e-4);
    let dx_frac = delta_local_x / (geometry.pre_crop_size_px.x.max(1.0e-3) * scale);
    let dy_frac = delta_local_y / (geometry.pre_crop_size_px.y.max(1.0e-3) * scale);
    let mut crop = start_crop;
    match edge {
        CropEdge::Left => {
            crop.left = clamp_crop_side(crop.left + dx_frac, crop.right);
        }
        CropEdge::Right => {
            crop.right = clamp_crop_side(crop.right - dx_frac, crop.left);
        }
        CropEdge::Top => {
            crop.top = clamp_crop_side(crop.top + dy_frac, crop.bottom);
        }
        CropEdge::Bottom => {
            crop.bottom = clamp_crop_side(crop.bottom - dy_frac, crop.top);
        }
    }
    crop
}

fn move_update(
    start: &GizmoDragStart,
    cursor_canvas: Vec2,
    modifiers: GizmoModifiers,
) -> (Vec2, Vec<SnapGuide>) {
    let delta = sub(cursor_canvas, start.start_cursor_canvas);
    let half_w = start.canvas_size.x * 0.5;
    let half_h = start.canvas_size.y * 0.5;
    let mut position = Vec2::new(
        start.start_transform.position.x + delta.x / half_w.max(1.0e-3),
        start.start_transform.position.y + delta.y / half_h.max(1.0e-3),
    );
    let mut guides = Vec::new();
    let snap_disabled = modifiers.alt || modifiers.ctrl;
    if snap_disabled {
        return (position, guides);
    }
    let threshold = 6.0 * modifiers.ui_scale / modifiers.canvas_to_screen_scale.max(0.01);
    let shifted = start
        .geometry
        .corners
        .map(|corner| Vec2::new(corner.x + delta.x, corner.y + delta.y));
    let min_x = shifted.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
    let max_x = shifted
        .iter()
        .map(|p| p.x)
        .fold(f32::NEG_INFINITY, f32::max);
    let min_y = shifted.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
    let max_y = shifted
        .iter()
        .map(|p| p.y)
        .fold(f32::NEG_INFINITY, f32::max);
    let candidates_x = [
        (-position.x * half_w, start.canvas_size.x * 0.5),
        (-min_x, 0.0),
        (start.canvas_size.x - max_x, start.canvas_size.x),
    ];
    if let Some((shift, guide)) = candidates_x
        .into_iter()
        .filter(|(shift, _)| shift.abs() <= threshold)
        .min_by(|(a, _), (b, _)| a.abs().total_cmp(&b.abs()))
    {
        position.x += shift / half_w.max(1.0e-3);
        guides.push(SnapGuide {
            axis: SnapAxis::Vertical,
            position_px: guide,
        });
    }
    let candidates_y = [
        (-position.y * half_h, start.canvas_size.y * 0.5),
        (-min_y, 0.0),
        (start.canvas_size.y - max_y, start.canvas_size.y),
    ];
    if let Some((shift, guide)) = candidates_y
        .into_iter()
        .filter(|(shift, _)| shift.abs() <= threshold)
        .min_by(|(a, _), (b, _)| a.abs().total_cmp(&b.abs()))
    {
        position.y += shift / half_h.max(1.0e-3);
        guides.push(SnapGuide {
            axis: SnapAxis::Horizontal,
            position_px: guide,
        });
    }
    (position, guides)
}

fn scale_update(start: &GizmoDragStart, cursor_canvas: Vec2) -> f32 {
    let anchor = start.geometry.anchor_canvas;
    let start_dist = length(sub(start.start_cursor_canvas, anchor));
    let curr_dist = length(sub(cursor_canvas, anchor));
    let ratio = if start_dist < 1.0e-3 {
        1.0 + (curr_dist - start_dist) / start.geometry.pre_crop_size_px.x.max(1.0e-3)
    } else {
        curr_dist / start_dist
    };
    let scale = start.start_transform.scale * ratio;
    if scale.is_finite() {
        scale.max(MIN_SCALE)
    } else {
        start.start_transform.scale.max(MIN_SCALE)
    }
}

/// Angles are normalized across the ±π branch cut so crossing -X does not add/subtract a full
/// turn; multi-turn accumulation is handled incrementally by the interactive drag state.
pub(crate) fn wrap_angle_pi(angle: f32) -> f32 {
    (angle + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

fn rotate_update(start: &GizmoDragStart, cursor_canvas: Vec2, snap: bool) -> f32 {
    let anchor = start.geometry.anchor_canvas;
    let start_dx = start.start_cursor_canvas.x - anchor.x;
    let start_dy = start.start_cursor_canvas.y - anchor.y;
    let current_dx = cursor_canvas.x - anchor.x;
    let current_dy = cursor_canvas.y - anchor.y;
    if start_dx * start_dx + start_dy * start_dy < 1.0e-6
        || current_dx * current_dx + current_dy * current_dy < 1.0e-6
    {
        return start.start_transform.rotation;
    }
    let a0 = start_dy.atan2(start_dx);
    let a1 = current_dy.atan2(current_dx);
    let delta = wrap_angle_pi(a1 - a0);
    let delta_deg = f64::from(delta).to_degrees() as f32;
    let rotation = start.start_transform.rotation + delta_deg;
    if snap && rotation.is_finite() {
        (rotation / 15.0).round() * 15.0
    } else {
        rotation
    }
}

#[must_use]
pub fn compute_drag_update(
    start: &GizmoDragStart,
    cursor_canvas: Vec2,
    modifiers: GizmoModifiers,
) -> GizmoDragUpdate {
    let delta = sub(cursor_canvas, start.start_cursor_canvas);
    let mut transform = start.start_transform;
    let mut crop = start.start_crop;
    let mut guides = Vec::new();
    match start.handle {
        GizmoHandle::Move => {
            let (position, active_guides) = move_update(start, cursor_canvas, modifiers);
            transform.position = position;
            guides = active_guides;
        }
        GizmoHandle::ScaleCorner(_) => {
            transform.scale = scale_update(start, cursor_canvas);
        }
        GizmoHandle::Rotate => {
            transform.rotation = rotate_update(start, cursor_canvas, modifiers.shift);
        }
        GizmoHandle::CropEdge(edge) => {
            crop = compute_crop_update(
                start.start_crop,
                &start.geometry,
                edge,
                delta,
                start.start_transform.scale,
            );
        }
    }
    GizmoDragUpdate {
        transform,
        crop,
        snap_guides: guides,
    }
}
