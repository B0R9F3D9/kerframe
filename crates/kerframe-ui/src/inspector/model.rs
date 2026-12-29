//! Typed inspector fields: transient preview application and single-command commit mapping.

use kerframe_core::{
    Animated, AudioEffect, AudioMaster, ClipId, EditCommand, EffectId, EffectKind, EffectParam,
    LayerParam, Project, PropertyChange, TimeRemap, TrackId, TrimEdge, Vec2,
};

use super::{
    db_to_linear, effect_param_range, linear_to_db, micro_fade_us, rgba_channel_mut,
    set_audio_effect_param, update_clip, update_track,
};

/// Clip/track target for audio effect scalar edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioEffectTarget {
    Clip(ClipId),
    Track(TrackId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorEffectKind {
    ColorGrade,
    ChromaKey,
    DualKawaseBlur,
    DropShadow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioEffectKind {
    Eq3Band,
    Compressor,
    NoiseGate,
    PeakLimiter,
}

pub use crate::widgets::color_picker::ColorPickerTarget as HexColorTarget;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct AudioEffectParamSpec {
    pub(super) label: &'static str,
    pub(super) value: f32,
    pub(super) min: f32,
    pub(super) max: f32,
    pub(super) default: f32,
}

/// Numeric/scrubbable inspector target bound to the selected clip, track or master bus.
#[derive(Clone, Debug, PartialEq)]
pub enum InspectorField {
    PositionX(ClipId),
    PositionY(ClipId),
    Scale(ClipId),
    Rotation(ClipId),
    AnchorX(ClipId),
    AnchorY(ClipId),
    Opacity(ClipId),
    CropLeft(ClipId),
    CropRight(ClipId),
    CropTop(ClipId),
    CropBottom(ClipId),
    CornerRadius(ClipId),
    BorderWidth(ClipId),
    VideoFadeIn(ClipId),
    VideoFadeOut(ClipId),
    TimeRemapSpeed(ClipId),
    TextFontSize(ClipId),
    TextOutlineWidth(ClipId),
    EffectParam {
        clip_id: ClipId,
        effect_id: EffectId,
        param: EffectParam,
    },
    EffectColor {
        clip_id: ClipId,
        effect_id: EffectId,
        param: EffectParam,
        channel: usize,
    },
    EffectKeyColor {
        clip_id: ClipId,
        effect_id: EffectId,
        channel: usize,
    },
    AudioVolume(ClipId),
    AudioPan(ClipId),
    AudioFadeIn(ClipId),
    AudioFadeOut(ClipId),
    AudioMicroFade(ClipId),
    TrackGain(TrackId),
    AudioMasterGain,
    AudioMasterTruePeak,
    DuckingThreshold(TrackId),
    DuckingRatio(TrackId),
    DuckingAttack(TrackId),
    DuckingRelease(TrackId),
    AudioEffectParam {
        target: AudioEffectTarget,
        index: usize,
        param: usize,
    },
}

impl InspectorField {
    #[must_use]
    pub(super) fn key(&self) -> String {
        format!("{self:?}")
    }

    #[must_use]
    pub(super) fn is_live_volume(&self) -> bool {
        matches!(self, Self::AudioVolume(_))
    }

    #[must_use]
    pub(super) fn is_live_track_gain(&self) -> bool {
        matches!(self, Self::TrackGain(_))
    }

    #[must_use]
    pub(super) fn live_clip_volume(&self, display_value: f32) -> Option<f32> {
        matches!(self, Self::AudioVolume(_)).then(|| db_to_linear(display_value))
    }

    #[must_use]
    pub(super) fn supports_visual_preview(&self) -> bool {
        !matches!(
            self,
            Self::AudioVolume(_)
                | Self::AudioPan(_)
                | Self::AudioFadeIn(_)
                | Self::AudioFadeOut(_)
                | Self::AudioMicroFade(_)
                | Self::TrackGain(_)
                | Self::AudioMasterGain
                | Self::AudioMasterTruePeak
                | Self::DuckingThreshold(_)
                | Self::DuckingRatio(_)
                | Self::DuckingAttack(_)
                | Self::DuckingRelease(_)
                | Self::AudioEffectParam { .. }
        )
    }

    #[must_use]
    pub(super) fn clip_id(&self) -> Option<&ClipId> {
        match self {
            Self::PositionX(id)
            | Self::PositionY(id)
            | Self::Scale(id)
            | Self::Rotation(id)
            | Self::AnchorX(id)
            | Self::AnchorY(id)
            | Self::Opacity(id)
            | Self::CropLeft(id)
            | Self::CropRight(id)
            | Self::CropTop(id)
            | Self::CropBottom(id)
            | Self::CornerRadius(id)
            | Self::BorderWidth(id)
            | Self::VideoFadeIn(id)
            | Self::VideoFadeOut(id)
            | Self::TimeRemapSpeed(id)
            | Self::TextFontSize(id)
            | Self::TextOutlineWidth(id)
            | Self::EffectParam { clip_id: id, .. }
            | Self::EffectColor { clip_id: id, .. }
            | Self::EffectKeyColor { clip_id: id, .. }
            | Self::AudioVolume(id)
            | Self::AudioPan(id)
            | Self::AudioFadeIn(id)
            | Self::AudioFadeOut(id)
            | Self::AudioMicroFade(id) => Some(id),
            Self::AudioEffectParam {
                target: AudioEffectTarget::Clip(id),
                ..
            } => Some(id),
            Self::TrackGain(_)
            | Self::AudioMasterGain
            | Self::AudioMasterTruePeak
            | Self::DuckingThreshold(_)
            | Self::DuckingRatio(_)
            | Self::DuckingAttack(_)
            | Self::DuckingRelease(_)
            | Self::AudioEffectParam {
                target: AudioEffectTarget::Track(_),
                ..
            } => None,
        }
    }

    #[must_use]
    pub(super) fn track_id(&self) -> Option<&TrackId> {
        match self {
            Self::TrackGain(id)
            | Self::DuckingThreshold(id)
            | Self::DuckingRatio(id)
            | Self::DuckingAttack(id)
            | Self::DuckingRelease(id) => Some(id),
            Self::AudioEffectParam {
                target: AudioEffectTarget::Track(id),
                ..
            } => Some(id),
            _ => None,
        }
    }

    /// Coarse action label used for transaction history entries.
    #[must_use]
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::PositionX(_) | Self::PositionY(_) => "Position",
            Self::Scale(_) => "Scale",
            Self::Rotation(_) => "Rotation",
            Self::AnchorX(_) | Self::AnchorY(_) => "Anchor",
            Self::Opacity(_) => "Opacity",
            Self::CropLeft(_) | Self::CropRight(_) | Self::CropTop(_) | Self::CropBottom(_) => {
                "Crop"
            }
            Self::CornerRadius(_) => "Corner radius",
            Self::BorderWidth(_) => "Border width",
            Self::VideoFadeIn(_) | Self::VideoFadeOut(_) => "Video fade",
            Self::TimeRemapSpeed(_) => "Clip speed",
            Self::TextFontSize(_) | Self::TextOutlineWidth(_) => "Text style",
            Self::EffectParam { .. } | Self::EffectColor { .. } | Self::EffectKeyColor { .. } => {
                "Effect parameter"
            }
            Self::AudioVolume(_) => "Clip volume",
            Self::AudioPan(_) => "Clip pan",
            Self::AudioFadeIn(_) | Self::AudioFadeOut(_) => "Audio fade",
            Self::AudioMicroFade(_) => "Audio micro-fade",
            Self::TrackGain(_) => "Track gain",
            Self::AudioMasterGain => "Master gain",
            Self::AudioMasterTruePeak => "True peak limiter",
            Self::DuckingThreshold(_)
            | Self::DuckingRatio(_)
            | Self::DuckingAttack(_)
            | Self::DuckingRelease(_) => "Ducking",
            Self::AudioEffectParam { .. } => "Audio effect",
        }
    }

    /// Allowed numeric range `(min, max)` in display units.
    #[must_use]
    pub(super) fn range_in(&self, project: &Project) -> (f32, f32) {
        match self {
            Self::PositionX(_) | Self::PositionY(_) => (-8.0, 8.0),
            Self::Scale(_) => (0.0, 1000.0),
            Self::Rotation(_) => (-3600.0, 3600.0),
            Self::AnchorX(_) | Self::AnchorY(_) => (0.0, 1.0),
            Self::Opacity(_) => (0.0, 100.0),
            Self::CropLeft(_) | Self::CropRight(_) | Self::CropTop(_) | Self::CropBottom(_) => {
                (0.0, 99.9)
            }
            Self::CornerRadius(_) | Self::BorderWidth(_) => (0.0, 0.5),
            Self::VideoFadeIn(_)
            | Self::VideoFadeOut(_)
            | Self::AudioFadeIn(_)
            | Self::AudioFadeOut(_) => (0.0, 60_000.0),
            Self::TimeRemapSpeed(_) => (0.125, 16.0),
            Self::TextFontSize(_) => (0.0001, 2.0),
            Self::TextOutlineWidth(_) => (0.0, 0.5),
            Self::EffectParam { param, .. } => effect_param_range(*param),
            Self::EffectColor { param, .. } => match param {
                EffectParam::Lift => (-1.0, 1.0),
                EffectParam::Gamma => (0.1, 4.0),
                EffectParam::Gain => (0.0, 4.0),
                _ => (0.0, 1.0),
            },
            Self::EffectKeyColor { .. } => (0.0, 1.0),
            Self::AudioVolume(_) | Self::TrackGain(_) | Self::AudioMasterGain => (-96.0, 24.0),
            Self::AudioPan(_) => (-1.0, 1.0),
            Self::AudioMicroFade(_) => (0.0, 20.0),
            Self::AudioMasterTruePeak => (-40.0, 0.0),
            Self::DuckingThreshold(_) => (-100.0, 0.0),
            Self::DuckingRatio(_) => (1.0, 40.0),
            Self::DuckingAttack(_) => (0.1, 2000.0),
            Self::DuckingRelease(_) => (0.1, 5000.0),
            Self::AudioEffectParam {
                target,
                index,
                param,
            } => audio_effect_spec_at(project, target, *index, *param)
                .map_or((-1000.0, 10_000.0), |spec| (spec.min, spec.max)),
        }
    }

    /// Decimal places shown in the numeric field.
    #[must_use]
    pub(super) fn decimals(&self) -> usize {
        match self {
            Self::AudioPan(_)
            | Self::PositionX(_)
            | Self::PositionY(_)
            | Self::AnchorX(_)
            | Self::AnchorY(_)
            | Self::CornerRadius(_)
            | Self::BorderWidth(_)
            | Self::TextFontSize(_)
            | Self::TextOutlineWidth(_)
            | Self::EffectColor { .. }
            | Self::EffectKeyColor { .. } => 3,
            Self::Rotation(_)
            | Self::Scale(_)
            | Self::Opacity(_)
            | Self::CropLeft(_)
            | Self::CropRight(_)
            | Self::CropTop(_)
            | Self::CropBottom(_)
            | Self::AudioVolume(_)
            | Self::TrackGain(_)
            | Self::AudioMasterGain
            | Self::AudioMasterTruePeak
            | Self::DuckingThreshold(_)
            | Self::DuckingAttack(_)
            | Self::DuckingRelease(_)
            | Self::AudioMicroFade(_) => 1,
            Self::TimeRemapSpeed(_)
            | Self::DuckingRatio(_)
            | Self::AudioEffectParam { .. }
            | Self::EffectParam { .. } => 2,
            Self::VideoFadeIn(_)
            | Self::VideoFadeOut(_)
            | Self::AudioFadeIn(_)
            | Self::AudioFadeOut(_) => 0,
        }
    }

    #[must_use]
    pub(super) fn suffix(&self) -> &'static str {
        match self {
            Self::Scale(_)
            | Self::Opacity(_)
            | Self::CropLeft(_)
            | Self::CropRight(_)
            | Self::CropTop(_)
            | Self::CropBottom(_) => "%",
            Self::Rotation(_) => "°",
            Self::VideoFadeIn(_)
            | Self::VideoFadeOut(_)
            | Self::AudioFadeIn(_)
            | Self::AudioFadeOut(_)
            | Self::AudioMicroFade(_) => " ms",
            Self::TimeRemapSpeed(_) => "×",
            Self::AudioVolume(_) | Self::TrackGain(_) | Self::AudioMasterGain => " dB",
            Self::AudioMasterTruePeak => " dBTP",
            Self::DuckingThreshold(_) => " dB",
            Self::DuckingAttack(_) | Self::DuckingRelease(_) => " ms",
            Self::EffectParam {
                param: EffectParam::Exposure,
                ..
            } => " EV",
            _ => "",
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn drag_step(&self) -> f32 {
        match self {
            Self::PositionX(_) | Self::PositionY(_) | Self::AnchorX(_) | Self::AnchorY(_) => 0.005,
            Self::Scale(_) | Self::Opacity(_) => 0.5,
            Self::Rotation(_) => 0.5,
            Self::CropLeft(_) | Self::CropRight(_) | Self::CropTop(_) | Self::CropBottom(_) => 0.2,
            Self::CornerRadius(_) | Self::BorderWidth(_) | Self::EffectKeyColor { .. } => 0.002,
            Self::VideoFadeIn(_) | Self::VideoFadeOut(_) => 100.0,
            Self::AudioFadeIn(_) | Self::AudioFadeOut(_) => 50.0,
            Self::AudioMicroFade(_) => 0.5,
            Self::TimeRemapSpeed(_) => 0.01,
            Self::TextFontSize(_) => 0.002,
            Self::TextOutlineWidth(_) => 0.002,
            Self::EffectParam { .. } | Self::EffectColor { .. } => 0.02,
            Self::AudioVolume(_) | Self::TrackGain(_) | Self::AudioMasterGain => 0.1,
            Self::AudioMasterTruePeak => 0.1,
            Self::AudioPan(_) => 0.005,
            Self::DuckingThreshold(_) => 0.2,
            Self::DuckingRatio(_) => 0.05,
            Self::DuckingAttack(_) => 0.5,
            Self::DuckingRelease(_) => 2.0,
            Self::AudioEffectParam { .. } => 0.05,
        }
    }

    #[must_use]
    pub(super) fn clamp_in(&self, project: &Project, value: f32) -> f32 {
        let (min, max) = self.range_in(project);
        let value = if value.is_finite() { value } else { min };
        value.clamp(min, max)
    }

    /// Reads the current value from a project snapshot in display units.
    #[must_use]
    pub(super) fn read(&self, project: &Project) -> Option<f32> {
        match self {
            Self::PositionX(_)
            | Self::PositionY(_)
            | Self::Scale(_)
            | Self::Rotation(_)
            | Self::AnchorX(_)
            | Self::AnchorY(_)
            | Self::Opacity(_)
            | Self::CropLeft(_)
            | Self::CropRight(_)
            | Self::CropTop(_)
            | Self::CropBottom(_)
            | Self::CornerRadius(_)
            | Self::BorderWidth(_)
            | Self::VideoFadeIn(_)
            | Self::VideoFadeOut(_)
            | Self::TimeRemapSpeed(_)
            | Self::TextFontSize(_)
            | Self::TextOutlineWidth(_) => self.read_visual(project),
            Self::EffectParam { .. } | Self::EffectColor { .. } | Self::EffectKeyColor { .. } => {
                self.read_effect(project)
            }
            Self::AudioVolume(_)
            | Self::AudioPan(_)
            | Self::AudioFadeIn(_)
            | Self::AudioFadeOut(_)
            | Self::AudioMicroFade(_)
            | Self::TrackGain(_)
            | Self::AudioMasterGain
            | Self::AudioMasterTruePeak
            | Self::DuckingThreshold(_)
            | Self::DuckingRatio(_)
            | Self::DuckingAttack(_)
            | Self::DuckingRelease(_)
            | Self::AudioEffectParam { .. } => self.read_audio(project),
        }
    }

    fn read_visual(&self, project: &Project) -> Option<f32> {
        match self {
            Self::PositionX(id) | Self::PositionY(id) => {
                let clip = project.find_clip(id)?.2;
                let position = clip.transform.position.sample(0);
                Some(if matches!(self, Self::PositionX(_)) {
                    position.x
                } else {
                    position.y
                })
            }
            Self::Scale(id) => Some(project.find_clip(id)?.2.transform.scale.sample(0) * 100.0),
            Self::Rotation(id) => Some(project.find_clip(id)?.2.transform.rotation.sample(0)),
            Self::AnchorX(id) => Some(project.find_clip(id)?.2.transform.anchor.x),
            Self::AnchorY(id) => Some(project.find_clip(id)?.2.transform.anchor.y),
            Self::Opacity(id) => Some(project.find_clip(id)?.2.transform.opacity.sample(0) * 100.0),
            Self::CropLeft(id) => Some(project.find_clip(id)?.2.crop.left * 100.0),
            Self::CropRight(id) => Some(project.find_clip(id)?.2.crop.right * 100.0),
            Self::CropTop(id) => Some(project.find_clip(id)?.2.crop.top * 100.0),
            Self::CropBottom(id) => Some(project.find_clip(id)?.2.crop.bottom * 100.0),
            Self::CornerRadius(id) => Some(
                project
                    .find_clip(id)?
                    .2
                    .layer_params
                    .corner_radius
                    .sample(0),
            ),
            Self::BorderWidth(id) => {
                Some(project.find_clip(id)?.2.layer_params.border_width.sample(0))
            }
            Self::VideoFadeIn(id) => {
                Some(project.find_clip(id)?.2.video_fade_in_us as f32 / 1000.0)
            }
            Self::VideoFadeOut(id) => {
                Some(project.find_clip(id)?.2.video_fade_out_us as f32 / 1000.0)
            }
            Self::TimeRemapSpeed(id) => match &project.find_clip(id)?.2.time_remap {
                TimeRemap::Constant { speed, .. } => Some((*speed as f32).clamp(0.125, 16.0)),
                TimeRemap::SpeedCurve { .. } | TimeRemap::FreezeFrame { .. } => None,
            },
            Self::TextFontSize(id) => {
                let clip = project.find_clip(id)?.2;
                clip.text().map(|text| text.style.font_size)
            }
            Self::TextOutlineWidth(id) => {
                let clip = project.find_clip(id)?.2;
                clip.text().map(|text| text.style.outline_width)
            }
            _ => None,
        }
    }

    fn read_effect(&self, project: &Project) -> Option<f32> {
        match self {
            Self::EffectParam {
                clip_id,
                effect_id,
                param,
            } => {
                let clip = project.find_clip(clip_id)?.2;
                let effect = clip.effects.iter().find(|effect| &effect.id == effect_id)?;
                effect.kind.param(*param).ok().map(|value| value.sample(0))
            }
            Self::EffectColor {
                clip_id,
                effect_id,
                param,
                channel,
            } => {
                let clip = project.find_clip(clip_id)?.2;
                let effect = clip.effects.iter().find(|effect| &effect.id == effect_id)?;
                effect
                    .kind
                    .color_param(*param)
                    .ok()
                    .and_then(|value| value.sample(0).get(*channel).copied())
            }
            Self::EffectKeyColor {
                clip_id,
                effect_id,
                channel,
            } => {
                let clip = project.find_clip(clip_id)?.2;
                let effect = clip.effects.iter().find(|effect| &effect.id == effect_id)?;
                let EffectKind::ChromaKey { key_color, .. } = &effect.kind else {
                    return None;
                };
                [key_color.r, key_color.g, key_color.b, key_color.a]
                    .get(*channel)
                    .copied()
            }
            _ => None,
        }
    }

    fn read_audio(&self, project: &Project) -> Option<f32> {
        match self {
            Self::AudioVolume(id) => {
                let volume = project.find_clip(id)?.2.audio.volume.sample(0);
                Some(linear_to_db(volume))
            }
            Self::AudioPan(id) => Some(project.find_clip(id)?.2.audio.pan),
            Self::AudioFadeIn(id) => {
                Some(project.find_clip(id)?.2.audio.fade_in_us as f32 / 1000.0)
            }
            Self::AudioFadeOut(id) => {
                Some(project.find_clip(id)?.2.audio.fade_out_us as f32 / 1000.0)
            }
            Self::AudioMicroFade(id) => {
                Some(project.find_clip(id)?.2.audio.micro_fade_us as f32 / 1000.0)
            }
            Self::TrackGain(id) => Some(project.find_track(id)?.1.gain_db),
            Self::AudioMasterGain => Some(project.audio_master.gain_db),
            Self::AudioMasterTruePeak => project.audio_master.true_peak_dbtp,
            Self::DuckingThreshold(id) => {
                Some(project.find_track(id)?.1.ducking.as_ref()?.threshold_db)
            }
            Self::DuckingRatio(id) => Some(project.find_track(id)?.1.ducking.as_ref()?.ratio),
            Self::DuckingAttack(id) => Some(project.find_track(id)?.1.ducking.as_ref()?.attack_ms),
            Self::DuckingRelease(id) => {
                Some(project.find_track(id)?.1.ducking.as_ref()?.release_ms)
            }
            Self::AudioEffectParam {
                target,
                index,
                param,
            } => audio_effect_spec_at(project, target, *index, *param).map(|spec| spec.value),
            _ => None,
        }
    }

    /// Builds the single `SetProperty` command for a committed value.
    #[must_use]
    pub(super) fn command(&self, project: &Project, value: f32) -> Option<EditCommand> {
        let value = self.clamp_in(project, value);
        let change = match self {
            Self::PositionX(_)
            | Self::PositionY(_)
            | Self::Scale(_)
            | Self::Rotation(_)
            | Self::AnchorX(_)
            | Self::AnchorY(_)
            | Self::Opacity(_)
            | Self::CropLeft(_)
            | Self::CropRight(_)
            | Self::CropTop(_)
            | Self::CropBottom(_)
            | Self::CornerRadius(_)
            | Self::BorderWidth(_)
            | Self::VideoFadeIn(_)
            | Self::VideoFadeOut(_)
            | Self::TimeRemapSpeed(_)
            | Self::TextFontSize(_)
            | Self::TextOutlineWidth(_) => self.visual_change(project, value)?,
            Self::EffectParam { .. } | Self::EffectColor { .. } | Self::EffectKeyColor { .. } => {
                self.effect_change(project, value)?
            }
            Self::AudioVolume(_)
            | Self::AudioPan(_)
            | Self::AudioFadeIn(_)
            | Self::AudioFadeOut(_)
            | Self::AudioMicroFade(_)
            | Self::TrackGain(_)
            | Self::AudioMasterGain
            | Self::AudioMasterTruePeak
            | Self::DuckingThreshold(_)
            | Self::DuckingRatio(_)
            | Self::DuckingAttack(_)
            | Self::DuckingRelease(_) => self.audio_change(project, value)?,
            Self::AudioEffectParam { .. } => self.audio_effect_change(project, value)?,
        };
        Some(EditCommand::SetProperty { change })
    }

    fn visual_change(&self, project: &Project, value: f32) -> Option<PropertyChange> {
        match self {
            Self::PositionX(id) | Self::PositionY(id) => {
                let clip = project.find_clip(id)?.2;
                let current = clip.transform.position.sample(0);
                let next = if matches!(self, Self::PositionX(_)) {
                    Vec2::new(value, current.y)
                } else {
                    Vec2::new(current.x, value)
                };
                Some(PropertyChange::TransformPosition {
                    clip_id: id.clone(),
                    value: next,
                })
            }
            Self::Scale(id) => Some(PropertyChange::TransformScale {
                clip_id: id.clone(),
                value: value / 100.0,
            }),
            Self::Rotation(id) => Some(PropertyChange::TransformRotation {
                clip_id: id.clone(),
                value,
            }),
            Self::AnchorX(id) | Self::AnchorY(id) => {
                let clip = project.find_clip(id)?.2;
                let current = clip.transform.anchor;
                let next = if matches!(self, Self::AnchorX(_)) {
                    Vec2::new(value, current.y)
                } else {
                    Vec2::new(current.x, value)
                };
                Some(PropertyChange::TransformAnchor {
                    clip_id: id.clone(),
                    value: next,
                })
            }
            Self::Opacity(id) => Some(PropertyChange::Opacity {
                clip_id: id.clone(),
                value: value / 100.0,
            }),
            Self::CropLeft(id) | Self::CropRight(id) | Self::CropTop(id) | Self::CropBottom(id) => {
                let clip = project.find_clip(id)?.2;
                let crop = crop_with_side(clip.crop, self, value);
                Some(PropertyChange::Crop {
                    clip_id: id.clone(),
                    value: crop,
                })
            }
            Self::CornerRadius(id) => Some(PropertyChange::LayerParam {
                clip_id: id.clone(),
                param: LayerParam::CornerRadius,
                value,
            }),
            Self::BorderWidth(id) => Some(PropertyChange::LayerParam {
                clip_id: id.clone(),
                param: LayerParam::BorderWidth,
                value,
            }),
            Self::VideoFadeIn(id) => Some(PropertyChange::VideoFade {
                clip_id: id.clone(),
                edge: TrimEdge::Start,
                duration_us: (value * 1000.0).round() as i64,
            }),
            Self::VideoFadeOut(id) => Some(PropertyChange::VideoFade {
                clip_id: id.clone(),
                edge: TrimEdge::End,
                duration_us: (value * 1000.0).round() as i64,
            }),
            Self::TimeRemapSpeed(id) => {
                let clip = project.find_clip(id)?.2;
                let TimeRemap::Constant { reverse, .. } = clip.time_remap else {
                    return None;
                };
                Some(PropertyChange::TimeRemap {
                    clip_id: id.clone(),
                    value: TimeRemap::Constant {
                        speed: f64::from(value),
                        reverse,
                    },
                })
            }
            Self::TextFontSize(id) | Self::TextOutlineWidth(id) => {
                let clip = project.find_clip(id)?.2;
                let mut data = clip.text()?.clone();
                if matches!(self, Self::TextFontSize(_)) {
                    data.style.font_size = value;
                } else {
                    data.style.outline_width = value;
                }
                Some(PropertyChange::TextClip {
                    clip_id: id.clone(),
                    value: data,
                })
            }
            _ => None,
        }
    }

    fn effect_change(&self, project: &Project, value: f32) -> Option<PropertyChange> {
        match self {
            Self::EffectParam {
                clip_id,
                effect_id,
                param,
            } => Some(PropertyChange::EffectParam {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: *param,
                value,
            }),
            Self::EffectColor {
                clip_id,
                effect_id,
                param,
                channel,
            } => {
                let clip = project.find_clip(clip_id)?.2;
                let effect = clip.effects.iter().find(|effect| &effect.id == effect_id)?;
                let mut color = effect.kind.color_param(*param).ok()?.sample(0);
                *color.get_mut(*channel)? = value;
                Some(PropertyChange::EffectColorParam {
                    clip_id: clip_id.clone(),
                    effect_id: effect_id.clone(),
                    param: *param,
                    value: color,
                })
            }
            Self::EffectKeyColor {
                clip_id,
                effect_id,
                channel,
            } => {
                let clip = project.find_clip(clip_id)?.2;
                let effect = clip.effects.iter().find(|effect| &effect.id == effect_id)?;
                let EffectKind::ChromaKey { key_color, .. } = &effect.kind else {
                    return None;
                };
                let mut color = *key_color;
                *rgba_channel_mut(&mut color, *channel)? = value;
                Some(PropertyChange::EffectKeyColor {
                    clip_id: clip_id.clone(),
                    effect_id: effect_id.clone(),
                    value: color,
                })
            }
            _ => None,
        }
    }

    fn audio_change(&self, project: &Project, value: f32) -> Option<PropertyChange> {
        match self {
            Self::AudioVolume(id) => Some(PropertyChange::AudioVolume {
                clip_id: id.clone(),
                value: db_to_linear(value),
            }),
            Self::AudioPan(id) => Some(PropertyChange::AudioPan {
                clip_id: id.clone(),
                value,
            }),
            Self::AudioFadeIn(id) | Self::AudioFadeOut(id) => {
                let clip = project.find_clip(id)?.2;
                let (fade_in_us, fade_out_us) = if matches!(self, Self::AudioFadeIn(_)) {
                    ((value * 1000.0).round() as i64, clip.audio.fade_out_us)
                } else {
                    (clip.audio.fade_in_us, (value * 1000.0).round() as i64)
                };
                Some(PropertyChange::AudioFade {
                    clip_id: id.clone(),
                    fade_in_us,
                    fade_out_us,
                })
            }
            Self::AudioMicroFade(id) => Some(PropertyChange::AudioMicroFade {
                clip_id: id.clone(),
                duration_us: micro_fade_us(value),
            }),
            Self::TrackGain(id) => Some(PropertyChange::TrackGain {
                track_id: id.clone(),
                gain_db: value,
            }),
            Self::AudioMasterGain => Some(PropertyChange::AudioMaster {
                value: AudioMaster {
                    gain_db: value,
                    true_peak_dbtp: project.audio_master.true_peak_dbtp,
                },
            }),
            Self::AudioMasterTruePeak => Some(PropertyChange::AudioMaster {
                value: AudioMaster {
                    gain_db: project.audio_master.gain_db,
                    true_peak_dbtp: Some(value),
                },
            }),
            Self::DuckingThreshold(id)
            | Self::DuckingRatio(id)
            | Self::DuckingAttack(id)
            | Self::DuckingRelease(id) => {
                let track_id = self.track_id()?;
                let mut ducking = project.find_track(track_id)?.1.ducking.clone()?;
                match self {
                    Self::DuckingThreshold(_) => ducking.threshold_db = value,
                    Self::DuckingRatio(_) => ducking.ratio = value,
                    Self::DuckingAttack(_) => ducking.attack_ms = value,
                    Self::DuckingRelease(_) => ducking.release_ms = value,
                    _ => return None,
                }
                Some(PropertyChange::TrackDucking {
                    track_id: id.clone(),
                    value: Some(ducking),
                })
            }
            _ => None,
        }
    }

    fn audio_effect_change(&self, project: &Project, value: f32) -> Option<PropertyChange> {
        match self {
            Self::AudioEffectParam {
                target,
                index,
                param,
            } => match target {
                AudioEffectTarget::Clip(clip_id) => {
                    let clip = project.find_clip(clip_id)?.2;
                    let mut effects = clip.audio.effects.clone();
                    let effect = effects.get_mut(*index)?;
                    let spec = audio_effect_params(effect).get(*param).copied()?;
                    set_audio_effect_param(effect, *param, value.clamp(spec.min, spec.max))?;
                    Some(PropertyChange::ClipAudioEffects {
                        clip_id: clip_id.clone(),
                        value: effects,
                    })
                }
                AudioEffectTarget::Track(track_id) => {
                    let track = project.find_track(track_id)?.1;
                    let mut effects = track.audio_effects.clone();
                    let effect = effects.get_mut(*index)?;
                    let spec = audio_effect_params(effect).get(*param).copied()?;
                    set_audio_effect_param(effect, *param, value.clamp(spec.min, spec.max))?;
                    Some(PropertyChange::TrackAudioEffects {
                        track_id: track_id.clone(),
                        value: effects,
                    })
                }
            },
            _ => None,
        }
    }

    /// Applies the transient value directly to a cloned project for live preview.
    pub(super) fn apply_preview(&self, project: &mut Project, value: f32) -> bool {
        let value = self.clamp_in(project, value);
        match self {
            Self::PositionX(_)
            | Self::PositionY(_)
            | Self::Scale(_)
            | Self::Rotation(_)
            | Self::AnchorX(_)
            | Self::AnchorY(_)
            | Self::Opacity(_)
            | Self::CropLeft(_)
            | Self::CropRight(_)
            | Self::CropTop(_)
            | Self::CropBottom(_)
            | Self::CornerRadius(_)
            | Self::BorderWidth(_)
            | Self::VideoFadeIn(_)
            | Self::VideoFadeOut(_)
            | Self::TimeRemapSpeed(_)
            | Self::TextFontSize(_)
            | Self::TextOutlineWidth(_) => self.preview_visual(project, value),
            Self::EffectParam { .. } | Self::EffectColor { .. } | Self::EffectKeyColor { .. } => {
                self.preview_effect(project, value)
            }
            Self::AudioVolume(_)
            | Self::AudioPan(_)
            | Self::AudioFadeIn(_)
            | Self::AudioFadeOut(_)
            | Self::AudioMicroFade(_)
            | Self::TrackGain(_)
            | Self::AudioMasterGain
            | Self::AudioMasterTruePeak
            | Self::DuckingThreshold(_)
            | Self::DuckingRatio(_)
            | Self::DuckingAttack(_)
            | Self::DuckingRelease(_) => self.preview_audio(project, value),
            Self::AudioEffectParam { .. } => self.preview_audio_effect(project, value),
        }
    }

    fn preview_visual(&self, project: &mut Project, value: f32) -> bool {
        match self {
            Self::PositionX(id) | Self::PositionY(id) => update_clip(project, id, |clip| {
                let mut current = clip.transform.position.sample(0);
                if matches!(self, Self::PositionX(_)) {
                    current.x = value;
                } else {
                    current.y = value;
                }
                clip.transform.position = Animated::Static(current);
            }),
            Self::Scale(id) => update_clip(project, id, |clip| {
                clip.transform.scale = Animated::Static(value / 100.0);
            }),
            Self::Rotation(id) => update_clip(project, id, |clip| {
                clip.transform.rotation = Animated::Static(value);
            }),
            Self::AnchorX(id) | Self::AnchorY(id) => update_clip(project, id, |clip| {
                let mut anchor = clip.transform.anchor;
                if matches!(self, Self::AnchorX(_)) {
                    anchor.x = value;
                } else {
                    anchor.y = value;
                }
                clip.transform.anchor = anchor;
            }),
            Self::Opacity(id) => update_clip(project, id, |clip| {
                clip.transform.opacity = Animated::Static(value / 100.0);
            }),
            Self::CropLeft(id) | Self::CropRight(id) | Self::CropTop(id) | Self::CropBottom(id) => {
                update_clip(project, id, |clip| {
                    clip.crop = crop_with_side(clip.crop, self, value);
                })
            }
            Self::CornerRadius(id) => update_clip(project, id, |clip| {
                clip.layer_params.corner_radius = Animated::Static(value);
            }),
            Self::BorderWidth(id) => update_clip(project, id, |clip| {
                clip.layer_params.border_width = Animated::Static(value);
            }),
            Self::VideoFadeIn(id) => update_clip(project, id, |clip| {
                clip.video_fade_in_us = (value * 1000.0).round() as i64;
            }),
            Self::VideoFadeOut(id) => update_clip(project, id, |clip| {
                clip.video_fade_out_us = (value * 1000.0).round() as i64;
            }),
            Self::TimeRemapSpeed(id) => update_clip(project, id, |clip| {
                if let TimeRemap::Constant { speed, .. } = &mut clip.time_remap {
                    *speed = f64::from(value);
                }
            }),
            Self::TextFontSize(id) | Self::TextOutlineWidth(id) => {
                update_clip(project, id, |clip| {
                    if let Some(data) = clip.text_mut() {
                        if matches!(self, Self::TextFontSize(_)) {
                            data.style.font_size = value;
                        } else {
                            data.style.outline_width = value;
                        }
                    }
                })
            }
            _ => false,
        }
    }

    fn preview_effect(&self, project: &mut Project, value: f32) -> bool {
        match self {
            Self::EffectParam {
                clip_id,
                effect_id,
                param,
            } => update_clip(project, clip_id, |clip| {
                if let Some(effect) = clip
                    .effects
                    .iter_mut()
                    .find(|effect| &effect.id == effect_id)
                    && let Ok(slot) = effect.kind.param_mut(*param)
                {
                    *slot = Animated::Static(value);
                }
            }),
            Self::EffectColor {
                clip_id,
                effect_id,
                param,
                channel,
            } => update_clip(project, clip_id, |clip| {
                if let Some(effect) = clip
                    .effects
                    .iter_mut()
                    .find(|effect| &effect.id == effect_id)
                    && let Ok(slot) = effect.kind.color_param_mut(*param)
                {
                    let mut color = slot.sample(0);
                    if let Some(entry) = color.get_mut(*channel) {
                        *entry = value;
                    }
                    *slot = Animated::Static(color);
                }
            }),
            Self::EffectKeyColor {
                clip_id,
                effect_id,
                channel,
            } => update_clip(project, clip_id, |clip| {
                if let Some(effect) = clip
                    .effects
                    .iter_mut()
                    .find(|effect| &effect.id == effect_id)
                    && let EffectKind::ChromaKey { key_color, .. } = &mut effect.kind
                    && let Some(slot) = rgba_channel_mut(key_color, *channel)
                {
                    *slot = value;
                }
            }),
            _ => false,
        }
    }

    fn preview_audio(&self, project: &mut Project, value: f32) -> bool {
        match self {
            Self::AudioVolume(id) => update_clip(project, id, |clip| {
                clip.audio.volume = Animated::Static(db_to_linear(value));
            }),
            Self::AudioPan(id) => update_clip(project, id, |clip| {
                clip.audio.pan = value;
            }),
            Self::AudioFadeIn(id) => update_clip(project, id, |clip| {
                clip.audio.fade_in_us = (value * 1000.0).round() as i64;
            }),
            Self::AudioFadeOut(id) => update_clip(project, id, |clip| {
                clip.audio.fade_out_us = (value * 1000.0).round() as i64;
            }),
            Self::AudioMicroFade(id) => update_clip(project, id, |clip| {
                clip.audio.micro_fade_us = micro_fade_us(value);
            }),
            Self::TrackGain(id) => update_track(project, id, |track| track.gain_db = value),
            Self::AudioMasterGain => {
                project.audio_master.gain_db = value;
                true
            }
            Self::AudioMasterTruePeak => {
                project.audio_master.true_peak_dbtp = Some(value);
                true
            }
            Self::DuckingThreshold(_)
            | Self::DuckingRatio(_)
            | Self::DuckingAttack(_)
            | Self::DuckingRelease(_) => {
                let Some(track_id) = self.track_id().cloned() else {
                    return false;
                };
                update_track(project, &track_id, |track| {
                    let Some(ducking) = track.ducking.as_mut() else {
                        return;
                    };
                    match self {
                        Self::DuckingThreshold(_) => ducking.threshold_db = value,
                        Self::DuckingRatio(_) => ducking.ratio = value,
                        Self::DuckingAttack(_) => ducking.attack_ms = value,
                        Self::DuckingRelease(_) => ducking.release_ms = value,
                        _ => {}
                    }
                })
            }
            _ => false,
        }
    }

    fn preview_audio_effect(&self, project: &mut Project, value: f32) -> bool {
        match self {
            Self::AudioEffectParam {
                target,
                index,
                param,
            } => match target {
                AudioEffectTarget::Clip(id) => update_clip(project, id, |clip| {
                    if let Some(effect) = clip.audio.effects.get_mut(*index)
                        && let Some(spec) = audio_effect_params(effect).get(*param).copied()
                    {
                        let _ =
                            set_audio_effect_param(effect, *param, value.clamp(spec.min, spec.max));
                    }
                }),
                AudioEffectTarget::Track(id) => update_track(project, id, |track| {
                    if let Some(effect) = track.audio_effects.get_mut(*index)
                        && let Some(spec) = audio_effect_params(effect).get(*param).copied()
                    {
                        let _ =
                            set_audio_effect_param(effect, *param, value.clamp(spec.min, spec.max));
                    }
                }),
            },
            _ => false,
        }
    }

    pub(super) fn reset_value_in(&self, project: &Project) -> f32 {
        reset_value_in(self, project)
    }

    #[must_use]
    pub(super) fn modified_in(&self, project: &Project, value: f32) -> bool {
        let tolerance = 0.5 * 10_f32.powi(-(self.decimals() as i32));
        (value - reset_value_in(self, project)).abs() > tolerance.max(1e-5)
    }
}

fn crop_with_side(
    mut crop: kerframe_core::Crop,
    field: &InspectorField,
    value: f32,
) -> kerframe_core::Crop {
    let max_side = 99.9_f32;
    match field {
        InspectorField::CropLeft(_) => {
            let limit = (100.0 - crop.right * 100.0 - 0.1).clamp(0.0, max_side);
            crop.left = value.clamp(0.0, limit) / 100.0;
        }
        InspectorField::CropRight(_) => {
            let limit = (100.0 - crop.left * 100.0 - 0.1).clamp(0.0, max_side);
            crop.right = value.clamp(0.0, limit) / 100.0;
        }
        InspectorField::CropTop(_) => {
            let limit = (100.0 - crop.bottom * 100.0 - 0.1).clamp(0.0, max_side);
            crop.top = value.clamp(0.0, limit) / 100.0;
        }
        InspectorField::CropBottom(_) => {
            let limit = (100.0 - crop.top * 100.0 - 0.1).clamp(0.0, max_side);
            crop.bottom = value.clamp(0.0, limit) / 100.0;
        }
        _ => {}
    }
    crop
}

#[must_use]
fn reset_value_for_field(field: &InspectorField) -> f32 {
    match field {
        InspectorField::Scale(_) | InspectorField::Opacity(_) => 100.0,
        InspectorField::AnchorX(_) | InspectorField::AnchorY(_) => 0.5,
        InspectorField::AudioVolume(_)
        | InspectorField::AudioPan(_)
        | InspectorField::TrackGain(_)
        | InspectorField::AudioMasterGain => 0.0,
        InspectorField::AudioMicroFade(_) => 5.0,
        InspectorField::TimeRemapSpeed(_) => 1.0,
        InspectorField::TextFontSize(_) => 0.06,
        InspectorField::AudioMasterTruePeak => -1.0,
        InspectorField::DuckingThreshold(_) => -20.0,
        InspectorField::DuckingRatio(_) => 4.0,
        InspectorField::DuckingAttack(_) => 10.0,
        InspectorField::DuckingRelease(_) => 200.0,
        InspectorField::EffectColor {
            param: EffectParam::Gamma | EffectParam::Gain,
            ..
        } => 1.0,
        InspectorField::EffectKeyColor { channel, .. } => {
            if matches!(*channel, 1 | 3) {
                1.0
            } else {
                0.0
            }
        }
        InspectorField::EffectParam { param, .. } => match param {
            EffectParam::Radius => 3.0,
            EffectParam::OffsetX | EffectParam::OffsetY => 4.0,
            EffectParam::Blur => 8.0,
            EffectParam::Opacity => 0.5,
            EffectParam::Contrast | EffectParam::Saturation => 1.0,
            EffectParam::Similarity | EffectParam::Smoothness => 0.1,
            EffectParam::Spill => 0.5,
            _ => 0.0,
        },
        InspectorField::AudioEffectParam { param, .. } => {
            // Parameter defaults depend on the bound effect; the view passes a
            // project-aware override through `reset_value_in`.
            let _ = param;
            0.0
        }
        _ => 0.0,
    }
}

/// Project-aware reset value (needed for audio effect parameter defaults).
#[must_use]
fn reset_value_in(field: &InspectorField, project: &Project) -> f32 {
    if let InspectorField::AudioEffectParam {
        target,
        index,
        param,
    } = field
    {
        return audio_effect_spec_at(project, target, *index, *param)
            .map_or(0.0, |spec| spec.default);
    }
    reset_value_for_field(field)
}

fn audio_effect_spec_at(
    project: &Project,
    target: &AudioEffectTarget,
    index: usize,
    param: usize,
) -> Option<AudioEffectParamSpec> {
    let effect = match target {
        AudioEffectTarget::Clip(id) => project.find_clip(id)?.2.audio.effects.get(index)?,
        AudioEffectTarget::Track(id) => project.find_track(id)?.1.audio_effects.get(index)?,
    };
    audio_effect_params(effect).get(param).copied()
}

pub(super) fn audio_effect_params(effect: &AudioEffect) -> Vec<AudioEffectParamSpec> {
    let spec = |label, value, min, max, default| AudioEffectParamSpec {
        label,
        value,
        min,
        max,
        default,
    };
    match effect {
        AudioEffect::Eq3Band {
            low_db,
            mid_db,
            high_db,
        } => vec![
            spec("Low", *low_db, -24.0, 24.0, 0.0),
            spec("Mid", *mid_db, -24.0, 24.0, 0.0),
            spec("High", *high_db, -24.0, 24.0, 0.0),
        ],
        AudioEffect::Compressor {
            threshold_db,
            ratio,
            attack_ms,
            release_ms,
        } => vec![
            spec("Threshold", *threshold_db, -100.0, 0.0, -18.0),
            spec("Ratio", *ratio, 1.0, 40.0, 4.0),
            spec("Attack", *attack_ms, 0.1, 2000.0, 10.0),
            spec("Release", *release_ms, 0.1, 5000.0, 100.0),
        ],
        AudioEffect::NoiseGate {
            threshold_db,
            reduction_db,
            attack_ms,
            release_ms,
        } => vec![
            spec("Threshold", *threshold_db, -100.0, 0.0, -40.0),
            spec("Reduction", *reduction_db, 0.0, 100.0, 20.0),
            spec("Attack", *attack_ms, 0.1, 2000.0, 5.0),
            spec("Release", *release_ms, 0.1, 5000.0, 100.0),
        ],
        AudioEffect::PeakLimiter {
            ceiling_dbfs,
            release_ms,
            ..
        } => vec![
            spec("Ceiling", *ceiling_dbfs, -40.0, 0.0, -1.0),
            spec("Release", *release_ms, 0.1, 2000.0, 50.0),
        ],
    }
}
