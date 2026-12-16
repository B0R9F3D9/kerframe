//! Output frame containers produced by the offscreen compositor.
//!
//! All output formats are **display-referred sRGB**: the GPU output pass applies the exact
//! sRGB OETF and encodes Y'CbCr with BT.709 luma-matrix coefficients (no BT.709 camera OETF),
//! so sRGB/BT.709 limited-range code 0.5 round-trips through preview and export consistently.
//!
//! - [`RgbaFrame`]: straight-alpha sRGB RGBA8 bytes (`width * height * 4`, tightly packed).
//! - [`Nv12Frame`]: 8-bit display-referred sRGB + BT.709-matrix limited-range NV12 with separate
//!   `y` (`width * height`, codes 16..235) and `uv` (`width * height / 2`, interleaved U/V,
//!   codes 16..240) planes; packed densely on the GPU with deterministic IGN dithering.
//! - [`Yuv420p10Frame`]: 10-bit display-referred sRGB + BT.709-matrix limited-range planar YUV
//!   with exact integer code values (`0..=1023`, limited Y 64..940 / chroma 64..960) per
//!   sample written directly by the GPU; [`Yuv420p10Frame::to_le_bytes`] writes FFmpeg's
//!   `yuv420p10le` rawvideo layout.
//!
//! ```
//! use kerframe_render::Nv12Frame;
//!
//! let frame = Nv12Frame { width: 2, height: 2, y: vec![16; 4], uv: vec![128; 2] };
//! assert_eq!(frame.y.len(), 4);
//! assert_eq!(frame.uv.len(), 2);
//! assert_eq!(frame.data().len(), 6);
//! ```

/// Straight-alpha sRGB RGBA8 frame (`4` bytes per pixel, row-major, top-to-bottom).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 bytes (`width * height * 4`).
    pub data: Vec<u8>,
}

/// 8-bit display-referred sRGB + BT.709-matrix limited-range NV12 frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nv12Frame {
    /// Frame width in pixels (always even for NV12 output).
    pub width: u32,
    /// Frame height in pixels (always even for NV12 output).
    pub height: u32,
    /// Full-resolution luma plane (`width * height` bytes, limited range 16..235).
    pub y: Vec<u8>,
    /// Half-resolution interleaved chroma plane (`width * height / 2` bytes, U then V,
    /// limited range 16..240).
    pub uv: Vec<u8>,
}

impl Nv12Frame {
    /// Total byte length of the raw `nv12` frame (`y.len() + uv.len()`).
    pub fn byte_len(&self) -> usize {
        self.y.len().saturating_add(self.uv.len())
    }

    /// Returns a tightly packed `nv12` buffer: luma plane followed by the UV plane.
    ///
    /// ```
    /// let frame = kerframe_render::Nv12Frame {
    ///     width: 2,
    ///     height: 2,
    ///     y: vec![16, 16, 16, 16],
    ///     uv: vec![128, 128],
    /// };
    /// assert_eq!(frame.data(), vec![16, 16, 16, 16, 128, 128]);
    /// ```
    pub fn data(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.byte_len());
        out.extend_from_slice(&self.y);
        out.extend_from_slice(&self.uv);
        out
    }
}

/// 10-bit display-referred sRGB + BT.709-matrix limited-range planar YUV420 frame
/// (`yuv420p10le` sample layout, exact integer codes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Yuv420p10Frame {
    /// Frame width in pixels (always even for YUV420 output).
    pub width: u32,
    /// Frame height in pixels (always even for YUV420 output).
    pub height: u32,
    /// Full-resolution luma samples, each in `0..=1023` (limited range 64..940).
    pub y: Vec<u16>,
    /// Half-resolution Cb samples, each in `0..=1023` (limited range 64..960).
    pub u: Vec<u16>,
    /// Half-resolution Cr samples, each in `0..=1023` (limited range 64..960).
    pub v: Vec<u16>,
}

impl Yuv420p10Frame {
    /// Total byte length of the little-endian raw frame (`(y + u + v) * 2`).
    pub fn byte_len(&self) -> usize {
        self.y
            .len()
            .saturating_add(self.u.len())
            .saturating_add(self.v.len())
            .saturating_mul(2)
    }

    /// Serializes to FFmpeg's `yuv420p10le` rawvideo layout (Y, then U, then V, 16-bit LE).
    pub fn to_le_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.byte_len());
        for plane in [&self.y, &self.u, &self.v] {
            for sample in plane {
                out.extend_from_slice(&sample.to_le_bytes());
            }
        }
        out
    }
}

/// 8-bit display-referred sRGB + BT.709 limited-range planar YUV420 frame (`yuv420p`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Yuv420pFrame {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl Yuv420pFrame {
    /// Total dense byte length (`y + u + v`).
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.y
            .len()
            .saturating_add(self.u.len())
            .saturating_add(self.v.len())
    }

    /// Concatenates Y, U and V planes into FFmpeg's dense `yuv420p` rawvideo layout.
    #[must_use]
    pub fn data(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.byte_len());
        out.extend_from_slice(&self.y);
        out.extend_from_slice(&self.u);
        out.extend_from_slice(&self.v);
        out
    }
}

/// 10-bit display-referred sRGB + BT.709 limited-range semi-planar P010LE frame (`sample << 6`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct P010Frame {
    pub width: u32,
    pub height: u32,
    /// Full-resolution MSB-aligned 10-bit luma words (`sample << 6`).
    pub y: Vec<u16>,
    /// Half-resolution interleaved `(U << 6, V << 6)` chroma words.
    pub uv: Vec<u16>,
}

impl P010Frame {
    /// Total dense byte length (`(y + uv) * 2`).
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.y.len().saturating_add(self.uv.len()).saturating_mul(2)
    }

    /// Serializes to FFmpeg's `p010le` rawvideo layout.
    #[must_use]
    pub fn to_le_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.byte_len());
        for plane in [&self.y, &self.uv] {
            for sample in plane {
                out.extend_from_slice(&sample.to_le_bytes());
            }
        }
        out
    }
}
