//! Layer texture cache keys and content fingerprints.

use kerframe_core::frames::{FramePayload, VideoFrame};
use kerframe_core::{
    AssetId, ColorMatrix, ColorMetadata, ColorPrimaries, ColorRange, PixelFormat, TimeUs,
    TransferFunction,
};

/// Hashable projection of a frame's [`ColorMetadata`] used by the layer texture cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayerFrameColor {
    chroma_location: kerframe_core::ChromaLocation,
    matrix: u8,
    range: u8,
    primaries: u8,
    transfer: u8,
    bit_depth: u8,
}

impl LayerFrameColor {
    fn from_metadata(color: ColorMetadata) -> Self {
        let matrix = match color.matrix {
            ColorMatrix::Bt709 => 0,
            ColorMatrix::Bt601 => 1,
            ColorMatrix::Bt2020Ncl => 2,
            ColorMatrix::Bt2020Cl => 4,
            ColorMatrix::Unknown => 3,
        };
        let range = match color.range {
            ColorRange::Limited => 0,
            ColorRange::Full => 1,
            ColorRange::Unknown => 2,
        };
        let primaries = match color.primaries {
            ColorPrimaries::Bt709 => 0,
            ColorPrimaries::Bt601 => 1,
            ColorPrimaries::Bt2020 => 2,
            ColorPrimaries::DisplayP3 => 3,
            ColorPrimaries::Unknown => 4,
        };
        let transfer = match color.transfer {
            TransferFunction::Bt709 => 0,
            TransferFunction::Srgb => 1,
            TransferFunction::Smpte2084 => 2,
            TransferFunction::Hlg => 3,
            TransferFunction::Unknown => 4,
        };
        Self {
            chroma_location: color.chroma_location,
            matrix,
            range,
            primaries,
            transfer,
            bit_depth: color.bit_depth,
        }
    }
}

/// Deterministic key identifying a decoded frame's converted layer texture in the VRAM cache.
///
/// The contract key is asset id + requested source time + frame metadata (dimensions, pixel
/// format, color metadata, returned PTS). A cheap content fingerprint (`content_hash`) guards
/// against a provider returning different pixels for the same key without scanning multi-megabyte
/// 4K frames on the CPU: small planes (up to 256 KiB) are hashed in full, larger planes hash
/// their head/tail bytes plus evenly spaced samples.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LayerFrameKey {
    /// Stable asset identifier that produced the frame.
    pub asset_id: AssetId,
    /// Requested source timestamp passed to the provider.
    pub source_time_us: TimeUs,
    /// Timestamp carried by the returned [`kerframe_core::frames::FrameMeta::pts_us`].
    pub frame_pts_us: TimeUs,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Decoded pixel format.
    pub format: PixelFormat,
    /// Color metadata affecting the input conversion constants.
    pub color: LayerFrameColor,
    /// Cheap content fingerprint of the frame planes.
    pub content_hash: u64,
}

impl LayerFrameKey {
    pub(super) fn new(asset_id: AssetId, source_time_us: TimeUs, frame: &VideoFrame) -> Self {
        Self {
            asset_id,
            source_time_us,
            frame_pts_us: frame.meta.pts_us,
            width: frame.meta.width,
            height: frame.meta.height,
            format: frame.meta.format.clone(),
            color: LayerFrameColor::from_metadata(frame.meta.color),
            content_hash: frame_content_hash(frame),
        }
    }
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const CONTENT_FULL_SCAN_LIMIT: usize = 256 * 1024;
const CONTENT_SAMPLE_BYTES: usize = 64;

fn hash_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn frame_content_hash(frame: &VideoFrame) -> u64 {
    match &frame.payload {
        FramePayload::Cpu(planes) => {
            let mut hash = hash_bytes(FNV_OFFSET_BASIS, &(planes.len() as u64).to_le_bytes());
            for plane in planes.iter() {
                hash = hash_bytes(hash, &(plane.data.len() as u64).to_le_bytes());
                hash = hash_bytes(hash, &(plane.stride as u64).to_le_bytes());
                if plane.data.len() <= CONTENT_FULL_SCAN_LIMIT {
                    hash = hash_bytes(hash, plane.data);
                    continue;
                }
                let len = plane.data.len();
                if let Some(head) = plane.data.get(..CONTENT_SAMPLE_BYTES) {
                    hash = hash_bytes(hash, head);
                }
                if let Some(tail) = plane.data.get(len - CONTENT_SAMPLE_BYTES..) {
                    hash = hash_bytes(hash, tail);
                }
                let denominator = (CONTENT_SAMPLE_BYTES as u128) - 1;
                for index in 0..CONTENT_SAMPLE_BYTES {
                    let sample = (len as u128 * index as u128 / denominator) as usize;
                    if let Some(&byte) = plane.data.get(sample) {
                        hash ^= u64::from(byte);
                        hash = hash.wrapping_mul(FNV_PRIME);
                    }
                }
            }
            hash
        }
        FramePayload::Gpu(surface) => {
            let mut hash = hash_bytes(FNV_OFFSET_BASIS, &surface.width.to_le_bytes());
            hash = hash_bytes(hash, &surface.height.to_le_bytes());
            hash_bytes(hash, &surface.handle_id.to_le_bytes())
        }
    }
}
