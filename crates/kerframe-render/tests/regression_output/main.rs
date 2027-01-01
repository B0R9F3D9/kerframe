//! Regression tests for output alignment, chroma siting, odd dimensions, crop/mipmap sampling,
//! dithering, unpremultiply thresholds, Multiply fast-path, layer cache keys and texture reuse.
//!
//! Every test creates its own headless `wgpu` device and computes expectations analytically.

#![expect(
    clippy::panic,
    reason = "integration test helpers report failures directly"
)]

#[path = "../common/mod.rs"]
mod common;

mod awkward;
mod cache;
mod conversion;
mod dither;
mod multiply;
mod sampling;
