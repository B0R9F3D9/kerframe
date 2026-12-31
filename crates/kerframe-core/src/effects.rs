//! Typed post-processing effects (`Effect`, `EffectKind`, `EffectParam`) attached to clips.
//!
//! Effect parameters are scalar or RGB `Animated<T>` values so they support keyframes; effect
//! kinds validate their own parameter ranges and expose typed getter/setter access for
//! `SetProperty` and `AddKeyframe`/`RemoveKeyframe`.
use serde::{Deserialize, Serialize};

use crate::animation::{Animated, Keyframe};
use crate::error::CoreError;
use crate::geometry::{Mask, Rgba, finite_in_range};
use crate::ids::{AssetId, EffectId};
use crate::time::TimeUs;

/// Parameters that can be changed on an existing effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EffectParam {
    Amount,
    Midpoint,
    Feather,
    Radius,
    OffsetX,
    OffsetY,
    Blur,
    Opacity,
    Exposure,
    Contrast,
    Saturation,
    Temperature,
    Tint,
    Lift,
    Gamma,
    Gain,
    Similarity,
    Smoothness,
    Spill,
}

/// Typed post-processing effect attached to a clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EffectKind {
    Vignette {
        #[serde(default = "static_half")]
        amount: Animated<f32>,
        #[serde(default = "static_half")]
        midpoint: Animated<f32>,
        #[serde(default = "static_half")]
        feather: Animated<f32>,
    },
    DualKawaseBlur {
        #[serde(default = "static_three")]
        radius: Animated<f32>,
    },
    DropShadow {
        #[serde(default = "static_four")]
        offset_x: Animated<f32>,
        #[serde(default = "static_four")]
        offset_y: Animated<f32>,
        #[serde(default = "static_eight")]
        blur: Animated<f32>,
        #[serde(default = "static_half")]
        opacity: Animated<f32>,
    },
    ColorGrade {
        #[serde(default = "static_zero")]
        exposure: Animated<f32>,
        #[serde(default = "static_one")]
        contrast: Animated<f32>,
        #[serde(default = "static_one")]
        saturation: Animated<f32>,
        #[serde(default = "static_zero")]
        temperature: Animated<f32>,
        #[serde(default = "static_zero")]
        tint: Animated<f32>,
        #[serde(
            default = "static_color_zero",
            deserialize_with = "deserialize_color_animated"
        )]
        lift: Animated<[f32; 3]>,
        #[serde(
            default = "static_color_one",
            deserialize_with = "deserialize_color_animated"
        )]
        gamma: Animated<[f32; 3]>,
        #[serde(
            default = "static_color_one",
            deserialize_with = "deserialize_color_animated"
        )]
        gain: Animated<[f32; 3]>,
        #[serde(default)]
        lut_asset_id: Option<AssetId>,
    },
    ChromaKey {
        #[serde(default = "default_key_color")]
        key_color: Rgba,
        #[serde(default = "static_one_tenth")]
        similarity: Animated<f32>,
        #[serde(default = "static_one_tenth")]
        smoothness: Animated<f32>,
        #[serde(default = "static_half")]
        spill: Animated<f32>,
    },
}

fn static_zero() -> Animated<f32> {
    Animated::Static(0.0)
}
fn static_one() -> Animated<f32> {
    Animated::Static(1.0)
}
fn static_color_zero() -> Animated<[f32; 3]> {
    Animated::Static([0.0; 3])
}

fn deserialize_color_animated<'de, D>(deserializer: D) -> Result<Animated<[f32; 3]>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Repr {
        Color(Animated<[f32; 3]>),
        Scalar(Animated<f32>),
    }
    match Repr::deserialize(deserializer)? {
        Repr::Color(value) => Ok(value),
        Repr::Scalar(Animated::Static(value)) => Ok(Animated::Static([value; 3])),
        Repr::Scalar(Animated::Keyframed(keyframes)) => Ok(Animated::Keyframed(
            keyframes
                .into_iter()
                .map(|keyframe| {
                    Keyframe::new(
                        keyframe.time_us,
                        [keyframe.value; 3],
                        keyframe.interpolation,
                    )
                })
                .collect(),
        )),
    }
}
fn static_color_one() -> Animated<[f32; 3]> {
    Animated::Static([1.0; 3])
}
fn static_three() -> Animated<f32> {
    Animated::Static(3.0)
}
fn static_four() -> Animated<f32> {
    Animated::Static(4.0)
}
fn static_eight() -> Animated<f32> {
    Animated::Static(8.0)
}
fn static_half() -> Animated<f32> {
    Animated::Static(0.5)
}
fn static_one_tenth() -> Animated<f32> {
    Animated::Static(0.1)
}
fn default_key_color() -> Rgba {
    Rgba::new(0.0, 1.0, 0.0, 1.0)
}

