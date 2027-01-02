//! Canvas, track and timeline containers.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::audio_dsp::{AudioEffect, Ducking};
use crate::error::CoreError;
use crate::ids::{MarkerId, TrackId};
use crate::time::{Rational, TimeUs};

use super::clip::Clip;
use super::transition::Transition;

/// Output/working color space of the canvas.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum ColorSpace {
    #[default]
    Bt709,
}

/// Logical canvas and audio parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CanvasSettings {
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    #[serde(default)]
    pub color_space: ColorSpace,
}

fn default_sample_rate() -> u32 {
    48_000
}

impl Default for CanvasSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: Rational::new(30, 1),
            sample_rate: 48_000,
            color_space: ColorSpace::Bt709,
        }
    }
}

impl CanvasSettings {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.width == 0 || self.height == 0 {
            return Err(CoreError::validation(
                "canvas width and height must be positive",
            ));
        }
        if !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return Err(CoreError::validation(format!(
                "canvas dimensions must be even, got {}x{}",
                self.width, self.height
            )));
        }
        if !self.fps.is_valid() {
            return Err(CoreError::validation(
                "canvas fps must be a positive rational with den > 0",
            ));
        }
        if self.sample_rate == 0 {
            return Err(CoreError::validation("canvas sample_rate must be positive"));
        }
        Ok(())
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    #[default]
    Video,
    Audio,
    OverlayText,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum RippleScope {
    TrackOnly,
    #[default]
    AllUnlockedTracks,
    LinkedTracks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackColor {
    Blue,
    Teal,
    Green,
    Yellow,
    Orange,
    Purple,
    Red,
    Gray,
}

/// Marker colors share the NLE palette with track color labels.
pub type MarkerColor = TrackColor;

/// Timeline marker bound to an absolute timeline time. Markers never affect rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Marker {
    pub id: MarkerId,
    pub time_us: TimeUs,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<MarkerColor>,
}

impl Marker {
    #[must_use]
    pub fn new(id: MarkerId, time_us: TimeUs, name: impl Into<String>) -> Self {
        Self {
            id,
            time_us,
            name: name.into(),
            color: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Track {
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default)]
    pub color: Option<TrackColor>,
    pub id: TrackId,
    pub kind: TrackKind,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub clips: Vec<Arc<Clip>>,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub solo: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_effects: Vec<AudioEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ducking: Option<Ducking>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<Transition>,
}

impl Track {
    #[must_use]
    pub fn first_clip_ending_after(&self, time_us: i64) -> usize {
        self.clips
            .partition_point(|clip| clip.timeline_end() <= time_us)
    }

    #[must_use]
    pub fn first_clip_starting_at_or_after(&self, time_us: i64) -> usize {
        self.clips
            .partition_point(|clip| clip.timeline_start < time_us)
    }

    pub fn new(id: TrackId, kind: TrackKind, name: impl Into<String>) -> Self {
        Self {
            id,
            kind,
            name: name.into(),
            clips: Vec::new(),
            mute: false,
            solo: false,
            locked: false,
            gain_db: 0.,
            color: None,
            hidden: false,
            audio_effects: Vec::new(),
            ducking: None,
            transitions: Vec::new(),
        }
    }

    /// Appends `clip` wrapped in an `Arc` to the end of `clips`.
    pub fn push_clip(&mut self, clip: Clip) {
        self.clips.push(Arc::new(clip));
    }

    /// Returns a unique mutable reference to `clips[index]` via copy-on-write (`Arc::make_mut`).
    pub fn clip_mut(&mut self, index: usize) -> Option<&mut Clip> {
        self.clips.get_mut(index).map(Arc::make_mut)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Timeline {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_area: Option<(TimeUs, TimeUs)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    #[serde(default)]
    pub tracks: Vec<Arc<Track>>,
}

impl Timeline {
    pub(crate) fn duration_us(&self) -> TimeUs {
        self.tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(|clip| clip.timeline_end())
            .max()
            .unwrap_or(0)
    }
}
