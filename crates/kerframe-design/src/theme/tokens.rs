//! Theme token schema, validation, raw-to-resolved defaults and the built-in Shadcn Zinc palette.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;
pub const NEUTRAL_VIEWPORT: HexColor = HexColor::new(5, 5, 5);

/// Validated sRGB hex color with an optional 8-bit alpha channel (`#RRGGBB` or `#RRGGBBAA`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct HexColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl HexColor {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    #[must_use]
    pub const fn new_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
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
        let short = |index: usize| -> Result<u8, ThemeError> {
            let value = char::from(digits[index])
                .to_digit(16)
                .ok_or_else(|| ThemeError::InvalidColor(text.to_owned()))?;
            Ok((value * 17) as u8)
        };
        match digits.len() {
            3 => Ok(Self::new(short(0)?, short(1)?, short(2)?)),
            4 => Ok(Self::new_rgba(short(0)?, short(1)?, short(2)?, short(3)?)),
            6 => Ok(Self::new(channel(0)?, channel(2)?, channel(4)?)),
            8 => Ok(Self::new_rgba(
                channel(0)?,
                channel(2)?,
                channel(4)?,
                channel(6)?,
            )),
            _ => Err(ThemeError::InvalidColor(text.to_owned())),
        }
    }

    #[must_use]
    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    #[must_use]
    pub fn to_iced(self) -> iced::Color {
        iced::Color::from_rgba8(self.r, self.g, self.b, f32::from(self.a) / 255.0)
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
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
    pub match_highlight: HexColor,
    pub palette_backdrop: HexColor,
    pub accent_foreground: HexColor,
    pub danger: HexColor,
    pub warning: HexColor,
    pub success: HexColor,
    pub context_menu_bg: HexColor,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MetricTokens {
    pub radius_sm: f32,
    pub radius_md: f32,
    pub border_width: f32,
    pub panel_gap: f32,
}

/// Canonical indexes for the NLE track and marker palette.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PaletteColor {
    Blue,
    Teal,
    Green,
    Yellow,
    Orange,
    Purple,
    Red,
    Gray,
}