impl EffectKind {
    /// Creates a `ColorGrade` effect with neutral default parameters.
    #[must_use]
    pub fn color_grade() -> Self {
        Self::ColorGrade {
            exposure: static_zero(),
            contrast: static_one(),
            saturation: static_one(),
            temperature: static_zero(),
            tint: static_zero(),
            lift: static_color_zero(),
            gamma: static_color_one(),
            gain: static_color_one(),
            lut_asset_id: None,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Vignette { .. } => "vignette",
            Self::DualKawaseBlur { .. } => "dual_kawase_blur",
            Self::DropShadow { .. } => "drop_shadow",
            Self::ColorGrade { .. } => "color_grade",
            Self::ChromaKey { .. } => "chroma_key",
        }
    }

    pub fn supports_param(&self, param: EffectParam) -> bool {
        matches!(
            (self, param),
            (
                Self::Vignette { .. },
                EffectParam::Amount | EffectParam::Midpoint | EffectParam::Feather
            ) | (Self::DualKawaseBlur { .. }, EffectParam::Radius)
                | (
                    Self::DropShadow { .. },
                    EffectParam::OffsetX
                        | EffectParam::OffsetY
                        | EffectParam::Blur
                        | EffectParam::Opacity
                )
                | (
                    Self::ColorGrade { .. },
                    EffectParam::Exposure
                        | EffectParam::Contrast
                        | EffectParam::Saturation
                        | EffectParam::Temperature
                        | EffectParam::Tint
                        | EffectParam::Lift
                        | EffectParam::Gamma
                        | EffectParam::Gain
                )
                | (
                    Self::ChromaKey { .. },
                    EffectParam::Similarity | EffectParam::Smoothness | EffectParam::Spill
                )
        )
    }

    pub fn param(&self, param: EffectParam) -> Result<&Animated<f32>, CoreError> {
        let type_name = self.type_name();
        match (self, param) {
            (Self::Vignette { amount, .. }, EffectParam::Amount) => Ok(amount),
            (Self::Vignette { midpoint, .. }, EffectParam::Midpoint) => Ok(midpoint),
            (Self::Vignette { feather, .. }, EffectParam::Feather) => Ok(feather),
            (Self::DualKawaseBlur { radius }, EffectParam::Radius) => Ok(radius),
            (Self::DropShadow { offset_x, .. }, EffectParam::OffsetX) => Ok(offset_x),
            (Self::DropShadow { offset_y, .. }, EffectParam::OffsetY) => Ok(offset_y),
            (Self::DropShadow { blur, .. }, EffectParam::Blur) => Ok(blur),
            (Self::DropShadow { opacity, .. }, EffectParam::Opacity) => Ok(opacity),
            (Self::ColorGrade { exposure, .. }, EffectParam::Exposure) => Ok(exposure),
            (Self::ColorGrade { contrast, .. }, EffectParam::Contrast) => Ok(contrast),
            (Self::ColorGrade { saturation, .. }, EffectParam::Saturation) => Ok(saturation),
            (Self::ColorGrade { temperature, .. }, EffectParam::Temperature) => Ok(temperature),
            (Self::ColorGrade { tint, .. }, EffectParam::Tint) => Ok(tint),
            (
                Self::ColorGrade { .. },
                EffectParam::Lift | EffectParam::Gamma | EffectParam::Gain,
            ) => Err(CoreError::validation(format!(
                "effect {type_name} parameter {param:?} is a color triple, not a scalar"
            ))),
            (Self::ChromaKey { similarity, .. }, EffectParam::Similarity) => Ok(similarity),
            (Self::ChromaKey { smoothness, .. }, EffectParam::Smoothness) => Ok(smoothness),
            (Self::ChromaKey { spill, .. }, EffectParam::Spill) => Ok(spill),
            _ => Err(CoreError::validation(format!(
                "effect {type_name} does not support parameter {param:?}"
            ))),
        }
    }

