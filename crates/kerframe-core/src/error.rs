//! Typed error type (`CoreError`) shared by model validation, command execution, the project
//! engine, JSON persistence and parsing helpers.
use thiserror::Error;

use crate::ids::{AssetId, ClipId, EffectId, MarkerId, TrackId};

/// Errors returned by the core model, commands, persistence and engine.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("transaction label must not be empty")]
    EmptyLabel,

    #[error("transaction must contain at least one command")]
    EmptyCommands,

    #[error("unsupported schema_version {found}; expected {expected}")]
    InvalidSchemaVersion { found: u32, expected: u32 },

    #[error("invalid project: {0}")]
    Validation(String),

    #[error("duplicate {kind} id: {id}")]
    DuplicateId { kind: &'static str, id: String },

    #[error("clip overlap on track {track_id}")]
    Overlap { track_id: TrackId },

    #[error("unknown asset {0}")]
    UnknownAsset(AssetId),

    #[error("unknown track {0}")]
    UnknownTrack(TrackId),

    #[error("unknown clip {0}")]
    UnknownClip(ClipId),

    #[error("unknown effect {0}")]
    UnknownEffect(EffectId),

    #[error("unknown marker {0}")]
    UnknownMarker(MarkerId),

    #[error("nothing to undo")]
    NothingToUndo,

    #[error("nothing to redo")]
    NothingToRedo,

    #[error("history index {index} out of bounds for {len} entries")]
    HistoryIndexOutOfBounds { index: usize, len: usize },

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("recovery failed: {0}")]
    Recovery(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl CoreError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self::Validation(message.into())
    }
}
