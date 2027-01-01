//! Interactive `shader::Program` combining safe zones, gizmo drawing and zero-message drag
//! coalescing with a single preview override publication per redraw.

use std::collections::BTreeSet;
use std::sync::Arc;

use iced::widget::shader::{self, Action};
use iced::{Color, Point, Rectangle};
use kerframe_core::{ClipId, Crop, ProjectSnapshot, SampledTransform, TimeUs, TrackId, Vec2};
use kerframe_render::PreviewOverride;

use kerframe_design::theme::{HexColor, ThemeTokens};
use kerframe_session::playback::preview_control::{
    ActiveInteractiveEdit, InteractiveEditKind, PreviewController,
};

use super::gizmos::{
    CropEdge, GizmoDragStart, GizmoDragUpdate, GizmoEdit, GizmoEditValue, GizmoHandle,
    GizmoModifiers, GizmoScreenLayout, GizmoTarget, SnapAxis, SnapGuide, find_gizmo_target,
    geometry_for_clip, hit_test_gizmo, screen_layout, wrap_angle_pi,
};
use super::shader::{OverlayInstance, PlayerOverlayPrimitive, allocate_overlay_id};
use super::zones::safe_zone_instances;
use super::{CanvasMapping, ViewportDisplayOptions};

fn token_color(hex: HexColor, alpha: f32) -> Color {
    let color = hex.to_iced();
    Color::from_rgba(color.r, color.g, color.b, (color.a * alpha).clamp(0.0, 1.0))
}

const GIZMO_DRAG_THRESHOLD_PX: f32 = 1.5;

#[derive(Clone)]
struct DragState {
    token: ActiveInteractiveEdit,
    clip_id: ClipId,
    source_start: TimeUs,
    target_track_id: TrackId,
    local_time_us: TimeUs,
    handle: GizmoHandle,
    start: GizmoDragStart,
    transform: SampledTransform,
    crop: Crop,
    moved: bool,
    last_rotation_angle: Option<f32>,
    rotation_delta_rad: f32,
}

fn cursor_angle(anchor: Vec2, cursor: Vec2) -> Option<f32> {
    let dx = cursor.x - anchor.x;
    let dy = cursor.y - anchor.y;
    if dx.is_finite() && dy.is_finite() && dx * dx + dy * dy >= 1.0e-6 {
        Some(dy.atan2(dx))
    } else {
        None
    }
}

impl DragState {
    fn rotation_update(
        &mut self,
        cursor_canvas: Vec2,
        modifiers: GizmoModifiers,
    ) -> GizmoDragUpdate {
        let anchor = self.start.geometry.anchor_canvas;
        if let Some(angle) = cursor_angle(anchor, cursor_canvas) {
            if let Some(previous) = self.last_rotation_angle {
                let step = wrap_angle_pi(angle - previous);
                if step.is_finite() {
                    self.rotation_delta_rad += step;
                }
            }
            self.last_rotation_angle = Some(angle);
        }
        let mut transform = self.start.start_transform;
        let rotation = transform.rotation + self.rotation_delta_rad.to_degrees();
        transform.rotation = if modifiers.shift && rotation.is_finite() {
            (rotation / 15.0).round() * 15.0
        } else if rotation.is_finite() {
            rotation
        } else {
            self.start.start_transform.rotation
        };
        GizmoDragUpdate {
            transform,
            crop: self.start.start_crop,
            snap_guides: Vec::new(),
        }
    }

    fn commit_value(&self) -> Option<GizmoEditValue> {
        match self.handle {
            GizmoHandle::Move => (self.transform.position != self.start.start_transform.position)
                .then_some(GizmoEditValue::Position(self.transform.position)),
            GizmoHandle::ScaleCorner(_) => (self.transform.scale
                != self.start.start_transform.scale)
                .then_some(GizmoEditValue::Scale(self.transform.scale)),
            GizmoHandle::Rotate => (self.transform.rotation != self.start.start_transform.rotation)
                .then_some(GizmoEditValue::Rotation(self.transform.rotation)),
            GizmoHandle::CropEdge(_) => {
                (self.crop != self.start.start_crop).then_some(GizmoEditValue::Crop(self.crop))
            }
        }
    }
}

/// Local widget state for the overlay program.
#[derive(Default)]
pub struct OverlayState {
    pending_cursor: Option<Point>,
    drag: Option<DragState>,
    hover: Option<GizmoHandle>,
    snap_guides: Vec<SnapGuide>,
    alt: bool,
    ctrl: bool,
    shift: bool,
}

