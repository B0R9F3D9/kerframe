//! Shared bounds on decoder and import frame geometry.
//!
//! FFmpeg's `AVCodecContext.max_pixels` enforces the total `16384 × 16384`
//! budget before allocation; the same `16384` per-side limit covers GPU
//! texture dimensions and is applied at probe, context creation and frame
//! conversion boundaries.

pub(crate) const MAX_FRAME_DIMENSION: i64 = 16_384;
pub(crate) const MAX_VIDEO_PIXELS: i64 = MAX_FRAME_DIMENSION * MAX_FRAME_DIMENSION;

pub(crate) fn within_frame_budget(width: i64, height: i64) -> bool {
    (1..=MAX_FRAME_DIMENSION).contains(&width) && (1..=MAX_FRAME_DIMENSION).contains(&height)
}

#[cfg(test)]
mod tests {
    use super::within_frame_budget;

    #[test]
    fn rejects_dimension_limits_before_computing_allocation_size() {
        assert!(within_frame_budget(16_384, 16_384));
        assert!(!within_frame_budget(16_385, 16_384));
        assert!(!within_frame_budget(1, i64::MAX));
        assert!(!within_frame_budget(-1, 16));
    }
}