    pub fn param_mut(&mut self, param: EffectParam) -> Result<&mut Animated<f32>, CoreError> {
        let type_name = self.type_name();
        match (self, param) {
            (Self::Vignette { amount, .. }, EffectParam::Amount) => Ok(amount),
            (Self::Vignette { midpoint, .. }, EffectParam::Midpoint) => Ok(midpoint),
            (Self::Vignette { feather, .. }, EffectParam::Feather) => Ok(feather),
            (Self::DualKawaseBlur { radius }, EffectParam::Radius) => Ok(radius),
            (Self::DropShadow { offset_x, .. }, EffectParam::OffsetX) => Ok(offset_x),
            (Self::DropShadow { offset_y, .. }, EffectParam::OffsetY) => Ok(offset_y),
            (Self::DropShadow { blur, .. }, EffectParam::Blur) => Ok(blur),
            (Self::DropShadow { opacity, .. }, EffectParam::Opacity) => Ok(opacity),
            (Self::ColorGrade { exposure, .. }, EffectParam::Exposure) => Ok(exposure),
            (Self::ColorGrade { contrast, .. }, EffectParam::Contrast) => Ok(contrast),
            (Self::ColorGrade { saturation, .. }, EffectParam::Saturation) => Ok(saturation),
            (Self::ColorGrade { temperature, .. }, EffectParam::Temperature) => Ok(temperature),
            (Self::ColorGrade { tint, .. }, EffectParam::Tint) => Ok(tint),
            (
                Self::ColorGrade { .. },
                EffectParam::Lift | EffectParam::Gamma | EffectParam::Gain,
            ) => Err(CoreError::validation(format!(
                "effect {type_name} parameter {param:?} is a color triple, not a scalar"
            ))),
            (Self::ChromaKey { similarity, .. }, EffectParam::Similarity) => Ok(similarity),
            (Self::ChromaKey { smoothness, .. }, EffectParam::Smoothness) => Ok(smoothness),
            (Self::ChromaKey { spill, .. }, EffectParam::Spill) => Ok(spill),
            _ => Err(CoreError::validation(format!(
                "effect {type_name} does not support parameter {param:?}"
            ))),
        }
    }

    /// Returns the RGB color triple parameter (`lift`, `gamma` or `gain`).
    pub fn color_param(&self, param: EffectParam) -> Result<&Animated<[f32; 3]>, CoreError> {
        let type_name = self.type_name();
        match (self, param) {
            (Self::ColorGrade { lift, .. }, EffectParam::Lift) => Ok(lift),
            (Self::ColorGrade { gamma, .. }, EffectParam::Gamma) => Ok(gamma),
            (Self::ColorGrade { gain, .. }, EffectParam::Gain) => Ok(gain),
            _ => Err(CoreError::validation(format!(
                "effect {type_name} parameter {param:?} is not a color triple parameter"
            ))),
        }
    }

    /// Returns the mutable RGB color triple parameter (`lift`, `gamma` or `gain`).
    pub fn color_param_mut(
        &mut self,
        param: EffectParam,
    ) -> Result<&mut Animated<[f32; 3]>, CoreError> {
        let type_name = self.type_name();
        match (self, param) {
            (Self::ColorGrade { lift, .. }, EffectParam::Lift) => Ok(lift),
            (Self::ColorGrade { gamma, .. }, EffectParam::Gamma) => Ok(gamma),
            (Self::ColorGrade { gain, .. }, EffectParam::Gain) => Ok(gain),
            _ => Err(CoreError::validation(format!(
                "effect {type_name} parameter {param:?} is not a color triple parameter"
            ))),
        }
    }

