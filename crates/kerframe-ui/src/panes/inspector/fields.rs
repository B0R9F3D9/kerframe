//! Inspector field, effect and formatting value helpers.

use super::{
    Animated, Arc, AudioChannelMode, AudioEffect, AudioEffectKind, AudioTimeStretch, BlendMode,
    Clip, ClipContent, ClipId, ColorMatrix, ColorMetadata, ColorPrimaries, ColorRange, Ducking,
    EditCommand, EditSource, Effect, EffectId, EffectKind, EffectParam, HexColorTarget,
    InspectorEffectKind, InspectorField, InspectorHost, Message, Project, PropertyChange, Rgba,
    Task, TextClipData, TimeRemap, Track, TrackId, Transaction, TransferFunction,
};

pub(crate) fn linear_to_db(volume: f32) -> f32 {
    if !volume.is_finite() || volume <= 0.0 {
        return -96.0;
    }
    (20.0 * volume.log10()).clamp(-96.0, 24.0)
}

pub(crate) fn db_to_linear(db: f32) -> f32 {
    if db <= -96.0 {
        return 0.0;
    }
    10_f32.powf(db / 20.0).clamp(0.0, 16.0)
}

pub(crate) fn micro_fade_us(ms: f32) -> i64 {
    if ms < 2.5 {
        0
    } else {
        ((ms.clamp(5.0, 20.0)) * 1000.0).round() as i64
    }
}

pub(crate) fn rgba_channel_mut(color: &mut Rgba, channel: usize) -> Option<&mut f32> {
    match channel {
        0 => Some(&mut color.r),
        1 => Some(&mut color.g),
        2 => Some(&mut color.b),
        3 => Some(&mut color.a),
        _ => None,
    }
}

pub(crate) fn update_clip(
    project: &mut Project,
    clip_id: &ClipId,
    apply: impl FnOnce(&mut Clip),
) -> bool {
    let Some((track, clip_index, _)) = project.find_clip(clip_id) else {
        return false;
    };
    let Some(track_index) = project
        .timeline
        .tracks
        .iter()
        .position(|candidate| candidate.id == track.id)
    else {
        return false;
    };
    let Some(track) = project.track_mut(track_index) else {
        return false;
    };
    let Some(slot) = track.clips.get_mut(clip_index) else {
        return false;
    };
    apply(Arc::make_mut(slot));
    true
}

pub(crate) fn update_track(
    project: &mut Project,
    track_id: &TrackId,
    apply: impl FnOnce(&mut Track),
) -> bool {
    let Some((track_index, _)) = project.find_track(track_id) else {
        return false;
    };
    let Some(track) = project.track_mut(track_index) else {
        return false;
    };
    apply(track);
    true
}

pub(crate) fn effect_param_range(param: EffectParam) -> (f32, f32) {
    match param {
        EffectParam::Amount => (0., 1.),
        EffectParam::Midpoint | EffectParam::Feather => (0., 2.),
        EffectParam::Radius | EffectParam::Blur => (0.0, 256.0),
        EffectParam::OffsetX | EffectParam::OffsetY => (-1024.0, 1024.0),
        EffectParam::Opacity
        | EffectParam::Similarity
        | EffectParam::Smoothness
        | EffectParam::Spill => (0.0, 1.0),
        EffectParam::Exposure => (-10.0, 10.0),
        EffectParam::Contrast | EffectParam::Saturation => (0.0, 4.0),
        EffectParam::Temperature | EffectParam::Tint => (-1.0, 1.0),
        EffectParam::Lift => (-1.0, 1.0),
        EffectParam::Gamma => (0.1, 4.0),
        EffectParam::Gain => (0.0, 4.0),
    }
}

