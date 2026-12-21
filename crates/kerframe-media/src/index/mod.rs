//! Container indexing: MP4 sample tables and exact video presentation timestamps.

pub(crate) mod mp4_index;
mod pool;
mod table;

pub(crate) use pool::{PtsIndexJob, spawn_packet_index};
pub use table::{FramePtsIndex, PtsIndexSource};
pub(crate) use table::{
    IndexStream, likely_mp4, resolve_stream, resolve_stream_in_format, select_video_stream,
};
