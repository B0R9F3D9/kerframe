//! Keyframe animation primitives (`Animatable`, `Interpolation`, `Keyframe<T>`, `Animated<T>`,
//! `AnimatedValue`, `sample_keyframes`) and trimming helpers used by `TrimClip`/`SplitClip`.
//!
//! When a cut lands strictly inside an interpolation segment, a boundary keyframe with the
//! interpolated value is inserted. Stretching never inserts boundary keys; outside the key
//! range values clamp to the first/last keyframe.
//!
//! Cubic Bezier easing permits `y1`/`y2` outside `[0; 1]` for overshoot/bounce curves while
//! `x1`/`x2` stay within `[0; 1]`.
//!
//! ```
//! use kerframe_core::{Animated, Interpolation, Keyframe, trim_animated_end};
//!
//! let animated = Animated::Keyframed(vec![
//!     Keyframe::new(0, 0.0_f32, Interpolation::Linear),
//!     Keyframe::new(1_000_000, 10.0, Interpolation::Linear),
//! ]);
//! let trimmed = trim_animated_end(&animated, 500_000);
//! match trimmed {
//!     Animated::Keyframed(keys) => {
//!         assert_eq!(keys.len(), 2);
//!         assert_eq!(keys[1].time_us, 500_000);
//!         assert!((keys[1].value - 5.0).abs() < 1e-6);
//!     }
//!     other => panic!("expected keyframes, got {other:?}"),
//! }
//! ```
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::time::TimeUs;

/// Easing applied between a keyframe and the next one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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

/// Trims the start of an animated property by `delta_us` (positive trims, negative stretches).
///
/// Keyframes shift by `-delta_us`; keys before the cut are dropped. If the cut falls strictly
/// inside an interpolation segment, a boundary keyframe with the interpolated value is inserted
/// at time 0. Stretching never adds boundary keyframes (values clamp outside the key range).
pub fn trim_animated_start<T: Animatable>(animated: &Animated<T>, delta_us: TimeUs) -> Animated<T> {
    trim_animated_start_with(animated, delta_us, |value| value)
}

/// Like [`trim_animated_start`] but clamps keyframe values with `clamp`.
///
/// Clip commands use this for constrained properties (opacity, scale, volume, layer/effect
/// parameters) so a boundary key sampled inside an overshooting easing segment stays valid.
pub(crate) fn trim_animated_start_with<T: Animatable>(
    animated: &Animated<T>,
    delta_us: TimeUs,
    clamp: impl Fn(T) -> T + Copy,
) -> Animated<T> {
    match animated {
        Animated::Static(value) => Animated::Static(clamp(*value)),
        Animated::Keyframed(keyframes) => {
            if keyframes.is_empty() {
                return Animated::Static(clamp(T::zero()));
            }
            if delta_us == 0 {
                return animated.clone();
            }
            if delta_us < 0 {
                let shifted = keyframes
                    .iter()
                    .map(|key| {
                        Keyframe::new(
                            key.time_us.saturating_sub(delta_us),
                            key.value,
                            key.interpolation,
                        )
                    })
                    .collect();
                return Animated::Keyframed(shifted);
            }

            let boundary_value = clamp(sample_keyframes(keyframes, delta_us));
            let exact = keyframes.iter().any(|key| key.time_us == delta_us);
            let has_before = keyframes.iter().any(|key| key.time_us < delta_us);
            let has_after = keyframes.iter().any(|key| key.time_us > delta_us);

            let mut result: Vec<Keyframe<T>> = keyframes
                .iter()
                .filter(|key| key.time_us >= delta_us)
                .map(|key| {
                    Keyframe::new(
                        key.time_us.saturating_sub(delta_us),
                        key.value,
                        key.interpolation,
                    )
                })
                .collect();

            if !exact
                && has_before
                && has_after
                && let Some(left) = keyframes.iter().rev().find(|key| key.time_us < delta_us)
            {
                result.insert(0, Keyframe::new(0, boundary_value, left.interpolation));
            }

            if result.is_empty() {
                Animated::Static(boundary_value)
            } else {
                Animated::Keyframed(result)
            }
        }
    }
}

/// Trims the end of an animated property to `new_duration_us`.
///
/// Keyframe times stay unchanged; keys after the cut are dropped. If the cut falls strictly
/// inside an interpolation segment, a boundary keyframe is inserted at `new_duration_us`.
/// Stretching past the last keyframe adds no keys (clamp semantics).
pub fn trim_animated_end<T: Animatable>(
    animated: &Animated<T>,
    new_duration_us: TimeUs,
) -> Animated<T> {
    trim_animated_end_with(animated, new_duration_us, |value| value)
}

/// Like [`trim_animated_end`] but clamps keyframe values with `clamp`.
pub(crate) fn trim_animated_end_with<T: Animatable>(
    animated: &Animated<T>,
    new_duration_us: TimeUs,
    clamp: impl Fn(T) -> T + Copy,
) -> Animated<T> {
    match animated {
        Animated::Static(value) => Animated::Static(clamp(*value)),
        Animated::Keyframed(keyframes) => {
            if keyframes.is_empty() {
                return Animated::Static(clamp(T::zero()));
            }
            let boundary_value = clamp(sample_keyframes(keyframes, new_duration_us));
            let exact = keyframes.iter().any(|key| key.time_us == new_duration_us);
            let has_before = keyframes.iter().any(|key| key.time_us < new_duration_us);
            let has_after = keyframes.iter().any(|key| key.time_us > new_duration_us);

            let mut result: Vec<Keyframe<T>> = keyframes
                .iter()
                .filter(|key| key.time_us <= new_duration_us)
                .cloned()
                .collect();

            if !exact
                && has_before
                && has_after
                && let Some(left) = keyframes
                    .iter()
                    .rev()
                    .find(|key| key.time_us < new_duration_us)
            {
                result.push(Keyframe::new(
                    new_duration_us,
                    boundary_value,
                    left.interpolation,
                ));
            }

            if result.is_empty() {
                Animated::Static(boundary_value)
            } else {
                Animated::Keyframed(result)
            }
        }
    }
}

/// Splits an animated property at `cut_us`: `(left, right)`.
///
/// The right half has its keyframe times shifted by `-cut_us` and a boundary key at 0 when the
/// cut falls inside an interpolation segment; the left half is trimmed to `cut_us`.
pub fn split_animated<T: Animatable>(
    animated: &Animated<T>,
    cut_us: TimeUs,
) -> (Animated<T>, Animated<T>) {
    (
        trim_animated_end(animated, cut_us),
        trim_animated_start(animated, cut_us),
    )
}

/// Trims an audio-volume animation to `new_duration_us` using the clip volume clamp `[0; 16]`.
pub fn trim_audio_volume_end(volume: &Animated<f32>, new_duration_us: TimeUs) -> Animated<f32> {
    trim_animated_end_with(volume, new_duration_us, |value| value.clamp(0.0, 16.0))
}
