//! Normalized 2D geometry, transforms, crops, layer parameters, colors and keyframe
//! interpolation (`Animated<T>`, `Keyframe<T>`, `Interpolation`, `Animatable`).
//!
//! Positions are normalized to the visible canvas `[-1; 1]` but are intentionally unclamped;
//! anchors and crop fractions live in `[0; 1]`. Cubic Bezier easing permits `y1`/`y2` outside
//! `[0; 1]` for overshoot/bounce curves while `x1`/`x2` stay within `[0; 1]`.
//!
//! ```
//! use kerframe_core::{Animated, Interpolation, Keyframe};
//!
//! let spring = Interpolation::CubicBezier { x1: 0.1, y1: 1.5, x2: 0.2, y2: 1.0 };
//! assert!(spring.apply(0.2375) > 1.0);
//!
//! let position = Animated::Keyframed(vec![
//!     Keyframe::new(0, kerframe_core::Vec2::new(0.0, 0.0), Interpolation::Linear),
//!     Keyframe::new(1_000_000, kerframe_core::Vec2::new(2.0, -3.0), Interpolation::Linear),
//! ]);
//! assert_eq!(position.sample(500_000), kerframe_core::Vec2::new(1.0, -1.5));
//! ```
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::time::TimeUs;

/// A 2D vector in normalized canvas coordinates (`+x` right, `+y` down).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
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
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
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

/// Easing applied between a keyframe and the next one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Interpolation {
    #[default]
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    CubicBezier {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
}

impl Interpolation {
    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::CubicBezier { x1, y1, x2, y2 } => {
                let values = [*x1, *y1, *x2, *y2];
                if values.iter().any(|value| !value.is_finite()) {
                    return Err(CoreError::validation(
                        "cubic bezier interpolation coordinates must be finite",
                    ));
                }
                if !(0.0..=1.0).contains(x1) || !(0.0..=1.0).contains(x2) {
                    return Err(CoreError::validation(
                        "cubic bezier x1 and x2 must be within [0.0; 1.0]",
                    ));
                }
                Ok(())
            }
            Self::Linear | Self::EaseIn | Self::EaseOut | Self::EaseInOut => Ok(()),
        }
    }

    pub fn apply(&self, progress: f32) -> f32 {
        let t = progress.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::EaseIn => t * t,
            Self::EaseOut => 1.0 - (1.0 - t) * (1.0 - t),
            Self::EaseInOut => {
                if t < 0.5 {
                    2.0 * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
                }
            }
            Self::CubicBezier { x1, y1, x2, y2 } => cubic_bezier(*x1, *y1, *x2, *y2, t),
        }
    }
}

fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, progress: f32) -> f32 {
    let bezier = |t: f32, p1: f32, p2: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
    };
    let derivative = |t: f32, p1: f32, p2: f32| {
        let u = 1.0 - t;
        3.0 * u * u * p1 + 6.0 * u * t * (p2 - p1) + 3.0 * t * t * (1.0 - p2)
    };

    let target = progress.clamp(0.0, 1.0);
    let mut t = target;
    for _ in 0..8 {
        let error = bezier(t, x1, x2) - target;
        if error.abs() < 1e-6 {
            return bezier(t, y1, y2);
        }
        let slope = derivative(t, x1, x2);
        if slope.abs() < 1e-6 {
            break;
        }
        t = (t - error / slope).clamp(0.0, 1.0);
    }

    let mut low = 0.0_f32;
    let mut high = 1.0_f32;
    for _ in 0..32 {
        t = (low + high) * 0.5;
        let x = bezier(t, x1, x2);
        if x < target {
            low = t;
        } else {
            high = t;
        }
    }
    bezier(t, y1, y2)
}

/// Values that can be interpolated between keyframes.
pub trait Animatable: Copy {
    fn lerp(from: Self, to: Self, t: f32) -> Self;
    fn zero() -> Self;
}

impl Animatable for f32 {
    fn lerp(from: Self, to: Self, t: f32) -> Self {
        from + (to - from) * t
    }

