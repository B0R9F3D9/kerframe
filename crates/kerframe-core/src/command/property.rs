//! Handler for `SetProperty`: validates and applies typed `PropertyChange` values to clips,
//! tracks and project metadata using copy-on-write on touched `Track`/`Clip` `Arc`s.
use super::{PropertyChange, locate_track};
use crate::animation::Animated;
use crate::effects::EffectKind;
use crate::error::CoreError;
use crate::model::{Clip, Project};

pub(super) fn apply_set_property(
    project: &mut Project,
    change: &PropertyChange,
) -> Result<(), CoreError> {
    match change {
        PropertyChange::TrackAudioEffects { track_id, value } => {
            let index = locate_track(project, track_id)?;
            let track = project
                .track_mut(index)
                .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
            track.audio_effects.clone_from(value);
            Ok(())
        }
        PropertyChange::TrackDucking { track_id, value } => {
            let index = locate_track(project, track_id)?;
            let track = project
                .track_mut(index)
                .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
            track.ducking.clone_from(value);
            Ok(())
        }
        PropertyChange::AudioMaster { value } => {
            project.audio_master = *value;
            Ok(())
        }
        PropertyChange::TrackLocked { track_id, locked } => {
            let i = locate_track(project, track_id)?;
            std::sync::Arc::make_mut(&mut project.timeline.tracks[i]).locked = *locked;
            Ok(())
        }
        PropertyChange::TrackHidden { track_id, hidden } => {
            let i = locate_track(project, track_id)?;
            std::sync::Arc::make_mut(&mut project.timeline.tracks[i]).hidden = *hidden;
            Ok(())
        }
        PropertyChange::TrackColor { track_id, color } => {
            let i = locate_track(project, track_id)?;
            std::sync::Arc::make_mut(&mut project.timeline.tracks[i]).color = *color;
            Ok(())
        }
        PropertyChange::TrackGain { track_id, gain_db } => {
            let i = locate_track(project, track_id)?;
            std::sync::Arc::make_mut(&mut project.timeline.tracks[i]).gain_db = *gain_db;
            Ok(())
        }
        PropertyChange::TrackMute { track_id, mute } => {
            let index = locate_track(project, track_id)?;
            let track = project
                .track_mut(index)
                .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
            track.mute = *mute;
            Ok(())
        }
        PropertyChange::TrackSolo { track_id, solo } => {
            let index = locate_track(project, track_id)?;
            let track = project
                .track_mut(index)
                .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
            track.solo = *solo;
            Ok(())
        }
        PropertyChange::TrackName { track_id, name } => {
            let index = locate_track(project, track_id)?;
            let track = project
                .track_mut(index)
                .ok_or_else(|| CoreError::UnknownTrack(track_id.clone()))?;
            if name.trim().is_empty() {
                return Err(CoreError::validation("empty track name"));
            }
            track.name = name.clone();
            Ok(())
        }
        PropertyChange::ProjectMetadata { value } => {
            project.metadata = value.clone();
            Ok(())
        }
        _ => apply_clip_property(project, change),
    }
}

fn apply_clip_property(project: &mut Project, change: &PropertyChange) -> Result<(), CoreError> {
    let clip_id = change
        .clip_id()
        .ok_or_else(|| CoreError::validation("unsupported property change"))?;
    match change {
        PropertyChange::AudioStreamIndex { stream_index, .. } => {
            validate_audio_stream(project, clip_id, Some(*stream_index))?;
        }
        PropertyChange::AudioChannelMode { .. } => {
            validate_audio_stream(project, clip_id, None)?;
        }
        _ => {}
    }
    let (track_index, clip_index) = project.locate_clip(clip_id)?;
    if project
        .timeline
        .tracks
        .get(track_index)
        .is_some_and(|track| track.locked)
    {
        return Err(CoreError::validation(format!(
            "track {} is locked",
            project.timeline.tracks[track_index].id
        )));
    }
    let track = project
        .track_mut(track_index)
        .ok_or_else(|| CoreError::validation("track index out of bounds"))?;
    let clip = track
        .clip_mut(clip_index)
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    apply_property_to_clip(clip, change)
}

