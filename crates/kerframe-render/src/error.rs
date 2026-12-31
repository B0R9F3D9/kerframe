//! Error type for the render crate: device setup, compositing, readback and export.
//!
//! Every failure path in `kerframe-render` is expressed through [`RenderError`] so callers
//! (`kerframe-cli`, MCP host, tests) can surface actionable diagnostics without panicking.
//!
//! ```
//! use kerframe_render::RenderError;
//!
//! let error = RenderError::OddDimensions { width: 321, height: 180 };
//! assert!(error.to_string().contains("321x180"));
//! ```
use thiserror::Error;

/// Errors returned by the GPU compositor, headless device setup, readback and video export.
#[derive(Debug, Error)]
pub enum RenderError {
    /// Constant luminance requires a nonlinear chroma reconstruction.
    #[error("unsupported color matrix: BT.2020 constant luminance")]
    UnsupportedConstantLuminance,

    /// No usable `wgpu` adapter was found on this machine.
    #[error("no suitable GPU adapter available: {0}")]
    DeviceUnavailable(String),

    /// The adapter was found but `request_device` failed.
    #[error("GPU device request failed: {0}")]
    DeviceRequest(String),

    /// The shared `wgpu::Device` was lost.
    #[error("GPU device lost: {0}")]
    DeviceLost(String),

    /// Shader compilation or pipeline creation reported a validation error.
    #[error("GPU validation error: {0}")]
    Validation(String),

    /// A render or export parameter combination is invalid.
    #[error("invalid render configuration: {0}")]
    InvalidConfig(String),

    /// YUV420 output requires positive, even width and height.
    #[error("NV12/YUV420 output requires even width and height, got {width}x{height}")]
    OddDimensions {
        /// Requested width in pixels.
        width: u32,
        /// Requested height in pixels.
        height: u32,
    },

    /// The decoded frame uses a pixel format outside the frozen media hand-off contract.
    #[error("unsupported pixel format {format} in {context}")]
    UnsupportedPixelFormat {
        /// Pixel format reported by the decoder.
        format: String,
        /// Which stage rejected the frame.
        context: &'static str,
    },

    /// A decoded frame failed plane/stride validation or has zero dimensions.
    #[error("invalid decoded frame: {0}")]
    InvalidFrame(String),

    /// Copying GPU output into a host buffer failed or produced unexpected bytes.
    #[error("frame readback failed: {0}")]
    Readback(String),

    /// The caller did not provide PCM matching the export settings.
    #[error("audio export configuration: {0}")]
    AudioUnsupported(String),

    /// The [`kerframe_core::export::ExportConfig`] cannot be satisfied (empty path, odd canvas, ...).
    #[error("export configuration error: {0}")]
    ExportConfig(String),

    /// No encoder matching the requested codec is available in the active FFmpeg build.
    #[error("encoder unavailable: {0}")]
    EncoderUnavailable(String),

    /// A native codec or container step failed.
    #[error("native media export failed: {0}")]
    NativeEncode(String),

    /// Spawning the legacy ffmpeg CLI process failed.
    #[error("failed to launch ffmpeg: {0}")]
    FfmpegSpawn(String),

    /// `ffmpeg` exited with a non-zero status; `stderr` holds the tail of its diagnostics.
    #[error("ffmpeg exited with {status}: {stderr}")]
    FfmpegFailed {
        /// Exit status description (`exit code ...` or signal).
        status: String,
        /// Tail of the process standard error stream.
        stderr: String,
    },

    /// The export was cancelled through the cancellation flag.
    #[error("export cancelled")]
    ExportCancelled,

    /// Filesystem or pipe I/O failed during export.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