impl OverlayState {
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }
}

/// On-canvas overlay `shader::Program`: safe zones, gizmo frame/handles, coalesced drag
/// publication and a single commit message on `MouseUp`.
pub struct PlayerOverlayProgram<Message> {
    tokens: ThemeTokens,
    snapshot: Arc<ProjectSnapshot>,
    selected: BTreeSet<ClipId>,
    playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
    is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
    controller: Arc<PreviewController>,
    display: ViewportDisplayOptions,
    source_active: bool,
    native_zoom: bool,
    scale_factor: f32,
    primitive_id: u64,
    on_commit: Arc<dyn Fn(GizmoEdit) -> Message + Send + Sync>,
}

impl<Message> PlayerOverlayProgram<Message> {
    #[must_use]
    pub fn new(
        tokens: ThemeTokens,
        snapshot: Arc<ProjectSnapshot>,
        controller: Arc<PreviewController>,
        playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
        is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
        on_commit: Arc<dyn Fn(GizmoEdit) -> Message + Send + Sync>,
    ) -> Self {
        Self {
            tokens,
            snapshot,
            selected: BTreeSet::new(),
            playhead,
            is_playing,
            controller,
            display: ViewportDisplayOptions::default(),
            source_active: false,
            native_zoom: false,
            scale_factor: 1.0,
            primitive_id: allocate_overlay_id(),
            on_commit,
        }
    }

    #[must_use]
    pub fn with_selection(mut self, selected: &BTreeSet<ClipId>) -> Self {
        self.selected.clone_from(selected);
        self
    }

    #[must_use]
    pub fn with_display(mut self, display: ViewportDisplayOptions) -> Self {
        self.display = display;
        self
    }

    #[must_use]
    pub fn with_source_active(mut self, source_active: bool) -> Self {
        self.source_active = source_active;
        self
    }

    #[must_use]
    pub fn with_native_zoom(mut self, native_zoom: bool) -> Self {
        self.native_zoom = native_zoom;
        self
    }

    #[must_use]
    pub fn with_scale_factor(mut self, scale_factor: f32) -> Self {
        if scale_factor.is_finite() && scale_factor > 0.0 {
            self.scale_factor = scale_factor;
        }
        self
    }

    #[must_use]
    pub fn with_primitive_id(mut self, primitive_id: u64) -> Self {
        self.primitive_id = primitive_id;
        self
    }

    fn mapping(&self, bounds: Rectangle) -> CanvasMapping {
        let canvas = &self.snapshot.project().canvas;
        CanvasMapping::new(
            bounds.size(),
            (canvas.width, canvas.height),
            self.native_zoom,
            self.scale_factor,
        )
    }

    fn target_for(&self, state: &OverlayState) -> Option<GizmoTarget> {
        let project = self.snapshot.project();
        let playhead = (self.playhead)();
        let canvas = &project.canvas;
        let mut target = find_gizmo_target(
            project,
            &self.selected,
            playhead,
            canvas.width as f32,
            canvas.height as f32,
        )?;
        if !self.drag_is_stale(state)
            && let Some(drag) = &state.drag
            && drag.clip_id == target.clip_id
            && let Some((_, _, clip)) = project.find_clip(&drag.clip_id)
            && let Some(geometry) = geometry_for_clip(
                project,
                clip,
                canvas.width as f32,
                canvas.height as f32,
                &drag.transform,
                &drag.crop,
            )
        {
            target.transform = drag.transform;
            target.crop = drag.crop;
            target.geometry = geometry;
        }
        Some(target)
    }

    fn drag_is_stale(&self, state: &OverlayState) -> bool {
        let Some(drag) = &state.drag else {
            return false;
        };
        self.source_active
            || (self.is_playing)()
            || drag.token.identity != self.snapshot.identity()
            || drag.token.revision != self.snapshot.revision()
            || !self.controller.is_edit_active(drag.token)
    }

    fn cancel_drag(&self, state: &mut OverlayState, submit_base: bool) {
        if let Some(drag) = state.drag.take()
            && self.controller.is_edit_active(drag.token)
        {
            self.controller.finish_move_edit(drag.token, submit_base);
        }
        state.pending_cursor = None;
        state.snap_guides.clear();
        state.hover = None;
    }