    /// Applies a transformation to every animated numeric parameter of the effect.
    pub(crate) fn map_f32_params(&mut self, transform: &mut impl FnMut(&mut Animated<f32>)) {
        match self {
            Self::Vignette {
                amount,
                midpoint,
                feather,
            } => {
                for value in [amount, midpoint, feather] {
                    transform(value);
                }
            }
            Self::DualKawaseBlur { radius } => transform(radius),
            Self::DropShadow {
                offset_x,
                offset_y,
                blur,
                opacity,
            } => {
                transform(offset_x);
                transform(offset_y);
                transform(blur);
                transform(opacity);
            }
            Self::ColorGrade {
                exposure,
                contrast,
                saturation,
                temperature,
                tint,
                ..
            } => {
                transform(exposure);
                transform(contrast);
                transform(saturation);
                transform(temperature);
                transform(tint);
            }
            Self::ChromaKey {
                similarity,
                smoothness,
                spill,
                ..
            } => {
                transform(similarity);
                transform(smoothness);
                transform(spill);
            }
        }
    }

    /// Applies a transformation to every animated RGB color parameter of the effect.
    pub(crate) fn map_color_params(&mut self, transform: &mut impl FnMut(&mut Animated<[f32; 3]>)) {
        if let Self::ColorGrade {
            lift, gamma, gain, ..
        } = self
        {
            transform(lift);
            transform(gamma);
            transform(gain);
        }
    }

    /// Clamps all animated parameter values into their validated ranges (used after trim/split
    /// inserts interpolated boundary keys that may overshoot on easing curves).
    pub(crate) fn clamp_animated_params(&mut self) {
        fn clamp(animated: &mut Animated<f32>, min: f32, max: f32) {
            match animated {
                Animated::Static(value) => *value = value.clamp(min, max),
                Animated::Keyframed(keyframes) => {
                    for keyframe in keyframes {
                        keyframe.value = keyframe.value.clamp(min, max);
                    }
                }
            }
        }
        fn clamp_color(animated: &mut Animated<[f32; 3]>, min: f32, max: f32) {
            let clamp_value = |value: &mut [f32; 3]| {
                for channel in value {
                    *channel = channel.clamp(min, max);
                }
            };
            match animated {
                Animated::Static(value) => clamp_value(value),
                Animated::Keyframed(keyframes) => {
                    for keyframe in keyframes {
                        clamp_value(&mut keyframe.value);
                    }
                }
            }
        }
        match self {
            Self::Vignette {
                amount,
                midpoint,
                feather,
            } => {
                clamp(amount, 0., 1.);
                clamp(midpoint, 0., 2.);
                clamp(feather, 0., 2.);
            }
            Self::DualKawaseBlur { radius } => clamp(radius, 0.0, 256.0),
            Self::DropShadow {
                offset_x,
                offset_y,
                blur,
                opacity,
            } => {
                clamp(offset_x, -1024.0, 1024.0);
                clamp(offset_y, -1024.0, 1024.0);
                clamp(blur, 0.0, 256.0);
                clamp(opacity, 0.0, 1.0);
            }
            Self::ColorGrade {
                exposure,
                contrast,
                saturation,
                temperature,
                tint,
                lift,
                gamma,
                gain,
                ..
            } => {
                clamp(exposure, -10.0, 10.0);
                clamp(contrast, 0.0, 4.0);
                clamp(saturation, 0.0, 4.0);
                clamp(temperature, -1.0, 1.0);
                clamp(tint, -1.0, 1.0);
                clamp_color(lift, -1.0, 1.0);
                clamp_color(gamma, 0.1, 4.0);
                clamp_color(gain, 0.0, 4.0);
            }
            Self::ChromaKey {
                similarity,
                smoothness,
                spill,
                ..
            } => {
                clamp(similarity, 0.0, 1.0);
                clamp(smoothness, 0.0, 1.0);
                clamp(spill, 0.0, 1.0);
            }
        }
    }

