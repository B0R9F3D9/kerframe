//! Sequence/image probing and A/V sync audit tests for `kerframe-media`.
//!
//! Covers concrete-first-frame and directory sequences, `.peaks` caching and block boundaries,
//! reference pixel output, audio precision and format changes, encoder autodetect, rotation
//! conventions, printf pattern rules, MPEG-TS shared time bases and MP4 AAC priming.

#[path = "../common/mod.rs"]
mod common;
#[path = "../common_extra/mod.rs"]
mod common_extra;

mod audio;
mod frames;
mod metadata;
mod peaks;
mod sequences;
mod support;
mod timing;
