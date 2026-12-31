//! Scene render options and sampled color-grade parameters.

use kerframe_core::{Mask, MaskKind, TimeUs};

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

/// Mask in normalized coordinates of its application area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampledMask {
    pub center: [f32; 2],
    pub size: [f32; 2],
    pub angle: f32,
    pub kind: MaskKind,
    pub invert: bool,
    pub feather: f32,
}

impl SampledMask {
    pub(super) fn sample(mask: &Mask, time: TimeUs, canvas: bool) -> Self {
        let center = mask.center.sample(time);
        let size = mask.size.sample(time);
        let center = [center.x, center.y];

        Self {
            center: if canvas {
                center.map(|v| 0.5 * (1.0 + v))
            } else {
                center
            },
            size: [size.x, size.y],
            angle: mask.rotation_deg.sample(time).to_radians(),
            kind: mask.kind,
            invert: mask.invert,
            feather: mask.feather.sample(time).clamp(0.0, 1.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LayerEffect {
    Vignette {
        amount: f32,
        midpoint: f32,
        feather: f32,
    },
    Grade(SampledColorGrade),
    ChromaKey {
        color: [f32; 3],
        similarity: f32,
        smoothness: f32,
        spill: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampledEffect {
    pub kind: LayerEffect,
    pub mask: Option<SampledMask>,
}
