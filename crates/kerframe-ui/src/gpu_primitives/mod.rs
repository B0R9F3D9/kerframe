//! GPU instanced waveform/filmstrip primitives and `ThumbnailAtlas` metadata.

mod atlas;
mod filmstrip;
mod peaks;
mod slot_buffers;

#[cfg(test)]
pub(crate) use slot_buffers::*;

pub use atlas::*;
pub use filmstrip::*;
pub use peaks::*;

#[cfg(test)]
mod style_tests;
#[cfg(test)]
mod tests;
