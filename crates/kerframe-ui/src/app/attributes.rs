//! Copy/Paste Attributes clipboard (session state) and batch command builder.
//! Attributes are applied as one `Transaction` of typed `SetProperty`/keyframe/effect commands;
//! no separate project entity or undo entry is created.

use kerframe_core::ClipId;
use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, AudioChannelMode, AudioEffect, AudioTimeStretch,
    Crop, EditCommand, Effect, Keyframe, LayerParam, LayerParams, Project, ProjectEngine,
    PropertyChange, TimeUs, Transform, TrimEdge,
};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ClipAttributes {
    transform: Transform,
    crop: Crop,
    layer_params: LayerParams,
    video_fade_in_us: TimeUs,
    video_fade_out_us: TimeUs,
    effects: Vec<Effect>,
    audio_volume: Animated<f32>,
    audio_pan: f32,
    audio_fade_in_us: TimeUs,
    audio_fade_out_us: TimeUs,
    audio_channel_mode: AudioChannelMode,
    audio_micro_fade_us: TimeUs,
    audio_time_stretch: AudioTimeStretch,
    audio_effects: Vec<AudioEffect>,
}

impl ClipAttributes {
    pub fn from_clip(clip: &kerframe_core::Clip) -> Self {
        Self {
            transform: clip.transform.clone(),
            crop: clip.crop,
            layer_params: clip.layer_params.clone(),
            video_fade_in_us: clip.video_fade_in_us,
            video_fade_out_us: clip.video_fade_out_us,
            effects: clip.effects.clone(),
            audio_volume: clip.audio.volume.clone(),
            audio_pan: clip.audio.pan,
            audio_fade_in_us: clip.audio.fade_in_us,
            audio_fade_out_us: clip.audio.fade_out_us,
            audio_channel_mode: clip.audio.channel_mode,
            audio_micro_fade_us: clip.audio.micro_fade_us,
            audio_time_stretch: clip.audio.time_stretch,
            audio_effects: clip.audio.effects.clone(),
        }
    }
}

fn replace_f32(
    commands: &mut Vec<EditCommand>,
    clip_id: &ClipId,
    property: AnimatedProperty,
    target: &Animated<f32>,
    source: &Animated<f32>,
    target_duration: TimeUs,
    static_change: impl FnOnce(f32) -> PropertyChange,
) {
    if target == source {
        return;
    }
    if let Animated::Keyframed(keyframes) = target {
        for keyframe in keyframes {
            commands.push(EditCommand::RemoveKeyframe {
                clip_id: clip_id.clone(),
                property: property.clone(),
                time_us: keyframe.time_us,
            });
        }
    }
    match source {
        Animated::Static(value) => commands.push(EditCommand::SetProperty {
            change: static_change(*value),
        }),
        Animated::Keyframed(keyframes) => {
            let kept: Vec<_> = keyframes
                .iter()
                .filter(|keyframe| keyframe.time_us <= target_duration)
                .collect();
            if kept.is_empty() {
                commands.push(EditCommand::SetProperty {
                    change: static_change(source.sample(0)),
                });
            } else {
                for keyframe in kept {
                    commands.push(EditCommand::AddKeyframe {
                        clip_id: clip_id.clone(),
                        property: property.clone(),
                        keyframe: Keyframe::new(
                            keyframe.time_us,
                            AnimatedValue::Float(keyframe.value),
                            keyframe.interpolation,
                        ),
                    });
                }
            }
        }
    }
}

fn replace_vec2(
    commands: &mut Vec<EditCommand>,
    clip_id: &ClipId,
    property: AnimatedProperty,
    target: &Animated<kerframe_core::Vec2>,
    source: &Animated<kerframe_core::Vec2>,
    target_duration: TimeUs,
    static_change: impl FnOnce(kerframe_core::Vec2) -> PropertyChange,
) {
    if target == source {
        return;
    }
    if let Animated::Keyframed(keyframes) = target {
        for keyframe in keyframes {
            commands.push(EditCommand::RemoveKeyframe {
                clip_id: clip_id.clone(),
                property: property.clone(),
                time_us: keyframe.time_us,
            });
        }
    }
    match source {
        Animated::Static(value) => commands.push(EditCommand::SetProperty {
            change: static_change(*value),
        }),
        Animated::Keyframed(keyframes) => {
            let kept: Vec<_> = keyframes
                .iter()
                .filter(|keyframe| keyframe.time_us <= target_duration)
                .collect();
            if kept.is_empty() {
                commands.push(EditCommand::SetProperty {
                    change: static_change(source.sample(0)),
                });
            } else {
                for keyframe in kept {
                    commands.push(EditCommand::AddKeyframe {
                        clip_id: clip_id.clone(),
                        property: property.clone(),
                        keyframe: Keyframe::new(
                            keyframe.time_us,
                            AnimatedValue::Vec2(keyframe.value),
                            keyframe.interpolation,
                        ),
                    });
                }
            }
        }
    }
}

fn effects_equivalent(left: &[Effect], right: &[Effect]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| a.kind == b.kind && a.enabled == b.enabled && a.mask == b.mask)
}