    fn apply_cursor(
        &self,
        state: &mut OverlayState,
        local: Point,
        bounds: Rectangle,
        publish: bool,
    ) {
        let mapping = self.mapping(bounds);
        let cursor_canvas = mapping.screen_to_canvas(Vec2::new(local.x, local.y));
        let modifiers = GizmoModifiers {
            alt: state.alt,
            ctrl: state.ctrl,
            shift: state.shift,
            ui_scale: self.tokens.ui_scale,
            canvas_to_screen_scale: mapping.canvas_to_screen_scale(),
        };
        let Some(drag) = state.drag.as_mut() else {
            return;
        };
        if !drag.moved {
            let delta = Vec2::new(
                cursor_canvas.x - drag.start.start_cursor_canvas.x,
                cursor_canvas.y - drag.start.start_cursor_canvas.y,
            );
            let distance = (delta.x * delta.x + delta.y * delta.y).sqrt();
            let threshold = GIZMO_DRAG_THRESHOLD_PX * self.tokens.ui_scale
                / mapping.canvas_to_screen_scale().max(0.01);
            if distance < threshold {
                return;
            }
            drag.moved = true;
        }
        let update = if drag.handle == GizmoHandle::Rotate {
            drag.rotation_update(cursor_canvas, modifiers)
        } else {
            drag.start.update(cursor_canvas, modifiers)
        };
        drag.transform = update.transform;
        drag.crop = update.crop;
        if publish {
            let preview = PreviewOverride {
                trim: None,
                clip_id: drag.clip_id.clone(),
                source_start: drag.source_start,
                target_track_id: drag.target_track_id.clone(),
                timeline_start: drag.source_start,
                video_fade: None,
                group: Vec::new(),
                position: Some(update.transform.position),
                scale: Some(update.transform.scale),
                rotation: Some(update.transform.rotation),
                crop: Some(update.crop),
                fit: None,
            };
            self.controller.move_preview(drag.token, Some(preview));
        }
        state.snap_guides = update.snap_guides;
    }

    fn hover_at(&self, bounds: Rectangle, local: Point) -> Option<GizmoHandle> {
        if self.source_active
            || (self.is_playing)()
            || self.selected.is_empty()
            || local.x < 0.0
            || local.y < 0.0
            || local.x > bounds.width
            || local.y > bounds.height
        {
            return None;
        }
        let project = self.snapshot.project();
        let canvas = &project.canvas;
        let playhead = (self.playhead)();
        let target = find_gizmo_target(
            project,
            &self.selected,
            playhead,
            canvas.width as f32,
            canvas.height as f32,
        )?;
        if target.locked {
            return None;
        }
        let mapping = self.mapping(bounds);
        hit_test_gizmo(
            &target.geometry,
            &mapping,
            Vec2::new(local.x, local.y),
            self.tokens.ui_scale,
        )
    }

    fn build_instances(&self, state: &OverlayState, bounds: Rectangle) -> Vec<OverlayInstance> {
        if self.source_active {
            return Vec::new();
        }
        let mapping = self.mapping(bounds);
        let scale = self.tokens.ui_scale;
        let mut instances = safe_zone_instances(
            &self.tokens,
            self.display.safe_zones,
            mapping.canvas_rect(),
            scale,
        );
        let Some(target) = self.target_for(state) else {
            return instances;
        };
        let border_width = (self.tokens.metrics.border_width * scale).max(1.0);
        let layout = screen_layout(&target.geometry, &mapping, scale);
        if !layout.visible {
            return instances;
        }
        self.push_selection_frame(&mut instances, &target, &layout, border_width);
        super::masks::push_contours(
            &mut instances,
            self.snapshot.project(),
            &target,
            &mapping,
            &self.tokens,
        );
        if target.locked {
            return instances;
        }
        let active = self.active_handle(state);
        self.push_anchor_rotate(
            &mut instances,
            &target,
            &layout,
            &mapping,
            active,
            border_width,
        );
        self.push_transform_handles(&mut instances, &layout, active, border_width);
        self.push_snap_guides(&mut instances, state, &mapping, border_width);
        instances
    }

    fn active_handle(&self, state: &OverlayState) -> Option<GizmoHandle> {
        if self.drag_is_stale(state) {
            return None;
        }
        let hover_active = !self.source_active && !(self.is_playing)() && !self.selected.is_empty();
        state
            .drag
            .as_ref()
            .map(|drag| drag.handle)
            .or_else(|| hover_active.then_some(state.hover).flatten())
    }

