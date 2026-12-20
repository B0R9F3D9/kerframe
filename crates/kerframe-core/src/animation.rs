//! Pure keyframe trimming and splitting helpers used by `TrimClip` and `SplitClip`.
//!
//! When a cut lands strictly inside an interpolation segment, a boundary keyframe with the
//! interpolated value is inserted. Stretching never inserts boundary keys; outside the key
//! range values clamp to the first/last keyframe.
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
use crate::geometry::{Animatable, Animated, Keyframe, sample_keyframes};
use crate::time::TimeUs;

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