pub(crate) fn set_audio_effect_param(
    effect: &mut AudioEffect,
    param: usize,
    value: f32,
) -> Option<()> {
    match effect {
        AudioEffect::Eq3Band {
            low_db,
            mid_db,
            high_db,
        } => match param {
            0 => *low_db = value,
            1 => *mid_db = value,
            2 => *high_db = value,
            _ => return None,
        },
        AudioEffect::Compressor {
            threshold_db,
            ratio,
            attack_ms,
            release_ms,
        } => match param {
            0 => *threshold_db = value,
            1 => *ratio = value,
            2 => *attack_ms = value,
            3 => *release_ms = value,
            _ => return None,
        },
        AudioEffect::NoiseGate {
            threshold_db,
            reduction_db,
            attack_ms,
            release_ms,
        } => match param {
            0 => *threshold_db = value,
            1 => *reduction_db = value,
            2 => *attack_ms = value,
            3 => *release_ms = value,
            _ => return None,
        },
        AudioEffect::PeakLimiter {
            ceiling_dbfs,
            release_ms,
            ..
        } => match param {
            0 => *ceiling_dbfs = value,
            1 => *release_ms = value,
            _ => return None,
        },
    }
    Some(())
}

#[must_use]
pub(crate) fn audio_effect_name(effect: &AudioEffect) -> &'static str {
    match effect {
        AudioEffect::Eq3Band { .. } => "3-Band EQ",
        AudioEffect::Compressor { .. } => "Compressor",
        AudioEffect::NoiseGate { .. } => "Noise Gate",
        AudioEffect::PeakLimiter { .. } => "Peak Limiter",
    }
}

#[must_use]
pub(crate) fn audio_effect_default(kind: AudioEffectKind) -> AudioEffect {
    match kind {
        AudioEffectKind::Eq3Band => AudioEffect::Eq3Band {
            low_db: 0.0,
            mid_db: 0.0,
            high_db: 0.0,
        },
        AudioEffectKind::Compressor => AudioEffect::Compressor {
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 10.0,
            release_ms: 100.0,
        },
        AudioEffectKind::NoiseGate => AudioEffect::NoiseGate {
            threshold_db: -40.0,
            reduction_db: 20.0,
            attack_ms: 5.0,
            release_ms: 100.0,
        },
        AudioEffectKind::PeakLimiter => AudioEffect::PeakLimiter {
            ceiling_dbfs: -1.0,
            release_ms: 50.0,
            lookahead_ms: 0,
        },
    }
}

#[must_use]
pub(crate) fn audio_effect_kind_label(kind: AudioEffectKind) -> &'static str {
    match kind {
        AudioEffectKind::Eq3Band => "EQ",
        AudioEffectKind::Compressor => "Compressor",
        AudioEffectKind::NoiseGate => "Noise Gate",
        AudioEffectKind::PeakLimiter => "Limiter",
    }
}

#[must_use]
pub(crate) fn inspector_effect_kind(kind: InspectorEffectKind) -> EffectKind {
    match kind {
        InspectorEffectKind::ColorGrade => EffectKind::color_grade(),
        InspectorEffectKind::ChromaKey => EffectKind::ChromaKey {
            key_color: Rgba::new(0.0, 1.0, 0.0, 1.0),
            similarity: Animated::Static(0.1),
            smoothness: Animated::Static(0.1),
            spill: Animated::Static(0.5),
        },
        InspectorEffectKind::Vignette => EffectKind::Vignette {
            amount: Animated::Static(0.5),
            midpoint: Animated::Static(0.5),
            feather: Animated::Static(0.5),
        },
        InspectorEffectKind::DualKawaseBlur => EffectKind::DualKawaseBlur {
            radius: Animated::Static(3.0),
        },
        InspectorEffectKind::DropShadow => EffectKind::DropShadow {
            offset_x: Animated::Static(4.0),
            offset_y: Animated::Static(4.0),
            blur: Animated::Static(8.0),
            opacity: Animated::Static(0.5),
        },
    }
}

#[must_use]
pub(crate) fn inspector_effect_kind_label(kind: InspectorEffectKind) -> &'static str {
    match kind {
        InspectorEffectKind::ColorGrade => "Color Grade",
        InspectorEffectKind::ChromaKey => "Chroma Key",
        InspectorEffectKind::Vignette => "Vignette",
        InspectorEffectKind::DualKawaseBlur => "Blur",
        InspectorEffectKind::DropShadow => "Drop Shadow",
    }
}

