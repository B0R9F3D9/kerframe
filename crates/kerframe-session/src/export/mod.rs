//! Background export orchestration, PCM preparation and the native Decode → GPU Composite → Encode + Mux pipeline.

mod audio;
mod audio_source;
mod bridge;
mod native;
mod preview;
mod service;

pub use audio::start_export_audio;
pub use audio_source::AudioSampleSource;
pub use bridge::{ExportBridge, ExportProjectSnapshot, ExportRequest, ExportRequestError};
pub use native::{
    CodecFamily, ExportFrameSample, ExportOptions, ExportPlan, ExportReport, ExportTimings,
    available_encoders, export_audio_only, export_range_us, export_video, export_video_prefetched,
    export_video_prefetched_device, export_video_with_options, plan_export, project_duration_us,
    resolve_export_config,
};
pub use preview::PreviewEncoding;
pub use service::ExportService;

#[must_use]
pub fn normalize_codec_option_key(key: &str) -> &str {
    key.trim().trim_start_matches('-').trim_end_matches(":v")
}
