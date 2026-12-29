//! Serializable DSP controls and validation for the audio sidechain graph.

use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::ids::TrackId;

pub const MAX_AUDIO_EFFECTS: usize = 16;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AudioTimeStretch {
    #[default]
    Varispeed,
    PitchPreserved,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AudioEffect {
    Eq3Band {
        low_db: f32,
        mid_db: f32,
        high_db: f32,
    },
    Compressor {
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
    },
    NoiseGate {
        threshold_db: f32,
        reduction_db: f32,
        attack_ms: f32,
        release_ms: f32,
    },
    PeakLimiter {
        ceiling_dbfs: f32,
        release_ms: f32,
        #[serde(default)]
        lookahead_ms: u16,
    },
}

impl AudioEffect {
    #[must_use]
    pub const fn lookahead_ms(self) -> u16 {
        match self {
            Self::PeakLimiter { lookahead_ms, .. } => lookahead_ms,
            _ => 0,
        }
    }

    pub fn validate(self) -> Result<(), CoreError> {
        match self {
            Self::Eq3Band {
                low_db,
                mid_db,
                high_db,
            } => {
                for v in [low_db, mid_db, high_db] {
                    check(v, -24.0, 24.0, "EQ gain")?;
                }
            }
            Self::Compressor {
                threshold_db,
                ratio,
                attack_ms,
                release_ms,
            } => {
                dynamics(threshold_db, ratio, attack_ms, release_ms)?;
            }
            Self::NoiseGate {
                threshold_db,
                reduction_db,
                attack_ms,
                release_ms,
            } => {
                dynamics(threshold_db, 1.0, attack_ms, release_ms)?;
                check(reduction_db, 0.0, 100.0, "gate reduction")?;
            }
            Self::PeakLimiter {
                ceiling_dbfs,
                release_ms,
                lookahead_ms,
            } => {
                check(ceiling_dbfs, -40.0, 0.0, "limiter ceiling")?;
                check(release_ms, 0.1, 2000.0, "limiter release")?;
                if lookahead_ms > 25 {
                    return Err(CoreError::validation("lookahead exceeds 25 ms"));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Ducking {
    pub source_track_id: TrackId,
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AudioMaster {
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default)]
    pub true_peak_dbtp: Option<f32>,
}

impl AudioMaster {
    pub fn validate(self) -> Result<(), CoreError> {
        check(self.gain_db, -96.0, 24.0, "master gain")?;
        if let Some(ceiling) = self.true_peak_dbtp {
            check(ceiling, -40.0, 0.0, "true-peak ceiling")?;
        }
        Ok(())
    }
}

pub(crate) fn dynamics(
    threshold_db: f32,
    ratio: f32,
    attack_ms: f32,
    release_ms: f32,
) -> Result<(), CoreError> {
    check(threshold_db, -100.0, 0.0, "threshold")?;
    check(ratio, 1.0, 40.0, "ratio")?;
    check(attack_ms, 0.1, 2000.0, "attack")?;
    check(release_ms, 0.1, 5000.0, "release")
}

fn check(value: f32, min: f32, max: f32, label: &str) -> Result<(), CoreError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(CoreError::validation(format!(
            "{label} must be finite within [{min}; {max}]"
        )))
    }
}