pub(super) fn paste_attribute_commands(
    attributes: &ClipAttributes,
    project: &Project,
    engine: &ProjectEngine,
    clip_id: &ClipId,
    target: &kerframe_core::Clip,
) -> Vec<EditCommand> {
    let mut commands = Vec::new();
    let property = AnimatedProperty::TransformPosition;
    replace_vec2(
        &mut commands,
        clip_id,
        property,
        &target.transform.position,
        &attributes.transform.position,
        target.duration,
        |value| PropertyChange::TransformPosition {
            clip_id: clip_id.clone(),
            value,
        },
    );
    replace_f32(
        &mut commands,
        clip_id,
        AnimatedProperty::TransformScale,
        &target.transform.scale,
        &attributes.transform.scale,
        target.duration,
        |value| PropertyChange::TransformScale {
            clip_id: clip_id.clone(),
            value,
        },
    );
    replace_f32(
        &mut commands,
        clip_id,
        AnimatedProperty::TransformRotation,
        &target.transform.rotation,
        &attributes.transform.rotation,
        target.duration,
        |value| PropertyChange::TransformRotation {
            clip_id: clip_id.clone(),
            value,
        },
    );
    replace_f32(
        &mut commands,
        clip_id,
        AnimatedProperty::Opacity,
        &target.transform.opacity,
        &attributes.transform.opacity,
        target.duration,
        |value| PropertyChange::Opacity {
            clip_id: clip_id.clone(),
            value,
        },
    );
    if target.transform.anchor != attributes.transform.anchor {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::TransformAnchor {
                clip_id: clip_id.clone(),
                value: attributes.transform.anchor,
            },
        });
    }
    if target.transform.blend_mode != attributes.transform.blend_mode {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::BlendMode {
                clip_id: clip_id.clone(),
                value: attributes.transform.blend_mode,
            },
        });
    }
    if target.crop != attributes.crop {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::Crop {
                clip_id: clip_id.clone(),
                value: attributes.crop,
            },
        });
    }
    replace_f32(
        &mut commands,
        clip_id,
        AnimatedProperty::LayerParam {
            param: LayerParam::CornerRadius,
        },
        &target.layer_params.corner_radius,
        &attributes.layer_params.corner_radius,
        target.duration,
        |value| PropertyChange::LayerParam {
            clip_id: clip_id.clone(),
            param: LayerParam::CornerRadius,
            value,
        },
    );
    replace_f32(
        &mut commands,
        clip_id,
        AnimatedProperty::LayerParam {
            param: LayerParam::BorderWidth,
        },
        &target.layer_params.border_width,
        &attributes.layer_params.border_width,
        target.duration,
        |value| PropertyChange::LayerParam {
            clip_id: clip_id.clone(),
            param: LayerParam::BorderWidth,
            value,
        },
    );
    if target.layer_params.border_color != attributes.layer_params.border_color {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::LayerBorderColor {
                clip_id: clip_id.clone(),
                value: attributes.layer_params.border_color,
            },
        });
    }
    if target.video_fade_in_us != attributes.video_fade_in_us {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::VideoFade {
                clip_id: clip_id.clone(),
                edge: TrimEdge::Start,
                duration_us: attributes.video_fade_in_us,
            },
        });
    }
    if target.video_fade_out_us != attributes.video_fade_out_us {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::VideoFade {
                clip_id: clip_id.clone(),
                edge: TrimEdge::End,
                duration_us: attributes.video_fade_out_us,
            },
        });
    }
    if !effects_equivalent(&target.effects, &attributes.effects) {
        for effect in &target.effects {
            commands.push(EditCommand::RemoveEffect {
                clip_id: clip_id.clone(),
                effect_id: effect.id.clone(),
            });
        }
        for (index, effect) in attributes.effects.iter().enumerate() {
            let base = format!("{}__{}__{}", clip_id.as_str(), effect.id.as_str(), index);
            let mut pasted = effect.clone();
            pasted.id = engine.fresh_effect_id(&base);
            commands.push(EditCommand::AddEffect {
                clip_id: clip_id.clone(),
                effect: pasted,
                index: None,
            });
        }
    }
    let target_has_audio = target.asset_id().is_some_and(|asset_id| {
        project
            .assets
            .get(asset_id)
            .is_some_and(|asset| asset.metadata.has_audio_stream(target.audio.stream_index))
    });
    replace_f32(
        &mut commands,
        clip_id,
        AnimatedProperty::AudioVolume,
        &target.audio.volume,
        &attributes.audio_volume,
        target.duration,
        |value| PropertyChange::AudioVolume {
            clip_id: clip_id.clone(),
            value,
        },
    );
    if (target.audio.pan - attributes.audio_pan).abs() > f32::EPSILON {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::AudioPan {
                clip_id: clip_id.clone(),
                value: attributes.audio_pan,
            },
        });
    }
    if target.audio.fade_in_us != attributes.audio_fade_in_us
        || target.audio.fade_out_us != attributes.audio_fade_out_us
    {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::AudioFade {
                clip_id: clip_id.clone(),
                fade_in_us: attributes.audio_fade_in_us,
                fade_out_us: attributes.audio_fade_out_us,
            },
        });
    }
    if target_has_audio && target.audio.channel_mode != attributes.audio_channel_mode {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::AudioChannelMode {
                clip_id: clip_id.clone(),
                value: attributes.audio_channel_mode,
            },
        });
    }
    if target.audio.micro_fade_us != attributes.audio_micro_fade_us {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::AudioMicroFade {
                clip_id: clip_id.clone(),
                duration_us: attributes.audio_micro_fade_us,
            },
        });
    }
    if target.audio.time_stretch != attributes.audio_time_stretch {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::AudioTimeStretch {
                clip_id: clip_id.clone(),
                value: attributes.audio_time_stretch,
            },
        });
    }
    if target.audio.effects != attributes.audio_effects {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::ClipAudioEffects {
                clip_id: clip_id.clone(),
                value: attributes.audio_effects.clone(),
            },
        });
    }
    commands
}
