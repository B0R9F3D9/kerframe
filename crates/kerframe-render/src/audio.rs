//! Timeline-synchronous PCM source contract for video export.
//!
//! `kerframe-render` never depends on `kerframe-audio`. The export API accepts an optional
//! object-safe [`AudioSampleSource`]; in Phase 1 `kerframe-cli` passes `None` and any non-`None`
//! source or `include_audio` request returns [`crate::RenderError::AudioUnsupported`].

use crate::error::RenderError;

/// Object-safe source of interleaved `f32` PCM samples synchronized with the export timeline.
///
/// Implementations (created by the CLI adapter around the offline mixer) return blocks of
/// `frames * channels` samples in timeline order starting at `t = 0`. Phase 1 export is
/// video-only; implementations exist so the API and CLI wiring are ready for Phase 2.
///
/// ```
/// use kerframe_render::{AudioSampleSource, RenderError};
///
/// struct Silence {
///     sample_rate: u32,
///     channels: u16,
/// }
///
/// impl AudioSampleSource for Silence {
///     fn sample_rate(&self) -> u32 {
///         self.sample_rate
///     }
///
///     fn channels(&self) -> u16 {
///         self.channels
///     }
///
///     fn next_samples(&mut self, frames: usize) -> Result<Vec<f32>, RenderError> {
///         Ok(vec![0.0; frames * usize::from(self.channels)])
///     }
/// }
///
/// let mut source = Silence { sample_rate: 48_000, channels: 2 };
/// let block = source.next_samples(2)?;
/// assert_eq!(block.len(), 4);
/// # Ok::<(), kerframe_render::RenderError>(())
/// ```
pub trait AudioSampleSource: Send {
    /// Sample rate of the produced PCM blocks in Hz.
    fn sample_rate(&self) -> u32;

    /// Number of interleaved channels per frame.
    fn channels(&self) -> u16;

    /// Produces the next `frames` interleaved `f32` frames (`frames * channels` samples).
    fn next_samples(&mut self, frames: usize) -> Result<Vec<f32>, RenderError>;
}