    pub fn validate(&self, duration_us: TimeUs) -> Result<(), CoreError> {
        let scalar = |param: &Animated<f32>, low, high, name| {
            param.validate_with(duration_us, |value| {
                finite_in_range(*value, low, high, name)
            })
        };

        match self {
            Self::Vignette {
                amount,
                midpoint,
                feather,
            } => {
                scalar(amount, 0., 1., "amount")?;
                scalar(midpoint, 0., 2., "midpoint")?;
                scalar(feather, 0., 2., "feather")?;
            }
            Self::DualKawaseBlur { radius } => {
                scalar(radius, 0.0, 256.0, "radius")?;
            }
            Self::DropShadow {
                offset_x,
                offset_y,
                blur,
                opacity,
            } => {
                scalar(offset_x, -1024.0, 1024.0, "offset_x")?;
                scalar(offset_y, -1024.0, 1024.0, "offset_y")?;
                scalar(blur, 0.0, 256.0, "blur")?;
                scalar(opacity, 0.0, 1.0, "opacity")?;
            }
            Self::ColorGrade {
                exposure,
                contrast,
                saturation,
                temperature,
                tint,
                lift,
                gamma,
                gain,
                lut_asset_id,
            } => {
                if let Some(asset_id) = lut_asset_id
                    && asset_id.as_str().trim().is_empty()
                {
                    return Err(CoreError::validation(
                        "color_grade lut_asset_id must not be empty",
                    ));
                }
                scalar(exposure, -10.0, 10.0, "exposure")?;
                scalar(contrast, 0.0, 4.0, "contrast")?;
                scalar(saturation, 0.0, 4.0, "saturation")?;
                scalar(temperature, -1.0, 1.0, "temperature")?;
                scalar(tint, -1.0, 1.0, "tint")?;
                let validate_color =
                    |animated: &Animated<[f32; 3]>, min: f32, max: f32, name: &str| {
                        animated.validate_with(duration_us, |value| {
                            if value
                                .iter()
                                .all(|channel| channel.is_finite() && (min..=max).contains(channel))
                            {
                                Ok(())
                            } else {
                                Err(CoreError::validation(format!(
                                    "{name} channels must be finite and within [{min}; {max}]"
                                )))
                            }
                        })
                    };
                validate_color(lift, -1.0, 1.0, "lift")?;
                validate_color(gamma, 0.1, 4.0, "gamma")?;
                validate_color(gain, 0.0, 4.0, "gain")?;
            }
            Self::ChromaKey {
                key_color,
                similarity,
                smoothness,
                spill,
            } => {
                if !key_color.is_valid() {
                    return Err(CoreError::validation(
                        "chroma key color channels must be within [0.0; 1.0]",
                    ));
                }
                scalar(similarity, 0.0, 1.0, "similarity")?;
                scalar(smoothness, 0.0, 1.0, "smoothness")?;
                scalar(spill, 0.0, 1.0, "spill")?;
            }
        }
        Ok(())
    }
}

/// An effect instance on a clip. The list order determines render pass order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Effect {
    pub id: EffectId,
    pub kind: EffectKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<Mask>,
}

fn default_true() -> bool {
    true
}

impl Effect {
    /// Returns a copy adapted to `new_duration_us` using the same trim-end rules as
    /// `TrimClip`: keyframes after the cut are dropped, an interpolated boundary key is added
    /// when the cut falls inside a segment, values are clamped and effect masks are trimmed.
    #[must_use]
    pub fn trimmed_to_duration(&self, new_duration_us: TimeUs) -> Self {
        use crate::animation::trim_animated_end_with;
        let mut effect = self.clone();
        effect.kind.map_f32_params(&mut |animated| {
            *animated = trim_animated_end_with(animated, new_duration_us, |value| value);
        });
        effect.kind.map_color_params(&mut |animated| {
            *animated = trim_animated_end_with(animated, new_duration_us, |value| value);
        });
        effect.kind.clamp_animated_params();
        if let Some(mask) = &mut effect.mask {
            mask.trim_animations_end(new_duration_us);
        }
        effect
    }

    pub fn new(id: EffectId, kind: EffectKind) -> Self {
        Self {
            id,
            kind,
            enabled: true,
            mask: None,
        }
    }

    pub fn validate(&self, duration_us: TimeUs) -> Result<(), CoreError> {
        if self.id.as_str().is_empty() {
            return Err(CoreError::validation("effect id must not be empty"));
        }
        self.kind.validate(duration_us)?;
        if let Some(mask) = &self.mask {
            mask.validate(duration_us)?;
        }
        Ok(())
    }
}
