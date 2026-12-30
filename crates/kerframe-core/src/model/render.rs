//! Frame sampling contract shared by session renderers and their clients.

use crate::TimeUs;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
/// Controls whether sampling may reuse cached decoded frames.
pub enum RenderQuality {
    #[default]
    Preview,
    HighQuality,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Geometry and cache policy for a set of timeline samples.
pub enum FrameOutput {
    Frames {
        max_width: Option<u32>,
        quality: RenderQuality,
    },
    ContactSheet {
        tile_width: u32,
        columns: u32,
    },
}

/// Invalid sampling input rejected before scheduling GPU work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidFrameRequest(&'static str);

/// Timeline samples in client order, including repeated timestamps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameRenderRequest {
    pub times_us: Vec<TimeUs>,
    pub output: FrameOutput,
}

impl FrameRenderRequest {
    /// Checks the request without allocating a render target.
    ///
    /// # Errors
    /// Rejects empty or oversized lists, negative times and unsupported column counts.
    pub fn validate(&self) -> Result<(), InvalidFrameRequest> {
        match self.output {
            FrameOutput::Frames { .. } if self.times_us.len() > 32 => {
                return Err(InvalidFrameRequest("times_us exceeds 32 frames"));
            }
            FrameOutput::ContactSheet { .. } if self.times_us.len() > 64 => {
                return Err(InvalidFrameRequest("times_us exceeds 64 tiles"));
            }
            FrameOutput::ContactSheet { columns, .. } if !matches!(columns, 3 | 4) => {
                return Err(InvalidFrameRequest("columns must be 3 or 4"));
            }
            _ => {}
        }

        if self.times_us.is_empty() || self.times_us.iter().any(|&time| time < 0) {
            return Err(InvalidFrameRequest(
                "expected at least one timestamp, all nonnegative",
            ));
        }

        Ok(())
    }
}

#[derive(Debug, Serialize)]
/// Row-major tile geometry in pixels.
pub struct TileGrid {
    pub columns: u32,
    pub tile_width: u32,
    pub tile_height: u32,
}

/// JPEG images and sample times in request order.
#[derive(Debug, Serialize)]
pub struct FrameImages {
    pub width: u32,
    pub height: u32,
    pub times_us: Vec<TimeUs>,
    #[serde(flatten)]
    pub grid: Option<TileGrid>,
    #[serde(skip)]
    pub jpeg: Vec<Vec<u8>>,
}
