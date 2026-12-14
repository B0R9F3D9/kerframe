//! Handler for `SetProperty`: validates and applies typed `PropertyChange` values to clips,
//! tracks and project metadata, returning exact undo operations (clip snapshot replacement
//! or the old scalar property value).
use super::{EditCommand, PropertyChange, UndoOp, locate_clip, locate_track};
use crate::effects::EffectKind;
use crate::error::CoreError;
use crate::geometry::Animated;
use crate::model::{Clip, MAX_CLIP_SPEED, Project};

pub(super) fn apply_set_property(
    project: &mut Project,
    change: &PropertyChange,
) -> Result<Vec<UndoOp>, CoreError> {
    match change {
        PropertyChange::TrackMute { track_id, mute } => {
            let index = locate_track(project, track_id)?;
            let track = project
                .timeline
                .tracks
                .get_mut(index)
                .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
            let old = track.mute;
            track.mute = *mute;
            Ok(vec![UndoOp::Command(EditCommand::SetProperty {
                change: PropertyChange::TrackMute {
                    track_id: track_id.clone(),
                    mute: old,
                },
            })])
        }
        PropertyChange::TrackSolo { track_id, solo } => {
            let index = locate_track(project, track_id)?;
            let track = project
                .timeline
                .tracks
                .get_mut(index)
                .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
            let old = track.solo;
            track.solo = *solo;
            Ok(vec![UndoOp::Command(EditCommand::SetProperty {
                change: PropertyChange::TrackSolo {
                    track_id: track_id.clone(),
                    solo: old,
                },
            })])
        }
        PropertyChange::TrackName { track_id, name } => {
            let index = locate_track(project, track_id)?;
            let track = project
                .timeline
                .tracks
                .get_mut(index)
                .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
            let old = std::mem::replace(&mut track.name, name.clone());
            Ok(vec![UndoOp::Command(EditCommand::SetProperty {
                change: PropertyChange::TrackName {
                    track_id: track_id.clone(),
                    name: old,
                },
            })])
        }
        PropertyChange::ProjectMetadata { value } => {
            let old = std::mem::replace(&mut project.metadata, value.clone());
            Ok(vec![UndoOp::Command(EditCommand::SetProperty {
                change: PropertyChange::ProjectMetadata { value: old },
            })])
        }
        _ => apply_clip_property(project, change),
    }
}

fn apply_clip_property(
    project: &mut Project,
    change: &PropertyChange,
) -> Result<Vec<UndoOp>, CoreError> {
    let clip_id = change
        .clip_id()
        .ok_or_else(|| CoreError::validation("unsupported property change"))?;
    if let PropertyChange::AudioStreamIndex { stream_index, .. } = change {
        validate_audio_stream(project, clip_id, *stream_index)?;
    }
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    let track = project
        .timeline
        .tracks
        .get(track_index)
        .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
    let track_id = track.id.clone();
    let old_clip = track
        .clips
        .get(clip_index)
        .cloned()
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    let track = project
        .timeline
        .tracks
        .get_mut(track_index)
        .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
    let clip = track
        .clips
        .get_mut(clip_index)
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    apply_property_to_clip(clip, change)?;
    Ok(vec![UndoOp::ReplaceClip {
        track_id,
        clip: Box::new(old_clip),
    }])
}

