//! wgpu offscreen compositor, WGSL shaders and video export pipeline (implemented in Wave 2).
//!
//! The offline renderer consumes the `kerframe_media::FrameProvider` contract, renders layers
//! into an `Rgba16Float` linear premultiplied workspace, converts to BT.709 limited `NV12` for
//! FFmpeg pipe export and provides deterministic RGBA8 frames for golden tests.
// Keeps the locked wgpu stack compiled into the skeleton; the compositor uses it from Wave 2.
pub use wgpu;
