//! Normalized 2D geometry, transforms, crops, layer parameters, colors, masks and finite-range
//! validation helpers.
//!
//! Positions are normalized to the visible canvas `[-1; 1]` but are intentionally unclamped;
//! anchors and crop fractions live in `[0; 1]`.
//!
//! ```
//! use kerframe_core::{Animated, Interpolation, Keyframe, Vec2};
//!
//! let position = Animated::Keyframed(vec![
//!     Keyframe::new(0, Vec2::new(0.0, 0.0), Interpolation::Linear),
//!     Keyframe::new(1_000_000, Vec2::new(2.0, -3.0), Interpolation::Linear),
//! ]);
//! assert_eq!(position.sample(500_000), Vec2::new(1.0, -1.5));
//! ```
use serde::{Deserialize, Serialize};

use crate::animation::{Animatable, Animated, trim_animated_end_with, trim_animated_start_with};
use crate::error::CoreError;
use crate::time::TimeUs;

/// Normalizes `rotation_deg` modulo 360 into counter-clockwise quarter turns (`0..=3`).
///
/// FFmpeg display-matrix metadata stores positive rotation as counter-clockwise rotation of the
/// coded image for upright display. Arbitrary angles snap to the nearest quarter turn.
#[must_use]
pub fn rotation_quarters(rotation_deg: i32) -> u32 {
    let degrees = rotation_deg.rem_euclid(360);
    match degrees {
        45..=134 => 1,
        135..=224 => 2,
        225..=315 => 3,
        _ => 0,
    }
}

/// A 2D vector in normalized canvas coordinates (`+x` right, `+y` down).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// Straight-alpha RGBA color with components in `[0.0; 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub fn is_valid(&self) -> bool {
        [self.r, self.g, self.b, self.a]
            .into_iter()
            .all(|channel| channel.is_finite() && (0.0..=1.0).contains(&channel))
    }

    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

impl Default for Rgba {
    fn default() -> Self {
        Self::WHITE
    }
}

impl Animatable for Vec2 {
    fn lerp(from: Self, to: Self, t: f32) -> Self {
        Self {
            x: f32::lerp(from.x, to.x, t),
            y: f32::lerp(from.y, to.y, t),
        }
    }

    fn zero() -> Self {
        Self::ZERO
    }
}

/// Typed animated value used by the generic `AddKeyframe` command.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum AnimatedValue {
    Float(f32),
    Vec2(Vec2),
    Color([f32; 3]),
}

impl AnimatedValue {
    pub fn as_f32(self) -> Option<f32> {
        match self {
            Self::Float(value) => Some(value),
            Self::Vec2(_) | Self::Color(_) => None,
        }
    }

    pub fn as_vec2(self) -> Option<Vec2> {
        match self {
            Self::Vec2(value) => Some(value),
            Self::Float(_) | Self::Color(_) => None,
        }
    }

    pub fn as_color(self) -> Option<[f32; 3]> {
        match self {
            Self::Color(value) => Some(value),
            Self::Float(_) | Self::Vec2(_) => None,
        }
    }
}

/// Normalized crop fractions of the untransformed logical layer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
pub struct Crop {
    #[serde(default)]
    pub left: f32,
    #[serde(default)]
    pub right: f32,
    #[serde(default)]
    pub top: f32,
    #[serde(default)]
    pub bottom: f32,
}

impl Crop {
    pub const NONE: Self = Self {
        left: 0.0,
        right: 0.0,
        top: 0.0,
        bottom: 0.0,
    };

    pub fn validate(&self) -> Result<(), CoreError> {
        let sides = [self.left, self.right, self.top, self.bottom];
        if sides.iter().any(|side| !side.is_finite() || *side < 0.0) {
            return Err(CoreError::validation(
                "crop sides must be finite and non-negative",
            ));
        }
        if self.left + self.right >= 1.0 {
            return Err(CoreError::validation(
                "crop left + right must be strictly less than 1.0",
            ));
        }
        if self.top + self.bottom >= 1.0 {
            return Err(CoreError::validation(
                "crop top + bottom must be strictly less than 1.0",
            ));
        }
        Ok(())
    }
}

/// Layer blending mode.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    #[default]
    Normal,
    Add,
    Screen,
    Multiply,
}

/// Parameters of the Layer Uber-Shader that are not part of `Transform`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct LayerParams {
    /// Corner radius as a fraction of the min layer dimension in `[0.0; 0.5]`.
    #[serde(default = "default_zero_animated")]
    pub corner_radius: Animated<f32>,
    /// Border width as a fraction of the min layer dimension in `[0.0; 0.5]`.
    #[serde(default = "default_zero_animated")]
    pub border_width: Animated<f32>,
    #[serde(default)]
    pub border_color: Rgba,
}

fn default_zero_animated() -> Animated<f32> {
    Animated::Static(0.0)
}

impl Default for LayerParams {
    fn default() -> Self {
        Self {
            corner_radius: Animated::Static(0.0),
            border_width: Animated::Static(0.0),
            border_color: Rgba::WHITE,
        }
    }
}