fn validate_audio_stream(
    project: &Project,
    clip_id: &crate::ids::ClipId,
    stream_index: Option<u32>,
) -> Result<(), CoreError> {
    let (track_index, clip_index) = project.locate_clip(clip_id)?;
    let clip = project
        .timeline
        .tracks
        .get(track_index)
        .and_then(|track| track.clips.get(clip_index))
        .ok_or_else(|| CoreError::UnknownClip(clip_id.clone()))?;
    let Some(asset_id) = clip.asset_id() else {
        return Err(CoreError::validation("only media clips have audio streams"));
    };
    let Some(asset) = project.assets.get(asset_id) else {
        return Err(CoreError::UnknownAsset(asset_id.clone()));
    };
    let stream_index = stream_index.unwrap_or(clip.audio.stream_index);
    if !asset.metadata.has_audio_stream(stream_index) {
        return Err(CoreError::validation(format!(
            "asset {asset_id} has no audio stream_index {stream_index}"
        )));
    }
    Ok(())
}

fn apply_property_to_clip(clip: &mut Clip, change: &PropertyChange) -> Result<(), CoreError> {
    if let Some(result) = apply_audio_property(clip, change) {
        return result;
    }
    if let Some(result) = apply_effect_property(clip, change) {
        return result;
    }
    apply_visual_property(clip, change)
}

fn effect_mut<'a>(
    clip: &'a mut Clip,
    effect_id: &crate::ids::EffectId,
) -> Result<&'a mut crate::effects::Effect, CoreError> {
    clip.effects
        .iter_mut()
        .find(|effect| &effect.id == effect_id)
        .ok_or_else(|| CoreError::UnknownEffect(effect_id.clone()))
}

fn apply_effect_property(
    clip: &mut Clip,
    change: &PropertyChange,
) -> Option<Result<(), CoreError>> {
    Some(match change {
        PropertyChange::EffectEnabled {
            effect_id, enabled, ..
        } => effect_mut(clip, effect_id).map(|effect| effect.enabled = *enabled),
        PropertyChange::EffectParam {
            effect_id,
            param,
            value,
            ..
        } => effect_mut(clip, effect_id).and_then(|effect| {
            *effect.kind.param_mut(*param)? = Animated::Static(*value);
            Ok(())
        }),
        PropertyChange::EffectColorParam {
            effect_id,
            param,
            value,
            ..
        } => effect_mut(clip, effect_id).and_then(|effect| {
            *effect.kind.color_param_mut(*param)? = Animated::Static(*value);
            Ok(())
        }),
        PropertyChange::EffectLutAssetId {
            effect_id,
            asset_id,
            ..
        } => effect_mut(clip, effect_id).and_then(|effect| match &mut effect.kind {
            EffectKind::ColorGrade { lut_asset_id, .. } => {
                *lut_asset_id = asset_id.clone();
                Ok(())
            }
            _ => Err(CoreError::validation(
                "effect_lut_asset_id only applies to color_grade effects",
            )),
        }),
        PropertyChange::EffectKeyColor {
            effect_id, value, ..
        } => effect_mut(clip, effect_id).and_then(|effect| match &mut effect.kind {
            EffectKind::ChromaKey { key_color, .. } => {
                *key_color = *value;
                Ok(())
            }
            _ => Err(CoreError::validation(
                "effect_key_color only applies to chroma_key effects",
            )),
        }),
        _ => return None,
    })
}

