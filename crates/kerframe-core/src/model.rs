//! Project data model and validation: `Project`, `ProjectMetadata`, `CanvasSettings`, `Asset`,
//! `AssetMetadata`, `Timeline`, `Track`, `Clip`, text/audio clip data and color metadata.
//!
//! Validation enforces even positive canvas dimensions, clip/source bounds, tagged
//! `ClipContent`/track compatibility, time-remap ranges, compound DAG limits, non-overlapping
//! sorted clips, transition handles/overlaps, masks and global ID uniqueness.
//!
//! ```
//! use kerframe_core::{CanvasSettings, Project, Rational};
//!
//! let mut project = Project::new(CanvasSettings::default());
//! assert!(project.validate().is_ok());
//! project.canvas.fps = Rational::new(30000, 1001);
//! assert!(project.validate().is_ok());
//! project.canvas.width = 641;
//! assert!(project.validate().is_err());
//! ```
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::audio_dsp::{AudioEffect, AudioMaster, AudioTimeStretch, Ducking, audio_dsp_levels};
use crate::effects::{Effect, EffectKind};
use crate::error::CoreError;
use crate::geometry::{Animated, Crop, LayerParams, Rgba, Transform, Vec2, finite_in_range};
use crate::ids::{
    AssetId, ClipId, CompoundId, EffectId, LinkGroupId, MediaBinId, TrackId, TransitionId,
};
use crate::time::{Rational, TimeUs, scale_time_us};

pub const SCHEMA_VERSION: u32 = 1;

/// Upper bound accepted for `Constant.speed` and `SpeedCurve` knots to keep time arithmetic finite.
pub const MAX_CLIP_SPEED: f64 = 1000.0;

/// Project-wide metadata that never affects rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMetadata {
    #[serde(default = "default_project_name")]
    pub name: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

fn default_project_name() -> String {
    "Untitled".to_owned()
}

impl Default for ProjectMetadata {
    fn default() -> Self {
        Self {
            name: default_project_name(),
            author: None,
            description: None,
        }
    }
}

/// Output/working color space of the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorSpace {
    #[default]
    Bt709,
}

/// Logical canvas and audio parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// YUV matrix metadata of a source stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorMatrix {
    Bt709,
    Bt601,
    Bt2020,
    #[default]
    Unknown,
}

/// YUV quantization range of a source stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorRange {
    Limited,
    Full,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorPrimaries {
    Bt709,
    Bt601,
    Bt2020,
    DisplayP3,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TransferFunction {
    Bt709,
    Srgb,
    Smpte2084,
    Hlg,
    #[default]
    Unknown,
}

/// Color metadata preserved from probe / decode into the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ColorMetadata {
    #[serde(default)]
    pub matrix: ColorMatrix,
    #[serde(default)]
    pub range: ColorRange,
    #[serde(default)]
    pub primaries: ColorPrimaries,
    #[serde(default)]
    pub transfer: TransferFunction,
    #[serde(default)]
    pub bit_depth: u8,
}

/// Pixel layout delivered by the decoder / expected by the input converter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum PixelFormat {
    Nv12,
    Yuv420p,
    Yuv420p10le,
    P010,
    Yuva420p,
    Rgba,
    Bgra,
    Argb,
    Abgr,
    Rgb24,
    Bgr24,
    Yuv422p,
    Yuv444p,
    Gray,
    #[default]
    Unknown,
    Other(String),
}

impl PixelFormat {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Nv12 => "nv12",
            Self::Yuv420p => "yuv420p",
            Self::Yuv420p10le => "yuv420p10le",
            Self::P010 => "p010le",
            Self::Yuva420p => "yuva420p",
            Self::Rgba => "rgba",
            Self::Bgra => "bgra",
            Self::Argb => "argb",
            Self::Abgr => "abgr",
            Self::Rgb24 => "rgb24",
            Self::Bgr24 => "bgr24",
            Self::Yuv422p => "yuv422p",
            Self::Yuv444p => "yuv444p",
            Self::Gray => "gray",
            Self::Unknown => "unknown",
            Self::Other(name) => name,
        }
    }

    pub fn is_alpha(&self) -> bool {
        matches!(
            self,
            Self::Rgba | Self::Bgra | Self::Argb | Self::Abgr | Self::Yuva420p
        )
    }
}

impl FromStr for PixelFormat {
    type Err = std::convert::Infallible;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(match value.trim().to_ascii_lowercase().as_str() {
            "nv12" => Self::Nv12,
            "yuv420p" | "yuvj420p" => Self::Yuv420p,
            "yuv420p10le" => Self::Yuv420p10le,
            "p010le" | "p010" => Self::P010,
            "yuva420p" => Self::Yuva420p,
            "rgba" => Self::Rgba,
            "bgra" => Self::Bgra,
            "argb" => Self::Argb,
            "abgr" => Self::Abgr,
            "rgb24" => Self::Rgb24,
            "bgr24" => Self::Bgr24,
            "yuv422p" => Self::Yuv422p,
            "yuv444p" => Self::Yuv444p,
            "gray" | "gray8" => Self::Gray,
            "" | "unknown" => Self::Unknown,
            other => Self::Other(other.to_owned()),
        })
    }
}

impl fmt::Display for PixelFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for PixelFormat {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PixelFormat {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(value.parse().unwrap_or(Self::Unknown))
    }
}

/// Audio stream descriptor from probe metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStreamInfo {
    pub stream_index: u32,
    #[serde(default)]
    pub codec: String,
    #[serde(default)]
    pub sample_rate: u32,
    #[serde(default)]
    pub channels: u32,
    #[serde(default)]
    pub language: Option<String>,
}

/// Probe results for an imported asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AssetMetadata {
    #[serde(default)]
    pub duration_us: TimeUs,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub fps: Option<Rational>,
    #[serde(default)]
    pub has_alpha: bool,
    #[serde(default)]
    pub video_codec: Option<String>,
    #[serde(default)]
    pub pixel_format: PixelFormat,
    #[serde(default)]
    pub color: ColorMetadata,
    #[serde(default)]
    pub is_vfr: bool,
    #[serde(default)]
    pub audio_streams: Vec<AudioStreamInfo>,
    #[serde(default)]
    pub rotation_deg: i32,
}

impl AssetMetadata {
    pub fn has_audio_stream(&self, stream_index: u32) -> bool {
        self.audio_streams
            .iter()
            .any(|stream| stream.stream_index == stream_index)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.duration_us < 0 {
            return Err(CoreError::validation(
                "asset duration_us must be non-negative",
            ));
        }
        if let Some(fps) = self.fps
            && !fps.is_valid()
        {
            return Err(CoreError::validation(
                "asset fps must be a positive rational with den > 0",
            ));
        }
        let mut seen_streams = Vec::with_capacity(self.audio_streams.len());
        for stream in &self.audio_streams {
            if seen_streams.contains(&stream.stream_index) {
                return Err(CoreError::validation(format!(
                    "duplicate audio stream_index {}",
                    stream.stream_index
                )));
            }
            if stream.sample_rate == 0 || stream.channels == 0 {
                return Err(CoreError::validation(
                    "audio stream sample_rate and channels must be positive",
                ));
            }
            seen_streams.push(stream.stream_index);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Video,
    Audio,
    Image,
    ImageSequence,
    Lut,
}

impl AssetKind {
    /// Only single-frame images are static. Image sequences have a timeline duration and
    /// support non-zero `source_in` like video.
    pub fn is_static(self) -> bool {
        matches!(self, Self::Image)
    }

    pub fn is_visual(self) -> bool {
        matches!(self, Self::Video | Self::Image | Self::ImageSequence)
    }
}

/// Runtime availability of an asset. Never serialized into `.kerframe.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssetStatus {
    Online,
    #[default]
    MissingMedia,
}

/// Imported source media.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Asset {
    pub id: AssetId,
    pub kind: AssetKind,
    #[serde(default)]
    pub relative_path: String,
    #[serde(default)]
    pub fallback_absolute_path: String,
    #[serde(skip)]
    pub status: AssetStatus,
    #[serde(default)]
    pub metadata: AssetMetadata,
}

impl Asset {
    pub fn new(
        id: AssetId,
        kind: AssetKind,
        relative_path: impl Into<String>,
        fallback_absolute_path: impl Into<String>,
        metadata: AssetMetadata,
    ) -> Self {
        Self {
            id,
            kind,
            relative_path: relative_path.into(),
            fallback_absolute_path: fallback_absolute_path.into(),
            status: AssetStatus::MissingMedia,
            metadata,
        }
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.id.as_str().is_empty() {
            return Err(CoreError::validation("asset id must not be empty"));
        }
        if self.relative_path.is_empty() && self.fallback_absolute_path.is_empty() {
            return Err(CoreError::validation(format!(
                "asset {} must have relative_path or fallback_absolute_path",
                self.id
            )));
        }
        self.metadata.validate()?;
        if self.kind.is_visual() && (self.metadata.width == 0 || self.metadata.height == 0) {
            return Err(CoreError::validation(format!(
                "visual asset {} must have positive width and height",
                self.id
            )));
        }
        if matches!(
            self.kind,
            AssetKind::Video | AssetKind::Audio | AssetKind::ImageSequence
        ) && self.metadata.duration_us <= 0
        {
            return Err(CoreError::validation(format!(
                "{:?} asset {} must have positive duration_us",
                self.kind, self.id
            )));
        }
        Ok(())
    }
}

/// Folder in the Media Pool (`Project.bins`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaBin {
    pub id: MediaBinId,
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<MediaBinId>,
    #[serde(default)]
    pub asset_ids: Vec<AssetId>,
}

