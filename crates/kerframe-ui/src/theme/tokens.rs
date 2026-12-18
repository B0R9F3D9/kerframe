//! Theme token schema, validation and the built-in Shadcn Zinc palette.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;
pub const NEUTRAL_VIEWPORT: HexColor = HexColor::new(5, 5, 5);

/// Validated sRGB hex color stored as three 8-bit channels.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct HexColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl HexColor {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn parse(text: &str) -> Result<Self, ThemeError> {
        let Some(hex) = text.strip_prefix('#') else {
            return Err(ThemeError::InvalidColor(text.to_owned()));
        };
        let digits = hex.as_bytes();
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return Err(ThemeError::InvalidColor(text.to_owned()));
        }
        let channel = |index: usize| -> Result<u8, ThemeError> {
            let pair = std::str::from_utf8(&digits[index..index + 2])
                .map_err(|_| ThemeError::InvalidColor(text.to_owned()))?;
            u8::from_str_radix(pair, 16).map_err(|_| ThemeError::InvalidColor(text.to_owned()))
        };
        match digits.len() {
            6 => Ok(Self::new(channel(0)?, channel(2)?, channel(4)?)),
            3 => {
                let expand = |byte: u8| -> Result<u8, ThemeError> {
                    let value = char::from(byte)
                        .to_digit(16)
                        .ok_or_else(|| ThemeError::InvalidColor(text.to_owned()))?;
                    Ok((value * 17) as u8)
                };
                Ok(Self::new(
                    expand(digits[0])?,
                    expand(digits[1])?,
                    expand(digits[2])?,
                ))
            }
            _ => Err(ThemeError::InvalidColor(text.to_owned())),
        }
    }

    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    #[must_use]
    pub fn to_iced(self) -> iced::Color {
        iced::Color::from_rgb8(self.r, self.g, self.b)
    }
}

impl fmt::Display for HexColor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_hex())
    }
}

impl Serialize for HexColor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for HexColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UiTokens {
    pub bg_base: HexColor,
    pub bg_panel: HexColor,
    pub bg_surface: HexColor,
    pub bg_hover: HexColor,
    pub border_subtle: HexColor,
    pub border_strong: HexColor,
    pub text_primary: HexColor,
    pub text_secondary: HexColor,
    pub text_muted: HexColor,
    pub accent: HexColor,
    pub accent_foreground: HexColor,
    pub danger: HexColor,
    pub warning: HexColor,
    pub success: HexColor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetricTokens {
    pub radius_sm: f32,
    pub radius_md: f32,
    pub border_width: f32,
    pub panel_gap: f32,
    pub ui_scale: f32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NleTokens {
    pub viewport_bg: HexColor,
    pub playhead: HexColor,
    pub selection_ring: HexColor,
    pub snap_guide: HexColor,
    pub ruler_text: HexColor,
    pub ruler_tick: HexColor,
    pub clip_video_bg: HexColor,
    pub clip_video_border: HexColor,
    pub clip_audio_bg: HexColor,
    pub clip_audio_border: HexColor,
    pub clip_text_bg: HexColor,
    pub clip_text_border: HexColor,
    pub waveform_fill: HexColor,
    pub keyframe_diamond: HexColor,
    pub agent_highlight: HexColor,
}

/// Complete, validated visual token set for one Kerframe theme.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThemeTokens {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub appearance: Appearance,
    pub ui: UiTokens,
    pub metrics: MetricTokens,
    pub nle: NleTokens,
}

#[derive(Debug, Error)]
pub enum ThemeError {
    #[error("invalid hex color: {0}")]
    InvalidColor(String),
    #[error("unsupported theme schema version {0}")]
    UnsupportedSchema(u32),
    #[error("invalid theme field: {0}")]
    InvalidField(String),
    #[error("unknown theme override key: {0}")]
    UnknownOverride(String),
    #[error("theme JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("theme I/O: {0}")]
    Io(#[from] std::io::Error),
}

impl ThemeTokens {
    /// Parses and validates a JSON theme document.
    pub fn from_json(text: &str) -> Result<Self, ThemeError> {
        let tokens: Self = serde_json::from_str(text)?;
        tokens.validate()?;
        Ok(tokens)
    }

