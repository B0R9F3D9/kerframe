//! Shared import contracts used by drag-and-drop handlers and browser events.

use std::path::PathBuf;

use kerframe_core::{AssetKind, AssetMetadata, TimeUs};

pub const STILL_IMPORT_DURATION_US: TimeUs = 5_000_000;

#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleCue {
    pub start_us: TimeUs,
    pub end_us: TimeUs,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PreparedImport {
    Media {
        path: PathBuf,
        kind: AssetKind,
        metadata: AssetMetadata,
        relative_path: String,
        fallback_absolute_path: String,
    },
    Lut {
        path: PathBuf,
        relative_path: String,
        fallback_absolute_path: String,
    },
    Subtitles {
        path: PathBuf,
        cues: Vec<SubtitleCue>,
    },
}
