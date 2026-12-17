//! Project data model and validation: `Project`, `ProjectMetadata`, `CanvasSettings`, `Asset`,
//! `AssetMetadata`, `Timeline`, `Track`, `Clip`, text/audio clip data and color metadata.
//!
//! Validation enforces even positive canvas dimensions, clip/source bounds, non-overlapping
//! sorted clips on each track, global ID uniqueness, channel compatibility and exact
//! `asset_id`/`text` exclusivity for clips.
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
use crate::ids::{AssetId, ClipId, EffectId, TrackId};
use crate::time::{Rational, TimeUs, scale_time_us};

pub const SCHEMA_VERSION: u32 = 1;

/// Upper bound accepted for `Clip::speed` to keep time arithmetic finite.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    #[default]
    Video,
    Audio,
    OverlayText,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_effects: Vec<AudioEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ducking: Option<Ducking>,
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
            audio_effects: Vec::new(),
            ducking: None,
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

/// A timeline clip: either a media clip (`asset_id`) or an inline text clip (`text`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: ClipId,
    #[serde(default)]
    pub asset_id: Option<AssetId>,
    #[serde(default)]
    pub text: Option<TextClipData>,
    pub timeline_start: TimeUs,
    #[serde(default)]
    pub source_in: TimeUs,
    pub duration: TimeUs,
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub transform: Transform,
    #[serde(default)]
    pub crop: Crop,
    #[serde(default)]
    pub layer_params: LayerParams,
    #[serde(default)]
    pub effects: Vec<Effect>,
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
    pub fn new_media(
        id: ClipId,
        asset_id: AssetId,
        timeline_start: TimeUs,
        source_in: TimeUs,
        duration: TimeUs,
    ) -> Self {
        Self {
            id,
            asset_id: Some(asset_id),
            text: None,
            timeline_start,
            source_in,
            duration,
            speed: 1.0,
            enabled: true,
            transform: Transform::default(),
            crop: Crop::default(),
            layer_params: LayerParams::default(),
            effects: Vec::new(),
            audio: AudioParams::default(),
        }
    }

    pub fn new_text(
        id: ClipId,
        text: TextClipData,
        timeline_start: TimeUs,
        duration: TimeUs,
    ) -> Self {
        let mut clip =
            Self::new_media(id, AssetId::new(String::new()), timeline_start, 0, duration);
        clip.asset_id = None;
        clip.text = Some(text);
        clip
    }

    pub fn timeline_end(&self) -> TimeUs {
        self.timeline_start.saturating_add(self.duration)
    }

    pub fn is_text(&self) -> bool {
        self.text.is_some()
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
    pub audio_master: AudioMaster,
}

impl Project {
    pub fn new(canvas: CanvasSettings) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            metadata: ProjectMetadata::default(),
            canvas,
            assets: BTreeMap::new(),
            timeline: Timeline::default(),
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
        for (asset_id, asset) in &self.assets {
            if asset_id != &asset.id {
                return Err(CoreError::validation(format!(
                    "asset map key {asset_id} does not match asset.id {}",
                    asset.id
                )));
            }
            asset.validate()?;
        }
        validate_unique_ids(self)?;
        for track in &self.timeline.tracks {
            self.validate_track(track)?;
        }
        audio_dsp_levels(self)?;
        Ok(())
    }

    fn validate_track(&self, track: &Track) -> Result<(), CoreError> {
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
        self.validate_audio_crossfades(track)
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
            let source_end = left
                .duration
                .checked_add(after)
                .and_then(|duration| scale_time_us(duration, left.speed))
                .and_then(|consumed| left.source_in.checked_add(consumed));
            let handle_start = scale_time_us(before, right.speed)
                .and_then(|consumed| right.source_in.checked_sub(consumed));
            let source_len = left
                .asset_id
                .as_ref()
                .and_then(|id| self.find_asset(id))
                .map(|asset| asset.metadata.duration_us);
            if source_end
                .zip(source_len)
                .is_none_or(|(end, len)| end > len)
                || handle_start.is_none_or(|start| start < 0)
            {
                return Err(CoreError::validation(
                    "audio crossfade requires source samples on both sides of the edit",
                ));
            }
        }
        Ok(())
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
        if !clip.speed.is_finite() || clip.speed <= 0.0 || clip.speed > MAX_CLIP_SPEED {
            return Err(CoreError::validation(format!(
                "clip {} speed must be finite and within (0.0; {MAX_CLIP_SPEED}]",
                clip.id
            )));
        }
        if clip.asset_id.is_some() == clip.text.is_some() {
            return Err(CoreError::validation(format!(
                "clip {} must have exactly one of asset_id or text",
                clip.id
            )));
        }
        clip.transform.validate(clip.duration)?;
        clip.crop.validate()?;
        clip.layer_params.validate(clip.duration)?;
        clip.audio.validate(clip.duration)?;
        clip.audio.time_stretch.validate_speed(clip.speed)?;
        self.validate_effects(clip)?;
        if let Some(text) = &clip.text {
            validate_text_clip(track_kind, clip, text)?;
        }
        if let Some(asset_id) = &clip.asset_id {
            self.validate_media_clip(track_kind, clip, asset_id)?;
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
            TrackKind::Video | TrackKind::OverlayText => asset.kind.is_visual(),
            TrackKind::Audio => matches!(asset.kind, AssetKind::Video | AssetKind::Audio),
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
        let consumed = scale_time_us(clip.duration, clip.speed).ok_or_else(|| {
            CoreError::validation(format!("clip {} source range overflows", clip.id))
        })?;
        let source_end = clip.source_in.checked_add(consumed).ok_or_else(|| {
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
    for track in &project.timeline.tracks {
        if !track_ids.insert(track.id.clone()) {
            return Err(CoreError::DuplicateId {
                kind: "track",
                id: track.id.to_string(),
            });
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
    Ok(())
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
