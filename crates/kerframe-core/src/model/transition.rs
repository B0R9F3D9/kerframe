//! Video transition descriptors and validation helpers.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::ids::{ClipId, TransitionId};
use crate::time::TimeUs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    CrossDissolve,
    DipToBlack,
    Slide,
    Wipe,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum TransitionAlignment {
    #[default]
    Center,
    StartAtCut,
    EndAtCut,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum SlideDirection {
    #[default]
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TransitionParams {
    #[default]
    CrossDissolve,
    DipToBlack {
        #[serde(default)]
        dip_color: [f32; 3],
    },
    Slide {
        #[serde(default)]
        direction: SlideDirection,
    },
    Wipe {
        #[serde(default)]
        angle_deg: f32,
        #[serde(default)]
        feather: f32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Transition {
    pub id: TransitionId,
    pub left_clip_id: ClipId,
    pub right_clip_id: ClipId,
    pub kind: TransitionKind,
    pub duration_us: TimeUs,
    #[serde(default)]
    pub alignment: TransitionAlignment,
    #[serde(default)]
    pub params: TransitionParams,
}

impl Transition {
    /// Timeline overlap on the right side of the left clip.
    #[must_use]
    pub fn overlap_after_end(&self) -> TimeUs {
        match self.alignment {
            TransitionAlignment::Center => self.duration_us / 2,
            TransitionAlignment::StartAtCut => self.duration_us,
            TransitionAlignment::EndAtCut => 0,
        }
    }

    /// Timeline overlap on the left side of the right clip.
    #[must_use]
    pub fn overlap_before_start(&self) -> TimeUs {
        self.duration_us.saturating_sub(self.overlap_after_end())
    }

    pub(super) fn validate_params(&self) -> Result<(), CoreError> {
        if self.kind_matches_params() {
            match &self.params {
                TransitionParams::CrossDissolve | TransitionParams::Slide { .. } => Ok(()),
                TransitionParams::DipToBlack { dip_color } => {
                    if dip_color
                        .iter()
                        .all(|channel| channel.is_finite() && (0.0..=1.0).contains(channel))
                    {
                        Ok(())
                    } else {
                        Err(CoreError::validation(
                            "dip_color channels must be finite and within [0.0; 1.0]",
                        ))
                    }
                }
                TransitionParams::Wipe { angle_deg, feather } => {
                    if angle_deg.is_finite()
                        && (0.0..360.0).contains(angle_deg)
                        && feather.is_finite()
                        && (0.0..=1.0).contains(feather)
                    {
                        Ok(())
                    } else {
                        Err(CoreError::validation(
                            "wipe requires angle_deg in [0; 360) and feather in [0; 1]",
                        ))
                    }
                }
            }
        } else {
            Err(CoreError::validation(
                "transition kind and params variant must match",
            ))
        }
    }

    fn kind_matches_params(&self) -> bool {
        matches!(
            (&self.kind, &self.params),
            (
                TransitionKind::CrossDissolve,
                TransitionParams::CrossDissolve
            ) | (
                TransitionKind::DipToBlack,
                TransitionParams::DipToBlack { .. }
            ) | (TransitionKind::Slide, TransitionParams::Slide { .. })
                | (TransitionKind::Wipe, TransitionParams::Wipe { .. })
        )
    }
}
