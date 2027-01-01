//! Mask outlines share the compositor's sampling time and coordinate spaces.
use std::f32::consts::TAU;

use kerframe_core::{EffectKind, MaskKind, Project, Vec2};
use kerframe_design::theme::ThemeTokens;
use kerframe_render::scene::SampledMask;

use super::gizmos::{GizmoTarget, canvas_view_bounds, clip_segment_to_rect};
use super::{CanvasMapping, OverlayInstance};

fn contour(mask: SampledMask, dims: Vec2, mut segment: impl FnMut(Vec2, Vec2)) {
    let (sin, cos) = mask.angle.sin_cos();
    let point = |x: f32, y: f32| {
        let dx = x * mask.size[0] * 0.5 * dims.x;
        let dy = y * mask.size[1] * 0.5 * dims.y;
        Vec2::new(
            mask.center[0] + (cos * dx - sin * dy) / dims.x,
            mask.center[1] + (sin * dx + cos * dy) / dims.y,
        )
    };

    match mask.kind {
        MaskKind::Rect => {
            let corners = [
                point(-1., -1.),
                point(1., -1.),
                point(1., 1.),
                point(-1., 1.),
            ];
            for i in 0..4 {
                segment(corners[i], corners[(i + 1) % 4]);
            }
        }
        MaskKind::Ellipse => {
            let first = point(1., 0.);
            let mut last = first;
            for step in 1..128 {
                let (y, x) = (TAU * step as f32 / 128.).sin_cos();
                let next = point(x, y);
                segment(last, next);
                last = next;
            }
            segment(last, first);
        }
    }
}

