//! Media assets, media bins and probe/color metadata types.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::ids::{AssetId, MediaBinId};
use crate::time::{Rational, TimeUs};

/// YUV matrix metadata of a source stream.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum ColorMatrix {
    Bt709,
    Bt601,
    #[serde(alias = "bt2020", alias = "bt2020nc")]
    Bt2020Ncl,
    #[serde(alias = "bt2020c")]
    Bt2020Cl,
    #[default]
    Unknown,
}

/// YUV quantization range of a source stream.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum ColorRange {
    Limited,
    Full,
    #[default]
    Unknown,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum ColorPrimaries {
    Bt709,
    Bt601,
    Bt2020,
    DisplayP3,
    #[default]
    Unknown,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum TransferFunction {
    Bt709,
    Srgb,
    Smpte2084,
    Hlg,
    #[default]
    Unknown,
}

/// Chroma siting for subsampled YUV in coded orientation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ChromaLocation {
    #[default]
    Unspecified,
    Left,
    Center,
    TopLeft,
    Top,
    BottomLeft,
    Bottom,
}

/// Color metadata preserved from probe / decode into the renderer.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
pub struct ColorMetadata {
    #[serde(default)]
    pub chroma_location: ChromaLocation,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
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
    #[schemars(with = "String")]
    pub pixel_format: PixelFormat,
    #[serde(default)]
    pub color: ColorMetadata,
    #[serde(default)]
    pub is_vfr: bool,
    #[serde(default)]
    pub audio_streams: Vec<AudioStreamInfo>,
    #[serde(default)]
    pub rotation_deg: i32,
    #[serde(default = "default_sar")]
    pub sar: Rational,
}

fn default_sar() -> Rational {
    Rational::new(1, 1)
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
        if !self.sar.is_valid() {
            return Err(CoreError::validation(
                "asset sar must be a positive rational with den > 0",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum AssetStatus {
    Online,
    #[default]
    MissingMedia,
}

/// Imported source media.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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

/// Helper used by tests and hosts to build an online asset without a probe round-trip.
pub fn online_asset(mut asset: Asset) -> Asset {
    asset.status = AssetStatus::Online;
    asset
}

#[cfg(test)]
mod color_tests {
    use super::ColorMatrix;

    #[test]
    fn legacy_matrix_round_trips_as_canonical_ncl() -> serde_json::Result<()> {
        for (name, matrix, canonical) in [
            ("bt2020", ColorMatrix::Bt2020Ncl, "bt2020_ncl"),
            ("bt2020nc", ColorMatrix::Bt2020Ncl, "bt2020_ncl"),
            ("bt2020c", ColorMatrix::Bt2020Cl, "bt2020_cl"),
        ] {
            let parsed: ColorMatrix = serde_json::from_value(name.into())?;

            assert_eq!(parsed, matrix);
            assert_eq!(serde_json::to_value(parsed)?, canonical);
        }

        Ok(())
    }
}