    fn push_selection_frame(
        &self,
        instances: &mut Vec<OverlayInstance>,
        target: &GizmoTarget,
        layout: &GizmoScreenLayout,
        border_width: f32,
    ) {
        let selection = self.tokens.nle.selection_ring;
        let frame_color = if target.locked {
            token_color(selection, 0.45)
        } else {
            token_color(selection, 1.0)
        };
        for (a, b) in layout.frame_segments.iter().flatten() {
            instances.push(OverlayInstance::segment(
                *a,
                *b,
                border_width * 1.5,
                0.0,
                frame_color,
            ));
        }
        if target.crop != Crop::NONE {
            for (a, b) in layout.uncropped_segments.iter().flatten() {
                instances.push(OverlayInstance::segment(
                    *a,
                    *b,
                    border_width,
                    0.0,
                    token_color(selection, 0.30),
                ));
            }
        }
    }

    fn push_anchor_rotate(
        &self,
        instances: &mut Vec<OverlayInstance>,
        target: &GizmoTarget,
        layout: &GizmoScreenLayout,
        mapping: &CanvasMapping,
        active: Option<GizmoHandle>,
        border_width: f32,
    ) {
        let selection = self.tokens.nle.selection_ring;
        let accent = self.tokens.ui.accent;
        let surface = self.tokens.ui.bg_surface;
        let scale = self.tokens.ui_scale;
        let anchor = mapping.canvas_to_screen(target.geometry.anchor_canvas);
        let arm = 6.0 * scale;
        instances.push(OverlayInstance::segment(
            Vec2::new(anchor.x - arm, anchor.y),
            Vec2::new(anchor.x + arm, anchor.y),
            border_width,
            0.0,
            token_color(selection, 0.9),
        ));
        instances.push(OverlayInstance::segment(
            Vec2::new(anchor.x, anchor.y - arm),
            Vec2::new(anchor.x, anchor.y + arm),
            border_width,
            0.0,
            token_color(selection, 0.9),
        ));
        if let (Some(anchor), Some(rotate_center)) = (layout.rotate_anchor, layout.rotate_center) {
            let rotate_active = active == Some(GizmoHandle::Rotate);
            instances.push(OverlayInstance::segment(
                anchor,
                rotate_center,
                border_width * 1.5,
                0.0,
                token_color(selection, 0.9),
            ));
            instances.push(OverlayInstance::circle(
                rotate_center,
                5.0 * scale,
                border_width * 1.5,
                token_color(surface, 1.0),
                token_color(if rotate_active { accent } else { selection }, 1.0),
            ));
        }
    }

    fn push_transform_handles(
        &self,
        instances: &mut Vec<OverlayInstance>,
        layout: &GizmoScreenLayout,
        active: Option<GizmoHandle>,
        border_width: f32,
    ) {
        let selection = self.tokens.nle.selection_ring;
        let accent = self.tokens.ui.accent;
        let surface = self.tokens.ui.bg_surface;
        let scale = self.tokens.ui_scale;
        let corners = layout.corners;
        let edge_angle = |index: usize| {
            let a = corners[index];
            let b = corners[(index + 1) % 4];
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            if dx == 0.0 && dy == 0.0 {
                0.0
            } else {
                dy.atan2(dx)
            }
        };
        let angle_x = edge_angle(0);
        for (index, center) in layout.scale_centers.iter().enumerate() {
            let Some(center) = center else {
                continue;
            };
            let corner_active = active == Some(GizmoHandle::ScaleCorner(index));
            instances.push(OverlayInstance::filled_rect(
                *center,
                Vec2::new(4.0 * scale, 4.0 * scale),
                angle_x,
                1.0 * scale,
                border_width * 1.5,
                token_color(surface, 1.0),
                token_color(if corner_active { accent } else { selection }, 1.0),
            ));
        }
        for (index, center) in layout.crop_centers.iter().enumerate() {
            let Some(center) = center else {
                continue;
            };
            let Some(edge) = CropEdge::from_index(index) else {
                continue;
            };
            let edge_active = active == Some(GizmoHandle::CropEdge(edge));
            instances.push(OverlayInstance::filled_rect(
                *center,
                Vec2::new(8.0 * scale, 2.5 * scale),
                edge_angle(index),
                2.5 * scale,
                border_width * 1.5,
                token_color(surface, 1.0),
                token_color(if edge_active { accent } else { selection }, 1.0),
            ));
        }
    }