impl MediaBin {
    pub fn new(id: MediaBinId, name: impl Into<String>, parent_id: Option<MediaBinId>) -> Self {
        Self {
            id,
            name: name.into(),
            parent_id,
            asset_ids: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    #[default]
    Video,
    Audio,
    OverlayText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RippleScope {
    TrackOnly,
    #[default]
    AllUnlockedTracks,
    LinkedTracks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    CrossDissolve,
    DipToBlack,
    Slide,
    Wipe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TransitionAlignment {
    #[default]
    Center,
    StartAtCut,
    EndAtCut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SlideDirection {
    #[default]
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

    fn validate_params(&self) -> Result<(), CoreError> {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub tracks: Vec<Arc<Track>>,
}

/// Word-level timing relative to the start of a text clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WordTiming {
    pub text: String,
    pub start_us: TimeUs,
    pub end_us: TimeUs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    #[serde(default)]
    pub font_family: Option<String>,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_text_color")]
    pub color: Rgba,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub outline_width: f32,
    #[serde(default = "default_background_color")]
    pub background_color: Rgba,
    #[serde(default)]
    pub align: TextAlign,
}

fn default_font_size() -> f32 {
    0.06
}

fn default_text_color() -> Rgba {
    Rgba::WHITE
}

fn default_background_color() -> Rgba {
    Rgba::TRANSPARENT
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_family: None,
            font_size: default_font_size(),
            color: Rgba::WHITE,
            bold: false,
            italic: false,
            outline_width: 0.0,
            background_color: Rgba::TRANSPARENT,
            align: TextAlign::Center,
        }
    }
}

impl TextStyle {
    fn validate(&self) -> Result<(), CoreError> {
        finite_in_range(self.font_size, 0.0001, 2.0, "text font_size")?;
        finite_in_range(self.outline_width, 0.0, 0.5, "text outline_width")?;
        if !self.color.is_valid() || !self.background_color.is_valid() {
            return Err(CoreError::validation(
                "text colors must be finite and within [0.0; 1.0]",
            ));
        }
        Ok(())
    }
}

/// Inline text content of a text clip (`asset_id == None`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextClipData {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub style: TextStyle,
    #[serde(default)]
    pub words: Vec<WordTiming>,
}

impl TextClipData {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: TextStyle::default(),
            words: Vec::new(),
        }
    }
}

/// Routes a clip's decoded audio to the stereo mixer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AudioChannelMode {
    #[default]
    Stereo,
    MonoMix,
    LeftOnly,
    RightOnly,
}

/// Shape of the overlap between two touching audio clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CrossfadeCurve {
    #[default]
    EqualPower,
    Linear,
    Exponential,
}

/// An outgoing transition to the next clip on the same audio track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCrossfade {
    pub next_clip_id: ClipId,
    pub duration_us: TimeUs,
    #[serde(default)]
    pub curve: CrossfadeCurve,
}

impl AudioCrossfade {
    /// Timeline lengths around the edit point: the incoming clip's head handle
    /// before the cut (`ceil(D/2)`) and the outgoing clip's tail handle after
    /// the cut (`floor(D/2)`).
    #[must_use]
    pub fn lengths(&self) -> (TimeUs, TimeUs) {
        Self::lengths_for(self.duration_us)
    }

    /// Splits a positive crossfade duration into head and tail handle lengths.
    #[must_use]
    pub fn lengths_for(duration_us: TimeUs) -> (TimeUs, TimeUs) {
        let after = duration_us / 2;
        (duration_us - after, after)
    }
}

const fn default_micro_fade_us() -> TimeUs {
    5_000
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde passes a field reference to the skip predicate"
)]
fn is_default_micro_fade_us(value: &TimeUs) -> bool {
    *value == default_micro_fade_us()
}

/// Per-clip audio parameters. Only relevant for clips on `Audio` tracks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioParams {
    #[serde(default = "default_volume")]
    pub volume: Animated<f32>,
    #[serde(default)]
    pub pan: f32,
    #[serde(default)]
    pub fade_in_us: TimeUs,
    #[serde(default)]
    pub fade_out_us: TimeUs,
    #[serde(default)]
    pub stream_index: u32,
    #[serde(default)]
    pub channel_mode: AudioChannelMode,
    #[serde(
        default = "default_micro_fade_us",
        skip_serializing_if = "is_default_micro_fade_us"
    )]
    pub micro_fade_us: TimeUs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crossfade_out: Option<AudioCrossfade>,
    #[serde(default)]
    pub time_stretch: AudioTimeStretch,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<AudioEffect>,
}

fn default_volume() -> Animated<f32> {
    Animated::Static(1.0)
}

impl Default for AudioParams {
    fn default() -> Self {
        Self {
            volume: default_volume(),
            pan: 0.0,
            fade_in_us: 0,
            fade_out_us: 0,
            stream_index: 0,
            channel_mode: AudioChannelMode::default(),
            micro_fade_us: default_micro_fade_us(),
            crossfade_out: None,
            time_stretch: AudioTimeStretch::Varispeed,
            effects: Vec::new(),
        }
    }
}

impl AudioParams {
    /// Trims the animated clip volume to `new_duration_us` using the `[0; 16]` clamp while
    /// preserving explicit fades and all other audio settings.
    #[must_use]
    pub fn trimmed_end(&self, new_duration_us: TimeUs) -> Self {
        Self {
            volume: crate::animation::trim_audio_volume_end(&self.volume, new_duration_us),
            ..self.clone()
        }
    }

    fn validate(&self, duration_us: TimeUs) -> Result<(), CoreError> {
        if self.effects.len() > crate::audio_dsp::MAX_AUDIO_EFFECTS {
            return Err(CoreError::validation("too many clip audio effects"));
        }
        for effect in &self.effects {
            effect.validate()?;
            if effect.lookahead_ms() > 0 {
                return Err(CoreError::validation(
                    "a lookahead limiter belongs on an audio track or master",
                ));
            }
        }
        self.volume.validate_with(duration_us, |value| {
            finite_in_range(*value, 0.0, 16.0, "audio volume")
        })?;
        finite_in_range(self.pan, -1.0, 1.0, "audio pan")?;
        if self.micro_fade_us != 0 && !(5_000..=20_000).contains(&self.micro_fade_us) {
            return Err(CoreError::validation(
                "automatic audio fade must be zero or between 5 and 20 ms",
            ));
        }
        if self
            .crossfade_out
            .as_ref()
            .is_some_and(|transition| transition.duration_us <= 0)
        {
            return Err(CoreError::validation(
                "audio crossfade duration must be positive",
            ));
        }
        if self.fade_in_us < 0 || self.fade_out_us < 0 {
            return Err(CoreError::validation(
                "audio fade_in_us and fade_out_us must be non-negative",
            ));
        }
        Ok(())
    }
}

/// What a clip contains. Serialized with an internal `kind` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClipContent {
    Media { asset_id: AssetId },
    Text(TextClipData),
    Adjustment,
    Compound { compound_id: CompoundId },
}

/// One control point `(time_us, speed)` of a piecewise-linear speed curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpeedPoint {
    #[serde(default)]
    pub time_us: TimeUs,
    #[serde(default = "default_speed")]
    pub speed: f64,
}

/// Piecewise-linear speed function over clip-local timeline time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeedCurve {
    #[serde(default = "default_speed_points")]
    pub points: Vec<SpeedPoint>,
}

fn default_speed_points() -> Vec<SpeedPoint> {
    vec![SpeedPoint {
        time_us: 0,
        speed: 1.0,
    }]
}

impl Default for SpeedCurve {
    fn default() -> Self {
        Self {
            points: default_speed_points(),
        }
    }
}

