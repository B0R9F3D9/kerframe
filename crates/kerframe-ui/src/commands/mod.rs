//! User-invoked editing actions and copy/paste attribute commands.

pub(crate) mod keymap;
#[path = "../modals/mod.rs"]
pub mod modals;

use kerframe_core::ClipId;
use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, AudioChannelMode, AudioEffect, AudioTimeStretch,
    Crop, EditCommand, Effect, Keyframe, LayerParam, LayerParams, Project, ProjectEngine,
    PropertyChange, TimeUs, TrackKind, Transform, TrimEdge,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClipAttributes {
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
    source_has_visual: bool,
    source_has_audio: bool,
}

impl ClipAttributes {
    pub(crate) fn from_clip(clip: &kerframe_core::Clip, track_kind: TrackKind) -> Self {
        let source_has_visual = track_kind != TrackKind::Audio;
        let source_has_audio = track_kind == TrackKind::Audio;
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
            source_has_visual,
            source_has_audio,
        }
    }
}

fn replace_f32(
    commands: &mut Vec<EditCommand>,
    clip_id: &ClipId,
    property: &AnimatedProperty,
    target: &Animated<f32>,
    source: &Animated<f32>,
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
            for keyframe in keyframes {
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

fn replace_vec2(
    commands: &mut Vec<EditCommand>,
    clip_id: &ClipId,
    property: &AnimatedProperty,
    target: &Animated<kerframe_core::Vec2>,
    source: &Animated<kerframe_core::Vec2>,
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
            for keyframe in keyframes {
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

fn effects_equivalent(left: &[Effect], right: &[Effect]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| a.kind == b.kind && a.enabled == b.enabled && a.mask == b.mask)
}

pub(crate) fn paste_attribute_commands(
    attributes: &ClipAttributes,
    project: &Project,
    engine: &ProjectEngine,
    clip_id: &ClipId,
    target: &kerframe_core::Clip,
    target_track_kind: TrackKind,
) -> Vec<EditCommand> {
    let mut commands = Vec::new();
    let target_has_visual = attributes.source_has_visual && target_track_kind != TrackKind::Audio;
    if target_has_visual {
        paste_visual_attributes(&mut commands, attributes, engine, clip_id, target);
    }
    if !attributes.source_has_audio {
        return commands;
    }
    let (target_has_audio, target_has_audio_stream) =
        audio_target_capabilities(attributes, project, target, target_track_kind);
    if target_has_audio {
        paste_audio_attributes(
            &mut commands,
            attributes,
            clip_id,
            target,
            target_has_audio_stream,
        );
    }
    commands
}

fn paste_visual_attributes(
    commands: &mut Vec<EditCommand>,
    attributes: &ClipAttributes,
    engine: &ProjectEngine,
    clip_id: &ClipId,
    target: &kerframe_core::Clip,
) {
    paste_transform_attributes(commands, attributes, clip_id, target);
    paste_layer_and_fades(commands, attributes, clip_id, target);
    paste_effects(commands, attributes, engine, clip_id, target);
}

fn paste_transform_attributes(
    commands: &mut Vec<EditCommand>,
    attributes: &ClipAttributes,
    clip_id: &ClipId,
    target: &kerframe_core::Clip,
) {
    let transform = attributes.transform.trimmed_end(target.duration);
    replace_vec2(
        commands,
        clip_id,
        &AnimatedProperty::TransformPosition,
        &target.transform.position,
        &transform.position,
        |value| PropertyChange::TransformPosition {
            clip_id: clip_id.clone(),
            value,
        },
    );
    replace_f32(
        commands,
        clip_id,
        &AnimatedProperty::TransformScale,
        &target.transform.scale,
        &transform.scale,
        |value| PropertyChange::TransformScale {
            clip_id: clip_id.clone(),
            value,
        },
    );
    replace_f32(
        commands,
        clip_id,
        &AnimatedProperty::TransformRotation,
        &target.transform.rotation,
        &transform.rotation,
        |value| PropertyChange::TransformRotation {
            clip_id: clip_id.clone(),
            value,
        },
    );
    replace_f32(
        commands,
        clip_id,
        &AnimatedProperty::Opacity,
        &target.transform.opacity,
        &transform.opacity,
        |value| PropertyChange::Opacity {
            clip_id: clip_id.clone(),
            value,
        },
    );
    if target.transform.anchor != transform.anchor {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::TransformAnchor {
                clip_id: clip_id.clone(),
                value: transform.anchor,
            },
        });
    }
    if target.transform.blend_mode != transform.blend_mode {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::BlendMode {
                clip_id: clip_id.clone(),
                value: transform.blend_mode,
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
}

fn paste_layer_and_fades(
    commands: &mut Vec<EditCommand>,
    attributes: &ClipAttributes,
    clip_id: &ClipId,
    target: &kerframe_core::Clip,
) {
    let layer_params = attributes.layer_params.trimmed_end(target.duration);
    replace_f32(
        commands,
        clip_id,
        &AnimatedProperty::LayerParam {
            param: LayerParam::CornerRadius,
        },
        &target.layer_params.corner_radius,
        &layer_params.corner_radius,
        |value| PropertyChange::LayerParam {
            clip_id: clip_id.clone(),
            param: LayerParam::CornerRadius,
            value,
        },
    );
    replace_f32(
        commands,
        clip_id,
        &AnimatedProperty::LayerParam {
            param: LayerParam::BorderWidth,
        },
        &target.layer_params.border_width,
        &layer_params.border_width,
        |value| PropertyChange::LayerParam {
            clip_id: clip_id.clone(),
            param: LayerParam::BorderWidth,
            value,
        },
    );
    if target.layer_params.border_color != layer_params.border_color {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::LayerBorderColor {
                clip_id: clip_id.clone(),
                value: layer_params.border_color,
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
}

fn paste_effects(
    commands: &mut Vec<EditCommand>,
    attributes: &ClipAttributes,
    engine: &ProjectEngine,
    clip_id: &ClipId,
    target: &kerframe_core::Clip,
) {
    let trimmed_effects: Vec<Effect> = attributes
        .effects
        .iter()
        .map(|effect| effect.trimmed_to_duration(target.duration))
        .collect();
    if effects_equivalent(&target.effects, &trimmed_effects) {
        return;
    }
    for effect in &target.effects {
        commands.push(EditCommand::RemoveEffect {
            clip_id: clip_id.clone(),
            effect_id: effect.id.clone(),
        });
    }
    for (index, effect) in trimmed_effects.iter().enumerate() {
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

fn audio_target_capabilities(
    attributes: &ClipAttributes,
    project: &Project,
    target: &kerframe_core::Clip,
    target_track_kind: TrackKind,
) -> (bool, bool) {
    if !attributes.source_has_audio || target_track_kind != TrackKind::Audio {
        return (false, false);
    }
    match &target.content {
        kerframe_core::ClipContent::Media { asset_id } => {
            let has_stream = project
                .assets
                .get(asset_id)
                .is_some_and(|asset| asset.metadata.has_audio_stream(target.audio.stream_index));
            (has_stream, has_stream)
        }
        kerframe_core::ClipContent::Compound { .. } => (true, false),
        _ => (false, false),
    }
}

fn paste_audio_attributes(
    commands: &mut Vec<EditCommand>,
    attributes: &ClipAttributes,
    clip_id: &ClipId,
    target: &kerframe_core::Clip,
    target_has_audio_stream: bool,
) {
    let audio_volume =
        kerframe_core::trim_audio_volume_end(&attributes.audio_volume, target.duration);
    replace_f32(
        commands,
        clip_id,
        &AnimatedProperty::AudioVolume,
        &target.audio.volume,
        &audio_volume,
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
    if target_has_audio_stream && target.audio.channel_mode != attributes.audio_channel_mode {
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
        let target_pitch_compatible = matches!(
            &target.time_remap,
            kerframe_core::TimeRemap::Constant {
                speed,
                reverse: false,
            } if (0.125..=8.0).contains(speed)
        );
        if attributes.audio_time_stretch != AudioTimeStretch::PitchPreserved
            || target_pitch_compatible
        {
            commands.push(EditCommand::SetProperty {
                change: PropertyChange::AudioTimeStretch {
                    clip_id: clip_id.clone(),
                    value: attributes.audio_time_stretch,
                },
            });
        }
    }
    if target.audio.effects != attributes.audio_effects {
        commands.push(EditCommand::SetProperty {
            change: PropertyChange::ClipAudioEffects {
                clip_id: clip_id.clone(),
                value: attributes.audio_effects.clone(),
            },
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Copy,
    Cut,
    Paste,
    CopyAttributes,
    PasteAttributes,
    Delete,
    RippleDelete,
    Link,
    Unlink,
    ToggleLinkGroup,
    Toggle,
    Forward,
    In,
    Out,
    Clear,
    AddMarker,
    NextMarker,
    PreviousMarker,
    Close,
    Export,
    ExportStill,
    Whole,
}
