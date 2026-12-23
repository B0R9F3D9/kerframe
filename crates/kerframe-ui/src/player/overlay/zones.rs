//! Safe-zone overlay geometry from `nle.safe_zone_guide` theme tokens.

use iced::{Color, Rectangle};
use kerframe_core::Vec2;

use crate::theme::{HexColor, ThemeTokens};

use super::SafeZoneMode;
use super::shader::OverlayInstance;

fn token_color(hex: HexColor, alpha: f32) -> Color {
    let color = hex.to_iced();
    let alpha = (color.a * alpha).clamp(0.0, 1.0);
    Color::from_rgba(color.r, color.g, color.b, alpha)
}

fn rect_segments(
    out: &mut Vec<OverlayInstance>,
    rect: Rectangle,
    color: Color,
    thickness: f32,
    dash: f32,
) {
    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.x + rect.width;
    let y1 = rect.y + rect.height;
    let corners = [
        Vec2::new(x0, y0),
        Vec2::new(x1, y0),
        Vec2::new(x1, y1),
        Vec2::new(x0, y1),
    ];
    for index in 0..4 {
        out.push(OverlayInstance::segment(
            corners[index],
            corners[(index + 1) % 4],
            thickness,
            dash,
            color,
        ));
    }
}

fn filled_zone(
    out: &mut Vec<OverlayInstance>,
    rect: Rectangle,
    fill: Color,
    border: Color,
    thickness: f32,
) {
    out.push(OverlayInstance::filled_rect(
        Vec2::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
        Vec2::new(rect.width * 0.5, rect.height * 0.5),
        0.0,
        0.0,
        0.0,
        fill,
        Color::TRANSPARENT,
    ));
    rect_segments(out, rect, border, thickness, 0.0);
}

/// Builds the safe-zone guide instances in widget-local logical coordinates.
#[must_use]
pub fn safe_zone_instances(
    tokens: &ThemeTokens,
    mode: SafeZoneMode,
    canvas: Rectangle,
    ui_scale: f32,
) -> Vec<OverlayInstance> {
    let mut out = Vec::new();
    if mode == SafeZoneMode::Off || canvas.width <= 0.0 || canvas.height <= 0.0 {
        return out;
    }
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    let thickness = (tokens.metrics.border_width * scale).max(1.0);
    let guide = tokens.nle.safe_zone_guide;
    match mode {
        SafeZoneMode::Off => {}
        SafeZoneMode::Broadcast16x9 => {
            let action = inset_rect(canvas, 0.05, 0.05);
            rect_segments(&mut out, action, token_color(guide, 1.0), thickness, 0.0);
            let title = inset_rect(canvas, 0.10, 0.10);
            rect_segments(
                &mut out,
                title,
                token_color(guide, 0.9),
                thickness,
                6.0 * scale,
            );
            let center = Vec2::new(
                canvas.x + canvas.width * 0.5,
                canvas.y + canvas.height * 0.5,
            );
            let arm = 6.0 * scale;
            out.push(OverlayInstance::segment(
                Vec2::new(center.x - arm, center.y),
                Vec2::new(center.x + arm, center.y),
                thickness,
                0.0,
                token_color(guide, 1.0),
            ));
            out.push(OverlayInstance::segment(
                Vec2::new(center.x, center.y - arm),
                Vec2::new(center.x, center.y + arm),
                thickness,
                0.0,
                token_color(guide, 1.0),
            ));
        }
        SafeZoneMode::VerticalShorts9x16 => {
            let vertical_canvas = canvas.height > canvas.width;
            let zone = if vertical_canvas {
                canvas
            } else {
                let width = (canvas.height * 9.0 / 16.0).min(canvas.width);
                let x = canvas.x + (canvas.width - width) * 0.5;
                let zone = Rectangle {
                    x,
                    y: canvas.y,
                    width,
                    height: canvas.height,
                };
                // Vertical 9:16 crop boundaries.
                out.push(OverlayInstance::segment(
                    Vec2::new(zone.x, canvas.y),
                    Vec2::new(zone.x, canvas.y + canvas.height),
                    thickness,
                    0.0,
                    token_color(guide, 0.9),
                ));
                out.push(OverlayInstance::segment(
                    Vec2::new(zone.x + zone.width, canvas.y),
                    Vec2::new(zone.x + zone.width, canvas.y + canvas.height),
                    thickness,
                    0.0,
                    token_color(guide, 0.9),
                ));
                zone
            };
            let fill = token_color(guide, 0.18);
            let border = token_color(guide, 0.85);
            let top = Rectangle {
                x: zone.x,
                y: zone.y,
                width: zone.width,
                height: zone.height * 0.12,
            };
            let right = Rectangle {
                x: zone.x + zone.width * 0.82,
                y: zone.y + zone.height * 0.45,
                width: zone.width * 0.18,
                height: zone.height * 0.33,
            };
            let bottom = Rectangle {
                x: zone.x,
                y: zone.y + zone.height * 0.78,
                width: zone.width,
                height: zone.height * 0.22,
            };
            filled_zone(&mut out, top, fill, border, thickness);
            filled_zone(&mut out, right, fill, border, thickness);
            filled_zone(&mut out, bottom, fill, border, thickness);
            // Content safe contour inside the free area.
            let content = Rectangle {
                x: zone.x + zone.width * 0.05,
                y: zone.y + zone.height * 0.15,
                width: zone.width * 0.72,
                height: zone.height * 0.60,
            };
            rect_segments(
                &mut out,
                content,
                token_color(guide, 0.95),
                thickness,
                5.0 * scale,
            );
        }
    }
    out
}

fn inset_rect(rect: Rectangle, fx: f32, fy: f32) -> Rectangle {
    Rectangle {
        x: rect.x + rect.width * fx,
        y: rect.y + rect.height * fy,
        width: rect.width * (1.0 - 2.0 * fx),
        height: rect.height * (1.0 - 2.0 * fy),
    }
}
