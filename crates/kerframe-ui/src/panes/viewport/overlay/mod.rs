//! Player on-canvas overlay: GPU SDF primitives, safe zones, on-canvas gizmos and interaction.

pub mod gizmos;
pub mod program;
pub mod shader;
pub mod zones;

use kerframe_core::Vec2;

pub use gizmos::{
    CropEdge, GizmoDragStart, GizmoDragUpdate, GizmoEdit, GizmoEditValue, GizmoHandle,
    GizmoModifiers, GizmoScreenLayout, GizmoTarget, SnapAxis, SnapGuide, canonical_playhead_us,
    compute_crop_update, compute_drag_update, find_gizmo_target, fit_control_target,
    geometry_for_clip, hit_test_gizmo, screen_layout,
};
pub use program::{OverlayState, PlayerOverlayProgram};
pub use shader::{
    OverlayInstance, PLAYER_OVERLAY_WGSL, PlayerOverlayPipeline, PlayerOverlayPrimitive,
    allocate_overlay_id, premultiplied_color, srgb_to_linear, srgb_to_linear_rgb,
};
pub use zones::safe_zone_instances;

#[cfg(test)]
mod tests;

/// Safe-zone guide mode stored in session UI state (never mutates the project).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SafeZoneMode {
    #[default]
    Off,
    Broadcast16x9,
    VerticalShorts9x16,
}

impl SafeZoneMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Broadcast16x9 => "16:9",
            Self::VerticalShorts9x16 => "9:16",
        }
    }

    #[must_use]
    pub const fn full_name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Broadcast16x9 => "Broadcast 16:9",
            Self::VerticalShorts9x16 => "Shorts / Reels / TikTok 9:16",
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::Broadcast16x9,
            Self::Broadcast16x9 => Self::VerticalShorts9x16,
            Self::VerticalShorts9x16 => Self::Off,
        }
    }
}

/// Session-only viewport display flags. These never enter `Project`, `Undo/Redo`,
/// `PreviewOverride` or export/render_frame pipelines and never create `BusyInteractiveEdit`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewportDisplayOptions {
    pub bypass_all_fx: bool,
    pub safe_zones: SafeZoneMode,
}

/// Maps logical canvas pixels to logical widget-local coordinates for the player viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasMapping {
    pub origin: Vec2,
    pub size: Vec2,
    pub widget: Vec2,
    pub canvas: Vec2,
    pub scale_factor: f32,
}

impl CanvasMapping {
    #[must_use]
    pub fn new(
        widget_size: iced::Size,
        canvas: (u32, u32),
        native_zoom: bool,
        scale_factor: f32,
    ) -> Self {
        let widget_w = widget_size.width.max(1.0);
        let widget_h = widget_size.height.max(1.0);
        let canvas_w = canvas.0.max(1) as f32;
        let canvas_h = canvas.1.max(1) as f32;
        let dpi = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let (width, height) = if native_zoom {
            (canvas_w / dpi, canvas_h / dpi)
        } else {
            let fit = (widget_w / canvas_w).min(widget_h / canvas_h);
            (canvas_w * fit, canvas_h * fit)
        };
        Self {
            origin: Vec2::new((widget_w - width) * 0.5, (widget_h - height) * 0.5),
            size: Vec2::new(width.max(1.0e-3), height.max(1.0e-3)),
            widget: Vec2::new(widget_w, widget_h),
            canvas: Vec2::new(canvas_w, canvas_h),
            scale_factor: dpi,
        }
    }

    #[must_use]
    pub fn canvas_to_screen(&self, point: Vec2) -> Vec2 {
        Vec2::new(
            self.origin.x + point.x / self.canvas.x * self.size.x,
            self.origin.y + point.y / self.canvas.y * self.size.y,
        )
    }

    #[must_use]
    pub fn screen_to_canvas(&self, point: Vec2) -> Vec2 {
        Vec2::new(
            (point.x - self.origin.x) / self.size.x * self.canvas.x,
            (point.y - self.origin.y) / self.size.y * self.canvas.y,
        )
    }

    #[must_use]
    pub fn canvas_to_screen_scale(&self) -> f32 {
        self.size.x / self.canvas.x
    }

    #[must_use]
    pub fn canvas_rect(&self) -> iced::Rectangle {
        iced::Rectangle {
            x: self.origin.x,
            y: self.origin.y,
            width: self.size.x,
            height: self.size.y,
        }
    }
}
