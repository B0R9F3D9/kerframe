//! Inspector and color-picker message payloads.

use kerframe_core::{ClipId, EffectId, EffectParam, TrackId};
use kerframe_design::widgets::color_picker::ColorPickerEvent as DesignColorPickerEvent;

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
    Vignette,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskParam {
    CenterX,
    CenterY,
    Width,
    Height,
    Angle,
    Feather,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MaskField {
    pub source_space: bool,
    pub clip_id: ClipId,
    pub effect_id: Option<EffectId>,
    pub param: MaskParam,
}

/// Numeric/scrubbable inspector target bound to the selected clip, track or master bus.
#[derive(Clone, Debug, PartialEq)]
pub enum InspectorField {
    Mask(MaskField),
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

/// Inspector color field that can own the open color picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColorPickerTarget {
    Border(ClipId),
    Text(ClipId),
    EffectKey {
        clip_id: ClipId,
        effect_id: EffectId,
    },
}

pub type HexColorTarget = ColorPickerTarget;

pub type ColorPickerEvent = DesignColorPickerEvent<ColorPickerTarget>;