impl SpeedCurve {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.points.is_empty() {
            return Err(CoreError::validation(
                "speed curve must contain at least one point",
            ));
        }
        let mut previous: Option<TimeUs> = None;
        for point in &self.points {
            if point.time_us < 0 {
                return Err(CoreError::validation(
                    "speed curve point time_us must be non-negative",
                ));
            }
            if let Some(previous_time) = previous
                && point.time_us <= previous_time
            {
                return Err(CoreError::validation(
                    "speed curve points must be strictly ordered by time_us",
                ));
            }
            if !point.speed.is_finite() || point.speed <= 0.0 || point.speed > MAX_CLIP_SPEED {
                return Err(CoreError::validation(format!(
                    "speed curve point speed must be finite and within (0.0; {MAX_CLIP_SPEED}]"
                )));
            }
            previous = Some(point.time_us);
        }
        Ok(())
    }

    /// Piecewise-linear speed at clip-local `time_us`; outside the knots it continues with the
    /// extreme point speed.
    #[must_use]
    pub fn speed_at(&self, time_us: TimeUs) -> f64 {
        let Some(first) = self.points.first() else {
            return 1.0;
        };
        if time_us <= first.time_us {
            return first.speed;
        }
        let Some(last) = self.points.last() else {
            return first.speed;
        };
        if time_us >= last.time_us {
            return last.speed;
        }
        let right_index = self
            .points
            .partition_point(|point| point.time_us <= time_us);
        let Some(right) = self.points.get(right_index) else {
            return last.speed;
        };
        let Some(left) = right_index
            .checked_sub(1)
            .and_then(|index| self.points.get(index))
        else {
            return right.speed;
        };
        let span = (right.time_us - left.time_us) as f64;
        if span <= 0.0 {
            return right.speed;
        }
        let progress = (time_us - left.time_us) as f64 / span;
        left.speed + (right.speed - left.speed) * progress
    }

    /// Integral of speed from `0` to `time_us`, rounded to integer microseconds.
    #[must_use]
    pub fn integral_us(&self, time_us: TimeUs) -> Option<TimeUs> {
        self.integral_seconds(time_us).and_then(round_microseconds)
    }

    fn integral_seconds(&self, time_us: TimeUs) -> Option<f64> {
        let first_speed = self.points.first().map_or(1.0, |point| point.speed);
        if time_us <= 0 {
            return Some(time_us as f64 * first_speed);
        }
        let target = time_us as f64;
        let mut accumulated = 0.0_f64;
        let mut previous_time = 0.0_f64;
        let mut previous_speed = first_speed;
        for point in &self.points {
            let point_time = point.time_us as f64;
            if point_time <= 0.0 {
                previous_speed = point.speed;
                continue;
            }
            if point_time >= target {
                let span = point_time - previous_time;
                let target_speed = if span > 0.0 {
                    previous_speed
                        + (point.speed - previous_speed) * (target - previous_time) / span
                } else {
                    point.speed
                };
                accumulated += 0.5 * (previous_speed + target_speed) * (target - previous_time);
                return Some(accumulated);
            }
            accumulated += 0.5 * (previous_speed + point.speed) * (point_time - previous_time);
            previous_time = point_time;
            previous_speed = point.speed;
        }
        accumulated += previous_speed * (target - previous_time);
        Some(accumulated).filter(|value| value.is_finite())
    }

    /// Largest clip-local timeline time whose integrated source duration does not exceed
    /// `source_us`, rounded down to whole microseconds.
    #[must_use]
    pub fn inverse_integral_us(&self, source_us: TimeUs) -> Option<TimeUs> {
        if source_us <= 0 {
            return Some(0);
        }
        let target = source_us as f64;
        let first_speed = self.points.first().map_or(1.0, |point| point.speed);
        let mut accumulated = 0.0_f64;
        let mut previous_time = 0.0_f64;
        let mut previous_speed = first_speed;
        for point in &self.points {
            let point_time = point.time_us as f64;
            if point_time <= 0.0 {
                previous_speed = point.speed;
                continue;
            }
            let span = point_time - previous_time;
            let segment = 0.5 * (previous_speed + point.speed) * span;
            if accumulated + segment >= target {
                let delta_from = target - accumulated;
                let slope = (point.speed - previous_speed) / span;
                let delta = if slope.abs() < 1e-12 {
                    delta_from / previous_speed
                } else {
                    let discriminant = previous_speed * previous_speed + 2.0 * slope * delta_from;
                    if discriminant <= 0.0 {
                        0.0
                    } else {
                        (-previous_speed + discriminant.sqrt()) / slope
                    }
                };
                let local = previous_time + delta.clamp(0.0, span);
                return floor_microseconds(local);
            }
            accumulated += segment;
            previous_time = point_time;
            previous_speed = point.speed;
        }
        let remaining = (target - accumulated).max(0.0) / previous_speed;
        floor_microseconds(previous_time + remaining)
    }
}

fn round_microseconds(value: f64) -> Option<TimeUs> {
    if !value.is_finite() || value < i64::MIN as f64 || value >= i64::MAX as f64 {
        return None;
    }
    Some(value.round() as TimeUs)
}

