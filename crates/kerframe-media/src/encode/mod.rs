//! Video/audio encoding and muxing for export.

pub(crate) mod media_encoder;

pub use media_encoder::{
    AudioEncodeSpec, ChapterSpec, EncodeInputFrame, MediaEncoder, MoovPlacement, VideoEncodeSpec,
};
