//! `rusty_ffmpeg 0.16.7` requires `bindgen ^0.71`, but bindgen 0.71 emits
//! opaque FFmpeg structs with libclang 23. Re-export bindgen 0.73.2 under the
//! 0.71.x patch slot so every platform generates native bindings.
pub use bindgen_upstream::*;