#[must_use]
pub(crate) fn effect_stage(kind: &EffectKind) -> u8 {
    match kind {
        EffectKind::ColorGrade { .. } | EffectKind::ChromaKey { .. } => 0,
        EffectKind::Vignette { .. }
        | EffectKind::DualKawaseBlur { .. }
        | EffectKind::DropShadow { .. } => 1,
    }
}

pub(crate) fn reset_effect_commands(clip: &Clip, effect: &Effect) -> Vec<EditCommand> {
    let mut builder = EffectResetBuilder::new(&clip.id, &effect.id);
    match &effect.kind {
        EffectKind::Vignette { .. } => {
            for param in [
                EffectParam::Amount,
                EffectParam::Midpoint,
                EffectParam::Feather,
            ] {
                builder.scalar(param, 0.5);
            }
        }
        EffectKind::DualKawaseBlur { .. } => {
            builder.scalar(EffectParam::Radius, 3.0);
        }
        EffectKind::DropShadow { .. } => {
            for (param, value) in [
                (EffectParam::OffsetX, 4.0),
                (EffectParam::OffsetY, 4.0),
                (EffectParam::Blur, 8.0),
                (EffectParam::Opacity, 0.5),
            ] {
                builder.scalar(param, value);
            }
        }
        EffectKind::ColorGrade { .. } => {
            for (param, value) in [
                (EffectParam::Exposure, 0.0),
                (EffectParam::Contrast, 1.0),
                (EffectParam::Saturation, 1.0),
                (EffectParam::Temperature, 0.0),
                (EffectParam::Tint, 0.0),
            ] {
                builder.scalar(param, value);
            }
            for (param, value) in [
                (EffectParam::Lift, [0.0; 3]),
                (EffectParam::Gamma, [1.0; 3]),
                (EffectParam::Gain, [1.0; 3]),
            ] {
                builder.color(param, value);
            }
            builder.clear_lut();
        }
        EffectKind::ChromaKey { .. } => {
            builder.key_color(Rgba::new(0.0, 1.0, 0.0, 1.0));
            for (param, value) in [
                (EffectParam::Similarity, 0.1),
                (EffectParam::Smoothness, 0.1),
                (EffectParam::Spill, 0.5),
            ] {
                builder.scalar(param, value);
            }
        }
    }
    builder.commands
}

pub(crate) fn hex_color_for(project: &Project, target: &HexColorTarget) -> Option<Rgba> {
    match target {
        HexColorTarget::Border(id) => Some(project.find_clip(id)?.2.layer_params.border_color),
        HexColorTarget::Text(id) => Some(project.find_clip(id)?.2.text()?.style.color),
        HexColorTarget::EffectKey { clip_id, effect_id } => {
            let clip = project.find_clip(clip_id)?.2;
            let effect = clip.effects.iter().find(|effect| &effect.id == effect_id)?;
            match &effect.kind {
                EffectKind::ChromaKey { key_color, .. } => Some(*key_color),
                _ => None,
            }
        }
    }
}

/// Replaces only the text content in a text clip.
pub(crate) fn text_content_command(
    project: &Project,
    id: &ClipId,
    text: String,
) -> Option<EditCommand> {
    let mut data = project.find_clip(id)?.2.text()?.clone();
    data.text = text;
    Some(EditCommand::SetProperty {
        change: PropertyChange::TextClip {
            clip_id: id.clone(),
            value: data,
        },
    })
}

/// Updates one boolean/choice field of a text clip without discarding the rest.
pub(crate) fn text_style_command(
    project: &Project,
    id: &ClipId,
    update: impl FnOnce(&mut kerframe_core::TextStyle),
) -> Option<EditCommand> {
    let mut data = project.find_clip(id)?.2.text()?.clone();
    update(&mut data.style);
    Some(EditCommand::SetProperty {
        change: PropertyChange::TextClip {
            clip_id: id.clone(),
            value: data,
        },
    })
}

#[must_use]
pub(crate) fn text_clip_data(clip: &Clip) -> Option<&TextClipData> {
    clip.text()
}

