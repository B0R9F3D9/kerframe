//! Background export orchestration, PCM preparation and the native Decode → GPU Composite → Encode + Mux pipeline.

mod audio;
mod audio_source;
mod bridge;
mod native;
mod service;

pub use audio::start_export_audio;
pub use audio_source::AudioSampleSource;
pub use bridge::{ExportBridge, ExportProjectSnapshot};
pub use native::{
    CodecFamily, EncoderFamily, ExportFrameSample, ExportOptions, ExportPlan, ExportReport,
    ExportTimings, FFMPEG_PROGRAM, RawVideoFormat, available_encoders, build_ffmpeg_args,
    encoder_family, export_audio_only, export_range_us, export_video, export_video_prefetched,
    export_video_prefetched_device, export_video_with_options, format_command, native_video_spec,
    parse_encoder_list, plan_export, project_duration_us, resolve_export_config,
};
pub use service::ExportService;