fn validate_audio_stream(
    project: &Project,
    clip_id: &crate::ids::ClipId,
    stream_index: u32,
) -> Result<(), CoreError> {
    let (track_index, clip_index) = locate_clip(project, clip_id)?;
    let clip = project
        .timeline
        .tracks
        .get(track_index)
        .and_then(|track| track.clips.get(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    let Some(asset_id) = &clip.asset_id else {
        return Err(CoreError::validation(
            "text clips do not have audio streams",
        ));
    };
    let Some(asset) = project.assets.get(asset_id) else {
        return Err(CoreError::UnknownAsset(asset_id.clone()));
    };
    if !asset.metadata.has_audio_stream(stream_index) {
        return Err(CoreError::validation(format!(
            "asset {asset_id} has no audio stream_index {stream_index}"
        )));
    }
    Ok(())
}

fn apply_property_to_clip(clip: &mut Clip, change: &PropertyChange) -> Result<(), CoreError> {
    match change {
        PropertyChange::ClipEnabled { enabled, .. } => clip.enabled = *enabled,
        PropertyChange::ClipSpeed { speed, .. } => {
            if !speed.is_finite() || *speed <= 0.0 || *speed > MAX_CLIP_SPEED {
                return Err(CoreError::validation(format!(
                    "clip speed must be finite and within (0.0; {MAX_CLIP_SPEED}]"
                )));
            }
            clip.speed = *speed;
        }
        PropertyChange::TransformPosition { value, .. } => {
            clip.transform.position = Animated::Static(*value);
        }
        PropertyChange::TransformScale { value, .. } => {
            clip.transform.scale = Animated::Static(*value);
        }
        PropertyChange::TransformRotation { value, .. } => {
            clip.transform.rotation = Animated::Static(*value);
        }
        PropertyChange::TransformAnchor { value, .. } => clip.transform.anchor = *value,
        PropertyChange::Opacity { value, .. } => {
            clip.transform.opacity = Animated::Static(*value);
        }
        PropertyChange::Crop { value, .. } => clip.crop = *value,
        PropertyChange::BlendMode { value, .. } => clip.transform.blend_mode = *value,
        PropertyChange::LayerParam { param, value, .. } => match param {
            crate::geometry::LayerParam::CornerRadius => {
                clip.layer_params.corner_radius = Animated::Static(*value);
            }
            crate::geometry::LayerParam::BorderWidth => {
                clip.layer_params.border_width = Animated::Static(*value);
            }
        },
        PropertyChange::LayerBorderColor { value, .. } => {
            clip.layer_params.border_color = *value;
        }
        PropertyChange::EffectEnabled {
            effect_id, enabled, ..
        } => {
            let effect = clip
                .effects
                .iter_mut()
                .find(|effect| &effect.id == effect_id)
                .ok_or_else(|| CoreError::UnknownEffect(effect_id.clone()))?;
            effect.enabled = *enabled;
        }
        PropertyChange::EffectParam {
            effect_id,
            param,
            value,
            ..
        } => {
            let effect = clip
                .effects
                .iter_mut()
                .find(|effect| &effect.id == effect_id)
                .ok_or_else(|| CoreError::UnknownEffect(effect_id.clone()))?;
            *effect.kind.param_mut(*param)? = Animated::Static(*value);
        }
        PropertyChange::EffectLutPath {
            effect_id, path, ..
        } => {
            let effect = clip
                .effects
                .iter_mut()
                .find(|effect| &effect.id == effect_id)
                .ok_or_else(|| CoreError::UnknownEffect(effect_id.clone()))?;
            match &mut effect.kind {
                EffectKind::ColorGrade { lut_path, .. } => *lut_path = path.clone(),
                _ => {
                    return Err(CoreError::validation(
                        "effect_lut_path only applies to color_grade effects",
                    ));
                }
            }
        }
        PropertyChange::EffectKeyColor {
            effect_id, value, ..
        } => {
            let effect = clip
                .effects
                .iter_mut()
                .find(|effect| &effect.id == effect_id)
                .ok_or_else(|| CoreError::UnknownEffect(effect_id.clone()))?;
            match &mut effect.kind {
                EffectKind::ChromaKey { key_color, .. } => *key_color = *value,
                _ => {
                    return Err(CoreError::validation(
                        "effect_key_color only applies to chroma_key effects",
                    ));
                }
            }
        }
        PropertyChange::AudioVolume { value, .. } => {
            clip.audio.volume = Animated::Static(*value);
        }
        PropertyChange::AudioPan { value, .. } => clip.audio.pan = *value,
        PropertyChange::AudioFade {
            fade_in_us,
            fade_out_us,
            ..
        } => {
            if *fade_in_us < 0 || *fade_out_us < 0 {
                return Err(CoreError::validation("audio fades must be non-negative"));
            }
            clip.audio.fade_in_us = *fade_in_us;
            clip.audio.fade_out_us = *fade_out_us;
        }
        PropertyChange::AudioStreamIndex { stream_index, .. } => {
            clip.audio.stream_index = *stream_index;
        }
        PropertyChange::TextClip { value, .. } => {
            if clip.text.is_none() {
                return Err(CoreError::validation(
                    "text_clip property only applies to text clips",
                ));
            }
            clip.text = Some(value.clone());
        }
        PropertyChange::TrackMute { .. }
        | PropertyChange::TrackSolo { .. }
        | PropertyChange::TrackName { .. }
        | PropertyChange::ProjectMetadata { .. } => {
            return Err(CoreError::validation(
                "non-clip property cannot be applied to a clip",
            ));
        }
    }
    Ok(())
}