    pub fn validate(&self) -> Result<(), ThemeError> {
        if self.schema_version != SUPPORTED_SCHEMA_VERSION {
            return Err(ThemeError::UnsupportedSchema(self.schema_version));
        }
        if self.id.is_empty()
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(ThemeError::InvalidField("id".to_owned()));
        }
        if self.name.trim().is_empty() {
            return Err(ThemeError::InvalidField("name".to_owned()));
        }
        let metrics = &self.metrics;
        let values = [
            ("radius_sm", metrics.radius_sm, 0.0, 32.0),
            ("radius_md", metrics.radius_md, 0.0, 32.0),
            ("border_width", metrics.border_width, 0.5, 8.0),
            ("panel_gap", metrics.panel_gap, 0.0, 32.0),
            ("ui_scale", metrics.ui_scale, 0.5, 4.0),
        ];
        for (name, value, min, max) in values {
            if !value.is_finite() || !(min..=max).contains(&value) {
                return Err(ThemeError::InvalidField(name.to_owned()));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn viewport_background(&self, lock_viewport_neutral: bool) -> HexColor {
        if lock_viewport_neutral {
            NEUTRAL_VIEWPORT
        } else {
            self.nle.viewport_bg
        }
    }
}

/// Partial token overrides stored in `settings.json` as `section.field` strings.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ThemeOverrides {
    #[serde(flatten)]
    pub values: std::collections::BTreeMap<String, String>,
}

impl ThemeOverrides {
    pub fn apply(&self, tokens: &mut ThemeTokens) -> Result<(), ThemeError> {
        for (key, value) in &self.values {
            apply_override(tokens, key, value)?;
        }
        tokens.validate()
    }
}

fn set_color(target: &mut HexColor, value: &str) -> Result<(), ThemeError> {
    *target = HexColor::parse(value)?;
    Ok(())
}

fn set_metric(target: &mut f32, value: &str) -> Result<(), ThemeError> {
    *target = value
        .parse::<f32>()
        .map_err(|_| ThemeError::InvalidField(value.to_owned()))?;
    Ok(())
}

fn apply_override(tokens: &mut ThemeTokens, key: &str, value: &str) -> Result<(), ThemeError> {
    let (section, field) = key
        .split_once('.')
        .ok_or_else(|| ThemeError::UnknownOverride(key.to_owned()))?;
    match (section, field) {
        ("ui", "bg_base") => set_color(&mut tokens.ui.bg_base, value),
        ("ui", "bg_panel") => set_color(&mut tokens.ui.bg_panel, value),
        ("ui", "bg_surface") => set_color(&mut tokens.ui.bg_surface, value),
        ("ui", "bg_hover") => set_color(&mut tokens.ui.bg_hover, value),
        ("ui", "border_subtle") => set_color(&mut tokens.ui.border_subtle, value),
        ("ui", "border_strong") => set_color(&mut tokens.ui.border_strong, value),
        ("ui", "text_primary") => set_color(&mut tokens.ui.text_primary, value),
        ("ui", "text_secondary") => set_color(&mut tokens.ui.text_secondary, value),
        ("ui", "text_muted") => set_color(&mut tokens.ui.text_muted, value),
        ("ui", "accent") => set_color(&mut tokens.ui.accent, value),
        ("ui", "accent_foreground") => set_color(&mut tokens.ui.accent_foreground, value),
        ("ui", "danger") => set_color(&mut tokens.ui.danger, value),
        ("ui", "warning") => set_color(&mut tokens.ui.warning, value),
        ("ui", "success") => set_color(&mut tokens.ui.success, value),
        ("metrics", "radius_sm") => set_metric(&mut tokens.metrics.radius_sm, value),
        ("metrics", "radius_md") => set_metric(&mut tokens.metrics.radius_md, value),
        ("metrics", "border_width") => set_metric(&mut tokens.metrics.border_width, value),
        ("metrics", "panel_gap") => set_metric(&mut tokens.metrics.panel_gap, value),
        ("metrics", "ui_scale") => set_metric(&mut tokens.metrics.ui_scale, value),
        ("nle", "viewport_bg") => set_color(&mut tokens.nle.viewport_bg, value),
        ("nle", "playhead") => set_color(&mut tokens.nle.playhead, value),
        ("nle", "selection_ring") => set_color(&mut tokens.nle.selection_ring, value),
        ("nle", "snap_guide") => set_color(&mut tokens.nle.snap_guide, value),
        ("nle", "ruler_text") => set_color(&mut tokens.nle.ruler_text, value),
        ("nle", "ruler_tick") => set_color(&mut tokens.nle.ruler_tick, value),
        ("nle", "clip_video_bg") => set_color(&mut tokens.nle.clip_video_bg, value),
        ("nle", "clip_video_border") => set_color(&mut tokens.nle.clip_video_border, value),
        ("nle", "clip_audio_bg") => set_color(&mut tokens.nle.clip_audio_bg, value),
        ("nle", "clip_audio_border") => set_color(&mut tokens.nle.clip_audio_border, value),
        ("nle", "clip_text_bg") => set_color(&mut tokens.nle.clip_text_bg, value),
        ("nle", "clip_text_border") => set_color(&mut tokens.nle.clip_text_border, value),
        ("nle", "waveform_fill") => set_color(&mut tokens.nle.waveform_fill, value),
        ("nle", "keyframe_diamond") => set_color(&mut tokens.nle.keyframe_diamond, value),
        ("nle", "agent_highlight") => set_color(&mut tokens.nle.agent_highlight, value),
        _ => Err(ThemeError::UnknownOverride(key.to_owned())),
    }
}

/// Last-resort built-in Shadcn Zinc tokens if embedded JSON loading ever fails.
#[must_use]
pub fn fallback_shadcn_zinc() -> ThemeTokens {
    let color = |r, g, b| HexColor::new(r, g, b);
    ThemeTokens {
        schema_version: SUPPORTED_SCHEMA_VERSION,
        id: "shadcn-zinc".to_owned(),
        name: "Shadcn Zinc".to_owned(),
        appearance: Appearance::Dark,
        ui: UiTokens {
            bg_base: color(9, 9, 11),
            bg_panel: color(17, 17, 19),
            bg_surface: color(24, 24, 27),
            bg_hover: color(39, 39, 42),
            border_subtle: color(39, 39, 42),
            border_strong: color(63, 63, 70),
            text_primary: color(250, 250, 250),
            text_secondary: color(161, 161, 170),
            text_muted: color(113, 113, 122),
            accent: color(250, 250, 250),
            accent_foreground: color(9, 9, 11),
            danger: color(239, 68, 68),
            warning: color(234, 179, 8),
            success: color(34, 197, 94),
        },
        metrics: MetricTokens {
            radius_sm: 4.0,
            radius_md: 6.0,
            border_width: 1.0,
            panel_gap: 1.0,
            ui_scale: 1.0,
        },
        nle: NleTokens {
            viewport_bg: color(5, 5, 5),
            playhead: color(239, 68, 68),
            selection_ring: color(250, 250, 250),
            snap_guide: color(234, 179, 8),
            ruler_text: color(113, 113, 122),
            ruler_tick: color(39, 39, 42),
            clip_video_bg: color(30, 41, 59),
            clip_video_border: color(51, 65, 85),
            clip_audio_bg: color(20, 46, 37),
            clip_audio_border: color(31, 77, 61),
            clip_text_bg: color(46, 36, 27),
            clip_text_border: color(79, 60, 43),
            waveform_fill: color(74, 222, 128),
            keyframe_diamond: color(251, 191, 36),
            agent_highlight: color(129, 140, 248),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{Appearance, HexColor, NEUTRAL_VIEWPORT, ThemeError, ThemeTokens};

    #[test]
    fn parses_colors_and_rejects_malformed_hex() {
        assert_eq!(
            HexColor::parse("#09090b").ok(),
            Some(HexColor::new(9, 9, 11))
        );
        assert_eq!(
            HexColor::parse("#abc").ok(),
            Some(HexColor::new(170, 187, 204))
        );
        assert_eq!(HexColor::new(9, 9, 11).to_hex(), "#09090b");
        for bad in ["09090b", "#12345", "#ggg", "#1234567", "#+f+f+f", "#-1-2-3"] {
            assert!(matches!(
                HexColor::parse(bad),
                Err(ThemeError::InvalidColor(_))
            ));
        }
    }

    #[test]
    fn shadcn_zinc_builtin_tokens_are_valid_and_light_theme_can_override_viewport() {
        let tokens =
            ThemeTokens::from_json(include_str!("../../../../assets/themes/shadcn-zinc.json"));
        assert!(tokens.is_ok());
        let Ok(mut tokens) = tokens else {
            return;
        };
        assert_eq!(tokens.id, "shadcn-zinc");
        assert_eq!(tokens.appearance, Appearance::Dark);
        assert_eq!(tokens.ui.bg_base.to_hex(), "#09090b");
        assert_eq!(tokens.metrics.radius_sm, 4.0);
        assert_eq!(tokens.viewport_background(true), NEUTRAL_VIEWPORT);
        tokens.nle.viewport_bg = HexColor::new(1, 2, 3);
        assert_eq!(tokens.viewport_background(false), HexColor::new(1, 2, 3));
    }
}