    fn zero() -> Self {
        0.0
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

impl Animatable for [f32; 3] {
    fn lerp(from: Self, to: Self, t: f32) -> Self {
        [
            f32::lerp(from[0], to[0], t),
            f32::lerp(from[1], to[1], t),
            f32::lerp(from[2], to[2], t),
        ]
    }

    fn zero() -> Self {
        [0.0; 3]
    }
}

/// A single keyframe bound to clip-local time (`0 <= time_us <= clip.duration`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keyframe<T> {
    pub time_us: TimeUs,
    pub value: T,
    #[serde(default)]
    pub interpolation: Interpolation,
}

impl<T> Keyframe<T> {
    pub fn new(time_us: TimeUs, value: T, interpolation: Interpolation) -> Self {
        Self {
            time_us,
            value,
            interpolation,
        }
    }
}

impl<T: Animatable> Keyframe<T> {
    /// Evaluates this segment at clip-local time using its outgoing interpolation.
    /// The caller supplies the next keyframe; valid segments have increasing times.
    pub fn sample_to(&self, next: &Self, time_us: TimeUs) -> T {
        if time_us <= self.time_us {
            return self.value;
        }
        if time_us >= next.time_us {
            return next.value;
        }
        let span = (next.time_us - self.time_us) as f64;
        let progress = ((time_us - self.time_us) as f64 / span) as f32;
        T::lerp(self.value, next.value, self.interpolation.apply(progress))
    }
}

/// Either a constant value or a sorted list of keyframes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "value", rename_all = "snake_case")]
pub enum Animated<T> {
    Static(T),
    Keyframed(Vec<Keyframe<T>>),
}

impl<T> Animated<T> {
    pub fn static_value(value: T) -> Self {
        Self::Static(value)
    }

    pub fn is_keyframed(&self) -> bool {
        matches!(self, Self::Keyframed(_))
    }

    pub fn validate_with(
        &self,
        duration_us: TimeUs,
        mut validate_value: impl FnMut(&T) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        match self {
            Self::Static(value) => validate_value(value),
            Self::Keyframed(keyframes) => {
                if keyframes.is_empty() {
                    return Err(CoreError::validation(
                        "keyframed property must contain at least one keyframe",
                    ));
                }
                let mut previous_time: Option<TimeUs> = None;
                for keyframe in keyframes {
                    if keyframe.time_us < 0 || keyframe.time_us > duration_us {
                        return Err(CoreError::validation(format!(
                            "keyframe at {} us is outside clip range [0; {duration_us}]",
                            keyframe.time_us
                        )));
                    }
                    if let Some(previous) = previous_time
                        && keyframe.time_us <= previous
                    {
                        return Err(CoreError::validation(
                            "keyframes must be strictly ordered with unique timestamps",
                        ));
                    }
                    keyframe.interpolation.validate()?;
                    validate_value(&keyframe.value)?;
                    previous_time = Some(keyframe.time_us);
                }
                Ok(())
            }
        }
    }
}

impl<T: Animatable> Animated<T> {
    /// Samples the property at clip-local time. Values clamp outside the first/last keyframe.
    pub fn sample(&self, local_time_us: TimeUs) -> T {
        match self {
            Self::Static(value) => *value,
            Self::Keyframed(keyframes) => sample_keyframes(keyframes, local_time_us),
        }
    }
}

/// Samples a sorted keyframe slice; empty slices (invalid states) yield zero.
pub fn sample_keyframes<T: Animatable>(keyframes: &[Keyframe<T>], local_time_us: TimeUs) -> T {
    let Some(first) = keyframes.first() else {
        return T::zero();
    };
    if local_time_us <= first.time_us {
        return first.value;
    }
    let Some(last) = keyframes.last() else {
        return T::zero();
    };
    if local_time_us >= last.time_us {
        return last.value;
    }
    for pair in keyframes.windows(2) {
        let Some(left) = pair.first() else {
            continue;
        };
        let Some(right) = pair.get(1) else {
            continue;
        };
        if local_time_us >= left.time_us && local_time_us < right.time_us {
            return left.sample_to(right, local_time_us);
        }
    }
    last.value
}

/// Typed animated value used by the generic `AddKeyframe` command.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    #[default]
    Normal,
    Add,
    Screen,
    Multiply,
}

/// Parameters of the Layer Uber-Shader that are not part of `Transform`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
        use crate::animation::trim_animated_end_with;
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

/// Animated transform of a clip. `rotation` is in degrees clockwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
}

impl Transform {
    /// Trims animated transform properties to `new_duration_us` using the same TrimClip end
    /// rules and clamps (`scale >= 0`, `opacity in [0; 1]`).
    #[must_use]
    pub fn trimmed_end(&self, new_duration_us: TimeUs) -> Self {
        use crate::animation::trim_animated_end_with;
        Self {
            position: trim_animated_end_with(&self.position, new_duration_us, |value| value),
            scale: trim_animated_end_with(&self.scale, new_duration_us, |value| value.max(0.0)),
            rotation: trim_animated_end_with(&self.rotation, new_duration_us, |value| value),
            anchor: self.anchor,
            opacity: trim_animated_end_with(&self.opacity, new_duration_us, |value| {
                value.clamp(0.0, 1.0)
            }),
            blend_mode: self.blend_mode,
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