    fn push_snap_guides(
        &self,
        instances: &mut Vec<OverlayInstance>,
        state: &OverlayState,
        mapping: &CanvasMapping,
        border_width: f32,
    ) {
        let scale = self.tokens.ui_scale;
        let canvas_rect = mapping.canvas_rect();
        let snap_color = token_color(self.tokens.nle.snap_guide, 1.0);
        let active_drag = state.drag.is_some() && !self.drag_is_stale(state);
        for guide in state.snap_guides.iter().filter(|_| active_drag) {
            match guide.axis {
                SnapAxis::Vertical => {
                    let x = mapping
                        .canvas_to_screen(Vec2::new(guide.position_px, canvas_rect.y))
                        .x;
                    instances.push(OverlayInstance::segment(
                        Vec2::new(x, canvas_rect.y),
                        Vec2::new(x, canvas_rect.y + canvas_rect.height),
                        border_width,
                        6.0 * scale,
                        snap_color,
                    ));
                }
                SnapAxis::Horizontal => {
                    let y = mapping
                        .canvas_to_screen(Vec2::new(canvas_rect.x, guide.position_px))
                        .y;
                    instances.push(OverlayInstance::segment(
                        Vec2::new(canvas_rect.x, y),
                        Vec2::new(canvas_rect.x + canvas_rect.width, y),
                        border_width,
                        6.0 * scale,
                        snap_color,
                    ));
                }
            }
        }
    }
    fn handle_cursor_moved(
        &self,
        state: &mut OverlayState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
        position: Point,
    ) -> Option<Action<Message>> {
        let local = cursor.position().map_or(
            Point::new(position.x - bounds.x, position.y - bounds.y),
            |point| Point::new(point.x - bounds.x, point.y - bounds.y),
        );
        if state.drag.is_some() {
            state.pending_cursor = Some(local);
            return Some(Action::request_redraw().and_capture());
        }
        if self.source_active || (self.is_playing)() || self.selected.is_empty() {
            state.pending_cursor = None;
            if state.hover.take().is_some() {
                return Some(Action::request_redraw());
            }
            return None;
        }
        let inside =
            local.x >= 0.0 && local.y >= 0.0 && local.x <= bounds.width && local.y <= bounds.height;
        if !inside {
            state.pending_cursor = None;
            if state.hover.take().is_some() {
                return Some(Action::request_redraw());
            }
            return None;
        }
        state.pending_cursor = Some(local);
        Some(Action::request_redraw())
    }

