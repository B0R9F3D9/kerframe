//! Command handlers for keyframe editing (`AddKeyframe`, `RemoveKeyframe`) and helpers that
//! read or replace typed animated clip properties.
//!
//! Keyframes are stored sorted by timestamp with unique times; removing the last keyframe
//! collapses the property back to `Animated::Static` with the removed value.
use super::{AnimatedProperty, EditCommand, PropertyChange, UndoOp, locate_clip};
use crate::error::CoreError;
use crate::geometry::{Animated, AnimatedValue, Keyframe, LayerParam, Vec2};
use crate::ids::ClipId;
use crate::model::{Clip, Project};
use crate::time::TimeUs;

pub(super) fn apply_add_keyframe(
    project: &mut Project,
    clip_id: &ClipId,
    property: &AnimatedProperty,
    keyframe: &Keyframe<AnimatedValue>,
) -> Result<Vec<UndoOp>, CoreError> {
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    let clip = project
        .timeline
        .tracks
        .get_mut(track_index)
        .and_then(|track| track.clips.get_mut(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    if keyframe.time_us < 0 || keyframe.time_us > clip.duration {
        return Err(CoreError::validation(format!(
            "keyframe time {} is outside clip range [0; {}]",
            keyframe.time_us, clip.duration
        )));
    }
    keyframe.interpolation.validate()?;
    let old_static = match keyframe.value {
        AnimatedValue::Float(value) => {
            let animated = animated_f32_mut(clip, property)?;
            add_keyframe(
                animated,
                Keyframe::new(keyframe.time_us, value, keyframe.interpolation),
            )?
            .map(AnimatedValue::Float)
        }
        AnimatedValue::Vec2(value) => {
            let animated = animated_vec2_mut(clip, property)?;
            add_keyframe(
                animated,
                Keyframe::new(keyframe.time_us, value, keyframe.interpolation),
            )?
            .map(AnimatedValue::Vec2)
        }
    };
    match old_static {
        Some(old_value) => {
            let change = static_property_change(clip_id, property, old_value)?;
            Ok(vec![UndoOp::Command(EditCommand::SetProperty { change })])
        }
        None => Ok(vec![UndoOp::Command(EditCommand::RemoveKeyframe {
            clip_id: clip_id.clone(),
            property: property.clone(),
            time_us: keyframe.time_us,
        })]),
    }
}

pub(super) fn apply_remove_keyframe(
    project: &mut Project,
    clip_id: &ClipId,
    property: &AnimatedProperty,
    time_us: TimeUs,
) -> Result<Vec<UndoOp>, CoreError> {
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    let clip = project
        .timeline
        .tracks
        .get_mut(track_index)
        .and_then(|track| track.clips.get_mut(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    let removed = match property {
        AnimatedProperty::TransformPosition => {
            let animated = animated_vec2_mut(clip, property)?;
            let removed = remove_keyframe(animated, time_us)?;
            Keyframe::new(
                removed.time_us,
                AnimatedValue::Vec2(removed.value),
                removed.interpolation,
            )
        }
        _ => {
            let animated = animated_f32_mut(clip, property)?;
            let removed = remove_keyframe(animated, time_us)?;
            Keyframe::new(
                removed.time_us,
                AnimatedValue::Float(removed.value),
                removed.interpolation,
            )
        }
    };
    Ok(vec![UndoOp::Command(EditCommand::AddKeyframe {
        clip_id: clip_id.clone(),
        property: property.clone(),
        keyframe: removed,
    })])
}

fn add_keyframe<T: Copy>(
    animated: &mut Animated<T>,
    keyframe: Keyframe<T>,
) -> Result<Option<T>, CoreError> {
    match animated {
        Animated::Static(old) => {
            let old_value = *old;
            *animated = Animated::Keyframed(vec![keyframe]);
            Ok(Some(old_value))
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
            Ok(None)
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
            "property {property:?} requires a float keyframe"
        ))),
    }
}

fn static_property_change(
    clip_id: &ClipId,
    property: &AnimatedProperty,
    value: AnimatedValue,
) -> Result<PropertyChange, CoreError> {
    match (property, value) {
        (AnimatedProperty::TransformScale, AnimatedValue::Float(v)) => {
            Ok(PropertyChange::TransformScale {
                clip_id: clip_id.clone(),
                value: v,
            })
        }
        (AnimatedProperty::TransformRotation, AnimatedValue::Float(v)) => {
            Ok(PropertyChange::TransformRotation {
                clip_id: clip_id.clone(),
                value: v,
            })
        }
        (AnimatedProperty::Opacity, AnimatedValue::Float(v)) => Ok(PropertyChange::Opacity {
            clip_id: clip_id.clone(),
            value: v,
        }),
        (AnimatedProperty::AudioVolume, AnimatedValue::Float(v)) => {
            Ok(PropertyChange::AudioVolume {
                clip_id: clip_id.clone(),
                value: v,
            })
        }
        (AnimatedProperty::LayerParam { param }, AnimatedValue::Float(v)) => {
            Ok(PropertyChange::LayerParam {
                clip_id: clip_id.clone(),
                param: *param,
                value: v,
            })
        }
        (AnimatedProperty::EffectParam { effect_id, param }, AnimatedValue::Float(v)) => {
            Ok(PropertyChange::EffectParam {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: *param,
                value: v,
            })
        }
        (AnimatedProperty::TransformPosition, AnimatedValue::Vec2(v)) => {
            Ok(PropertyChange::TransformPosition {
                clip_id: clip_id.clone(),
                value: v,
            })
        }
        _ => Err(CoreError::validation(
            "keyframe value type does not match animated property",
        )),
    }
}
