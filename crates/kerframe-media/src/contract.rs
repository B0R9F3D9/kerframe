//! Public frame hand-off contract between `kerframe-media` and `kerframe-render`:
//! [`Plane`], [`DecodedFrame`], [`FrameRequest`], [`FrameProvider`] and [`MediaError`].
//!
//! The types keep their pinned names and signatures so a cache-free mock provider can be swapped
//! for the real [`crate::MediaEngine`] without touching the renderer.
//!
//! ```
//! use kerframe_core::{ColorMetadata, PixelFormat};
//! use kerframe_media::{DecodedFrame, Plane};
//!
//! let frame = DecodedFrame::new(
//!     4,
//!     4,
//!     PixelFormat::Nv12,
//!     vec![Plane::new(vec![0; 16], 4), Plane::new(vec![0; 8], 4)],
//!     ColorMetadata::default(),
//!     0,
//! );
//! assert!(frame.validate_layout().is_ok());
//! ```
use kerframe_core::{Asset, AssetId, ColorMetadata, CoreError, PixelFormat, TimeUs};
use thiserror::Error;

/// One tightly described image plane: bytes per row (`stride`) plus raw storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
}

impl Plane {
    pub fn new(data: Vec<u8>, stride: usize) -> Self {
        Self { data, stride }
    }
}

/// Decoded source frame delivered from `kerframe-media` to `kerframe-render`.
///
/// Supported layouts:
/// - `PixelFormat::Nv12`: planes `[Y, UV]`; UV is interleaved U/V, 1 byte per sample.
/// - `PixelFormat::Yuv420p`: planes `[Y, U, V]`, 8-bit samples.
/// - `PixelFormat::P010`: planes `[Y, UV]`; 10-bit samples stored little-endian in 16 bits
///   normalized to the low 10 bits (`0..=1023`) rather than FFmpeg's MSB-aligned `sample << 6`
///   storage (Y: `width * 2` bytes per row; UV: interleaved U/V pairs, `ceil(width/2) * 4`
///   bytes per row).
/// - `PixelFormat::Yuva420p`: planes `[Y, U, V, A]`; A is full-resolution 8-bit alpha.
/// - `PixelFormat::Rgba` / `Bgra` / `Argb` / `Abgr`: one plane, 4 bytes per pixel, straight alpha.
/// - `PixelFormat::Gray`: one plane, 1 byte per pixel.
///
/// `color` preserves the stream/frame metadata (matrix, range, primaries, transfer, bit depth)
/// so the GPU input converter never guesses beyond the documented fallback rules.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub planes: Vec<Plane>,
    pub color: ColorMetadata,
    pub pts_us: TimeUs,
}

impl DecodedFrame {
    pub fn new(
        width: u32,
        height: u32,
        format: PixelFormat,
        planes: Vec<Plane>,
        color: ColorMetadata,
        pts_us: TimeUs,
    ) -> Self {
        Self {
            width,
            height,
            format,
            planes,
            color,
            pts_us,
        }
    }

    /// Convenience constructor for a straight-alpha RGBA8 frame.
    pub fn rgba8(
        width: u32,
        height: u32,
        data: Vec<u8>,
        color: ColorMetadata,
        pts_us: TimeUs,
    ) -> Self {
        let stride = usize::try_from(width).unwrap_or(0).saturating_mul(4);
        Self::new(
            width,
            height,
            PixelFormat::Rgba,
            vec![Plane::new(data, stride)],
            color,
            pts_us,
        )
    }

    pub fn is_alpha(&self) -> bool {
        self.format.is_alpha()
    }

