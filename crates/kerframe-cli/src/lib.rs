//! Composition adapters for the application.

#![forbid(unsafe_code)]

mod audio_source;

pub use audio_source::MediaAudioSource;

#[cfg(feature = "playback")]
pub fn project_playback(
    project: std::sync::Arc<kerframe_core::Project>,
    project_dir: Option<std::path::PathBuf>,
) -> Result<kerframe_audio::DevicePlayback, kerframe_audio::PlaybackError> {
    kerframe_audio::DevicePlayback::spawn(move || {
        kerframe_audio::ProjectPcmSource::new(project, MediaAudioSource::new(project_dir))
    })
}
