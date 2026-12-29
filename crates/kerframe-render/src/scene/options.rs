//! Scene render options and sampled color-grade parameters.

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