    /// Validates plane count, strides and buffer lengths for the declared format.
    pub fn validate_layout(&self) -> Result<(), MediaError> {
        if self.width == 0 || self.height == 0 {
            return Err(MediaError::InvalidData(
                "decoded frame must have positive dimensions".to_owned(),
            ));
        }
        let width = usize::try_from(self.width).unwrap_or(usize::MAX);
        let height = usize::try_from(self.height).unwrap_or(usize::MAX);
        match &self.format {
            PixelFormat::Nv12 => {
                self.expect_planes(2)?;
                let uv_width = width.div_ceil(2).saturating_mul(2);
                let uv_height = height.div_ceil(2);
                self.check_plane(0, width, height)?;
                self.check_plane(1, uv_width, uv_height)
            }
            PixelFormat::Yuv420p => {
                self.expect_planes(3)?;
                let chroma_width = width.div_ceil(2);
                let chroma_height = height.div_ceil(2);
                self.check_plane(0, width, height)?;
                self.check_plane(1, chroma_width, chroma_height)?;
                self.check_plane(2, chroma_width, chroma_height)
            }
            PixelFormat::P010 => {
                self.expect_planes(2)?;
                let chroma_width = width.div_ceil(2);
                let chroma_height = height.div_ceil(2);
                self.check_plane_exact(0, width.saturating_mul(2), height, 2)?;
                self.check_plane_exact(1, chroma_width.saturating_mul(4), chroma_height, 4)
            }
            PixelFormat::Yuva420p => {
                self.expect_planes(4)?;
                let chroma_width = width.div_ceil(2);
                let chroma_height = height.div_ceil(2);
                self.check_plane(0, width, height)?;
                self.check_plane(1, chroma_width, chroma_height)?;
                self.check_plane(2, chroma_width, chroma_height)?;
                self.check_plane(3, width, height)
            }
            PixelFormat::Rgba | PixelFormat::Bgra | PixelFormat::Argb | PixelFormat::Abgr => {
                self.expect_planes(1)?;
                self.check_plane(0, width.saturating_mul(4), height)
            }
            PixelFormat::Gray => {
                self.expect_planes(1)?;
                self.check_plane(0, width, height)
            }
            other => Err(MediaError::Unsupported(format!(
                "decoded frame format {other} is not accepted by the contract; normalize to NV12, YUV420P, P010, YUVA420P, RGBA8 or Gray"
            ))),
        }
    }

    fn expect_planes(&self, expected: usize) -> Result<(), MediaError> {
        if self.planes.len() != expected {
            return Err(MediaError::InvalidData(format!(
                "frame format {} requires {expected} plane(s), got {}",
                self.format,
                self.planes.len()
            )));
        }
        Ok(())
    }

    /// Validates a plane whose row stride must also be aligned to `stride_alignment` bytes.
    fn check_plane_exact(
        &self,
        index: usize,
        min_row_bytes: usize,
        rows: usize,
        stride_alignment: usize,
    ) -> Result<(), MediaError> {
        self.check_plane(index, min_row_bytes, rows)?;
        let Some(plane) = self.planes.get(index) else {
            return Err(MediaError::InvalidData(format!(
                "frame format {} requires plane {index}",
                self.format
            )));
        };
        if !plane.stride.is_multiple_of(stride_alignment) {
            return Err(MediaError::InvalidData(format!(
                "plane {index} stride {} must be a multiple of {stride_alignment}",
                plane.stride
            )));
        }
        Ok(())
    }

    fn check_plane(
        &self,
        index: usize,
        min_row_bytes: usize,
        rows: usize,
    ) -> Result<(), MediaError> {
        let Some(plane) = self.planes.get(index) else {
            return Err(MediaError::InvalidData(format!(
                "frame format {} requires plane {index}",
                self.format
            )));
        };
        if plane.stride < min_row_bytes {
            return Err(MediaError::InvalidData(format!(
                "plane {index} stride {} is smaller than required {min_row_bytes}",
                plane.stride
            )));
        }
        let required = plane.stride.saturating_mul(rows);
        if plane.data.len() < required {
            return Err(MediaError::InvalidData(format!(
                "plane {index} has {} bytes, expected at least {required}",
                plane.data.len()
            )));
        }
        Ok(())
    }
}

/// Request passed to a [`FrameProvider`] for one clip frame.
#[derive(Debug, Clone, Copy)]
pub struct FrameRequest<'a> {
    pub asset: &'a Asset,
    pub source_time_us: TimeUs,
}

impl<'a> FrameRequest<'a> {
    pub fn new(asset: &'a Asset, source_time_us: TimeUs) -> Self {
        Self {
            asset,
            source_time_us,
        }
    }
}

/// Synchronous frame source used by the renderer (engine, cache and cache-free mocks alike).
///
/// Returning `Err` lets the renderer draw its deterministic MissingMedia/corrupt placeholder.
pub trait FrameProvider {
    fn frame(&mut self, request: &FrameRequest<'_>) -> Result<DecodedFrame, MediaError>;
}

/// Errors returned by the media crate.
#[derive(Debug, Error)]
pub enum MediaError {
    #[error("ffprobe failed for {path}: {message}")]
    Probe { path: String, message: String },

    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),