    fn press_hit(
        &self,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<(Point, GizmoTarget, GizmoHandle)> {
        let position = cursor.position_over(bounds)?;
        let local = Point::new(position.x - bounds.x, position.y - bounds.y);
        let project = self.snapshot.project();
        let canvas = &project.canvas;
        let playhead = (self.playhead)();
        let target = find_gizmo_target(
            project,
            &self.selected,
            playhead,
            canvas.width as f32,
            canvas.height as f32,
        )?;
        if target.locked {
            return None;
        }
        let mapping = self.mapping(bounds);
        let handle = hit_test_gizmo(
            &target.geometry,
            &mapping,
            vec2_from_point(local),
            self.tokens.ui_scale,
        )?;
        Some((local, target, handle))
    }

    fn handle_press(
        &self,
        state: &mut OverlayState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<Action<Message>> {
        if state.drag.is_some() {
            return Some(Action::capture());
        }
        if self.source_active || (self.is_playing)() {
            return None;
        }
        let (local, target, handle) = self.press_hit(bounds, cursor)?;
        let token = self.controller.begin_interactive_edit(
            InteractiveEditKind::Gizmo,
            self.snapshot.identity(),
            self.snapshot.revision(),
        );
        if !self.controller.is_edit_active(token) {
            return None;
        }
        let canvas_size = {
            let project = self.snapshot.project();
            let canvas = &project.canvas;
            Vec2::new(canvas.width as f32, canvas.height as f32)
        };
        let mapping = self.mapping(bounds);
        let start = GizmoDragStart {
            handle,
            start_cursor_canvas: mapping.screen_to_canvas(vec2_from_point(local)),
            start_transform: target.transform,
            start_crop: target.crop,
            geometry: target.geometry,
            canvas_size,
        };
        let last_rotation_angle = if handle == GizmoHandle::Rotate {
            cursor_angle(start.geometry.anchor_canvas, start.start_cursor_canvas)
        } else {
            None
        };
        state.drag = Some(DragState {
            token,
            clip_id: target.clip_id,
            source_start: target.source_start,
            target_track_id: target.track_id,
            local_time_us: target.local_time_us,
            handle,
            last_rotation_angle,
            rotation_delta_rad: 0.0,
            start,
            transform: target.transform,
            crop: target.crop,
            moved: false,
        });
        state.pending_cursor = None;
        state.hover = Some(handle);
        state.snap_guides.clear();
        Some(Action::capture())
    }

    fn handle_release(
        &self,
        state: &mut OverlayState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<Action<Message>> {
        let drag = state.drag.take()?;
        state.drag = Some(drag);
        let final_local = cursor
            .position()
            .map(|point| Point::new(point.x - bounds.x, point.y - bounds.y))
            .or_else(|| state.pending_cursor.take());
        if let Some(local) = final_local {
            self.apply_cursor(state, local, bounds, false);
        }
        let drag = state.drag.take()?;
        let moved = drag.moved;
        let commit = drag.commit_value();
        let token = drag.token;
        let clip_id = drag.clip_id.clone();
        let local_time_us = drag.local_time_us;
        state.pending_cursor = None;
        state.snap_guides.clear();
        let active = self.controller.is_edit_active(token);
        if active {
            if let Some(value) = commit {
                self.controller.finish_move_edit(token, false);
                let edit = GizmoEdit {
                    snapshot_id: token.identity,
                    revision: token.revision,
                    clip_id,
                    local_time_us,
                    value,
                };
                return Some(Action::publish((self.on_commit)(edit)).and_capture());
            }
            self.controller.finish_move_edit(token, moved);
        }
        Some(Action::request_redraw().and_capture())
    }
}

impl<Message: 'static> shader::Program<Message> for PlayerOverlayProgram<Message> {
    type State = OverlayState;
    type Primitive = PlayerOverlayPrimitive;

    fn update(
        &self,
        state: &mut Self::State,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<Action<Message>> {
        if let iced::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(modifiers)) = event {
            state.alt = modifiers.alt();
            state.ctrl = modifiers.control() || modifiers.command();
            state.shift = modifiers.shift();
        }
        if matches!(event, iced::Event::Window(iced::window::Event::Unfocused)) {
            state.alt = false;
            state.ctrl = false;
            state.shift = false;
            if state.drag.is_some() {
                let moved = state.drag.as_ref().is_some_and(|drag| drag.moved);
                self.cancel_drag(state, moved);
                return Some(Action::request_redraw());
            }
        }
        if matches!(
            event,
            iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
        ) && state.drag.is_some()
        {
            let moved = state.drag.as_ref().is_some_and(|drag| drag.moved);
            self.cancel_drag(state, moved);
            return Some(Action::request_redraw().and_capture());
        }
        if self.drag_is_stale(state) {
            let submit_base = state
                .drag
                .as_ref()
                .is_some_and(|drag| drag.moved && self.controller.is_edit_active(drag.token));
            self.cancel_drag(state, submit_base);
        }
        match event {
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                self.handle_cursor_moved(state, bounds, cursor, *position)
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)) => {
                self.handle_press(state, bounds, cursor)
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => {
                self.handle_release(state, bounds, cursor)
            }
            iced::Event::Mouse(iced::mouse::Event::CursorLeft) => {
                if state.drag.is_some() {
                    return None;
                }
                if state.hover.take().is_some() {
                    return Some(Action::request_redraw());
                }
                None
            }
            iced::Event::Window(iced::window::Event::RedrawRequested(_)) => {
                if let Some(local) = state.pending_cursor.take() {
                    if state.drag.is_some() {
                        self.apply_cursor(state, local, bounds, true);
                    } else {
                        state.hover = self.hover_at(bounds, local);
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        _cursor: iced::mouse::Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        let instances = self.build_instances(state, bounds);
        PlayerOverlayPrimitive::with_id(self.primitive_id, instances)
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> iced::mouse::Interaction {
        if self.source_active || (self.is_playing)() || self.selected.is_empty() {
            return iced::mouse::Interaction::None;
        }
        if let Some(drag) = &state.drag
            && !self.drag_is_stale(state)
        {
            return drag.handle.interaction(true);
        }
        if cursor.position_in(bounds).is_none() {
            return iced::mouse::Interaction::None;
        }
        state
            .hover
            .map_or(iced::mouse::Interaction::None, |handle| {
                handle.interaction(false)
            })
    }
}

fn vec2_from_point(point: Point) -> Vec2 {
    Vec2::new(point.x, point.y)
}
