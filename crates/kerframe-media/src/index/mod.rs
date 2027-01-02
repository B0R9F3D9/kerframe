//! Container indexing: MP4 sample tables and exact video presentation timestamps.

pub(crate) mod mp4_index;
mod pool;
mod table;

pub(crate) use pool::{PtsIndexJob, spawn_packet_index};
pub use table::{
    CPU_SEEK_PENALTY_FRAMES, FramePtsIndex, HW_SEEK_PENALTY_FRAMES, PtsIndexSource,
    SEEK_PENALTY_FRAMES, adaptive_seek_penalty_frames,
};
pub(crate) use table::{
    IndexStream, likely_mp4, resolve_stream, resolve_stream_in_format, select_video_stream,
    video_stream,
};
