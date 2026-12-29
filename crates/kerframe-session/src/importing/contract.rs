//! Shared import contracts used by drag-and-drop handlers and browser events.

use std::path::PathBuf;

use kerframe_core::{AssetKind, AssetMetadata, TimeUs, TrackId};

pub const STILL_IMPORT_DURATION_US: TimeUs = 5_000_000;

/// Merges incoming import paths into an existing asset without clearing known non-empty paths.
pub fn merge_existing_asset_paths(
    existing_relative: &str,
    existing_fallback: &str,
    incoming_relative: &str,
    incoming_fallback: &str,
) -> (String, String) {
    let relative = if incoming_relative.is_empty() {
        existing_relative
    } else {
        incoming_relative
    };
    let fallback = if incoming_fallback.is_empty() {
        existing_fallback
    } else {
        incoming_fallback
    };
    (relative.to_owned(), fallback.to_owned())
}

/// Timeline placement target for dropped or opened media imports.
#[derive(Clone, Debug, PartialEq)]
pub enum Destination {
    Timeline(TimeUs, Option<TrackId>),
    Pool,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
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