fn apply_audio_property(clip: &mut Clip, change: &PropertyChange) -> Option<Result<(), CoreError>> {
    Some(match change {
        PropertyChange::AudioEnabled { enabled, .. } => {
            clip.audio.enabled = *enabled;
            Ok(())
        }
        PropertyChange::ScaleAudioVolume { multiplier, .. } => {
            if !multiplier.is_finite() || *multiplier < 0.0 {
                return Some(Err(CoreError::validation("invalid volume multiplier")));
            }

            let scale = |v: &mut f32| *v = (*v * multiplier).clamp(0.0, 16.0);
            match &mut clip.audio.volume {
                Animated::Static(value) => scale(value),
                Animated::Keyframed(keys) => {
                    for key in keys {
                        scale(&mut key.value);
                    }
                }
            }

            Ok(())
        }
        PropertyChange::AudioVolume { value, .. } => {
            clip.audio.volume = Animated::Static(*value);
            Ok(())
        }
        PropertyChange::AudioPan { value, .. } => {
            clip.audio.pan = *value;
            Ok(())
        }
        PropertyChange::AudioFade {
            fade_in_us,
            fade_out_us,
            ..
        } => {
            if *fade_in_us < 0 || *fade_out_us < 0 {
                return Some(Err(CoreError::validation(
                    "audio fades must be non-negative",
                )));
            }
            clip.audio.fade_in_us = *fade_in_us;
            clip.audio.fade_out_us = *fade_out_us;
            Ok(())
        }
        PropertyChange::AudioStreamIndex { stream_index, .. } => {
            clip.audio.stream_index = *stream_index;
            Ok(())
        }
        PropertyChange::AudioChannelMode { value, .. } => {
            clip.audio.channel_mode = *value;
            Ok(())
        }
        PropertyChange::AudioMicroFade { duration_us, .. } => {
            clip.audio.micro_fade_us = *duration_us;
            Ok(())
        }
        PropertyChange::AudioCrossfade { value, .. } => {
            clip.audio.crossfade_out.clone_from(value);
            Ok(())
        }
        PropertyChange::ClipAudioEffects { value, .. } => {
            clip.audio.effects.clone_from(value);
            Ok(())
        }
        PropertyChange::AudioTimeStretch { value, .. } => {
            clip.audio.time_stretch = *value;
            Ok(())
        }
        _ => return None,
    })
}

fn apply_visual_property(clip: &mut Clip, change: &PropertyChange) -> Result<(), CoreError> {
    match change {
        PropertyChange::ClipEnabled { enabled, .. } => clip.enabled = *enabled,
        PropertyChange::TimeRemap { value, .. } => {
            value.validate()?;
            clip.time_remap = value.clone();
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
        PropertyChange::TransformFit { value, .. } => clip.transform.fit = *value,
        PropertyChange::TransformFlip { flip_x, flip_y, .. } => {
            clip.transform.flip_x = *flip_x;
            clip.transform.flip_y = *flip_y;
        }
        PropertyChange::TransformAnchor { value, .. } => clip.transform.anchor = *value,
        PropertyChange::Opacity { value, .. } => {
            clip.transform.opacity = Animated::Static(*value);
        }
        PropertyChange::VideoFade {
            edge, duration_us, ..
        } => {
            if *duration_us < 0 {
                return Err(CoreError::validation("video fades must be non-negative"));
            }
            match edge {
                crate::command::TrimEdge::Start => clip.video_fade_in_us = *duration_us,
                crate::command::TrimEdge::End => clip.video_fade_out_us = *duration_us,
            }
        }
        PropertyChange::Mask {
            effect_id, value, ..
        } => {
            if let Some(mask) = value {
                mask.validate(clip.duration)?;
            }

            match effect_id {
                Some(id) => effect_mut(clip, id)?.mask.clone_from(value),
                None => clip.mask.clone_from(value),
            }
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
        PropertyChange::TextClip { value, .. } => {
            let Some(text) = clip.text_mut() else {
                return Err(CoreError::validation(
                    "text_clip property only applies to text clips",
                ));
            };
            *text = value.clone();
        }
        _ => {
            return Err(CoreError::validation(
                "non-clip property cannot be applied to a clip",
            ));
        }
    }
    Ok(())
}
