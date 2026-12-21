//! Video/audio encoding and muxing for export.

pub(crate) mod media_encoder;

pub use media_encoder::{
    AudioEncodeSpec, EncodeInputFrame, MediaEncoder, MoovPlacement, VideoEncodeSpec,
};
