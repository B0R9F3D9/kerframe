//! Clip content, time remapping, text and audio parameters.

use crate::animation::trim_audio_volume_end;
use serde::{Deserialize, Serialize};

use crate::animation::Animated;
use crate::audio_dsp::{AudioEffect, AudioTimeStretch};
use crate::effects::Effect;
use crate::error::CoreError;
use crate::geometry::{Crop, LayerParams, Mask, Rgba, Transform, finite_in_range};
use crate::ids::{AssetId, ClipId, CompoundId, EffectId, LinkGroupId};
use crate::time::{TimeUs, scale_time_us};

/// Which edge of a clip `TrimClip` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrimEdge {
    Start,
    End,
}

impl TrimEdge {
    #[must_use]
    pub fn clip_time(self, clip: &Clip) -> TimeUs {
        match self {
            Self::Start => clip.timeline_start,
            Self::End => clip.timeline_end(),
        }
    }
}

/// Upper bound accepted for `Constant.speed` and `SpeedCurve` knots to keep time arithmetic finite.
pub const MAX_CLIP_SPEED: f64 = 1000.0;

/// Word-level timing relative to the start of a text clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WordTiming {
    pub text: String,
    pub start_us: TimeUs,
    pub end_us: TimeUs,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
    pub(super) fn validate(&self) -> Result<(), CoreError> {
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum AudioChannelMode {
    #[default]
    Stereo,
    MonoMix,
    LeftOnly,
    RightOnly,
}

/// Shape of the overlap between two touching audio clips.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum CrossfadeCurve {
    #[default]
    EqualPower,
    Linear,
    Exponential,
}

/// An outgoing transition to the next clip on the same audio track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
            volume: trim_audio_volume_end(&self.volume, new_duration_us),
            ..self.clone()
        }
    }

    pub(super) fn validate(&self, duration_us: TimeUs) -> Result<(), CoreError> {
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClipContent {
    Media { asset_id: AssetId },
    Text(TextClipData),
    Adjustment,
    Compound { compound_id: CompoundId },
}

/// One control point `(time_us, speed)` of a piecewise-linear speed curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SpeedPoint {
    #[serde(default)]
    pub time_us: TimeUs,
    #[serde(default = "default_speed")]
    pub speed: f64,
}

/// Piecewise-linear speed function over clip-local timeline time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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

/// A timeline clip with tagged content, time remapping and optional mask.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