#[must_use]
pub(crate) fn audio_channel_mode_from_label(label: &str) -> AudioChannelMode {
    match label {
        "Mono Mix" => AudioChannelMode::MonoMix,
        "Left Only" => AudioChannelMode::LeftOnly,
        "Right Only" => AudioChannelMode::RightOnly,
        _ => AudioChannelMode::Stereo,
    }
}

#[must_use]
pub(crate) fn audio_stretch_label(stretch: AudioTimeStretch) -> &'static str {
    match stretch {
        AudioTimeStretch::Varispeed => "Varispeed",
        AudioTimeStretch::PitchPreserved => "Pitch Preserved",
    }
}

#[must_use]
pub(crate) fn pitch_preserved_compatible(remap: &TimeRemap) -> bool {
    matches!(remap, TimeRemap::Constant { speed, reverse: false } if (0.125..=8.0).contains(speed))
}

#[must_use]
pub(crate) fn ducking_source_label(name: &str) -> String {
    format!("Sidechain: {name}")
}

#[must_use]
pub(crate) fn ducking_would_cycle(project: &Project, target: &TrackId, source: &TrackId) -> bool {
    if source == target {
        return true;
    }
    let mut current = source.clone();
    for _ in 0..project.timeline.tracks.len() {
        if &current == target {
            return true;
        }
        let Some(next) = project
            .find_track(&current)
            .and_then(|(_, track)| track.ducking.as_ref())
            .map(|ducking| ducking.source_track_id.clone())
        else {
            return false;
        };
        current = next;
    }
    true
}

pub(crate) fn set_ducking(
    project: &Project,
    track_id: &TrackId,
    source_track_id: Option<TrackId>,
) -> Option<Ducking> {
    let track = project.find_track(track_id)?.1;
    match source_track_id {
        Some(source_track_id) => {
            if ducking_would_cycle(project, track_id, &source_track_id) {
                return None;
            }
            let existing = track.ducking.clone();
            Some(Ducking {
                source_track_id,
                threshold_db: existing.as_ref().map_or(-20.0, |d| d.threshold_db),
                ratio: existing.as_ref().map_or(4.0, |d| d.ratio),
                attack_ms: existing.as_ref().map_or(10.0, |d| d.attack_ms),
                release_ms: existing.as_ref().map_or(200.0, |d| d.release_ms),
            })
        }
        None => None,
    }
}

#[must_use]
pub(crate) fn format_field_value(field: &InspectorField, value: f32) -> String {
    let decimals = field.decimals();
    let mut formatted = format!("{:.*}", decimals + 1, value);
    if formatted.ends_with('0') {
        formatted.pop();
        if decimals == 0 {
            formatted.pop();
        }
    }
    formatted
}

#[must_use]
pub(crate) fn parse_field_text(text: &str) -> Option<f32> {
    let trimmed = text.trim().replace(',', ".");
    let value = trimmed.parse::<f32>().ok()?;
    value.is_finite().then_some(value)
}

pub(crate) fn blend_label(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "Normal",
        BlendMode::Add => "Add",
        BlendMode::Screen => "Screen",
        BlendMode::Multiply => "Multiply",
    }
}

pub(crate) fn blend_from_label(label: &str) -> BlendMode {
    match label {
        "Add" => BlendMode::Add,
        "Screen" => BlendMode::Screen,
        "Multiply" => BlendMode::Multiply,
        _ => BlendMode::Normal,
    }
}

pub(crate) fn time_remap_label(remap: &TimeRemap) -> String {
    match remap {
        TimeRemap::Constant { speed, reverse } => {
            format!("{speed:.2}×{}", if *reverse { " (reverse)" } else { "" })
        }
        TimeRemap::SpeedCurve { .. } => "Speed curve".to_owned(),
        TimeRemap::FreezeFrame { source_time_us } => {
            format!("Freeze @ {:.3} s", *source_time_us as f64 / 1e6)
        }
    }
}

