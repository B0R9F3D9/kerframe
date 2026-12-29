//! Headless session services shared by the CLI and GUI entrypoints.

#![forbid(unsafe_code)]

pub mod autosave;
pub mod control;
pub mod diagnostics;
pub mod error;
pub mod export;
pub mod importing;
pub mod library;
pub mod persistence;
pub use persistence::{persist, settings_io};
pub mod playback;

/// Media crate facade for session clients.
pub use kerframe_audio as audio;
pub use kerframe_media as media;
pub mod preview;
pub mod project_io;
pub mod still_frame;
#[cfg(test)]
mod test_support;
pub mod timeline_media;

pub use error::{SessionError, SessionResult, SessionResultExt};
pub use export::{ExportBridge, ExportProjectSnapshot, ExportService, start_export_audio};
pub use persistence::recovery::{
    ActiveRecoveryTarget, JournalOp, RecoveredProject, RecoveryCandidate, RecoverySource,
    SessionState, default_autosaves_root, default_recovery_root, discard_session,
    load_recovered_project, scan_recovery_candidates, write_active_emergency_dump,
};
pub use persistence::{
    from_json_str, load_project_file, refresh_asset_statuses, resolve_asset_path,
    save_project_atomic, to_json_string,
};
pub use playback::MediaAudioSource;
#[cfg(feature = "playback")]
pub use playback::{project_playback, project_playback_with_shared_packet_rings};
pub use preview::{
    ClockSample, DEFAULT_VSYNC_INTERVAL, GpuPreviewImage, MasterClock, PREVIEW_QUEUE_DEPTH,
    PREVIEW_RING_SLOTS, PreviewBackend, PreviewFrame, PreviewImage, PreviewRenderer,
    PreviewRendererConfig, PreviewRequest, PreviewScale,
};
