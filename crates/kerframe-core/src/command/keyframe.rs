//! Command handlers for keyframe editing (`AddKeyframe`, `RemoveKeyframe`) and helpers that
//! read or replace typed animated clip properties.
//!
//! Keyframes are stored sorted by timestamp with unique times; removing the last keyframe
//! collapses the property back to `Animated::Static` with the removed value.
use super::AnimatedProperty;
use crate::animation::{Animated, Keyframe};
use crate::effects::EffectParam;
use crate::error::CoreError;
use crate::geometry::{AnimatedValue, LayerParam, Vec2};
use crate::ids::ClipId;
use crate::model::{Clip, Project};
use crate::time::TimeUs;

pub(super) fn apply_add_keyframe(
    project: &mut Project,
    clip_id: &ClipId,
    property: &AnimatedProperty,
    keyframe: &Keyframe<AnimatedValue>,
) -> Result<(), CoreError> {
    let (track_index, clip_index) = project.locate_clip(clip_id)?;
    let clip = project
        .track_mut(track_index)
        .and_then(|track| track.clip_mut(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    if keyframe.time_us < 0 || keyframe.time_us > clip.duration {
        return Err(CoreError::validation(format!(
            "keyframe time {} is outside clip range [0; {}]",
            keyframe.time_us, clip.duration
        )));
    }
    keyframe.interpolation.validate()?;
    match keyframe.value {
        AnimatedValue::Float(value) => {
            let animated = animated_f32_mut(clip, property)?;
            add_keyframe(
                animated,
                Keyframe::new(keyframe.time_us, value, keyframe.interpolation),
            )?;
        }
        AnimatedValue::Vec2(value) => {
            let animated = animated_vec2_mut(clip, property)?;
            add_keyframe(
                animated,
                Keyframe::new(keyframe.time_us, value, keyframe.interpolation),
            )?;
        }
        AnimatedValue::Color(value) => {
            let animated = animated_color_mut(clip, property)?;
            add_keyframe(
                animated,
                Keyframe::new(keyframe.time_us, value, keyframe.interpolation),
            )?;
        }
    }
    Ok(())
}

pub(super) fn apply_remove_keyframe(
    project: &mut Project,
    clip_id: &ClipId,
    property: &AnimatedProperty,
    time_us: TimeUs,
) -> Result<(), CoreError> {
    let (track_index, clip_index) = project.locate_clip(clip_id)?;
    let clip = project
        .track_mut(track_index)
        .and_then(|track| track.clip_mut(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    match property {
        AnimatedProperty::TransformPosition => {
            let animated = animated_vec2_mut(clip, property)?;
            let _ = remove_keyframe(animated, time_us)?;
        }
        AnimatedProperty::EffectParam {
            param: EffectParam::Lift | EffectParam::Gamma | EffectParam::Gain,
            ..
        } => {
            let animated = animated_color_mut(clip, property)?;
            let _ = remove_keyframe(animated, time_us)?;
        }
        _ => {
            let animated = animated_f32_mut(clip, property)?;
            let _ = remove_keyframe(animated, time_us)?;
        }
    }
    Ok(())
}

fn add_keyframe<T: Copy>(
    animated: &mut Animated<T>,
    keyframe: Keyframe<T>,
) -> Result<(), CoreError> {
    match animated {
        Animated::Static(_) => {
            *animated = Animated::Keyframed(vec![keyframe]);
            Ok(())
        }
        Animated::Keyframed(keyframes) => {
            if keyframes
                .iter()
                .any(|existing| existing.time_us == keyframe.time_us)
            {
                return Err(CoreError::validation(format!(
                    "duplicate keyframe at {} us",
                    keyframe.time_us
                )));
            }
            let position = keyframes
                .iter()
                .position(|existing| existing.time_us > keyframe.time_us)
                .unwrap_or(keyframes.len());
            keyframes.insert(position, keyframe);
            Ok(())
        }
    }
}

fn remove_keyframe<T: Copy>(
    animated: &mut Animated<T>,
    time_us: TimeUs,
) -> Result<Keyframe<T>, CoreError> {
    let Animated::Keyframed(keyframes) = animated else {
        return Err(CoreError::validation("property is not keyframed"));
    };
    let position = keyframes
        .iter()
        .position(|keyframe| keyframe.time_us == time_us)
        .ok_or_else(|| CoreError::validation(format!("no keyframe at {time_us} us")))?;
    let removed = keyframes.remove(position);
    if keyframes.is_empty() {
        *animated = Animated::Static(removed.value);
    }
    Ok(removed)
}

fn animated_f32_mut<'a>(
    clip: &'a mut Clip,
    property: &AnimatedProperty,
) -> Result<&'a mut Animated<f32>, CoreError> {
    match property {
        AnimatedProperty::TransformScale => Ok(&mut clip.transform.scale),
        AnimatedProperty::TransformRotation => Ok(&mut clip.transform.rotation),
        AnimatedProperty::Opacity => Ok(&mut clip.transform.opacity),
        AnimatedProperty::AudioVolume => Ok(&mut clip.audio.volume),
        AnimatedProperty::LayerParam { param } => match param {
            LayerParam::CornerRadius => Ok(&mut clip.layer_params.corner_radius),
            LayerParam::BorderWidth => Ok(&mut clip.layer_params.border_width),
        },
        AnimatedProperty::EffectParam { effect_id, param } => {
            let effect = clip
                .effects
                .iter_mut()
                .find(|effect| &effect.id == effect_id)
                .ok_or_else(|| CoreError::UnknownEffect(effect_id.clone()))?;
            effect.kind.param_mut(*param)
        }
        AnimatedProperty::TransformPosition => Err(CoreError::validation(
            "property transform_position requires a Vec2 keyframe",
        )),
    }
}

fn animated_vec2_mut<'a>(
    clip: &'a mut Clip,
    property: &AnimatedProperty,
) -> Result<&'a mut Animated<Vec2>, CoreError> {
    match property {
        AnimatedProperty::TransformPosition => Ok(&mut clip.transform.position),
        _ => Err(CoreError::validation(format!(
            "property {property:?} requires a vec2 keyframe"
        ))),
    }
}

fn animated_color_mut<'a>(
    clip: &'a mut Clip,
    property: &AnimatedProperty,
) -> Result<&'a mut Animated<[f32; 3]>, CoreError> {
    match property {
        AnimatedProperty::EffectParam { effect_id, param } => {
            let effect = clip
                .effects
                .iter_mut()
                .find(|effect| &effect.id == effect_id)
                .ok_or_else(|| CoreError::UnknownEffect(effect_id.clone()))?;
            effect.kind.color_param_mut(*param)
        }
        _ => Err(CoreError::validation(format!(
            "property {property:?} requires a color keyframe"
        ))),
    }
}