fn floor_microseconds(value: f64) -> Option<TimeUs> {
    if !value.is_finite() || value < i64::MIN as f64 || value >= i64::MAX as f64 {
        return None;
    }
    Some(value.floor() as TimeUs)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimeRemap {
    Constant {
        #[serde(default = "default_speed")]
        speed: f64,
        #[serde(default)]
        reverse: bool,
    },
    SpeedCurve {
        #[serde(default)]
        curve: SpeedCurve,
        #[serde(default)]
        reverse: bool,
    },
    FreezeFrame {
        source_time_us: TimeUs,
    },
}

impl Default for TimeRemap {
    fn default() -> Self {
        Self::Constant {
            speed: 1.0,
            reverse: false,
        }
    }
}

impl TimeRemap {
    #[must_use]
    pub fn constant_speed(&self) -> Option<f64> {
        match self {
            Self::Constant { speed, .. } => Some(*speed),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_reversed(&self) -> bool {
        match self {
            Self::Constant { reverse, .. } | Self::SpeedCurve { reverse, .. } => *reverse,
            Self::FreezeFrame { .. } => false,
        }
    }

    #[must_use]
    pub fn speed_at(&self, local_time_us: TimeUs) -> f64 {
        match self {
            Self::Constant { speed, .. } => *speed,
            Self::SpeedCurve { curve, .. } => curve.speed_at(local_time_us),
            Self::FreezeFrame { .. } => 0.0,
        }
    }

    /// Source-time duration consumed over `timeline_duration_us`.
    #[must_use]
    pub fn source_duration_us(&self, timeline_duration_us: TimeUs) -> Option<TimeUs> {
        match self {
            Self::Constant { speed, .. } => scale_time_us(timeline_duration_us, *speed),
            Self::SpeedCurve { curve, .. } => curve.integral_us(timeline_duration_us),
            Self::FreezeFrame { .. } => Some(0),
        }
    }

    /// Source-time offset from the clip's source start after `local_time_us`.
    #[must_use]
    pub fn source_offset_us(&self, local_time_us: TimeUs) -> Option<TimeUs> {
        match self {
            Self::Constant { speed, .. } => scale_time_us(local_time_us.max(0), *speed),
            Self::SpeedCurve { curve, .. } => curve.integral_us(local_time_us.max(0)),
            Self::FreezeFrame { .. } => Some(0),
        }
    }

    /// Source time consumed over `timeline_us` of timeline time immediately before the clip
    /// start, where the curve continues with the constant speed of its first knot.
    #[must_use]
    pub fn source_before_start_us(&self, timeline_us: TimeUs) -> Option<TimeUs> {
        if timeline_us <= 0 {
            return Some(0);
        }
        match self {
            Self::Constant { speed, .. } => scale_time_us(timeline_us, *speed),
            Self::SpeedCurve { curve, .. } => {
                let speed = curve.speed_at(0);
                if !speed.is_finite() || speed <= 0.0 {
                    return None;
                }
                scale_time_us(timeline_us, speed)
            }
            Self::FreezeFrame { .. } => Some(0),
        }
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::Constant { speed, .. } => {
                if !speed.is_finite() || *speed <= 0.0 || *speed > MAX_CLIP_SPEED {
                    return Err(CoreError::validation(format!(
                        "constant speed must be finite and within (0.0; {MAX_CLIP_SPEED}]"
                    )));
                }
                Ok(())
            }
            Self::SpeedCurve { curve, .. } => curve.validate(),
            Self::FreezeFrame { source_time_us } => {
                if *source_time_us < 0 {
                    return Err(CoreError::validation(
                        "freeze frame source_time_us must be non-negative",
                    ));
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MaskKind {
    #[default]
    Rect,
    Ellipse,
}

fn default_mask_size() -> Animated<Vec2> {
    Animated::Static(Vec2::new(1.0, 1.0))
}

fn default_mask_center() -> Animated<Vec2> {
    Animated::Static(Vec2::ZERO)
}

fn default_mask_rotation() -> Animated<f32> {
    Animated::Static(0.0)
}

fn default_mask_feather() -> Animated<f32> {
    Animated::Static(0.0)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mask {
    #[serde(default)]
    pub kind: MaskKind,
    #[serde(default = "default_mask_center")]
    pub center: Animated<Vec2>,
    #[serde(default = "default_mask_size")]
    pub size: Animated<Vec2>,
    #[serde(default = "default_mask_rotation")]
    pub rotation_deg: Animated<f32>,
    #[serde(default = "default_mask_feather")]
    pub feather: Animated<f32>,
    #[serde(default)]
    pub invert: bool,
}

impl Default for Mask {
    fn default() -> Self {
        Self {
            kind: MaskKind::Rect,
            center: Animated::Static(Vec2::ZERO),
            size: default_mask_size(),
            rotation_deg: Animated::Static(0.0),
            feather: Animated::Static(0.0),
            invert: false,
        }
    }
}

impl Mask {
    pub fn validate(&self, duration_us: TimeUs) -> Result<(), CoreError> {
        self.center.validate_with(duration_us, |value| {
            if value.is_finite() {
                Ok(())
            } else {
                Err(CoreError::validation("mask center must be finite"))
            }
        })?;
        self.size.validate_with(duration_us, |value| {
            if value.x.is_finite()
                && value.y.is_finite()
                && value.x > 0.0
                && value.x <= 1.0
                && value.y > 0.0
                && value.y <= 1.0
            {
                Ok(())
            } else {
                Err(CoreError::validation(
                    "mask size must be within (0.0; 1.0] on both axes",
                ))
            }
        })?;
        self.rotation_deg.validate_with(duration_us, |value| {
            if value.is_finite() {
                Ok(())
            } else {
                Err(CoreError::validation("mask rotation_deg must be finite"))
            }
        })?;
        self.feather.validate_with(duration_us, |value| {
            finite_in_range(*value, 0.0, 1.0, "mask feather")
        })?;
        Ok(())
    }

    pub(crate) fn trim_animations_start(&mut self, delta_us: TimeUs) {
        use crate::animation::trim_animated_start_with;
        fn clamp_size(value: Vec2) -> Vec2 {
            let clamp_axis = |axis: f32| {
                if axis.is_finite() && axis > 0.0 {
                    axis.min(1.0)
                } else {
                    f32::EPSILON
                }
            };
            Vec2::new(clamp_axis(value.x), clamp_axis(value.y))
        }
        self.center = trim_animated_start_with(&self.center, delta_us, |value| value);
        self.size = trim_animated_start_with(&self.size, delta_us, clamp_size);
        self.rotation_deg = trim_animated_start_with(&self.rotation_deg, delta_us, |value| value);
        self.feather =
            trim_animated_start_with(&self.feather, delta_us, |value| value.clamp(0.0, 1.0));
    }

    pub(crate) fn trim_animations_end(&mut self, new_duration_us: TimeUs) {
        use crate::animation::trim_animated_end_with;
        fn clamp_size(value: Vec2) -> Vec2 {
            let clamp_axis = |axis: f32| {
                if axis.is_finite() && axis > 0.0 {
                    axis.min(1.0)
                } else {
                    f32::EPSILON
                }
            };
            Vec2::new(clamp_axis(value.x), clamp_axis(value.y))
        }
        self.center = trim_animated_end_with(&self.center, new_duration_us, |value| value);
        self.size = trim_animated_end_with(&self.size, new_duration_us, clamp_size);
        self.rotation_deg =
            trim_animated_end_with(&self.rotation_deg, new_duration_us, |value| value);
        self.feather = trim_animated_end_with(&self.feather, new_duration_us, |value| {
            value.clamp(0.0, 1.0)
        });
    }
}

/// A timeline clip with tagged content, time remapping and optional mask.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: ClipId,
    pub content: ClipContent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_group: Option<LinkGroupId>,
    pub timeline_start: TimeUs,
    #[serde(default)]
    pub source_in: TimeUs,
    pub duration: TimeUs,
    #[serde(default)]
    pub time_remap: TimeRemap,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub transform: Transform,
    #[serde(default)]
    pub crop: Crop,
    #[serde(default)]
    pub video_fade_in_us: TimeUs,
    #[serde(default)]
    pub video_fade_out_us: TimeUs,
    #[serde(default)]
    pub layer_params: LayerParams,
    #[serde(default)]
    pub effects: Vec<Effect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<Mask>,
    #[serde(default)]
    pub audio: AudioParams,
}

fn default_speed() -> f64 {
    1.0
}

fn default_enabled() -> bool {
    true
}

impl Clip {
    fn base(
        id: ClipId,
        content: ClipContent,
        timeline_start: TimeUs,
        source_in: TimeUs,
        duration: TimeUs,
    ) -> Self {
        Self {
            id,
            content,
            link_group: None,
            timeline_start,
            source_in,
            duration,
            time_remap: TimeRemap::default(),
            enabled: true,
            transform: Transform::default(),
            crop: Crop::default(),
            video_fade_in_us: 0,
            video_fade_out_us: 0,
            layer_params: LayerParams::default(),
            effects: Vec::new(),
            mask: None,
            audio: AudioParams::default(),
        }
    }

    pub fn new_media(
        id: ClipId,
        asset_id: AssetId,
        timeline_start: TimeUs,
        source_in: TimeUs,
        duration: TimeUs,
    ) -> Self {
        Self::base(
            id,
            ClipContent::Media { asset_id },
            timeline_start,
            source_in,
            duration,
        )
    }

    pub fn new_text(
        id: ClipId,
        text: TextClipData,
        timeline_start: TimeUs,
        duration: TimeUs,
    ) -> Self {
        Self::base(id, ClipContent::Text(text), timeline_start, 0, duration)
    }

    pub fn new_adjustment(id: ClipId, timeline_start: TimeUs, duration: TimeUs) -> Self {
        Self::base(id, ClipContent::Adjustment, timeline_start, 0, duration)
    }

    pub fn new_compound(
        id: ClipId,
        compound_id: CompoundId,
        timeline_start: TimeUs,
        source_in: TimeUs,
        duration: TimeUs,
    ) -> Self {
        Self::base(
            id,
            ClipContent::Compound { compound_id },
            timeline_start,
            source_in,
            duration,
        )
    }

    pub fn timeline_end(&self) -> TimeUs {
        self.timeline_start.saturating_add(self.duration)
    }

    #[must_use]
    pub fn asset_id(&self) -> Option<&AssetId> {
        match &self.content {
            ClipContent::Media { asset_id } => Some(asset_id),
            _ => None,
        }
    }

    #[must_use]
    pub fn text(&self) -> Option<&TextClipData> {
        match &self.content {
            ClipContent::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn text_mut(&mut self) -> Option<&mut TextClipData> {
        match &mut self.content {
            ClipContent::Text(text) => Some(text),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_text(&self) -> bool {
        matches!(self.content, ClipContent::Text(_))
    }

    #[must_use]
    pub fn is_adjustment(&self) -> bool {
        matches!(self.content, ClipContent::Adjustment)
    }

    #[must_use]
    pub fn is_compound(&self) -> bool {
        matches!(self.content, ClipContent::Compound { .. })
    }

    #[must_use]
    pub fn compound_id(&self) -> Option<&CompoundId> {
        match &self.content {
            ClipContent::Compound { compound_id } => Some(compound_id),
            _ => None,
        }
    }

    /// End of the consumed source range, excluding FreezeFrame which keeps `source_end == source_in`.
    #[must_use]
    pub fn source_end(&self) -> Option<TimeUs> {
        match &self.time_remap {
            TimeRemap::FreezeFrame { .. } => Some(self.source_in),
            _ => self
                .source_in
                .checked_add(self.time_remap.source_duration_us(self.duration)?),
        }
    }

    /// Source timestamp sampled at clip-local timeline time.
    #[must_use]
    pub fn source_time_at(&self, local_time_us: TimeUs) -> Option<TimeUs> {
        match &self.time_remap {
            TimeRemap::FreezeFrame { source_time_us } => Some(*source_time_us),
            _ => {
                let total = self.time_remap.source_duration_us(self.duration)?;
                let clamped = local_time_us.clamp(0, self.duration);
                let offset = self.time_remap.source_offset_us(clamped)?;
                let effective = if self.time_remap.is_reversed() {
                    total.checked_sub(offset)?
                } else {
                    offset
                };
                self.source_in.checked_add(effective)
            }
        }
    }

    /// Effective playback speed used by legacy 1×/varispeed paths.
    #[must_use]
    pub fn speed(&self) -> f64 {
        self.time_remap.speed_at(0)
    }

    pub fn has_effect(&self, effect_id: &EffectId) -> bool {
        self.effects.iter().any(|effect| &effect.id == effect_id)
    }
}

/// Root project document stored in `.kerframe.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub schema_version: u32,
    #[serde(default)]
    pub metadata: ProjectMetadata,
    pub canvas: CanvasSettings,
    #[serde(default)]
    pub assets: BTreeMap<AssetId, Arc<Asset>>,
    #[serde(default)]
    pub timeline: Timeline,
    #[serde(default)]
    pub compounds: BTreeMap<CompoundId, Timeline>,
    #[serde(default)]
    pub bins: Vec<MediaBin>,
    #[serde(default)]
    pub audio_master: AudioMaster,
}

/// Clears `link_group` on clips whose group has fewer than two members anywhere in the project.
/// Called after transactions that remove or overwrite clips so an orphaned group cannot keep
/// rendering as linked.
pub(crate) fn normalize_link_groups(project: &mut Project) {
    fn normalize_timeline(timeline: &mut Timeline, orphaned: &BTreeSet<LinkGroupId>) {
        for track in &mut timeline.tracks {
            let touches_orphan = track.clips.iter().any(|clip| {
                clip.link_group
                    .as_ref()
                    .is_some_and(|g| orphaned.contains(g))
            });
            if !touches_orphan {
                continue;
            }
            let track = Arc::make_mut(track);
            for clip in &mut track.clips {
                if clip
                    .link_group
                    .as_ref()
                    .is_some_and(|group| orphaned.contains(group))
                {
                    Arc::make_mut(clip).link_group = None;
                }
            }
        }
    }

    let mut counts = BTreeMap::<LinkGroupId, usize>::new();
    for timeline in std::iter::once(&project.timeline).chain(project.compounds.values()) {
        for track in &timeline.tracks {
            for clip in &track.clips {
                if let Some(group) = &clip.link_group {
                    *counts.entry(group.clone()).or_default() += 1;
                }
            }
        }
    }
    let orphaned: BTreeSet<LinkGroupId> = counts
        .into_iter()
        .filter_map(|(group, count)| (count < 2).then_some(group))
        .collect();
    if orphaned.is_empty() {
        return;
    }
    normalize_timeline(&mut project.timeline, &orphaned);
    for timeline in project.compounds.values_mut() {
        normalize_timeline(timeline, &orphaned);
    }
}

impl Project {
    pub fn new(canvas: CanvasSettings) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            metadata: ProjectMetadata::default(),
            canvas,
            assets: BTreeMap::new(),
            timeline: Timeline::default(),
            compounds: BTreeMap::new(),
            bins: Vec::new(),
            audio_master: AudioMaster::default(),
        }
    }

    /// Inserts or replaces an asset wrapped in `Arc`.
    pub fn insert_asset(&mut self, asset: Asset) {
        self.assets.insert(asset.id.clone(), Arc::new(asset));
    }

    /// Appends a track wrapped in `Arc`.
    pub fn push_track(&mut self, track: Track) {
        self.timeline.tracks.push(Arc::new(track));
    }

    /// Returns a unique mutable reference to `timeline.tracks[index]` via copy-on-write.
    pub fn track_mut(&mut self, index: usize) -> Option<&mut Track> {
        self.timeline.tracks.get_mut(index).map(Arc::make_mut)
    }

    pub fn find_track(&self, track_id: &TrackId) -> Option<(usize, &Track)> {
        self.timeline
            .tracks
            .iter()
            .enumerate()
            .find(|(_, track)| &track.id == track_id)
            .map(|(index, track)| (index, track.as_ref()))
    }

    pub fn find_clip(&self, clip_id: &ClipId) -> Option<(&Track, usize, &Clip)> {
        self.timeline.tracks.iter().find_map(|track| {
            track
                .clips
                .iter()
                .enumerate()
                .find(|(_, clip)| &clip.id == clip_id)
                .map(|(index, clip)| (track.as_ref(), index, clip.as_ref()))
        })
    }

    pub(crate) fn clip_id_exists(&self, clip_id: &ClipId) -> bool {
        std::iter::once(&self.timeline)
            .chain(self.compounds.values())
            .flat_map(|timeline| &timeline.tracks)
            .flat_map(|track| &track.clips)
            .any(|clip| &clip.id == clip_id)
    }

    pub(crate) fn effect_id_exists(&self, effect_id: &EffectId) -> bool {
        std::iter::once(&self.timeline)
            .chain(self.compounds.values())
            .flat_map(|timeline| &timeline.tracks)
            .flat_map(|track| &track.clips)
            .any(|clip| clip.effects.iter().any(|effect| &effect.id == effect_id))
    }

    pub(crate) fn track_id_exists(&self, track_id: &TrackId) -> bool {
        std::iter::once(&self.timeline)
            .chain(self.compounds.values())
            .flat_map(|timeline| &timeline.tracks)
            .any(|track| &track.id == track_id)
    }

    pub(crate) fn link_group_exists(&self, group: &LinkGroupId) -> bool {
        std::iter::once(&self.timeline)
            .chain(self.compounds.values())
            .flat_map(|timeline| &timeline.tracks)
            .flat_map(|track| &track.clips)
            .any(|clip| clip.link_group.as_ref() == Some(group))
    }

    pub fn find_asset(&self, asset_id: &AssetId) -> Option<&Asset> {
        self.assets.get(asset_id).map(Arc::as_ref)
    }

    /// Validates every structural invariant of the model.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(CoreError::InvalidSchemaVersion {
                found: self.schema_version,
                expected: SCHEMA_VERSION,
            });
        }
        self.canvas.validate()?;
        self.audio_master.validate()?;
        self.validate_bins()?;
        for (asset_id, asset) in &self.assets {
            if asset_id != &asset.id {
                return Err(CoreError::validation(format!(
                    "asset map key {asset_id} does not match asset.id {}",
                    asset.id
                )));
            }
            asset.validate()?;
        }
        for timeline in std::iter::once(&self.timeline).chain(self.compounds.values()) {
            if timeline.work_area.is_some_and(|(a, b)| a < 0 || a >= b) {
                return Err(CoreError::validation("invalid work area"));
            }
        }
        self.validate_compounds()?;
        validate_unique_ids(self)?;
        for track in &self.timeline.tracks {
            self.validate_track(track)?;
        }
        for (compound_id, timeline) in &self.compounds {
            if compound_id.as_str().is_empty() {
                return Err(CoreError::validation("compound id must not be empty"));
            }
            for track in &timeline.tracks {
                self.validate_track(track)?;
            }
            crate::audio_dsp::audio_dsp_levels_in_tracks(&timeline.tracks)?;
        }
        audio_dsp_levels(self)?;
        Ok(())
    }

    fn validate_bins(&self) -> Result<(), CoreError> {
        let mut ids = BTreeSet::new();
        for bin in &self.bins {
            if bin.id.as_str().is_empty() {
                return Err(CoreError::validation("media bin id must not be empty"));
            }
            if !ids.insert(bin.id.clone()) {
                return Err(CoreError::DuplicateId {
                    kind: "media_bin",
                    id: bin.id.to_string(),
                });
            }
            if bin.name.trim().is_empty() {
                return Err(CoreError::validation("media bin name must not be empty"));
            }
            if let Some(parent_id) = &bin.parent_id {
                if parent_id == &bin.id {
                    return Err(CoreError::validation(format!(
                        "media bin {} cannot be its own parent",
                        bin.id
                    )));
                }
                if !self.bins.iter().any(|candidate| &candidate.id == parent_id) {
                    return Err(CoreError::validation(format!(
                        "media bin {} references unknown parent {parent_id}",
                        bin.id
                    )));
                }
            }
        }
        let mut seen_assets = BTreeSet::new();
        for bin in &self.bins {
            let mut cursor = bin.parent_id.as_ref();
            let mut steps = 0usize;
            while let Some(parent_id) = cursor {
                steps += 1;
                if steps > self.bins.len() + 1 {
                    return Err(CoreError::validation(format!(
                        "media bin {} has a parent cycle",
                        bin.id
                    )));
                }
                let Some(parent) = self
                    .bins
                    .iter()
                    .find(|candidate| &candidate.id == parent_id)
                else {
                    break;
                };
                if parent.id == bin.id {
                    return Err(CoreError::validation(format!(
                        "media bin {} has a parent cycle",
                        bin.id
                    )));
                }
                cursor = parent.parent_id.as_ref();
            }
            for asset_id in &bin.asset_ids {
                if !self.assets.contains_key(asset_id) {
                    return Err(CoreError::validation(format!(
                        "media bin {} references unknown asset {asset_id}",
                        bin.id
                    )));
                }
                if !seen_assets.insert(asset_id.clone()) {
                    return Err(CoreError::validation(format!(
                        "asset {asset_id} appears in more than one media bin"
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_compounds(&self) -> Result<(), CoreError> {
        let mut edges: BTreeMap<CompoundId, BTreeSet<CompoundId>> = self
            .compounds
            .keys()
            .map(|id| (id.clone(), BTreeSet::new()))
            .collect();
        let mut top_level_refs = BTreeSet::new();
        for timeline in std::iter::once(&self.timeline).chain(self.compounds.values()) {
            for track in &timeline.tracks {
                for clip in &track.clips {
                    let Some(compound_id) = clip.compound_id() else {
                        continue;
                    };
                    if !self.compounds.contains_key(compound_id) {
                        return Err(CoreError::validation(format!(
                            "clip {} references unknown compound {compound_id}",
                            clip.id
                        )));
                    }
                }
            }
        }
        for track in &self.timeline.tracks {
            for clip in &track.clips {
                if let Some(compound_id) = clip.compound_id() {
                    top_level_refs.insert(compound_id.clone());
                }
            }
        }
        for (source, timeline) in &self.compounds {
            let Some(targets) = edges.get_mut(source) else {
                continue;
            };
            for track in &timeline.tracks {
                for clip in &track.clips {
                    if let Some(target) = clip.compound_id() {
                        targets.insert(target.clone());
                    }
                }
            }
        }
        let mut state = BTreeMap::new();
        let mut depths = BTreeMap::new();
        for compound_id in self.compounds.keys() {
            let depth = compound_depth(compound_id, &edges, &mut state, &mut depths)?;
            if depth > MAX_COMPOUND_DEPTH {
                return Err(CoreError::validation(format!(
                    "compound nesting depth exceeds {MAX_COMPOUND_DEPTH}"
                )));
            }
        }
        for compound_id in &top_level_refs {
            let depth = compound_depth(compound_id, &edges, &mut state, &mut depths)?;
            if depth > MAX_COMPOUND_DEPTH {
                return Err(CoreError::validation(format!(
                    "compound nesting depth exceeds {MAX_COMPOUND_DEPTH}"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_track(&self, track: &Track) -> Result<(), CoreError> {
        if !(-96.0..=24.0).contains(&track.gain_db)
            || (track.kind != TrackKind::Audio && track.gain_db != 0.)
        {
            return Err(CoreError::validation("invalid track gain"));
        }
        if track.id.as_str().is_empty() {
            return Err(CoreError::validation("track id must not be empty"));
        }
        if track.kind != TrackKind::Audio
            && (!track.audio_effects.is_empty() || track.ducking.is_some())
        {
            return Err(CoreError::validation(
                "audio effects and ducking require an audio track",
            ));
        }
        if track.audio_effects.len() > crate::audio_dsp::MAX_AUDIO_EFFECTS {
            return Err(CoreError::validation("too many track audio effects"));
        }
        for effect in &track.audio_effects {
            effect.validate()?;
        }
        for clip in &track.clips {
            self.validate_clip(track.kind, clip)?;
        }
        validate_track_sequence(track)?;
        self.validate_transitions(track)?;
        self.validate_audio_crossfades(track)
    }

    pub(crate) fn repair_track_transitions(&mut self, track_index: usize) {
        let Some(mut track) = self
            .timeline
            .tracks
            .get(track_index)
            .map(|track| (**track).clone())
        else {
            return;
        };
        if track.kind == TrackKind::Audio {
            track.transitions.clear();
            self.timeline.tracks[track_index] = Arc::new(track);
            return;
        }
        let mut original = std::mem::take(&mut track.transitions);
        original.sort_by_key(|transition| {
            track
                .clips
                .iter()
                .find(|clip| clip.id == transition.left_clip_id)
                .map_or(TimeUs::MAX, |clip| clip.timeline_end())
        });
        let mut kept: Vec<Transition> = Vec::new();
        let mut pairs = BTreeSet::new();
        let mut previous_left_end: Option<TimeUs> = None;
        for transition in original {
            let pair = (
                transition.left_clip_id.clone(),
                transition.right_clip_id.clone(),
            );
            if pairs.contains(&pair) {
                continue;
            }
            let Some(left_index) = track
                .clips
                .iter()
                .position(|clip| clip.id == transition.left_clip_id)
            else {
                continue;
            };
            let Some(right_index) = track
                .clips
                .iter()
                .position(|clip| clip.id == transition.right_clip_id)
            else {
                continue;
            };
            if right_index != left_index + 1 {
                continue;
            }
            let left = &track.clips[left_index];
            let right = &track.clips[right_index];
            if left.timeline_end() != right.timeline_start {
                continue;
            }
            if previous_left_end.is_some_and(|previous| left.timeline_end() < previous) {
                continue;
            }
            if self
                .validate_transition_handles(
                    left,
                    right,
                    transition.overlap_after_end(),
                    transition.overlap_before_start(),
                )
                .is_err()
            {
                continue;
            }
            let overlap_ok = track.clips.iter().all(|clip| {
                let mut before: TimeUs = kept
                    .iter()
                    .filter(|existing| existing.right_clip_id == clip.id)
                    .map(Transition::overlap_before_start)
                    .sum();
                let mut after: TimeUs = kept
                    .iter()
                    .filter(|existing| existing.left_clip_id == clip.id)
                    .map(Transition::overlap_after_end)
                    .sum();
                if transition.right_clip_id == clip.id {
                    before = before.saturating_add(transition.overlap_before_start());
                }
                if transition.left_clip_id == clip.id {
                    after = after.saturating_add(transition.overlap_after_end());
                }
                before.saturating_add(after) <= clip.duration
            });
            if !overlap_ok {
                continue;
            }
            pairs.insert(pair);
            previous_left_end = Some(left.timeline_end());
            kept.push(transition);
        }
        track.transitions = kept;
        self.timeline.tracks[track_index] = Arc::new(track);
    }

    fn validate_transitions(&self, track: &Track) -> Result<(), CoreError> {
        if track.kind == TrackKind::Audio && !track.transitions.is_empty() {
            return Err(CoreError::validation(format!(
                "track {} is audio: use AudioParams.crossfade_out instead of Track.transitions",
                track.id
            )));
        }
        let mut pairs = BTreeSet::new();
        let mut previous_left_end: Option<TimeUs> = None;
        for transition in &track.transitions {
            if transition.id.as_str().is_empty() {
                return Err(CoreError::validation("transition id must not be empty"));
            }
            if transition.duration_us <= 0 {
                return Err(CoreError::validation(
                    "transition duration_us must be positive",
                ));
            }
            transition.validate_params()?;
            if !pairs.insert((
                transition.left_clip_id.clone(),
                transition.right_clip_id.clone(),
            )) {
                return Err(CoreError::validation(
                    "duplicate transition for the same clip pair",
                ));
            }
            let left_index = track
                .clips
                .iter()
                .position(|clip| clip.id == transition.left_clip_id)
                .ok_or_else(|| {
                    CoreError::validation(format!(
                        "transition {} references unknown left clip {}",
                        transition.id, transition.left_clip_id
                    ))
                })?;
            let right_index = track
                .clips
                .iter()
                .position(|clip| clip.id == transition.right_clip_id)
                .ok_or_else(|| {
                    CoreError::validation(format!(
                        "transition {} references unknown right clip {}",
                        transition.id, transition.right_clip_id
                    ))
                })?;
            if right_index != left_index + 1 {
                return Err(CoreError::validation(
                    "transitions require adjacent clips on the same track",
                ));
            }
            let left = &track.clips[left_index];
            let right = &track.clips[right_index];
            if left.timeline_end() != right.timeline_start {
                return Err(CoreError::validation(
                    "transitions require touching adjacent clips",
                ));
            }
            if let Some(previous) = previous_left_end
                && left.timeline_end() < previous
            {
                return Err(CoreError::validation(
                    "track transitions must be ordered by left clip end",
                ));
            }
            previous_left_end = Some(left.timeline_end());
            self.validate_transition_handles(
                left,
                right,
                transition.overlap_after_end(),
                transition.overlap_before_start(),
            )?;
        }
        for clip in &track.clips {
            let before_start: TimeUs = track
                .transitions
                .iter()
                .filter(|transition| transition.right_clip_id == clip.id)
                .map(Transition::overlap_before_start)
                .sum();
            let after_end: TimeUs = track
                .transitions
                .iter()
                .filter(|transition| transition.left_clip_id == clip.id)
                .map(Transition::overlap_after_end)
                .sum();
            if before_start.saturating_add(after_end) > clip.duration {
                return Err(CoreError::validation(format!(
                    "transitions on clip {} overlap beyond its duration",
                    clip.id
                )));
            }
        }
        Ok(())
    }

    fn validate_transition_handles(
        &self,
        left: &Clip,
        right: &Clip,
        need_left_tail: TimeUs,
        need_right_head: TimeUs,
    ) -> Result<(), CoreError> {
        if need_left_tail > 0
            && let Some((_, tail)) = self.clip_handles(left)?
            && tail < need_left_tail
        {
            return Err(CoreError::validation(
                "transition exceeds left clip available tail handle",
            ));
        }
        if need_right_head > 0
            && let Some((head, _)) = self.clip_handles(right)?
            && head < need_right_head
        {
            return Err(CoreError::validation(
                "transition exceeds right clip available head handle",
            ));
        }
        Ok(())
    }

    /// Returns `(head, tail)` timeline handles in microseconds, or `None` for static clips
    /// that hold their frame indefinitely.
    fn clip_handles(&self, clip: &Clip) -> Result<Option<(TimeUs, TimeUs)>, CoreError> {
        if matches!(clip.time_remap, TimeRemap::FreezeFrame { .. }) {
            return Ok(None);
        }
        let (source_limit, source_in, source_end) = match &clip.content {
            ClipContent::Media { asset_id } => {
                let asset = self.assets.get(asset_id).ok_or_else(|| {
                    CoreError::validation(format!("clip {} references unknown asset", clip.id))
                })?;
                if asset.kind.is_static() {
                    return Ok(None);
                }
                (
                    asset.metadata.duration_us,
                    clip.source_in,
                    clip.source_end().ok_or_else(|| {
                        CoreError::validation(format!("clip {} source range overflows", clip.id))
                    })?,
                )
            }
            ClipContent::Text(_) | ClipContent::Adjustment => return Ok(None),
            ClipContent::Compound { compound_id } => {
                let timeline = self.compounds.get(compound_id).ok_or_else(|| {
                    CoreError::validation(format!(
                        "clip {} references unknown compound {compound_id}",
                        clip.id
                    ))
                })?;
                (
                    max_timeline_end(timeline),
                    clip.source_in,
                    clip.source_end().ok_or_else(|| {
                        CoreError::validation(format!("clip {} source range overflows", clip.id))
                    })?,
                )
            }
        };
        let reversed = clip.time_remap.is_reversed();
        let available_head = if reversed {
            source_limit.saturating_sub(source_end)
        } else {
            source_in.max(0)
        };
        let available_tail = if reversed {
            source_in.max(0)
        } else {
            source_limit.saturating_sub(source_end)
        };
        match &clip.time_remap {
            TimeRemap::Constant { speed, .. } => {
                if !speed.is_finite() || *speed <= 0.0 {
                    return Err(CoreError::validation(format!(
                        "clip {} has invalid constant speed",
                        clip.id
                    )));
                }
                Ok(Some((
                    ((available_head.max(0) as f64) / *speed).floor().max(0.0) as TimeUs,
                    ((available_tail.max(0) as f64) / *speed).floor().max(0.0) as TimeUs,
                )))
            }
            TimeRemap::SpeedCurve { curve, .. } => {
                let start_speed = curve.speed_at(0);
                if !start_speed.is_finite() || start_speed <= 0.0 {
                    return Err(CoreError::validation(format!(
                        "clip {} has invalid speed curve",
                        clip.id
                    )));
                }
                let head = ((available_head.max(0) as f64) / start_speed)
                    .floor()
                    .max(0.0) as TimeUs;
                let base_source = curve.integral_us(clip.duration).ok_or_else(|| {
                    CoreError::validation(format!("clip {} source range overflows", clip.id))
                })?;
                let limit = base_source
                    .checked_add(available_tail.max(0))
                    .ok_or_else(|| {
                        CoreError::validation(format!("clip {} handle range overflows", clip.id))
                    })?;
                let absolute = curve.inverse_integral_us(limit).ok_or_else(|| {
                    CoreError::validation(format!("clip {} handle range overflows", clip.id))
                })?;
                let tail = absolute.saturating_sub(clip.duration).max(0);
                Ok(Some((head, tail)))
            }
            TimeRemap::FreezeFrame { .. } => Ok(None),
        }
    }

    fn validate_audio_crossfades(&self, track: &Track) -> Result<(), CoreError> {
        let mut previous_handle = 0;
        for (index, left) in track.clips.iter().enumerate() {
            let Some(transition) = &left.audio.crossfade_out else {
                previous_handle = 0;
                continue;
            };
            let Some(right) = track.clips.get(index + 1) else {
                return Err(CoreError::validation("audio crossfade has no next clip"));
            };
            if track.kind != TrackKind::Audio
                || right.id != transition.next_clip_id
                || left.timeline_end() != right.timeline_start
            {
                return Err(CoreError::validation(
                    "audio crossfade needs touching adjacent clips on one audio track",
                ));
            }
            let (before, after) = transition.lengths();
            if before.saturating_add(previous_handle) > left.duration || after > right.duration {
                return Err(CoreError::validation(
                    "audio crossfades overlap or exceed clip durations",
                ));
            }
            previous_handle = after;
            let left_limit = self.clip_source_limit(left).ok_or_else(|| {
                CoreError::validation("audio crossfade requires a media or compound clip")
            })?;
            let right_limit = self.clip_source_limit(right).ok_or_else(|| {
                CoreError::validation("audio crossfade requires a media or compound clip")
            })?;
            let left_total = left
                .time_remap
                .source_duration_us(left.duration)
                .ok_or_else(|| CoreError::validation("audio crossfade source range overflows"))?;
            let left_extended = left
                .duration
                .checked_add(after)
                .and_then(|duration| left.time_remap.source_duration_us(duration))
                .ok_or_else(|| CoreError::validation("audio crossfade source range overflows"))?;
            let left_ok = if left.time_remap.is_reversed() {
                left.source_in
                    .checked_add(left_total)
                    .and_then(|end| end.checked_sub(left_extended))
                    .is_some_and(|start| start >= 0)
            } else {
                left.source_in
                    .checked_add(left_extended)
                    .is_some_and(|end| end <= left_limit)
            };
            let right_total = right
                .time_remap
                .source_duration_us(right.duration)
                .ok_or_else(|| CoreError::validation("audio crossfade source range overflows"))?;
            let right_before = right
                .time_remap
                .source_before_start_us(before)
                .ok_or_else(|| CoreError::validation("audio crossfade source range overflows"))?;
            let right_ok = if right.time_remap.is_reversed() {
                right
                    .source_in
                    .checked_add(right_total)
                    .and_then(|end| end.checked_add(right_before))
                    .is_some_and(|end| end <= right_limit)
            } else {
                right
                    .source_in
                    .checked_sub(right_before)
                    .is_some_and(|start| start >= 0)
            };
            if !left_ok || !right_ok {
                return Err(CoreError::validation(
                    "audio crossfade requires source samples on both sides of the edit",
                ));
            }
        }
        Ok(())
    }

    fn clip_source_limit(&self, clip: &Clip) -> Option<TimeUs> {
        match &clip.content {
            ClipContent::Media { asset_id } => self
                .assets
                .get(asset_id)
                .map(|asset| asset.metadata.duration_us),
            ClipContent::Compound { compound_id } => {
                self.compounds.get(compound_id).map(max_timeline_end)
            }
            ClipContent::Text(_) | ClipContent::Adjustment => None,
        }
    }

    fn validate_clip(&self, track_kind: TrackKind, clip: &Clip) -> Result<(), CoreError> {
        if clip.id.as_str().is_empty() {
            return Err(CoreError::validation("clip id must not be empty"));
        }
        if clip.timeline_start < 0 {
            return Err(CoreError::validation(format!(
                "clip {} has negative timeline_start",
                clip.id
            )));
        }
        if clip.duration <= 0 {
            return Err(CoreError::validation(format!(
                "clip {} must have positive duration",
                clip.id
            )));
        }
        if clip.timeline_start.checked_add(clip.duration).is_none() {
            return Err(CoreError::validation(format!(
                "clip {} timeline range overflows TimeUs",
                clip.id
            )));
        }
        clip.time_remap.validate()?;
        if let TimeRemap::FreezeFrame { source_time_us } = &clip.time_remap {
            match &clip.content {
                ClipContent::Media { asset_id } => {
                    let asset = self
                        .assets
                        .get(asset_id)
                        .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
                    if *source_time_us > asset.metadata.duration_us {
                        return Err(CoreError::validation(format!(
                            "freeze frame source_time_us {source_time_us} exceeds asset {} duration {}",
                            asset.id, asset.metadata.duration_us
                        )));
                    }
                }
                _ => {
                    return Err(CoreError::validation(
                        "freeze frame time remap requires a media asset",
                    ));
                }
            }
        }
        if clip
            .link_group
            .as_ref()
            .is_some_and(|group| group.as_str().is_empty())
        {
            return Err(CoreError::validation(format!(
                "clip {} has an empty link_group",
                clip.id
            )));
        }
        clip.transform.validate(clip.duration)?;
        clip.crop.validate()?;
        if clip.video_fade_in_us < 0 || clip.video_fade_out_us < 0 {
            return Err(CoreError::validation(format!(
                "clip {} video fades must be non-negative",
                clip.id
            )));
        }
        clip.layer_params.validate(clip.duration)?;
        clip.mask
            .as_ref()
            .map_or(Ok(()), |mask| mask.validate(clip.duration))?;
        clip.audio.validate(clip.duration)?;
        validate_time_stretch(clip)?;
        self.validate_effects(clip)?;
        match &clip.content {
            ClipContent::Media { asset_id } => {
                self.validate_media_clip(track_kind, clip, asset_id)?;
            }
            ClipContent::Text(text) => validate_text_clip(track_kind, clip, text)?,
            ClipContent::Adjustment => {
                if !matches!(track_kind, TrackKind::Video | TrackKind::OverlayText) {
                    return Err(CoreError::validation(format!(
                        "adjustment clip {} is only allowed on Video and Overlay/Text tracks",
                        clip.id
                    )));
                }
                if clip.source_in != 0 {
                    return Err(CoreError::validation(format!(
                        "adjustment clip {} must keep source_in at 0",
                        clip.id
                    )));
                }
            }
            ClipContent::Compound { compound_id } => {
                if !matches!(track_kind, TrackKind::Video | TrackKind::Audio) {
                    return Err(CoreError::validation(format!(
                        "compound clip {} is only allowed on Video and Audio tracks",
                        clip.id
                    )));
                }
                if clip.source_in < 0 {
                    return Err(CoreError::validation(format!(
                        "clip {} has negative source_in",
                        clip.id
                    )));
                }
                let timeline = self.compounds.get(compound_id).ok_or_else(|| {
                    CoreError::validation(format!(
                        "clip {} references unknown compound {compound_id}",
                        clip.id
                    ))
                })?;
                let source_end = clip.source_end().ok_or_else(|| {
                    CoreError::validation(format!("clip {} source range overflows", clip.id))
                })?;
                let nested_end = max_timeline_end(timeline);
                if source_end > nested_end {
                    return Err(CoreError::validation(format!(
                        "compound clip {} source_end {source_end} exceeds nested timeline end {nested_end}",
                        clip.id
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_media_clip(
        &self,
        track_kind: TrackKind,
        clip: &Clip,
        asset_id: &AssetId,
    ) -> Result<(), CoreError> {
        let asset = self
            .assets
            .get(asset_id)
            .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
        let compatible = match track_kind {
            TrackKind::Video => asset.kind.is_visual(),
            TrackKind::Audio => matches!(asset.kind, AssetKind::Video | AssetKind::Audio),
            TrackKind::OverlayText => false,
        };
        if !compatible {
            return Err(CoreError::validation(format!(
                "clip {} with {:?} asset cannot be placed on {:?} track",
                clip.id, asset.kind, track_kind
            )));
        }
        if track_kind == TrackKind::Audio
            && !asset.metadata.has_audio_stream(clip.audio.stream_index)
        {
            return Err(CoreError::validation(format!(
                "clip {} references missing audio stream_index {} on asset {}",
                clip.id, clip.audio.stream_index, asset.id
            )));
        }
        if asset.kind.is_static() {
            if clip.source_in != 0 {
                return Err(CoreError::validation(format!(
                    "static clip {} must keep source_in at 0",
                    clip.id
                )));
            }
            return Ok(());
        }
        if clip.source_in < 0 {
            return Err(CoreError::validation(format!(
                "clip {} has negative source_in",
                clip.id
            )));
        }
        let source_end = clip.source_end().ok_or_else(|| {
            CoreError::validation(format!("clip {} source range overflows", clip.id))
        })?;
        if source_end > asset.metadata.duration_us {
            return Err(CoreError::validation(format!(
                "clip {} source range [{}; {}] exceeds asset {} duration {}",
                clip.id, clip.source_in, source_end, asset.id, asset.metadata.duration_us
            )));
        }
        Ok(())
    }
}

const MAX_COMPOUND_DEPTH: usize = 8;

fn max_timeline_end(timeline: &Timeline) -> TimeUs {
    timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .map(|clip| clip.timeline_end())
        .max()
        .unwrap_or(0)
}

fn compound_depth(
    compound_id: &CompoundId,
    edges: &BTreeMap<CompoundId, BTreeSet<CompoundId>>,
    state: &mut BTreeMap<CompoundId, u8>,
    depths: &mut BTreeMap<CompoundId, usize>,
) -> Result<usize, CoreError> {
    if let Some(depth) = depths.get(compound_id) {
        return Ok(*depth);
    }
    match state.get(compound_id).copied().unwrap_or(0) {
        1 => {
            return Err(CoreError::validation(format!(
                "compound reference cycle at {compound_id}"
            )));
        }
        2 => {
            return Ok(*depths.get(compound_id).unwrap_or(&1));
        }
        _ => {}
    }
    state.insert(compound_id.clone(), 1);
    let mut depth = 1;
    if let Some(children) = edges.get(compound_id) {
        for child in children {
            let child_depth = compound_depth(child, edges, state, depths)?;
            depth = depth.max(child_depth.saturating_add(1));
        }
    }
    state.insert(compound_id.clone(), 2);
    depths.insert(compound_id.clone(), depth);
    Ok(depth)
}

fn validate_time_stretch(clip: &Clip) -> Result<(), CoreError> {
    if clip.audio.time_stretch != AudioTimeStretch::PitchPreserved {
        return Ok(());
    }
    match &clip.time_remap {
        TimeRemap::Constant {
            speed,
            reverse: false,
        } if (0.125..=8.0).contains(speed) => Ok(()),
        _ => Err(CoreError::validation(
            "pitch-preserving stretch requires TimeRemap::Constant in 0.125×..8× without reverse",
        )),
    }
}

fn validate_text_clip(
    track_kind: TrackKind,
    clip: &Clip,
    text: &TextClipData,
) -> Result<(), CoreError> {
    if track_kind != TrackKind::OverlayText {
        return Err(CoreError::validation(format!(
            "text clip {} is only allowed on Overlay/Text tracks",
            clip.id
        )));
    }
    if clip.source_in != 0 {
        return Err(CoreError::validation(format!(
            "text clip {} must keep source_in at 0",
            clip.id
        )));
    }
    text.style.validate()?;
    let mut previous_end: Option<TimeUs> = None;
    for word in &text.words {
        if word.text.trim().is_empty() {
            return Err(CoreError::validation(format!(
                "word in clip {} must have non-empty text",
                clip.id
            )));
        }
        if word.start_us < 0 || word.end_us <= word.start_us || word.end_us > clip.duration {
            return Err(CoreError::validation(format!(
                "word timing [{}; {}] in clip {} must be a non-empty interval inside [0; {}]",
                word.start_us, word.end_us, clip.id, clip.duration
            )));
        }
        if let Some(previous) = previous_end
            && word.start_us < previous
        {
            return Err(CoreError::validation(format!(
                "word timings in clip {} overlap or are unsorted",
                clip.id
            )));
        }
        previous_end = Some(word.end_us);
    }
    Ok(())
}

/// Helper used by tests and hosts to build an online asset without a probe round-trip.
pub fn online_asset(mut asset: Asset) -> Asset {
    asset.status = AssetStatus::Online;
    asset
}

/// Helper to construct a [`Vec2`] from plain floats.
pub fn vec2(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y)
}

fn validate_unique_ids(project: &Project) -> Result<(), CoreError> {
    let mut track_ids = BTreeSet::new();
    let mut clip_ids = BTreeSet::new();
    let mut effect_ids = BTreeSet::new();
    let mut transition_ids = BTreeSet::new();
    for timeline in std::iter::once(&project.timeline).chain(project.compounds.values()) {
        for track in &timeline.tracks {
            if !track_ids.insert(track.id.clone()) {
                return Err(CoreError::DuplicateId {
                    kind: "track",
                    id: track.id.to_string(),
                });
            }
            for transition in &track.transitions {
                if !transition_ids.insert(transition.id.clone()) {
                    return Err(CoreError::DuplicateId {
                        kind: "transition",
                        id: transition.id.to_string(),
                    });
                }
            }
            for clip in &track.clips {
                if !clip_ids.insert(clip.id.clone()) {
                    return Err(CoreError::DuplicateId {
                        kind: "clip",
                        id: clip.id.to_string(),
                    });
                }
                for effect in &clip.effects {
                    if !effect_ids.insert(effect.id.clone()) {
                        return Err(CoreError::DuplicateId {
                            kind: "effect",
                            id: effect.id.to_string(),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

/// Classification of a committed project snapshot relative to the previous one for the audio
/// playback worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectAudioUpdateKind {
    /// Only visual tracks or other audio-irrelevant state changed; the audio stream is untouched.
    VisualOnly,
    /// Only live-adjustable audio mix parameters (`Track.gain_db`, static `Clip.audio.volume`)
    /// changed. The DSP graph and timing stay intact.
    AudioParamsOnly,
    /// Audio timing, clips, routing, effects, referenced assets or master configuration changed.
    StructuralAudio,
}

/// Returns `true` when two projects are identical after ignoring live-adjustable audio mix
/// parameters (`Track.gain_db` and `Clip.audio.volume`). Callers can skip rebuilding visual
/// previews and re-anchoring playback for commits that only touch these values.
#[must_use]
pub fn projects_equivalent_ignoring_audio_mix_params(previous: &Project, next: &Project) -> bool {
    if previous == next {
        return true;
    }
    fn normalized(mut project: Project) -> Project {
        for track in &mut project.timeline.tracks {
            let track = Arc::make_mut(track);
            track.gain_db = 0.0;
            for clip in &mut track.clips {
                let clip = Arc::make_mut(clip);
                if matches!(clip.audio.volume, Animated::Static(_)) {
                    clip.audio.volume = Animated::Static(1.0);
                }
            }
        }
        project
    }
    normalized(previous.clone()) == normalized(next.clone())
}

fn audio_project_view(
    project: &Project,
    ignore_mix_params: bool,
    window: Option<(TimeUs, TimeUs)>,
) -> Project {
    let mut assets = BTreeMap::new();
    let mut tracks = Vec::new();
    for track in &project.timeline.tracks {
        if track.kind != TrackKind::Audio {
            continue;
        }
        let mut view = (**track).clone();
        view.name.clear();
        view.color = None;
        view.locked = false;
        view.hidden = false;
        view.transitions.clear();
        if let Some((window_start, window_end)) = window {
            view.clips.retain(|clip| {
                clip.timeline_start < window_end && clip.timeline_end() > window_start
            });
        }
        if ignore_mix_params {
            view.gain_db = 0.0;
            for clip in &mut view.clips {
                let clip = Arc::make_mut(clip);
                if matches!(clip.audio.volume, Animated::Static(_)) {
                    clip.audio.volume = Animated::Static(1.0);
                }
            }
        }
        for clip in &view.clips {
            if let Some(asset_id) = clip.asset_id()
                && let Some(asset) = project.assets.get(asset_id)
            {
                assets.insert(asset_id.clone(), Arc::clone(asset));
            }
        }
        tracks.push(Arc::new(view));
    }
    Project {
        schema_version: project.schema_version,
        metadata: ProjectMetadata::default(),
        canvas: CanvasSettings {
            width: 2,
            height: 2,
            fps: Rational::new(1, 1),
            sample_rate: project.canvas.sample_rate,
            color_space: ColorSpace::Bt709,
        },
        assets,
        timeline: Timeline {
            work_area: None,
            tracks,
        },
        compounds: BTreeMap::new(),
        bins: Vec::new(),
        audio_master: project.audio_master,
    }
}

/// Returns `true` when the audible result of both projects is identical: only visual tracks and
/// other audio-irrelevant state may differ. Editing or moving video/text clips therefore never
/// requires touching the audio playback worker.
#[must_use]
pub fn projects_equivalent_for_audio(previous: &Project, next: &Project) -> bool {
    if previous == next {
        return true;
    }
    audio_project_view(previous, false, None) == audio_project_view(next, false, None)
}

/// Returns `true` when the audible result is identical after ignoring live-adjustable mix
/// parameters, so only track gain or static clip volume changed on affected audio tracks.
#[must_use]
pub fn projects_equivalent_for_audio_ignoring_mix_params(
    previous: &Project,
    next: &Project,
) -> bool {
    if previous == next {
        return true;
    }
    audio_project_view(previous, true, None) == audio_project_view(next, true, None)
}

/// Classifies a committed snapshot for the playback worker.
#[must_use]
pub fn classify_project_audio_update(previous: &Project, next: &Project) -> ProjectAudioUpdateKind {
    if previous == next || projects_equivalent_for_audio(previous, next) {
        ProjectAudioUpdateKind::VisualOnly
    } else if projects_equivalent_for_audio_ignoring_mix_params(previous, next) {
        ProjectAudioUpdateKind::AudioParamsOnly
    } else {
        ProjectAudioUpdateKind::StructuralAudio
    }
}

/// Returns `true` when structural audio changes between two projects intersect the playback
/// window `[window_start_us, window_end_us)`. Clip changes entirely outside the window and
/// edits to audio assets not used inside it do not require a crossfade at the playhead.
#[must_use]
pub fn audio_project_change_touches_window(
    previous: &Project,
    next: &Project,
    window_start_us: TimeUs,
    window_end_us: TimeUs,
) -> bool {
    if previous == next {
        return false;
    }
    if window_start_us >= window_end_us {
        return true;
    }
    audio_project_view(previous, false, Some((window_start_us, window_end_us)))
        != audio_project_view(next, false, Some((window_start_us, window_end_us)))
}

impl Project {
    fn validate_effects(&self, clip: &Clip) -> Result<(), CoreError> {
        let mut seen = BTreeSet::new();
        for effect in &clip.effects {
            effect.validate(clip.duration)?;
            if let EffectKind::ColorGrade {
                lut_asset_id: Some(lut_id),
                ..
            } = &effect.kind
            {
                let asset = self
                    .assets
                    .get(lut_id)
                    .ok_or_else(|| CoreError::UnknownAsset(lut_id.clone()))?;
                if asset.kind != AssetKind::Lut {
                    return Err(CoreError::validation(format!(
                        "color_grade lut_asset_id {lut_id} must reference a lut asset, found {:?}",
                        asset.kind
                    )));
                }
            }
            if !seen.insert(effect.id.clone()) {
                return Err(CoreError::DuplicateId {
                    kind: "effect",
                    id: effect.id.to_string(),
                });
            }
        }
        Ok(())
    }
}

fn validate_track_sequence(track: &Track) -> Result<(), CoreError> {
    for pair in track.clips.windows(2) {
        let Some(previous) = pair.first() else {
            continue;
        };
        let Some(current) = pair.get(1) else {
            continue;
        };
        if current.timeline_start < previous.timeline_start {
            return Err(CoreError::validation(format!(
                "clips on track {} must be sorted by timeline_start",
                track.id
            )));
        }
        if previous.timeline_end() > current.timeline_start {
            return Err(CoreError::Overlap {
                track_id: track.id.clone(),
            });
        }
    }
    Ok(())
}