pub(crate) fn clip_type_label(clip: &Clip) -> &'static str {
    match &clip.content {
        ClipContent::Media { .. } => "Media",
        ClipContent::Text(_) => "Text",
        ClipContent::Adjustment => "Adjustment",
        ClipContent::Compound { .. } => "Compound",
    }
}

pub(crate) fn color_primaries(color: ColorMetadata) -> &'static str {
    match color.primaries {
        ColorPrimaries::Bt709 => "BT.709",
        ColorPrimaries::Bt601 => "BT.601",
        ColorPrimaries::Bt2020 => "BT.2020",
        ColorPrimaries::DisplayP3 => "Display P3",
        ColorPrimaries::Unknown => "Unknown",
    }
}

pub(crate) fn transfer_function(color: ColorMetadata) -> &'static str {
    match color.transfer {
        TransferFunction::Bt709 => "BT.709",
        TransferFunction::Srgb => "sRGB",
        TransferFunction::Smpte2084 => "PQ (HDR10)",
        TransferFunction::Hlg => "HLG",
        TransferFunction::Unknown => "Unknown",
    }
}

pub(crate) fn color_matrix(color: ColorMetadata) -> &'static str {
    match color.matrix {
        ColorMatrix::Bt709 => "BT.709",
        ColorMatrix::Bt601 => "BT.601",
        ColorMatrix::Bt2020Ncl => "BT.2020 NCL",
        ColorMatrix::Bt2020Cl => "BT.2020 CL",
        ColorMatrix::Unknown => "Unknown",
    }
}

pub(crate) fn color_range(color: ColorMetadata) -> &'static str {
    match color.range {
        ColorRange::Full => "Full",
        ColorRange::Limited => "Limited",
        ColorRange::Unknown => "Unknown",
    }
}

pub(crate) fn selected_label_channel(mode: AudioChannelMode) -> &'static str {
    match mode {
        AudioChannelMode::Stereo => "Stereo",
        AudioChannelMode::MonoMix => "Mono Mix",
        AudioChannelMode::LeftOnly => "Left Only",
        AudioChannelMode::RightOnly => "Right Only",
    }
}

pub(crate) struct EffectResetBuilder {
    clip_id: ClipId,
    effect_id: EffectId,
    commands: Vec<EditCommand>,
}

impl EffectResetBuilder {
    fn new(clip_id: &ClipId, effect_id: &EffectId) -> Self {
        Self {
            clip_id: clip_id.clone(),
            effect_id: effect_id.clone(),
            commands: Vec::new(),
        }
    }

    fn scalar(&mut self, param: EffectParam, value: f32) {
        self.commands.push(EditCommand::SetProperty {
            change: PropertyChange::EffectParam {
                clip_id: self.clip_id.clone(),
                effect_id: self.effect_id.clone(),
                param,
                value,
            },
        });
    }

    fn color(&mut self, param: EffectParam, value: [f32; 3]) {
        self.commands.push(EditCommand::SetProperty {
            change: PropertyChange::EffectColorParam {
                clip_id: self.clip_id.clone(),
                effect_id: self.effect_id.clone(),
                param,
                value,
            },
        });
    }

    fn key_color(&mut self, value: Rgba) {
        self.commands.push(EditCommand::SetProperty {
            change: PropertyChange::EffectKeyColor {
                clip_id: self.clip_id.clone(),
                effect_id: self.effect_id.clone(),
                value,
            },
        });
    }

    fn clear_lut(&mut self) {
        self.commands.push(EditCommand::SetProperty {
            change: PropertyChange::EffectLutAssetId {
                clip_id: self.clip_id.clone(),
                effect_id: self.effect_id.clone(),
                asset_id: None,
            },
        });
    }
}

impl InspectorField {
    pub(crate) fn decimals(&self) -> usize {
        match self {
            Self::Mask(_)
            | Self::AudioPan(_)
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
}

pub(crate) fn handle_inspector_command(
    host: &mut impl InspectorHost,
    label: &'static str,
    commands: Vec<EditCommand>,
) -> Task<Message> {
    if commands.is_empty() {
        return Task::none();
    }
    let _ = host.insp_apply_transaction(Transaction::new(label, EditSource::Human, commands));
    Task::none()
}
