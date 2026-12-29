//! Headless session services shared by the CLI and GUI entrypoints.

#![forbid(unsafe_code)]

pub mod autosave;
pub mod control;
pub mod diagnostics;
pub mod error;
pub mod export;
pub mod importing;
pub mod persist;
pub mod playback;
pub mod project_io;
pub mod settings_io;
#[cfg(test)]
mod test_support;
pub mod timeline_media;

pub use error::{SessionError, SessionResult, SessionResultExt};
pub use export::{ExportBridge, ExportProjectSnapshot, ExportService, start_export_audio};
pub use playback::MediaAudioSource;
#[cfg(feature = "playback")]
pub use playback::{project_playback, project_playback_with_shared_packet_rings};
