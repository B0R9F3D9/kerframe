//! Composition adapters for the application.

#![forbid(unsafe_code)]

mod audio_source;
mod export_audio;
mod export_service;

pub use export_audio::start_export_audio;
pub use export_service::ExportService;
#[cfg(feature = "playback")]
mod stream_source;

pub use audio_source::MediaAudioSource;

#[cfg(feature = "playback")]
pub fn project_playback(
    project: std::sync::Arc<kerframe_core::Project>,
    project_dir: Option<std::path::PathBuf>,
) -> Result<kerframe_audio::DevicePlayback, kerframe_audio::PlaybackError> {
    project_playback_with_shared_packet_rings(
        project,
        project_dir,
        std::sync::Arc::new(kerframe_media::SharedPacketRingCache::new()),
    )
}

#[cfg(feature = "playback")]
pub fn project_playback_with_shared_packet_rings(
    project: std::sync::Arc<kerframe_core::Project>,
    project_dir: Option<std::path::PathBuf>,
    shared_packet_rings: std::sync::Arc<kerframe_media::SharedPacketRingCache>,
) -> Result<kerframe_audio::DevicePlayback, kerframe_audio::PlaybackError> {
    kerframe_audio::DevicePlayback::spawn(move || {
        kerframe_audio::ProjectPcmSource::new(
            &project,
            stream_source::StreamingMediaSource::new_with_shared_packet_rings(
                project_dir,
                shared_packet_rings,
            )?,
        )
    })
}