pub(super) fn push_contours(
    instances: &mut Vec<OverlayInstance>,
    project: &Project,
    target: &GizmoTarget,
    mapping: &CanvasMapping,
    tokens: &ThemeTokens,
) {
    let Some((_, _, clip)) = project.find_clip(&target.clip_id) else {
        return;
    };
    let (min, max) = canvas_view_bounds(mapping);
    let mut draw = |a, b, color| {
        if let Some((a, b)) = clip_segment_to_rect(a, b, min, max) {
            instances.push(OverlayInstance::segment(
                a,
                b,
                tokens.metrics.border_width * tokens.ui_scale,
                0.,
                color,
            ));
        }
    };
    let canvas = |p: Vec2| {
        mapping.canvas_to_screen(Vec2::new(p.x * mapping.canvas.x, p.y * mapping.canvas.y))
    };
    let time = target.local_time_us;
    if let Some(mask) = &clip.mask {
        contour(
            SampledMask::sample(mask, time, true),
            mapping.canvas,
            |a, b| {
                draw(canvas(a), canvas(b), tokens.nle.selection_ring.to_iced());
            },
        );
    }

    let [tl, tr, _, bl] = target.geometry.uncropped_corners;
    let crop = target.crop;
    let source = |p: Vec2| {
        let u = if target.transform.flip_x {
            1. - crop.right + crop.left - p.x
        } else {
            p.x
        };
        let v = if target.transform.flip_y {
            1. - crop.bottom + crop.top - p.y
        } else {
            p.y
        };
        mapping.canvas_to_screen(Vec2::new(
            tl.x + u * (tr.x - tl.x) + v * (bl.x - tl.x),
            tl.y + u * (tr.y - tl.y) + v * (bl.y - tl.y),
        ))
    };
    for effect in clip.effects.iter().filter(|fx| fx.enabled) {
        let Some(mask) = &effect.mask else { continue };
        let color = tokens.ui.text_primary.to_iced();
        match effect.kind {
            EffectKind::Vignette { .. } => {
                contour(
                    SampledMask::sample(mask, time, true),
                    mapping.canvas,
                    |a, b| draw(canvas(a), canvas(b), color),
                );
            }
            EffectKind::ColorGrade { .. } | EffectKind::ChromaKey { .. } => {
                let Some(asset) = clip.asset_id().and_then(|id| project.find_asset(id)) else {
                    continue;
                };
                let meta = &asset.metadata;
                let dims = Vec2::new(meta.width.max(1) as f32, meta.height.max(1) as f32);
                let dims = if meta.rotation_deg.rem_euclid(180) == 90 {
                    Vec2::new(dims.y, dims.x)
                } else {
                    dims
                };
                let lo = Vec2::new(crop.left, crop.top);
                let hi = Vec2::new(1. - crop.right, 1. - crop.bottom);
                contour(SampledMask::sample(mask, time, false), dims, |a, b| {
                    if let Some((a, b)) = clip_segment_to_rect(a, b, lo, hi) {
                        draw(source(a), source(b), color);
                    }
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::super::find_gizmo_target;
    use super::*;
    use kerframe_core::{
        Animated, Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, Effect,
        EffectId, Mask, Track, TrackId, TrackKind, online_asset,
    };
    use kerframe_design::theme::{DEFAULT_THEME_ID, ThemeRegistry};

    #[test]
    fn only_source_masks_follow_mirrored_crops() -> Result<(), Box<dyn std::error::Error>> {
        let mut project = Project::new(CanvasSettings {
            width: 200,
            height: 100,
            ..Default::default()
        });
        let asset = online_asset(Asset::new(
            AssetId::from("src"),
            AssetKind::Image,
            "src.png",
            "",
            AssetMetadata {
                width: 200,
                height: 100,
                ..Default::default()
            },
        ));
        let mut clip = Clip::new_media(ClipId::from("c"), asset.id.clone(), 0, 0, 1_000_000);
        project.insert_asset(asset);
        clip.crop.left = 0.25;
        clip.transform.flip_x = true;
        clip.mask = Some(Mask {
            kind: MaskKind::Rect,
            center: Animated::Static(Vec2::ZERO),
            size: Animated::Static(Vec2::new(0.5, 0.5)),
            ..Default::default()
        });
        let mut effect = Effect::new(EffectId::from("grade"), EffectKind::color_grade());
        effect.mask = Some(Mask {
            kind: MaskKind::Rect,
            center: Animated::Static(Vec2::new(0.5, 0.5)),
            size: Animated::Static(Vec2::new(0.25, 0.5)),
            ..Default::default()
        });
        clip.effects.push(effect);
        let selected = BTreeSet::from([clip.id.clone()]);
        let mut track = Track::new(TrackId::from("v"), TrackKind::Video, "V");
        track.push_clip(clip);
        project.push_track(track);
        let target = find_gizmo_target(&project, &selected, 0, 200., 100.).ok_or("selection")?;
        let mapping = CanvasMapping::new(iced::Size::new(200., 100.), (200, 100), false, 1.);
        let tokens = ThemeRegistry::builtin().resolve(DEFAULT_THEME_ID, &Default::default())?;
        let mut instances = Vec::new();

        push_contours(&mut instances, &project, &target, &mapping, &tokens);

        assert_eq!(instances.len(), 8);
        assert_eq!(instances[0].geometry, [50., 25., 150., 25.]);
        assert_eq!(instances[4].geometry, [175., 25., 125., 25.]);
        Ok(())
    }

    #[test]
    fn rotated_ellipse_preserves_pixel_radii_on_wide_canvas() {
        let mask = SampledMask {
            kind: MaskKind::Ellipse,
            center: [0.5, 0.5],
            size: [0.25, 0.25],
            angle: TAU / 4.,
            feather: 0.,
            invert: true,
        };
        let mut segments = Vec::new();

        contour(mask, Vec2::new(200., 100.), |a, b| segments.push((a, b)));

        assert_eq!(segments[0].0, segments[127].1);
        assert!((segments[0].0.y - 0.75).abs() < 1e-6);
        assert!((segments[32].0.x - 0.4375).abs() < 1e-6);
    }
}