impl PaletteColor {
    pub const ALL: [Self; 8] = [
        Self::Blue,
        Self::Teal,
        Self::Green,
        Self::Yellow,
        Self::Orange,
        Self::Purple,
        Self::Red,
        Self::Gray,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Blue => 0,
            Self::Teal => 1,
            Self::Green => 2,
            Self::Yellow => 3,
            Self::Orange => 4,
            Self::Purple => 5,
            Self::Red => 6,
            Self::Gray => 7,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct NleTokens {
    pub viewport_bg: HexColor,
    pub playhead: HexColor,
    pub selection_ring: HexColor,
    pub linked_ring: HexColor,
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
    pub work_area_fill: HexColor,
    pub clip_volume_line: HexColor,
    pub meter_green: HexColor,
    pub meter_yellow: HexColor,
    pub meter_red: HexColor,
    pub badge_bg: HexColor,
    pub safe_zone_guide: HexColor,
    pub track_colors: [HexColor; 8],
    pub marker_colors: [HexColor; 8],
    pub meter_clip: HexColor,
    pub agent_highlight: HexColor,
}

impl NleTokens {
    #[must_use]
    pub fn track_color(&self, color: PaletteColor) -> HexColor {
        self.track_colors[color.index()]
    }

    #[must_use]
    pub fn marker_color(&self, color: PaletteColor) -> HexColor {
        self.marker_colors[color.index()]
    }

    fn track_color_mut(&mut self, color: PaletteColor) -> &mut HexColor {
        &mut self.track_colors[color.index()]
    }

    fn marker_color_mut(&mut self, color: PaletteColor) -> &mut HexColor {
        &mut self.marker_colors[color.index()]
    }
}

/// Complete, validated visual token set for one Kerframe theme.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ThemeTokens {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub appearance: Appearance,
    pub ui: UiTokens,
    pub metrics: MetricTokens,
    pub nle: NleTokens,
    /// Effective UI scale resolved from `settings.json` (`appearance.ui_scale`), never a theme field.
    #[serde(skip)]
    pub ui_scale: f32,
}

/// Raw JSON document accepted from built-in or user theme files. Only the core UI palette and
/// metadata are required; `metrics`, `nle` and specialized `ui` tokens are optional and derived.
#[derive(Deserialize)]
struct RawTheme {
    schema_version: u32,
    id: String,
    name: String,
    appearance: Appearance,
    ui: RawUi,
    #[serde(default)]
    metrics: RawMetrics,
    #[serde(default)]
    nle: RawNle,
}

#[derive(Deserialize)]
struct RawUi {
    bg_base: HexColor,
    bg_panel: HexColor,
    bg_surface: HexColor,
    bg_hover: HexColor,
    border_subtle: HexColor,
    border_strong: HexColor,
    text_primary: HexColor,
    text_secondary: HexColor,
    text_muted: HexColor,
    accent: HexColor,
    match_highlight: Option<HexColor>,
    palette_backdrop: Option<HexColor>,
    accent_foreground: HexColor,
    danger: HexColor,
    warning: HexColor,
    success: HexColor,
    #[serde(default)]
    context_menu_bg: Option<HexColor>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawMetrics {
    radius_sm: Option<f32>,
    radius_md: Option<f32>,
    border_width: Option<f32>,
    panel_gap: Option<f32>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawNle {
    viewport_bg: Option<HexColor>,
    playhead: Option<HexColor>,
    selection_ring: Option<HexColor>,
    linked_ring: Option<HexColor>,
    snap_guide: Option<HexColor>,
    ruler_text: Option<HexColor>,
    ruler_tick: Option<HexColor>,
    clip_video_bg: Option<HexColor>,
    clip_video_border: Option<HexColor>,
    clip_audio_bg: Option<HexColor>,
    clip_audio_border: Option<HexColor>,
    clip_text_bg: Option<HexColor>,
    clip_text_border: Option<HexColor>,
    waveform_fill: Option<HexColor>,
    keyframe_diamond: Option<HexColor>,
    work_area_fill: Option<HexColor>,
    clip_volume_line: Option<HexColor>,
    meter_green: Option<HexColor>,
    meter_yellow: Option<HexColor>,
    meter_red: Option<HexColor>,
    badge_bg: Option<HexColor>,
    safe_zone_guide: Option<HexColor>,
    track_color_blue: Option<HexColor>,
    track_color_teal: Option<HexColor>,
    track_color_green: Option<HexColor>,
    track_color_yellow: Option<HexColor>,
    track_color_orange: Option<HexColor>,
    track_color_red: Option<HexColor>,
    track_color_purple: Option<HexColor>,
    track_color_gray: Option<HexColor>,
    marker_color_blue: Option<HexColor>,
    marker_color_teal: Option<HexColor>,
    marker_color_green: Option<HexColor>,
    marker_color_yellow: Option<HexColor>,
    marker_color_orange: Option<HexColor>,
    marker_color_red: Option<HexColor>,
    marker_color_purple: Option<HexColor>,
    marker_color_gray: Option<HexColor>,
    meter_clip: Option<HexColor>,
    agent_highlight: Option<HexColor>,
}

fn mix(left: HexColor, right: HexColor, amount: f32) -> HexColor {
    let blend = |a: u8, b: u8| -> u8 {
        (f32::from(a) + (f32::from(b) - f32::from(a)) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    HexColor::new_rgba(
        blend(left.r, right.r),
        blend(left.g, right.g),
        blend(left.b, right.b),
        blend(left.a, right.a),
    )
}

fn with_alpha(color: HexColor, alpha: u8) -> HexColor {
    HexColor::new_rgba(color.r, color.g, color.b, alpha)
}

impl RawTheme {
    fn resolve(self) -> ThemeTokens {
        let context_menu_bg = self.ui.context_menu_bg.unwrap_or(self.ui.bg_surface);
        let ui = UiTokens {
            bg_base: self.ui.bg_base,
            bg_panel: self.ui.bg_panel,
            bg_surface: self.ui.bg_surface,
            bg_hover: self.ui.bg_hover,
            border_subtle: self.ui.border_subtle,
            border_strong: self.ui.border_strong,
            text_primary: self.ui.text_primary,
            text_secondary: self.ui.text_secondary,
            text_muted: self.ui.text_muted,
            accent: self.ui.accent,
            match_highlight: self.ui.match_highlight.unwrap_or(self.ui.accent),
            palette_backdrop: self
                .ui
                .palette_backdrop
                .unwrap_or_else(|| with_alpha(self.ui.bg_base, 0x33)),
            accent_foreground: self.ui.accent_foreground,
            danger: self.ui.danger,
            warning: self.ui.warning,
            success: self.ui.success,
            context_menu_bg,
        };
        let metrics = MetricTokens {
            radius_sm: self.metrics.radius_sm.unwrap_or(4.0),
            radius_md: self.metrics.radius_md.unwrap_or(6.0),
            border_width: self.metrics.border_width.unwrap_or(1.0),
            panel_gap: self.metrics.panel_gap.unwrap_or(1.0),
        };
        let nle = self.resolve_nle(&ui);
        ThemeTokens {
            schema_version: self.schema_version,
            id: self.id,
            name: self.name,
            appearance: self.appearance,
            ui,
            metrics,
            nle,
            ui_scale: 1.0,
        }
    }

    fn resolve_track_colors(&self) -> [HexColor; 8] {
        [
            self.nle
                .track_color_blue
                .unwrap_or(HexColor::new(59, 130, 246)),
            self.nle
                .track_color_teal
                .unwrap_or(HexColor::new(45, 212, 191)),
            self.nle
                .track_color_green
                .unwrap_or(HexColor::new(34, 197, 94)),
            self.nle
                .track_color_yellow
                .unwrap_or(HexColor::new(234, 179, 8)),
            self.nle
                .track_color_orange
                .unwrap_or(HexColor::new(249, 115, 22)),
            self.nle
                .track_color_purple
                .unwrap_or(HexColor::new(168, 85, 247)),
            self.nle
                .track_color_red
                .unwrap_or(HexColor::new(239, 68, 68)),
            self.nle
                .track_color_gray
                .unwrap_or(HexColor::new(161, 161, 170)),
        ]
    }

    fn resolve_nle(&self, ui: &UiTokens) -> NleTokens {
        let clip_video_bg = self
            .nle
            .clip_video_bg
            .unwrap_or_else(|| mix(ui.bg_surface, ui.accent, 0.16));
        let clip_audio_bg = self
            .nle
            .clip_audio_bg
            .unwrap_or_else(|| mix(ui.bg_surface, ui.success, 0.18));
        let clip_text_bg = self
            .nle
            .clip_text_bg
            .unwrap_or_else(|| mix(ui.bg_surface, ui.warning, 0.16));
        let meter_red = self.nle.meter_red.unwrap_or(ui.danger);
        let selection_ring = self.nle.selection_ring.unwrap_or(ui.text_primary);
        let track_colors = self.resolve_track_colors();
        let marker_colors = [
            self.nle.marker_color_blue.unwrap_or(track_colors[0]),
            self.nle.marker_color_teal.unwrap_or(track_colors[1]),
            self.nle.marker_color_green.unwrap_or(track_colors[2]),
            self.nle.marker_color_yellow.unwrap_or(track_colors[3]),
            self.nle.marker_color_orange.unwrap_or(track_colors[4]),
            self.nle.marker_color_purple.unwrap_or(track_colors[5]),
            self.nle.marker_color_red.unwrap_or(track_colors[6]),
            self.nle.marker_color_gray.unwrap_or(track_colors[7]),
        ];
        NleTokens {
            viewport_bg: self.nle.viewport_bg.unwrap_or(ui.bg_base),
            playhead: self.nle.playhead.unwrap_or(ui.danger),
            selection_ring,
            linked_ring: self
                .nle
                .linked_ring
                .unwrap_or_else(|| with_alpha(selection_ring, 0x8C)),
            snap_guide: self.nle.snap_guide.unwrap_or(ui.warning),
            ruler_text: self.nle.ruler_text.unwrap_or(ui.text_muted),
            ruler_tick: self.nle.ruler_tick.unwrap_or(ui.border_subtle),
            clip_video_bg,
            clip_video_border: self
                .nle
                .clip_video_border
                .unwrap_or_else(|| mix(clip_video_bg, ui.text_primary, 0.20)),
            clip_audio_bg,
            clip_audio_border: self
                .nle
                .clip_audio_border
                .unwrap_or_else(|| mix(clip_audio_bg, ui.text_primary, 0.18)),
            clip_text_bg,
            clip_text_border: self
                .nle
                .clip_text_border
                .unwrap_or_else(|| mix(clip_text_bg, ui.text_primary, 0.16)),
            waveform_fill: self.nle.waveform_fill.unwrap_or(ui.success),
            keyframe_diamond: self.nle.keyframe_diamond.unwrap_or(ui.warning),
            work_area_fill: self
                .nle
                .work_area_fill
                .unwrap_or_else(|| with_alpha(ui.accent, 0x40)),
            clip_volume_line: self.nle.clip_volume_line.unwrap_or(ui.warning),
            meter_green: self.nle.meter_green.unwrap_or(ui.success),
            meter_yellow: self.nle.meter_yellow.unwrap_or(ui.warning),
            meter_red,
            badge_bg: self.nle.badge_bg.unwrap_or(ui.bg_hover),
            safe_zone_guide: self
                .nle
                .safe_zone_guide
                .unwrap_or_else(|| with_alpha(ui.text_secondary, 0x99)),
            track_colors,
            marker_colors,
            meter_clip: self.nle.meter_clip.unwrap_or(meter_red),
            agent_highlight: self.nle.agent_highlight.unwrap_or(ui.accent),
        }
    }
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

impl<'de> Deserialize<'de> for ThemeTokens {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let tokens = RawTheme::deserialize(deserializer)?.resolve();
        tokens.validate().map_err(serde::de::Error::custom)?;
        Ok(tokens)
    }
}

impl ThemeTokens {
    /// Parses a raw theme document, derives optional tokens and validates the result.
    pub fn from_json(text: &str) -> Result<Self, ThemeError> {
        let raw: RawTheme = serde_json::from_str(text)?;
        let tokens = raw.resolve();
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
        ];
        for (name, value, min, max) in values {
            if !value.is_finite() || !(min..=max).contains(&value) {
                return Err(ThemeError::InvalidField(name.to_owned()));
            }
        }
        if !self.ui_scale.is_finite() || !(0.5..=4.0).contains(&self.ui_scale) {
            return Err(ThemeError::InvalidField("ui_scale".to_owned()));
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
    pub values: BTreeMap<String, String>,
}

impl ThemeOverrides {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn from_values(values: BTreeMap<String, String>) -> Self {
        Self { values }
    }
}

/// Applies `settings.json` token overrides to resolved theme tokens.
pub fn apply_theme_overrides(
    overrides: &ThemeOverrides,
    tokens: &mut ThemeTokens,
) -> Result<(), ThemeError> {
    for (key, value) in &overrides.values {
        apply_override(tokens, key, value)?;
    }
    tokens.validate()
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
        ("ui", "palette_backdrop") => set_color(&mut tokens.ui.palette_backdrop, value),
        ("ui", "match_highlight") => set_color(&mut tokens.ui.match_highlight, value),
        ("ui", "accent") => set_color(&mut tokens.ui.accent, value),
        ("ui", "accent_foreground") => set_color(&mut tokens.ui.accent_foreground, value),
        ("ui", "danger") => set_color(&mut tokens.ui.danger, value),
        ("ui", "warning") => set_color(&mut tokens.ui.warning, value),
        ("ui", "success") => set_color(&mut tokens.ui.success, value),
        ("ui", "context_menu_bg") => set_color(&mut tokens.ui.context_menu_bg, value),
        ("metrics", "radius_sm") => set_metric(&mut tokens.metrics.radius_sm, value),
        ("metrics", "radius_md") => set_metric(&mut tokens.metrics.radius_md, value),
        ("metrics", "border_width") => set_metric(&mut tokens.metrics.border_width, value),
        ("metrics", "panel_gap") => set_metric(&mut tokens.metrics.panel_gap, value),
        ("nle", "viewport_bg") => set_color(&mut tokens.nle.viewport_bg, value),
        ("nle", "playhead") => set_color(&mut tokens.nle.playhead, value),
        ("nle", "selection_ring") => set_color(&mut tokens.nle.selection_ring, value),
        ("nle", "linked_ring") => set_color(&mut tokens.nle.linked_ring, value),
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
        ("nle", "work_area_fill") => set_color(&mut tokens.nle.work_area_fill, value),
        ("nle", "clip_volume_line") => set_color(&mut tokens.nle.clip_volume_line, value),
        ("nle", "meter_green") => set_color(&mut tokens.nle.meter_green, value),
        ("nle", "meter_yellow") => set_color(&mut tokens.nle.meter_yellow, value),
        ("nle", "meter_red") => set_color(&mut tokens.nle.meter_red, value),
        ("nle", "badge_bg") => set_color(&mut tokens.nle.badge_bg, value),
        ("nle", "safe_zone_guide") => set_color(&mut tokens.nle.safe_zone_guide, value),
        ("nle", "track_color_blue") => {
            set_color(tokens.nle.track_color_mut(PaletteColor::Blue), value)
        }
        ("nle", "track_color_teal") => {
            set_color(tokens.nle.track_color_mut(PaletteColor::Teal), value)
        }
        ("nle", "track_color_green") => {
            set_color(tokens.nle.track_color_mut(PaletteColor::Green), value)
        }
        ("nle", "track_color_yellow") => {
            set_color(tokens.nle.track_color_mut(PaletteColor::Yellow), value)
        }
        ("nle", "track_color_orange") => {
            set_color(tokens.nle.track_color_mut(PaletteColor::Orange), value)
        }
        ("nle", "track_color_purple") => {
            set_color(tokens.nle.track_color_mut(PaletteColor::Purple), value)
        }
        ("nle", "track_color_red") => {
            set_color(tokens.nle.track_color_mut(PaletteColor::Red), value)
        }
        ("nle", "track_color_gray") => {
            set_color(tokens.nle.track_color_mut(PaletteColor::Gray), value)
        }
        ("nle", "marker_color_blue") => {
            set_color(tokens.nle.marker_color_mut(PaletteColor::Blue), value)
        }
        ("nle", "marker_color_teal") => {
            set_color(tokens.nle.marker_color_mut(PaletteColor::Teal), value)
        }
        ("nle", "marker_color_green") => {
            set_color(tokens.nle.marker_color_mut(PaletteColor::Green), value)
        }
        ("nle", "marker_color_yellow") => {
            set_color(tokens.nle.marker_color_mut(PaletteColor::Yellow), value)
        }
        ("nle", "marker_color_orange") => {
            set_color(tokens.nle.marker_color_mut(PaletteColor::Orange), value)
        }
        ("nle", "marker_color_purple") => {
            set_color(tokens.nle.marker_color_mut(PaletteColor::Purple), value)
        }
        ("nle", "marker_color_red") => {
            set_color(tokens.nle.marker_color_mut(PaletteColor::Red), value)
        }
        ("nle", "marker_color_gray") => {
            set_color(tokens.nle.marker_color_mut(PaletteColor::Gray), value)
        }
        ("nle", "meter_clip") => set_color(&mut tokens.nle.meter_clip, value),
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
            match_highlight: color(129, 140, 248),
            palette_backdrop: with_alpha(color(9, 9, 11), 0x33),
            accent_foreground: color(9, 9, 11),
            danger: color(239, 68, 68),
            warning: color(234, 179, 8),
            success: color(34, 197, 94),
            context_menu_bg: color(24, 24, 27),
        },
        metrics: MetricTokens {
            radius_sm: 4.0,
            radius_md: 6.0,
            border_width: 1.0,
            panel_gap: 1.0,
        },
        nle: NleTokens {
            viewport_bg: color(5, 5, 5),
            playhead: color(239, 68, 68),
            selection_ring: color(250, 250, 250),
            linked_ring: HexColor::new_rgba(250, 250, 250, 0x8C),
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
            work_area_fill: HexColor::new_rgba(36, 59, 83, 153),
            clip_volume_line: color(251, 191, 36),
            meter_green: color(34, 197, 94),
            meter_yellow: color(234, 179, 8),
            meter_red: color(239, 68, 68),
            badge_bg: color(39, 39, 42),
            safe_zone_guide: HexColor::new_rgba(161, 161, 170, 0x99),
            track_colors: [
                color(59, 130, 246),
                color(45, 212, 191),
                color(34, 197, 94),
                color(234, 179, 8),
                color(249, 115, 22),
                color(168, 85, 247),
                color(239, 68, 68),
                color(161, 161, 170),
            ],
            marker_colors: [
                color(59, 130, 246),
                color(45, 212, 191),
                color(34, 197, 94),
                color(234, 179, 8),
                color(249, 115, 22),
                color(168, 85, 247),
                color(239, 68, 68),
                color(161, 161, 170),
            ],
            meter_clip: color(239, 68, 68),
            agent_highlight: color(129, 140, 248),
        },
        ui_scale: 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::fallback_shadcn_zinc;
    use super::mix;
    use super::{Appearance, HexColor, NEUTRAL_VIEWPORT, ThemeError, ThemeTokens};
    use crate::theme::ThemeRegistry;

    #[test]
    fn validates_ui_scale_at_both_limits() {
        let mut tokens = fallback_shadcn_zinc();

        for scale in [0.5, 4.] {
            tokens.ui_scale = scale;
            assert!(tokens.validate().is_ok());
        }
        for scale in [f32::NAN, f32::INFINITY, -1., 0., 0.49, 4.01] {
            tokens.ui_scale = scale;
            assert!(
                matches!(tokens.validate(), Err(ThemeError::InvalidField(field)) if field == "ui_scale")
            );
        }
    }

    #[test]
    fn parses_colors_including_alpha_and_rejects_malformed_hex() {
        assert_eq!(
            HexColor::parse("#09090b").ok(),
            Some(HexColor::new(9, 9, 11))
        );
        assert_eq!(
            HexColor::parse("#abc").ok(),
            Some(HexColor::new(170, 187, 204))
        );
        assert_eq!(
            HexColor::parse("#11223344").ok(),
            Some(HexColor::new_rgba(17, 34, 51, 68))
        );
        assert_eq!(
            HexColor::parse("#1234").ok(),
            Some(HexColor::new_rgba(17, 34, 51, 68))
        );
        assert_eq!(HexColor::new(9, 9, 11).to_hex(), "#09090b");
        assert_eq!(HexColor::new_rgba(17, 34, 51, 68).to_hex(), "#11223344");
        for bad in [
            "09090b",
            "#12345",
            "#ggg",
            "#1234567",
            "#+f+f+f",
            "#-1-2-3",
            "#123456789",
        ] {
            assert!(matches!(
                HexColor::parse(bad),
                Err(ThemeError::InvalidColor(_))
            ));
        }
    }

    fn minimal_theme_json() -> &'static str {
        r##"{
            "schema_version": 1,
            "id": "minimal",
            "name": "Minimal",
            "appearance": "dark",
            "ui": {
                "bg_base": "#09090b", "bg_panel": "#111113", "bg_surface": "#18181b",
                "bg_hover": "#27272a", "border_subtle": "#27272a", "border_strong": "#3f3f46",
                "text_primary": "#fafafa", "text_secondary": "#a1a1aa", "text_muted": "#71717a",
                "accent": "#fafafa", "accent_foreground": "#09090b", "danger": "#ef4444",
                "warning": "#eab308", "success": "#22c55e"
            }
        }"##
    }

    #[test]
    fn minimal_theme_derives_optional_tokens_and_alpha() {
        let minimal = minimal_theme_json();
        let mut doc: serde_json::Value = serde_json::from_str(minimal).unwrap();
        doc["nle"] = serde_json::json!({"clip_video_bg":"#123","clip_audio_bg":"#345","clip_text_bg":"#678","meter_red":"#abc","future_token":true});
        let t: ThemeTokens = serde_json::from_value(doc.clone()).unwrap();
        assert_eq!(t.ui_scale, 1.);
        assert_eq!(t.ui.match_highlight, t.ui.accent);
        let registry = ThemeRegistry::builtin();
        for id in registry.ids() {
            let theme = registry.get(id).unwrap();
            assert_ne!(theme.ui.match_highlight, theme.ui.text_primary);
        }
        assert_eq!(t.ui.context_menu_bg, t.ui.bg_surface);
        assert_eq!(t.nle.meter_clip, HexColor::parse("#abc").unwrap());
        for (color, border, amount) in [
            ("#123", t.nle.clip_video_border, 0.20),
            ("#345", t.nle.clip_audio_border, 0.18),
            ("#678", t.nle.clip_text_border, 0.16),
        ] {
            assert_eq!(
                border,
                mix(HexColor::parse(color).unwrap(), t.ui.text_primary, amount)
            );
        }
        doc["id"] = serde_json::json!("bad.id");
        assert!(serde_json::from_value::<ThemeTokens>(doc).is_err());
    }

    #[test]
    fn minimal_theme_parses_defaults_and_marker_palette() {
        let minimal = minimal_theme_json();
        let tokens = ThemeTokens::from_json(minimal).unwrap();
        assert_eq!(tokens.appearance, Appearance::Dark);
        assert_eq!(tokens.ui.context_menu_bg, tokens.ui.bg_surface);
        assert_eq!(tokens.nle.playhead, tokens.ui.danger);
        assert_eq!(tokens.nle.meter_green, tokens.ui.success);
        assert_eq!(tokens.nle.meter_clip, tokens.ui.danger);
        for color in super::PaletteColor::ALL {
            assert_eq!(
                tokens.nle.marker_color(color),
                tokens.nle.track_color(color)
            );
        }
        let mut custom: serde_json::Value = serde_json::from_str(minimal).unwrap();
        custom["nle"] = serde_json::json!({"track_color_blue": "#123456"});
        let custom: ThemeTokens = serde_json::from_value(custom).unwrap();
        assert_eq!(
            custom.nle.marker_color(super::PaletteColor::Blue),
            HexColor::new(0x12, 0x34, 0x56),
            "omitted marker colors fall back to the theme's resolved track palette"
        );
        assert_eq!(tokens.nle.work_area_fill.a, 0x40);
        assert_eq!(tokens.metrics.radius_sm, 4.0);
        assert_eq!(tokens.ui_scale, 1.0);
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