/// Animatable layer parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LayerParam {
    CornerRadius,
    BorderWidth,
}

impl LayerParams {
    /// Trims animated layer parameters to `new_duration_us` using the TrimClip end rules and
    /// the `[0; 0.5]` clamp for corner radius / border width.
    #[must_use]
    pub fn trimmed_end(&self, new_duration_us: TimeUs) -> Self {
        Self {
            corner_radius: trim_animated_end_with(&self.corner_radius, new_duration_us, |value| {
                value.clamp(0.0, 0.5)
            }),
            border_width: trim_animated_end_with(&self.border_width, new_duration_us, |value| {
                value.clamp(0.0, 0.5)
            }),
            border_color: self.border_color,
        }
    }

    pub fn validate(&self, duration_us: TimeUs) -> Result<(), CoreError> {
        self.corner_radius.validate_with(duration_us, |value| {
            finite_in_range(*value, 0.0, 0.5, "corner_radius")
        })?;
        self.border_width.validate_with(duration_us, |value| {
            finite_in_range(*value, 0.0, 0.5, "border_width")
        })?;
        if !self.border_color.is_valid() {
            return Err(CoreError::validation(
                "border_color channels must be finite and within [0.0; 1.0]",
            ));
        }
        Ok(())
    }

    pub fn sample(&self, local_time_us: TimeUs) -> SampledLayerParams {
        SampledLayerParams {
            corner_radius: self.corner_radius.sample(local_time_us),
            border_width: self.border_width.sample(local_time_us),
            border_color: self.border_color,
        }
    }
}

/// Sampled layer parameters at a specific clip-local time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SampledLayerParams {
    pub corner_radius: f32,
    pub border_width: f32,
    pub border_color: Rgba,
}

/// How the logical source layer is fitted into the logical canvas.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum FitMode {
    /// Fit the whole source inside the canvas without distortion (letterbox/pillarbox).
    #[default]
    Contain,
    /// Fill the canvas without distortion, cropping overflow at the canvas edges.
    Cover,
}

/// Animated transform of a clip. `rotation` is in degrees clockwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Transform {
    #[serde(default = "default_position")]
    pub position: Animated<Vec2>,
    #[serde(default = "default_scale")]
    pub scale: Animated<f32>,
    #[serde(default = "default_zero_animated")]
    pub rotation: Animated<f32>,
    /// Anchor inside local layer bounds `[0.0; 1.0]`, default center `(0.5, 0.5)`.
    #[serde(default = "default_anchor")]
    pub anchor: Vec2,
    #[serde(default = "default_opacity")]
    pub opacity: Animated<f32>,
    #[serde(default)]
    pub blend_mode: BlendMode,
    #[serde(default)]
    pub fit: FitMode,
    #[serde(default)]
    pub flip_x: bool,
    #[serde(default)]
    pub flip_y: bool,
}

fn default_position() -> Animated<Vec2> {
    Animated::Static(Vec2::ZERO)
}

fn default_scale() -> Animated<f32> {
    Animated::Static(1.0)
}

fn default_anchor() -> Vec2 {
    Vec2::new(0.5, 0.5)
}

fn default_opacity() -> Animated<f32> {
    Animated::Static(1.0)
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            position: default_position(),
            scale: default_scale(),
            rotation: default_zero_animated(),
            anchor: default_anchor(),
            opacity: default_opacity(),
            blend_mode: BlendMode::Normal,
            fit: FitMode::Contain,
            flip_x: false,
            flip_y: false,
        }
    }
}

/// Sampled transform values at a specific clip-local time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SampledTransform {
    pub position: Vec2,
    pub scale: f32,
    pub rotation: f32,
    pub anchor: Vec2,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub fit: FitMode,
    pub flip_x: bool,
    pub flip_y: bool,
}

impl Transform {
    /// Trims animated transform properties to `new_duration_us` using the same TrimClip end
    /// rules and clamps (`scale >= 0`, `opacity in [0; 1]`).
    #[must_use]
    pub fn trimmed_end(&self, new_duration_us: TimeUs) -> Self {
        Self {
            position: trim_animated_end_with(&self.position, new_duration_us, |value| value),
            scale: trim_animated_end_with(&self.scale, new_duration_us, |value| value.max(0.0)),
            rotation: trim_animated_end_with(&self.rotation, new_duration_us, |value| value),
            anchor: self.anchor,
            opacity: trim_animated_end_with(&self.opacity, new_duration_us, |value| {
                value.clamp(0.0, 1.0)
            }),
            blend_mode: self.blend_mode,
            fit: self.fit,
            flip_x: self.flip_x,
            flip_y: self.flip_y,
        }
    }