    #[error("decode failed: {0}")]
    Decode(String),

    #[error("unsupported media: {0}")]
    Unsupported(String),

    #[error("invalid media data: {0}")]
    InvalidData(String),

    #[error("asset not found: {0}")]
    AssetNotFound(AssetId),

    #[error("asset is offline/missing: {0}")]
    AssetOffline(AssetId),

    #[error("audio stream_index {0} not found")]
    AudioStreamNotFound(u32),

    #[error("executable not found: {0}")]
    ExecutableNotFound(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(String),

    #[error("core error: {0}")]
    Core(#[from] CoreError),

    #[error("media error: {0}")]
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::{DecodedFrame, MediaError, Plane};
    use kerframe_core::{ColorMetadata, PixelFormat};

    fn frame(width: u32, height: u32, format: PixelFormat, planes: Vec<Plane>) -> DecodedFrame {
        DecodedFrame::new(width, height, format, planes, ColorMetadata::default(), 0)
    }

    fn plane(rows: usize, row_bytes: usize) -> Plane {
        Plane::new(vec![0; rows * row_bytes], row_bytes)
    }

    #[test]
    fn validates_supported_frame_layouts() {
        let nv12 = frame(4, 4, PixelFormat::Nv12, vec![plane(4, 4), plane(2, 4)]);
        assert!(nv12.validate_layout().is_ok());

        let yuv420p = frame(
            4,
            4,
            PixelFormat::Yuv420p,
            vec![plane(4, 4), plane(2, 2), plane(2, 2)],
        );
        assert!(yuv420p.validate_layout().is_ok());

        let p010 = frame(4, 4, PixelFormat::P010, vec![plane(4, 8), plane(2, 8)]);
        assert!(p010.validate_layout().is_ok());

        let yuva420p = frame(
            4,
            4,
            PixelFormat::Yuva420p,
            vec![plane(4, 4), plane(2, 2), plane(2, 2), plane(4, 4)],
        );
        assert!(yuva420p.validate_layout().is_ok());

        let rgba = frame(2, 2, PixelFormat::Rgba, vec![plane(2, 8)]);
        assert!(rgba.validate_layout().is_ok());
        assert!(rgba.is_alpha());
    }

    #[test]
    fn rejects_bad_strides_short_buffers_and_zero_sizes() {
        let bad_stride = frame(2, 2, PixelFormat::Rgba, vec![plane(2, 4)]);
        assert!(matches!(
            bad_stride.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let short_buffer = frame(2, 2, PixelFormat::Rgba, vec![Plane::new(vec![0; 12], 8)]);
        assert!(matches!(
            short_buffer.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let zero_size = frame(0, 2, PixelFormat::Rgba, vec![plane(2, 8)]);
        assert!(matches!(
            zero_size.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let missing_uv = frame(4, 4, PixelFormat::Nv12, vec![plane(4, 4)]);
        assert!(matches!(
            missing_uv.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let odd_p010_stride = frame(
            4,
            4,
            PixelFormat::P010,
            vec![Plane::new(vec![0; 4 * 9], 9), plane(2, 8)],
        );
        assert!(matches!(
            odd_p010_stride.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let half_aligned_uv_p010 = frame(
            4,
            4,
            PixelFormat::P010,
            vec![
                Plane::new(vec![0; 4 * 8], 8),
                Plane::new(vec![0; 2 * 10], 10),
            ],
        );
        assert!(matches!(
            half_aligned_uv_p010.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));
        let aligned_uv_p010 = frame(
            4,
            4,
            PixelFormat::P010,
            vec![
                Plane::new(vec![0; 4 * 8], 8),
                Plane::new(vec![0; 2 * 12], 12),
            ],
        );
        assert!(aligned_uv_p010.validate_layout().is_ok());

        let extra_plane = frame(2, 2, PixelFormat::Rgba, vec![plane(2, 8), plane(2, 8)]);
        assert!(matches!(
            extra_plane.validate_layout(),
            Err(MediaError::InvalidData(_))
        ));

        let unsupported = frame(2, 2, PixelFormat::Other("yuv411p".to_owned()), vec![]);
        assert!(matches!(
            unsupported.validate_layout(),
            Err(MediaError::Unsupported(_))
        ));
    }
}