    pub fn validate(&self, duration_us: TimeUs) -> Result<(), CoreError> {
        self.position.validate_with(duration_us, |value| {
            if value.is_finite() {
                Ok(())
            } else {
                Err(CoreError::validation("position must be finite"))
            }
        })?;
        self.scale.validate_with(duration_us, |value| {
            finite_in_range(*value, 0.0, f32::MAX, "scale")
        })?;
        self.rotation.validate_with(duration_us, |value| {
            if value.is_finite() {
                Ok(())
            } else {
                Err(CoreError::validation("rotation must be finite"))
            }
        })?;
        if !self.anchor.is_finite() {
            return Err(CoreError::validation("anchor must be finite"));
        }
        if !(0.0..=1.0).contains(&self.anchor.x) || !(0.0..=1.0).contains(&self.anchor.y) {
            return Err(CoreError::validation("anchor must be within [0.0; 1.0]"));
        }
        self.opacity.validate_with(duration_us, |value| {
            finite_in_range(*value, 0.0, 1.0, "opacity")
        })?;
        Ok(())
    }

    pub fn sample(&self, local_time_us: TimeUs) -> SampledTransform {
        SampledTransform {
            position: self.position.sample(local_time_us),
            scale: self.scale.sample(local_time_us),
            rotation: self.rotation.sample(local_time_us),
            anchor: self.anchor,
            opacity: self.opacity.sample(local_time_us),
            blend_mode: self.blend_mode,
            fit: self.fit,
            flip_x: self.flip_x,
            flip_y: self.flip_y,
        }
    }
}

pub(crate) fn finite_in_range(value: f32, min: f32, max: f32, name: &str) -> Result<(), CoreError> {
    if value.is_finite() && value >= min && value <= max {
        Ok(())
    } else {
        Err(CoreError::validation(format!(
            "{name} must be finite and within [{min}; {max}]"
        )))
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum MaskKind {
    #[default]
    Rect,
    Ellipse,
}

fn default_mask_size() -> Animated<Vec2> {
    Animated::Static(Vec2::new(1.0, 1.0))
}

fn default_mask_center() -> Animated<Vec2> {
    Animated::Static(Vec2::ZERO)
}

fn default_mask_rotation() -> Animated<f32> {
    Animated::Static(0.0)
}

fn default_mask_feather() -> Animated<f32> {
    Animated::Static(0.0)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Mask {
    #[serde(default)]
    pub kind: MaskKind,
    #[serde(default = "default_mask_center")]
    pub center: Animated<Vec2>,
    #[serde(default = "default_mask_size")]
    pub size: Animated<Vec2>,
    #[serde(default = "default_mask_rotation")]
    pub rotation_deg: Animated<f32>,
    #[serde(default = "default_mask_feather")]
    pub feather: Animated<f32>,
    #[serde(default)]
    pub invert: bool,
}

impl Default for Mask {
    fn default() -> Self {
        Self {
            kind: MaskKind::Rect,
            center: Animated::Static(Vec2::ZERO),
            size: default_mask_size(),
            rotation_deg: Animated::Static(0.0),
            feather: Animated::Static(0.0),
            invert: false,
        }
    }
}

impl Mask {
    pub fn validate(&self, duration_us: TimeUs) -> Result<(), CoreError> {
        self.center.validate_with(duration_us, |value| {
            if value.is_finite() {
                Ok(())
            } else {
                Err(CoreError::validation("mask center must be finite"))
            }
        })?;
        self.size.validate_with(duration_us, |value| {
            if value.x.is_finite()
                && value.y.is_finite()
                && value.x > 0.0
                && value.x <= 1.0
                && value.y > 0.0
                && value.y <= 1.0
            {
                Ok(())
            } else {
                Err(CoreError::validation(
                    "mask size must be within (0.0; 1.0] on both axes",
                ))
            }
        })?;
        self.rotation_deg.validate_with(duration_us, |value| {
            if value.is_finite() {
                Ok(())
            } else {
                Err(CoreError::validation("mask rotation_deg must be finite"))
            }
        })?;
        self.feather.validate_with(duration_us, |value| {
            finite_in_range(*value, 0.0, 1.0, "mask feather")
        })?;
        Ok(())
    }

    fn clamp_size(value: Vec2) -> Vec2 {
        let clamp_axis = |axis: f32| {
            if axis.is_finite() && axis > 0.0 {
                axis.min(1.0)
            } else {
                f32::EPSILON
            }
        };
        Vec2::new(clamp_axis(value.x), clamp_axis(value.y))
    }

    pub(crate) fn trim_animations_start(&mut self, delta_us: TimeUs) {
        self.center = trim_animated_start_with(&self.center, delta_us, |value| value);
        self.size = trim_animated_start_with(&self.size, delta_us, Self::clamp_size);
        self.rotation_deg = trim_animated_start_with(&self.rotation_deg, delta_us, |value| value);
        self.feather =
            trim_animated_start_with(&self.feather, delta_us, |value| value.clamp(0.0, 1.0));
    }

    pub(crate) fn trim_animations_end(&mut self, new_duration_us: TimeUs) {
        self.center = trim_animated_end_with(&self.center, new_duration_us, |value| value);
        self.size = trim_animated_end_with(&self.size, new_duration_us, Self::clamp_size);
        self.rotation_deg =
            trim_animated_end_with(&self.rotation_deg, new_duration_us, |value| value);
        self.feather = trim_animated_end_with(&self.feather, new_duration_us, |value| {
            value.clamp(0.0, 1.0)
        });
    }
}
