//! Binary `.peaks` v1 waveform generation, mipmap pyramid construction and OS-cache I/O.
//!
//! [`compute_peaks`] decodes the selected audio stream through [`crate::audio`] (`rsmpeg`, never
//! an FFmpeg CLI) into `f32` PCM and folds it into min/max [`AudioPeak`] blocks of `step_ms`.
//! Cached waveforms are stored in the OS user cache directory (`cache_dir()/kerframe/peaks/<path_hash>-s<N>.peaks`)
//! rather than beside user source files, using a little-endian 72-byte binary header, `i16`
//! quantized `(min, max)` blocks (`32767.0`), and a `/2` mipmap pyramid down to a single block.
//! Corrupt, truncated or stale caches are logged and recomputed without panicking; writes use
//! temp-file + `sync_all` + atomic `rename`.
//!
//! ```no_run
//! use std::path::Path;
//! use kerframe_core::AssetId;
//! use kerframe_media::{asset_from_probe, compute_peaks, probe_file};
//!
//! let source = Path::new("voice.wav");
//! let asset = asset_from_probe(
//!     AssetId::from("voice"),
//!     source,
//!     Path::new("."),
//!     &probe_file(source)?,
//! );
//! let peaks = compute_peaks(&asset, 0, 10)?;
//! assert_eq!(peaks.step_ms, 10);
//! # Ok::<(), kerframe_media::MediaError>(())
//! ```
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::ops::Range;
use std::panic::AssertUnwindSafe;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use directories::ProjectDirs;
use kerframe_core::frames::{AudioPeak, AudioPeaks};
use kerframe_core::{APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER, Asset, AssetId, TimeUs};

use crate::audio::decode_audio_frames;
use crate::contract::MediaError;
use crate::paths::{
    AssetFingerprint, SourceFingerprint, ensure_online, fingerprint_file, resolve_asset_file_in,
    source_fingerprint_id,
};
use crate::util::panic_message;

/// Four-byte file magic identifying binary `.peaks` v1 files.
pub const PEAKS_MAGIC: [u8; 4] = *b"KFPK";
/// Supported `.peaks` binary format version.
pub const PEAKS_VERSION: u16 = 1;
/// Fixed header size in bytes for `.peaks` v1.
pub const PEAKS_HEADER_SIZE: u16 = 72;

static PEAKS_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Decoded 72-byte little-endian header of a binary `.peaks` v1 file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeaksHeader {
    pub version: u16,
    pub header_size: u16,
    pub step_ms: u32,
    pub count: u32,
    pub level_count: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub path_hash: [u8; 8],
    pub file_size: u64,
    pub mtime_ns: i64,
    pub dev: u64,
    pub ino: u64,
    pub total_samples: u64,
}

impl PeaksHeader {
    /// Serializes the 72-byte little-endian `.peaks` v1 header.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 72] {
        let mut buf = [0u8; 72];
        buf[0..4].copy_from_slice(&PEAKS_MAGIC);
        buf[4..6].copy_from_slice(&self.version.to_le_bytes());
        buf[6..8].copy_from_slice(&self.header_size.to_le_bytes());
        buf[8..12].copy_from_slice(&self.step_ms.to_le_bytes());
        buf[12..16].copy_from_slice(&self.count.to_le_bytes());
        buf[16..18].copy_from_slice(&self.level_count.to_le_bytes());
        buf[18..20].copy_from_slice(&self.channels.to_le_bytes());
        buf[20..24].copy_from_slice(&self.sample_rate.to_le_bytes());
        buf[24..32].copy_from_slice(&self.path_hash);
        buf[32..40].copy_from_slice(&self.file_size.to_le_bytes());
        buf[40..48].copy_from_slice(&(self.mtime_ns as u64).to_le_bytes());
        buf[48..56].copy_from_slice(&self.dev.to_le_bytes());
        buf[56..64].copy_from_slice(&self.ino.to_le_bytes());
        buf[64..72].copy_from_slice(&self.total_samples.to_le_bytes());
        buf
    }

    /// Parses and validates a 72-byte `.peaks` v1 header without touching `serde_json`.
    pub fn from_bytes(buf: &[u8; 72]) -> Result<Self, MediaError> {
        if buf[0..4] != PEAKS_MAGIC {
            return Err(MediaError::InvalidData(
                "invalid peaks cache magic header".to_owned(),
            ));
        }
        let version = u16::from_le_bytes([buf[4], buf[5]]);
        if version != PEAKS_VERSION {
            return Err(MediaError::InvalidData(format!(
                "unsupported peaks cache version {version}"
            )));
        }
        let header_size = u16::from_le_bytes([buf[6], buf[7]]);
        if header_size != PEAKS_HEADER_SIZE {
            return Err(MediaError::InvalidData(format!(
                "unexpected peaks header_size {header_size}"
            )));
        }
        let step_ms = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        validate_step_ms(step_ms)?;
        let count = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
        let level_count = u16::from_le_bytes([buf[16], buf[17]]);
        let expected_levels = mipmap_level_counts(count);
        if usize::from(level_count) != expected_levels.len() {
            return Err(MediaError::InvalidData(format!(
                "corrupt peaks level_count {level_count} for count {count}"
            )));
        }
        let channels = u16::from_le_bytes([buf[18], buf[19]]);
        let sample_rate = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
        let mut path_hash = [0u8; 8];
        path_hash.copy_from_slice(&buf[24..32]);
        let file_size = u64::from_le_bytes(slice_8(&buf[32..40]));
        let mtime_ns = u64::from_le_bytes(slice_8(&buf[40..48])) as i64;
        let dev = u64::from_le_bytes(slice_8(&buf[48..56]));
        let ino = u64::from_le_bytes(slice_8(&buf[56..64]));
        let total_samples = u64::from_le_bytes(slice_8(&buf[64..72]));
        Ok(Self {
            version,
            header_size,
            step_ms,
            count,
            level_count,
            channels,
            sample_rate,
            path_hash,
            file_size,
            mtime_ns,
            dev,
            ino,
            total_samples,
        })
    }

    /// Returns expected total byte size of header plus all mipmap levels.
    pub fn expected_file_bytes(&self) -> Result<u64, MediaError> {
        let levels = mipmap_level_counts(self.count);
        let mut payload_bytes = 0u64;
        for blocks in levels {
            let level_bytes = u64::from(blocks).checked_mul(4).ok_or_else(|| {
                MediaError::InvalidData("peaks mipmap level byte size overflow".to_owned())
            })?;
            payload_bytes = payload_bytes.checked_add(level_bytes).ok_or_else(|| {
                MediaError::InvalidData("peaks mipmap total byte size overflow".to_owned())
            })?;
        }
        u64::from(self.header_size)
            .checked_add(payload_bytes)
            .ok_or_else(|| MediaError::InvalidData("peaks file byte size overflow".to_owned()))
    }

    fn matches_source(&self, hash: [u8; 8], fp: &SourceFingerprint) -> bool {
        let cached = SourceFingerprint {
            path: String::new(),
            size: self.file_size,
            mtime_ns: self.mtime_ns,
            dev: self.dev,
            ino: self.ino,
        };
        self.path_hash == hash && cached.same_content_identity(fp)
    }
}

/// Quantized min/max pair stored in one level of a `.peaks` mipmap pyramid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PeakBlock {
    pub min: i16,
    pub max: i16,
}

impl PeakBlock {
    #[must_use]
    pub const fn new(min: i16, max: i16) -> Self {
        Self { min, max }
    }
}

/// One validated `.peaks` mipmap level together with its source identity and header.
#[derive(Clone, Debug)]
pub struct PeaksLevel {
    pub asset_fingerprint: AssetFingerprint,
    pub header: PeaksHeader,
    pub level: u16,
    pub blocks: Vec<PeakBlock>,
    pub rms: super::rms::RmsEnvelope,
}

impl PeaksLevel {
    pub fn payload_bytes(&self) -> usize {
        self.blocks.len() * size_of::<PeakBlock>() + self.rms.codes.len()
    }
}

/// Request for one background `.peaks` mipmap level generation/load.
#[derive(Clone, Debug)]
pub struct PeaksLevelRequest {
    pub asset: Asset,
    pub project_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub stream_index: u32,
    pub step_ms: u32,
    pub level: u16,
}

/// Computes a mipmap level such that the visible source span is drawn with at most
/// `target_columns` bars. Level 0 is the base `.peaks` resolution.
#[must_use]
pub fn select_peaks_level_for_span(
    step_ms: u32,
    source_start_us: TimeUs,
    source_end_us: TimeUs,
    target_columns: u32,
) -> u16 {
    let step_us = u128::from(step_ms.max(1)).saturating_mul(1_000);
    let columns = u128::from(target_columns.max(1));
    let start = u128::try_from(source_start_us.max(0)).unwrap_or(0);
    let end = u128::try_from(source_end_us.max(0)).unwrap_or(0).max(start);
    let mut level = 0u16;
    for candidate in 0..=30u16 {
        let block = step_us.saturating_mul(1u128 << candidate.min(30));
        if block == 0 {
            level = candidate;
            break;
        }
        let first = start / block;
        let last = end.saturating_sub(1) / block.max(1);
        let blocks = if end > start {
            last.saturating_sub(first).saturating_add(1)
        } else {
            1
        };
        level = candidate;
        if blocks <= columns {
            break;
        }
    }
    level
}

fn slice_8(slice: &[u8]) -> [u8; 8] {
    let mut out = [0u8; 8];
    out.copy_from_slice(slice);
    out
}

/// Quantizes an `f32` amplitude in `[-1.0; 1.0]` into an `i16` peak word (`round(v * 32767.0)`).
#[must_use]
pub fn quantize_peak_sample(value: f32) -> i16 {
    let clamped = if value.is_finite() {
        value.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    (clamped * 32767.0).round() as i16
}

/// Reconstructs an `f32` peak amplitude from its quantized `i16` value.
#[must_use]
pub fn dequantize_peak_sample(sample: i16) -> f32 {
    f32::from(sample) / 32767.0
}

fn mipmap_level_counts(base_count: u32) -> Vec<u32> {
    if base_count == 0 {
        return Vec::new();
    }
    let mut counts = Vec::new();
    let mut current = base_count;
    loop {
        counts.push(current);
        if current <= 1 {
            break;
        }
        current = current.div_ceil(2);
    }
    counts
}

/// Picks the finest mipmap level whose block count does not exceed `viewport_width_px`, returning
/// `(level_index, block_count)`. Returns `(0, 0)` when the peak stream has zero blocks.
#[must_use]
pub fn select_peaks_level_for_viewport(base_count: u32, viewport_width_px: u32) -> (u16, u32) {
    let counts = mipmap_level_counts(base_count);
    if counts.is_empty() {
        return (0, 0);
    }
    let target = viewport_width_px.max(1);
    for (idx, &count) in counts.iter().enumerate() {
        if count <= target {
            return (u16::try_from(idx).unwrap_or(u16::MAX), count);
        }
    }
    let last_idx = counts.len().saturating_sub(1);
    (
        u16::try_from(last_idx).unwrap_or(u16::MAX),
        counts[last_idx],
    )
}

#[derive(Debug, Clone)]
pub(crate) struct ComputedPeaksData {
    pub peaks: AudioPeaks,
    pub rms: Vec<u8>,
    pub channels: u16,
    pub sample_rate: u32,
    pub total_samples: u64,
}

impl ComputedPeaksData {
    pub(super) fn save_rms(
        &self,
        cache_path: &Path,
        path: &Path,
        fingerprint: &SourceFingerprint,
        stream: u32,
    ) -> Result<(), MediaError> {
        super::rms::Source {
            path_hash: peaks_path_hash(path),
            path,
            fingerprint,
            stream,
            rate: self.sample_rate,
            channels: u32::from(self.channels),
        }
        .save(
            &cache_path.with_extension("rms"),
            self.total_samples,
            &self.rms,
        )
    }
}

/// Computes waveform peaks for `stream_index` (real `ffprobe` index) with `step_ms` resolution.
pub fn compute_peaks(
    asset: &Asset,
    stream_index: u32,
    step_ms: u32,
) -> Result<AudioPeaks, MediaError> {
    compute_peaks_in(asset, None, stream_index, step_ms)
}

/// Project-dir-aware variant of [`compute_peaks`].
pub fn compute_peaks_in(
    asset: &Asset,
    project_dir: Option<&Path>,
    stream_index: u32,
    step_ms: u32,
) -> Result<AudioPeaks, MediaError> {
    ensure_online(asset)?;
    validate_step_ms(step_ms)?;
    let path = resolve_asset_file_in(asset, project_dir)
        .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
    compute_peaks_from_file(asset, &path, stream_index, step_ms).map(|computed| computed.peaks)
}

fn compute_peaks_from_file(
    asset: &Asset,
    path: &Path,
    stream_index: u32,
    step_ms: u32,
) -> Result<ComputedPeaksData, MediaError> {
    compute_peaks_from_file_observed(asset, path, stream_index, step_ms, |_| Ok(()))
}

pub(crate) fn compute_peaks_from_file_observed(
    asset: &Asset,
    path: &Path,
    stream_index: u32,
    step_ms: u32,
    mut observe: impl FnMut(&crate::audio::PcmFrame) -> Result<(), MediaError>,
) -> Result<ComputedPeaksData, MediaError> {
    validate_step_ms(step_ms)?;
    let mut peaks: Vec<AudioPeak> = Vec::new();
    let mut rms = super::rms::Accumulator::default();
    let mut sample_rate = 0u32;
    let mut channels = 0u32;
    let mut block_min = f32::INFINITY;
    let mut block_max = f32::NEG_INFINITY;
    let mut block_frames = 0u64;
    let mut total_frames = 0u64;
    let mut block_index = 0u64;
    let mut next_block_end = 0u64;
    let params = decode_audio_frames(path, stream_index, 0, &mut |frame| {
        if frame.channels == 0 || frame.sample_rate == 0 {
            return Ok(true);
        }
        if sample_rate == 0 {
            sample_rate = frame.sample_rate;
            channels = u32::from(frame.channels);
            next_block_end = block_boundary(1, sample_rate, step_ms);
        } else if frame.sample_rate != sample_rate || u32::from(frame.channels) != channels {
            return Err(MediaError::Decode(format!(
                "audio stream format changed mid-stream while computing peaks: expected {} Hz/{} channels, got {} Hz/{} channels",
                sample_rate, channels, frame.sample_rate, frame.channels
            )));
        }
        observe(frame)?;
        rms.push(sample_rate, frame.frame_count(), || frame.planes());
        let frame_count = frame.frame_count();
        let mut offset = 0;
        while offset < frame_count {
            if advance_peak_blocks(
                total_frames,
                &mut block_index,
                &mut next_block_end,
                |index| block_boundary(index, sample_rate, step_ms),
            )? && block_frames > 0
            {
                peaks.push(AudioPeak {
                    min: block_min,
                    max: block_max,
                });
                block_min = f32::INFINITY;
                block_max = f32::NEG_INFINITY;
                block_frames = 0;
            }
            let until_boundary =
                usize::try_from(next_block_end - total_frames).unwrap_or(usize::MAX);
            let count = (frame_count - offset).min(until_boundary);
            let end = offset + count;
            for plane in frame.planes() {
                for &sample in &plane[offset..end] {
                    let value = if sample.is_finite() { sample } else { 0.0 };
                    if value < block_min {
                        block_min = value;
                    }
                    if value > block_max {
                        block_max = value;
                    }
                }
            }
            block_frames += count as u64;
            total_frames += count as u64;
            offset = end;
        }
        Ok(true)
    })?;
    if block_frames > 0 {
        peaks.push(AudioPeak {
            min: block_min,
            max: block_max,
        });
    }
    if sample_rate == 0 {
        sample_rate = params.sample_rate;
    }
    if channels == 0 {
        channels = params.channels;
    }
    let duration_us = duration_from_samples(total_frames, sample_rate);
    let peaks = AudioPeaks {
        asset_id: asset.id.clone(),
        step_ms,
        duration_us,
        peaks,
    };
    Ok(ComputedPeaksData {
        peaks,
        rms: rms.finish(),
        channels: u16::try_from(channels).unwrap_or(u16::MAX),
        sample_rate,
        total_samples: total_frames,
    })
}

/// Returns the user cache directory used for `.peaks` files (`<cache_dir>/peaks`).
#[must_use]
pub fn peaks_cache_dir() -> Option<PathBuf> {
    ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_APPLICATION)
        .map(|dirs| dirs.cache_dir().join("peaks"))
}

/// Computes the 8-byte BLAKE3 hash of the canonicalized/normalized absolute `source_path`.
#[must_use]
pub fn peaks_path_hash(source_path: &Path) -> [u8; 8] {
    let normalized = canonical_or_normalized_path(source_path);
    let digest = blake3::hash(normalized.as_os_str().as_encoded_bytes());
    slice_8(&digest.as_bytes()[..8])
}

/// Builds `<cache_dir>/<path_hash>-s<N>.peaks` for a given `source_path` and `stream_index`.
#[must_use]
pub fn peaks_cache_path_in_cache_dir(
    cache_dir: &Path,
    source_path: &Path,
    stream_index: u32,
) -> PathBuf {
    let hash = peaks_path_hash(source_path);
    let mut hex = String::with_capacity(16 + 10);
    for byte in hash {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    let file_name = format!("{hex}-s{stream_index}.peaks");
    cache_dir.join(file_name)
}

fn canonical_or_normalized_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Cache path for stream index 0 inside the OS cache directory (`cache_dir()/peaks/<hash>-s0.peaks`).
pub fn peaks_cache_path(asset: &Asset) -> Option<PathBuf> {
    peaks_cache_path_in(asset, None, 0)
}

/// Cache path for `stream_index` inside the OS cache directory.
pub fn peaks_cache_path_for(asset: &Asset, stream_index: u32) -> Option<PathBuf> {
    peaks_cache_path_in(asset, None, stream_index)
}

/// Project-dir-aware cache path for `stream_index` inside the OS cache directory.
pub fn peaks_cache_path_in(
    asset: &Asset,
    project_dir: Option<&Path>,
    stream_index: u32,
) -> Option<PathBuf> {
    let file = resolve_asset_file_in(asset, project_dir)?;
    let cache_dir = peaks_cache_dir()?;
    Some(peaks_cache_path_in_cache_dir(
        &cache_dir,
        &file,
        stream_index,
    ))
}

fn open_validated_peaks_file(path: &Path) -> Result<(std::fs::File, PeaksHeader), MediaError> {
    let mut file = std::fs::File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut header_buf = [0u8; 72];
    file.read_exact(&mut header_buf).map_err(|err| {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            MediaError::InvalidData(format!("truncated peaks header in {}", path.display()))
        } else {
            MediaError::Io(err)
        }
    })?;
    let header = PeaksHeader::from_bytes(&header_buf)?;
    let expected_len = header.expected_file_bytes()?;
    if file_len != expected_len {
        return Err(MediaError::InvalidData(format!(
            "corrupt peaks cache {} size {file_len}, expected {expected_len}",
            path.display()
        )));
    }
    Ok((file, header))
}

fn read_peaks_level_blocks_from_file(
    file: &mut std::fs::File,
    header: &PeaksHeader,
    path: &Path,
    level: u16,
    range: Range<u32>,
) -> Result<Vec<PeakBlock>, MediaError> {
    if header.count == 0 {
        if level == 0 {
            return Ok(Vec::new());
        }
        return Err(MediaError::InvalidData(format!(
            "peaks mipmap level {level} requested for empty cache {}",
            path.display()
        )));
    }
    let levels = mipmap_level_counts(header.count);
    let level_idx = usize::from(level);
    let Some(&blocks) = levels.get(level_idx) else {
        return Err(MediaError::InvalidData(format!(
            "peaks mipmap level {level} out of bounds (level_count = {})",
            header.level_count
        )));
    };
    let mut byte_offset = u64::from(header.header_size);
    for &prev_blocks in &levels[..level_idx] {
        byte_offset = byte_offset
            .checked_add(u64::from(prev_blocks) * 4)
            .ok_or_else(|| MediaError::InvalidData("peaks seek offset overflow".to_owned()))?;
    }
    let first = range.start.min(blocks);
    let blocks = range.end.min(blocks).saturating_sub(first);
    file.seek(SeekFrom::Start(byte_offset + u64::from(first) * 4))?;
    let byte_len = usize::try_from(blocks)
        .ok()
        .and_then(|b| b.checked_mul(4))
        .ok_or_else(|| MediaError::InvalidData("peaks level byte length overflow".to_owned()))?;
    let mut raw = vec![0u8; byte_len];
    file.read_exact(&mut raw).map_err(|err| {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            MediaError::InvalidData(format!("truncated peaks payload in {}", path.display()))
        } else {
            MediaError::Io(err)
        }
    })?;
    let mut out = Vec::with_capacity(usize::try_from(blocks).unwrap_or(0));
    for chunk in raw.as_chunks::<4>().0 {
        let min_i16 = i16::from_le_bytes([chunk[0], chunk[1]]);
        let max_i16 = i16::from_le_bytes([chunk[2], chunk[3]]);
        out.push(PeakBlock::new(min_i16, max_i16));
    }
    Ok(out)
}

fn read_peaks_level_from_file(
    file: &mut std::fs::File,
    header: &PeaksHeader,
    path: &Path,
    level: u16,
    range: Range<u32>,
) -> Result<Vec<AudioPeak>, MediaError> {
    Ok(
        read_peaks_level_blocks_from_file(file, header, path, level, range)?
            .into_iter()
            .map(|block| AudioPeak {
                min: dequantize_peak_sample(block.min),
                max: dequantize_peak_sample(block.max),
            })
            .collect(),
    )
}

pub(super) fn cached_waveform(
    path: &Path,
    source: &Path,
    asset_id: &AssetId,
    step_ms: u32,
    select: impl FnOnce(TimeUs) -> (u16, Range<TimeUs>),
) -> Option<AudioPeaks> {
    let (mut file, header) = open_validated_peaks_file(path).ok()?;
    if header.step_ms != step_ms
        || !header.matches_source(peaks_path_hash(source), &fingerprint_file(source)?)
    {
        return None;
    }

    let duration = duration_from_samples(header.total_samples, header.sample_rate);
    let (requested, range) = select(duration);
    let level = cached_level_index(&header, requested);
    let step_ms = step_ms.checked_mul(1_u32.checked_shl(u32::from(level))?)?;
    let block_us = i64::from(step_ms) * 1000;
    let start = range.start.clamp(0, duration);
    let end = range.end.clamp(start, duration);
    let first = u32::try_from(start / block_us).ok()?;
    let last = if start == end {
        first
    } else {
        u32::try_from((end - 1) / block_us + 1).ok()?
    };
    let peaks = read_peaks_level_from_file(&mut file, &header, path, level, first..last).ok()?;

    Some(AudioPeaks {
        asset_id: asset_id.clone(),
        step_ms,
        duration_us: end - start,
        peaks,
    })
}

/// Reads ONLY the 72-byte `.peaks` v1 header in O(1) without reading peak payload bytes.
pub fn load_peaks_header(path: &Path) -> Result<PeaksHeader, MediaError> {
    let (_file, header) = open_validated_peaks_file(path)?;
    Ok(header)
}

/// Reads a single mipmap `level` (`0` = base resolution) from a `.peaks` v1 file via direct seek.
pub fn load_peaks_level(
    path: &Path,
    level: u16,
) -> Result<(PeaksHeader, Vec<AudioPeak>), MediaError> {
    let (mut file, header) = open_validated_peaks_file(path)?;
    let out = read_peaks_level_from_file(&mut file, &header, path, level, 0..u32::MAX)?;
    Ok((header, out))
}

/// Reads one mipmap level as raw `i16` peak words without `f32` conversion.
pub fn load_peaks_level_i16(
    path: &Path,
    level: u16,
) -> Result<(PeaksHeader, Vec<PeakBlock>), MediaError> {
    let (mut file, header) = open_validated_peaks_file(path)?;
    let out = read_peaks_level_blocks_from_file(&mut file, &header, path, level, 0..u32::MAX)?;
    Ok((header, out))
}

/// Reads level 0 from a binary `.peaks` v1 cache file and reconstructs [`AudioPeaks`].
pub fn load_peaks_cache(path: &Path) -> Result<AudioPeaks, MediaError> {
    let (header, peaks) = load_peaks_level(path, 0)?;
    let duration_us = if header.sample_rate > 0 {
        duration_from_samples(header.total_samples, header.sample_rate)
    } else {
        i64::try_from(peaks.len())
            .unwrap_or(i64::MAX)
            .saturating_mul(i64::from(header.step_ms))
            .saturating_mul(1_000)
    };
    Ok(AudioPeaks {
        asset_id: AssetId::new(""),
        step_ms: header.step_ms,
        duration_us,
        peaks,
    })
}

/// Atomically writes a binary `.peaks` v1 file with mipmap pyramid levels.
///
/// Preserves exact microsecond `duration_us` via `sample_rate = 1_000_000` and `total_samples = duration_us`.
pub fn save_peaks_cache(path: &Path, peaks: &AudioPeaks) -> Result<(), MediaError> {
    let duration_samples = u64::try_from(peaks.duration_us.max(0)).unwrap_or(0);
    write_binary_peaks_file(path, peaks, [0u8; 8], None, 0, 1_000_000, duration_samples)
}

fn quantize_and_build_pyramid(peaks: &[AudioPeak]) -> Vec<Vec<(i16, i16)>> {
    if peaks.is_empty() {
        return Vec::new();
    }
    let mut levels: Vec<Vec<(i16, i16)>> = Vec::new();
    let base: Vec<(i16, i16)> = peaks
        .iter()
        .map(|p| (quantize_peak_sample(p.min), quantize_peak_sample(p.max)))
        .collect();
    levels.push(base);
    while levels.last().is_some_and(|lvl| lvl.len() > 1) {
        let Some(prev) = levels.last() else {
            break;
        };
        let mut next = Vec::with_capacity(prev.len().div_ceil(2));
        for pair in prev.chunks(2) {
            match pair {
                [a, b] => next.push((a.0.min(b.0), a.1.max(b.1))),
                [single] => next.push(*single),
                _ => {}
            }
        }
        levels.push(next);
    }
    levels
}

fn write_binary_peaks_levels(
    path: &Path,
    step_ms: u32,
    count: u32,
    levels: &[Vec<(i16, i16)>],
    path_hash: [u8; 8],
    fingerprint: Option<&SourceFingerprint>,
    channels: u16,
    sample_rate: u32,
    total_samples: u64,
) -> Result<(), MediaError> {
    validate_step_ms(step_ms)?;
    let level_count = u16::try_from(levels.len())
        .map_err(|_| MediaError::InvalidData("peaks mipmap depth exceeds u16".to_owned()))?;
    let header = PeaksHeader {
        version: PEAKS_VERSION,
        header_size: PEAKS_HEADER_SIZE,
        step_ms,
        count,
        level_count,
        channels,
        sample_rate,
        path_hash,
        file_size: fingerprint.map_or(0, |fp| fp.size),
        mtime_ns: fingerprint.map_or(0, |fp| fp.mtime_ns),
        dev: fingerprint.map_or(0, |fp| fp.dev),
        ino: fingerprint.map_or(0, |fp| fp.ino),
        total_samples,
    };

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let sequence = PEAKS_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp_os = path.as_os_str().to_os_string();
    temp_os.push(format!(".tmp-{}-{sequence}", std::process::id()));
    let temp_path = PathBuf::from(temp_os);

    let total_pairs: usize = levels.iter().map(Vec::len).sum();
    let mut payload = Vec::with_capacity(total_pairs.saturating_mul(4));
    for level in levels {
        for &(min_i16, max_i16) in level {
            payload.extend_from_slice(&min_i16.to_le_bytes());
            payload.extend_from_slice(&max_i16.to_le_bytes());
        }
    }

    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp_path)?;
        file.write_all(&header.to_bytes())?;
        file.write_all(&payload)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp_path, path)?;
        #[cfg(unix)]
        {
            let parent = path
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            if let Ok(directory) = std::fs::File::open(parent) {
                let _ = directory.sync_all();
            }
        }
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(MediaError::Io(err));
    }
    Ok(())
}

pub(crate) fn write_binary_peaks_file(
    path: &Path,
    peaks: &AudioPeaks,
    path_hash: [u8; 8],
    fingerprint: Option<&SourceFingerprint>,
    channels: u16,
    sample_rate: u32,
    total_samples: u64,
) -> Result<(), MediaError> {
    validate_step_ms(peaks.step_ms)?;
    let count = u32::try_from(peaks.peaks.len())
        .map_err(|_| MediaError::InvalidData("peaks block count exceeds u32".to_owned()))?;
    let levels = quantize_and_build_pyramid(&peaks.peaks);
    write_binary_peaks_levels(
        path,
        peaks.step_ms,
        count,
        &levels,
        path_hash,
        fingerprint,
        channels,
        sample_rate,
        total_samples,
    )
}

/// Returns cached peaks when a valid cache matching `(path_hash, source fingerprint, step_ms)`
/// exists in the OS cache directory, otherwise computes them and atomically writes the cache file.
///
/// Online status is checked before touching the cache, so a missing asset never returns stale peaks.
pub fn load_or_compute_peaks(
    asset: &Asset,
    stream_index: u32,
    step_ms: u32,
) -> Result<AudioPeaks, MediaError> {
    load_or_compute_peaks_in(asset, None, stream_index, step_ms)
}

/// Project-dir-aware variant of [`load_or_compute_peaks`].
pub fn load_or_compute_peaks_in(
    asset: &Asset,
    project_dir: Option<&Path>,
    stream_index: u32,
    step_ms: u32,
) -> Result<AudioPeaks, MediaError> {
    ensure_online(asset)?;
    validate_step_ms(step_ms)?;
    let source_path = resolve_asset_file_in(asset, project_dir)
        .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
    let cache_dir = peaks_cache_dir();
    load_or_compute_peaks_with_cache_dir(
        asset,
        &source_path,
        cache_dir.as_deref(),
        stream_index,
        step_ms,
    )
}

/// Cache-root-explicit variant useful for isolated tests and custom cache directories.
pub fn load_or_compute_peaks_in_cache_dir(
    asset: &Asset,
    project_dir: Option<&Path>,
    cache_dir: &Path,
    stream_index: u32,
    step_ms: u32,
) -> Result<AudioPeaks, MediaError> {
    ensure_online(asset)?;
    validate_step_ms(step_ms)?;
    let source_path = resolve_asset_file_in(asset, project_dir)
        .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
    load_or_compute_peaks_with_cache_dir(
        asset,
        &source_path,
        Some(cache_dir),
        stream_index,
        step_ms,
    )
}

struct CachedPeaksRead<'a> {
    cache_path: &'a Path,
    asset_id: &'a AssetId,
    path_hash: [u8; 8],
    fingerprint: Option<&'a SourceFingerprint>,
    step_ms: u32,
}

fn open_peaks_cache_for_step(
    cache_path: &Path,
    step_ms: u32,
) -> Option<(std::fs::File, PeaksHeader)> {
    if !cache_path.is_file() {
        return None;
    }
    let (file, header) = match open_validated_peaks_file(cache_path) {
        Ok(opened) => opened,
        Err(err) => {
            tracing::warn!(path = %cache_path.display(), error = %err, "corrupt peaks cache; recomputing");
            return None;
        }
    };
    if header.step_ms != step_ms {
        tracing::warn!(
            path = %cache_path.display(),
            "peaks cache step_ms mismatch; recomputing"
        );
        return None;
    }
    Some((file, header))
}

fn cached_peaks_fingerprint_matches(query: &CachedPeaksRead<'_>, header: &PeaksHeader) -> bool {
    if query
        .fingerprint
        .is_some_and(|fp| header.matches_source(query.path_hash, fp))
    {
        return true;
    }
    tracing::warn!(
        path = %query.cache_path.display(),
        "peaks cache source fingerprint mismatch; recomputing"
    );
    false
}

fn read_cached_peaks(query: &CachedPeaksRead<'_>) -> Option<AudioPeaks> {
    let cache_path = query.cache_path;
    let (mut file, header) = open_peaks_cache_for_step(cache_path, query.step_ms)?;
    if !cached_peaks_fingerprint_matches(query, &header) {
        return None;
    }
    let peaks = match read_peaks_level_from_file(&mut file, &header, cache_path, 0, 0..u32::MAX) {
        Ok(peaks) => peaks,
        Err(err) => {
            tracing::warn!(path = %cache_path.display(), error = %err, "corrupt peaks payload; recomputing");
            return None;
        }
    };
    let duration_us = duration_from_samples(header.total_samples, header.sample_rate);
    Some(AudioPeaks {
        asset_id: query.asset_id.clone(),
        step_ms: header.step_ms,
        duration_us,
        peaks,
    })
}

fn load_or_compute_peaks_with_cache_dir(
    asset: &Asset,
    source_path: &Path,
    cache_dir: Option<&Path>,
    stream_index: u32,
    step_ms: u32,
) -> Result<AudioPeaks, MediaError> {
    let fingerprint = fingerprint_file(source_path);
    let path_hash = peaks_path_hash(source_path);
    let cache_path =
        cache_dir.map(|dir| peaks_cache_path_in_cache_dir(dir, source_path, stream_index));

    if let Some(cache_path) = cache_path.as_ref() {
        let query = CachedPeaksRead {
            cache_path,
            asset_id: &asset.id,
            path_hash,
            fingerprint: fingerprint.as_ref(),
            step_ms,
        };
        if let Some(peaks) = read_cached_peaks(&query) {
            return Ok(peaks);
        }
    }

    let mut computed = compute_peaks_from_file(asset, source_path, stream_index, step_ms)?;
    if let (Some(path), Some(identity)) = (cache_path.as_deref(), fingerprint.as_ref())
        && let Err(error) = computed.save_rms(path, source_path, identity, stream_index)
    {
        tracing::warn!(%error, "failed to cache RMS envelope");
    }
    if let Some(cache_path) = cache_path.as_ref()
        && let Err(err) = write_binary_peaks_file(
            cache_path,
            &computed.peaks,
            path_hash,
            fingerprint.as_ref(),
            computed.channels,
            computed.sample_rate,
            computed.total_samples,
        )
    {
        tracing::warn!(path = %cache_path.display(), error = %err, "failed to write peaks cache");
    }
    // Quantize returned peaks so cold computation and warm binary-cache hits match bit-for-bit.
    for peak in &mut computed.peaks.peaks {
        peak.min = dequantize_peak_sample(quantize_peak_sample(peak.min));
        peak.max = dequantize_peak_sample(quantize_peak_sample(peak.max));
    }
    Ok(computed.peaks)
}

/// Loads or computes a `.peaks` mipmap level and returns its quantized `i16` words.
pub fn load_or_compute_peaks_level(
    asset: &Asset,
    stream_index: u32,
    step_ms: u32,
    desired_level: u16,
) -> Result<PeaksLevel, MediaError> {
    load_or_compute_peaks_level_with_cache_dir(
        asset,
        None,
        peaks_cache_dir().as_deref(),
        stream_index,
        step_ms,
        desired_level,
        None,
    )
}

/// Project-dir-aware variant of [`load_or_compute_peaks_level`].
pub fn load_or_compute_peaks_level_in(
    asset: &Asset,
    project_dir: Option<&Path>,
    stream_index: u32,
    step_ms: u32,
    desired_level: u16,
) -> Result<PeaksLevel, MediaError> {
    load_or_compute_peaks_level_with_cache_dir(
        asset,
        project_dir,
        peaks_cache_dir().as_deref(),
        stream_index,
        step_ms,
        desired_level,
        None,
    )
}

/// Cache-root-explicit variant of [`load_or_compute_peaks_level_in`].
pub fn load_or_compute_peaks_level_in_cache_dir(
    asset: &Asset,
    project_dir: Option<&Path>,
    cache_dir: &Path,
    stream_index: u32,
    step_ms: u32,
    desired_level: u16,
) -> Result<PeaksLevel, MediaError> {
    load_or_compute_peaks_level_with_cache_dir(
        asset,
        project_dir,
        Some(cache_dir),
        stream_index,
        step_ms,
        desired_level,
        None,
    )
}

struct PeaksCacheLookup<'a> {
    cache_path: &'a Path,
    step_ms: u32,
    path_hash: [u8; 8],
    fingerprint: &'a SourceFingerprint,
    desired_level: u16,
}

fn cached_level_metadata_matches(header: &PeaksHeader, lookup: &PeaksCacheLookup<'_>) -> bool {
    if header.step_ms == lookup.step_ms
        && header.matches_source(lookup.path_hash, lookup.fingerprint)
    {
        return true;
    }
    tracing::warn!(
        path = %lookup.cache_path.display(),
        "peaks cache metadata mismatch; recomputing"
    );
    false
}

fn cached_level_index(header: &PeaksHeader, desired_level: u16) -> u16 {
    if header.count == 0 {
        0
    } else {
        desired_level.min(header.level_count.saturating_sub(1))
    }
}

fn read_cached_peaks_level(
    lookup: &PeaksCacheLookup<'_>,
    asset_fingerprint: AssetFingerprint,
    source: &Path,
    stream: u32,
) -> Option<PeaksLevel> {
    let cache_path = lookup.cache_path;
    let (mut file, header) = open_peaks_cache_for_step(cache_path, lookup.step_ms)?;
    if !cached_level_metadata_matches(&header, lookup) {
        return None;
    }
    let rms = super::rms::Source {
        path_hash: lookup.path_hash,
        path: source,
        fingerprint: lookup.fingerprint,
        stream,
        rate: header.sample_rate,
        channels: u32::from(header.channels),
    }
    .load(&cache_path.with_extension("rms"))?;
    let level = cached_level_index(&header, lookup.desired_level);
    match read_peaks_level_blocks_from_file(&mut file, &header, cache_path, level, 0..u32::MAX) {
        Ok(blocks) => Some(PeaksLevel {
            asset_fingerprint,
            rms,
            header,
            level,
            blocks,
        }),
        Err(err) => {
            tracing::warn!(path = %cache_path.display(), error = %err, "corrupt peaks level; recomputing");
            None
        }
    }
}

fn load_or_compute_peaks_level_with_cache_dir(
    asset: &Asset,
    project_dir: Option<&Path>,
    cache_dir: Option<&Path>,
    stream_index: u32,
    step_ms: u32,
    desired_level: u16,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<PeaksLevel, MediaError> {
    ensure_online(asset)?;
    validate_step_ms(step_ms)?;
    let source_path = resolve_asset_file_in(asset, project_dir)
        .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
    let fingerprint =
        fingerprint_file(&source_path).ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
    let fingerprint_id = source_fingerprint_id(&fingerprint);
    let path_hash = peaks_path_hash(&source_path);
    let cache_path =
        cache_dir.map(|dir| peaks_cache_path_in_cache_dir(dir, &source_path, stream_index));

    if let Some(cache_path) = cache_path.as_deref()
        && let Some(level) = read_cached_peaks_level(
            &PeaksCacheLookup {
                cache_path,
                step_ms,
                path_hash,
                fingerprint: &fingerprint,
                desired_level,
            },
            fingerprint_id,
            &source_path,
            stream_index,
        )
    {
        return Ok(level);
    }

    let computed =
        compute_peaks_from_file_observed(asset, &source_path, stream_index, step_ms, |_| {
            if cancel.is_some_and(|t| t.load(Ordering::Acquire)) {
                return Err(MediaError::Other("Cancelled".into()));
            }
            Ok(())
        })?;
    if let Some(path) = cache_path.as_deref()
        && let Err(error) = computed.save_rms(path, &source_path, &fingerprint, stream_index)
    {
        tracing::warn!(%error, "failed to cache RMS envelope");
    }
    let rms = super::rms::RmsEnvelope {
        duration_us: computed.peaks.duration_us,
        codes: computed.rms,
    };
    let levels = quantize_and_build_pyramid(&computed.peaks.peaks);
    let count = u32::try_from(computed.peaks.peaks.len())
        .map_err(|_| MediaError::InvalidData("peaks block count exceeds u32".to_owned()))?;
    let level_count = u16::try_from(levels.len())
        .map_err(|_| MediaError::InvalidData("peaks mipmap depth exceeds u16".to_owned()))?;
    let header = PeaksHeader {
        version: PEAKS_VERSION,
        header_size: PEAKS_HEADER_SIZE,
        step_ms,
        count,
        level_count,
        channels: computed.channels,
        sample_rate: computed.sample_rate,
        path_hash,
        file_size: fingerprint.size,
        mtime_ns: fingerprint.mtime_ns,
        dev: fingerprint.dev,
        ino: fingerprint.ino,
        total_samples: computed.total_samples,
    };
    if let Some(cache_path) = cache_path.as_ref()
        && let Err(err) = write_binary_peaks_levels(
            cache_path,
            step_ms,
            count,
            &levels,
            path_hash,
            Some(&fingerprint),
            computed.channels,
            computed.sample_rate,
            computed.total_samples,
        )
    {
        tracing::warn!(path = %cache_path.display(), error = %err, "failed to write peaks cache; using in-memory level");
    }
    let level = usize::from(desired_level).min(levels.len().saturating_sub(1));
    let blocks = levels
        .get(level)
        .into_iter()
        .flatten()
        .map(|&(min, max)| PeakBlock::new(min, max))
        .collect();
    Ok(PeaksLevel {
        asset_fingerprint: fingerprint_id,
        rms,
        header,
        level: u16::try_from(level).unwrap_or(u16::MAX),
        blocks,
    })
}

/// Runs one [`PeaksLevelRequest`] on the bounded audio worker pool and invokes `on_complete`
/// from that worker. Panics are converted into `MediaError::Other`.
pub fn spawn_peaks_level_generation<F>(request: PeaksLevelRequest, on_complete: F) -> bool
where
    F: FnOnce(Result<PeaksLevel, MediaError>) + Send + 'static,
{
    spawn_peaks_level_generation_cancellable(request, Default::default(), on_complete)
}

pub fn spawn_peaks_level_generation_cancellable<F>(
    request: PeaksLevelRequest,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    on_complete: F,
) -> bool
where
    F: FnOnce(Result<PeaksLevel, MediaError>) + Send + 'static,
{
    let job: PeaksJob = Box::new(move || {
        if cancel.load(Ordering::Acquire) {
            on_complete(Err(MediaError::Other("Cancelled".into())));
            return;
        }
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let dir = request.cache_dir.or_else(peaks_cache_dir);
            load_or_compute_peaks_level_with_cache_dir(
                &request.asset,
                request.project_dir.as_deref(),
                dir.as_deref(),
                request.stream_index,
                request.step_ms,
                request.level,
                Some(&cancel),
            )
        }))
        .unwrap_or_else(|payload| {
            Err(MediaError::Other(format!(
                "peaks level worker panicked: {}",
                panic_message(payload.as_ref())
            )))
        });
        on_complete(result);
    });
    submit_audio_job(job).is_ok()
}

/// Maximum concurrent background peaks worker threads.
const MAX_PEAKS_WORKERS: usize = 4;
const PEAKS_QUEUE_CAPACITY: usize = 64;

type PeaksJob = Box<dyn FnOnce() + Send + 'static>;

struct PeaksPool {
    sender: crossbeam_channel::Sender<PeaksJob>,
    workers: usize,
}

impl PeaksPool {
    fn new(max_workers: usize) -> Self {
        let (sender, receiver) = crossbeam_channel::bounded::<PeaksJob>(PEAKS_QUEUE_CAPACITY);
        let mut workers = 0usize;
        for index in 0..max_workers.max(1) {
            let jobs = receiver.clone();
            match std::thread::Builder::new()
                .name(format!("kerframe-peaks-{index}"))
                .spawn(move || {
                    while let Ok(job) = jobs.recv() {
                        if std::panic::catch_unwind(AssertUnwindSafe(job)).is_err() {
                            tracing::warn!("audio worker job panicked");
                        }
                    }
                }) {
                Ok(_) => workers += 1,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to spawn peaks worker thread");
                }
            }
        }
        Self { sender, workers }
    }

    fn submit(&self, job: PeaksJob) -> Result<(), PeaksJob> {
        if self.workers == 0 {
            return Err(job);
        }
        match self.sender.try_send(job) {
            Ok(()) => Ok(()),
            Err(crossbeam_channel::TrySendError::Full(job))
            | Err(crossbeam_channel::TrySendError::Disconnected(job)) => Err(job),
        }
    }
}

static PEAKS_POOL: OnceLock<PeaksPool> = OnceLock::new();

pub(crate) fn submit_audio_job(job: PeaksJob) -> Result<(), PeaksJob> {
    PEAKS_POOL
        .get_or_init(|| PeaksPool::new(MAX_PEAKS_WORKERS))
        .submit(job)
}

/// Computes (or loads) peaks on a bounded global worker pool and sends the single result through
/// the returned bounded(1) channel. Worker panics are caught and converted into an error message.
pub fn spawn_peaks_generation(
    asset: Asset,
    stream_index: u32,
    step_ms: u32,
) -> crossbeam_channel::Receiver<Result<AudioPeaks, MediaError>> {
    spawn_peaks_generation_in(asset, None, stream_index, step_ms)
}

/// Project-dir-aware variant of [`spawn_peaks_generation`].
pub fn spawn_peaks_generation_in(
    asset: Asset,
    project_dir: Option<PathBuf>,
    stream_index: u32,
    step_ms: u32,
) -> crossbeam_channel::Receiver<Result<AudioPeaks, MediaError>> {
    spawn_peaks_generation_with_cache(asset, project_dir, None, stream_index, step_ms)
}

/// Cache-root-explicit variant of [`spawn_peaks_generation_in`] for isolated tests and sandboxes.
pub fn spawn_peaks_generation_in_cache_dir(
    asset: Asset,
    project_dir: Option<PathBuf>,
    cache_dir: PathBuf,
    stream_index: u32,
    step_ms: u32,
) -> crossbeam_channel::Receiver<Result<AudioPeaks, MediaError>> {
    spawn_peaks_generation_with_cache(asset, project_dir, Some(cache_dir), stream_index, step_ms)
}

fn spawn_peaks_generation_with_cache(
    asset: Asset,
    project_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    stream_index: u32,
    step_ms: u32,
) -> crossbeam_channel::Receiver<Result<AudioPeaks, MediaError>> {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let error_sender = sender.clone();
    let job: PeaksJob = Box::new(move || {
        let result = run_guarded_peaks_job(|| match cache_dir.as_deref() {
            Some(dir) => load_or_compute_peaks_in_cache_dir(
                &asset,
                project_dir.as_deref(),
                dir,
                stream_index,
                step_ms,
            ),
            None => load_or_compute_peaks_in(&asset, project_dir.as_deref(), stream_index, step_ms),
        });
        let _ = sender.send(result);
    });
    if submit_audio_job(job).is_err() {
        let _ = error_sender.send(Err(MediaError::Other(
            "peaks worker pool is unavailable".to_owned(),
        )));
    }
    receiver
}

fn run_guarded_peaks_job<F>(job: F) -> Result<AudioPeaks, MediaError>
where
    F: FnOnce() -> Result<AudioPeaks, MediaError>,
{
    match std::panic::catch_unwind(AssertUnwindSafe(job)) {
        Ok(result) => result,
        Err(payload) => Err(MediaError::Other(format!(
            "peaks generation worker panicked: {}",
            panic_message(payload.as_ref())
        ))),
    }
}

fn validate_step_ms(step_ms: u32) -> Result<(), MediaError> {
    if step_ms == 0 {
        return Err(MediaError::InvalidData(
            "peaks step_ms must be greater than zero".to_owned(),
        ));
    }
    Ok(())
}

// Any intervening blocks contain no new samples. Advance far enough that the
// next contiguous run consumes at least one sample.
fn advance_peak_blocks(
    total_frames: u64,
    block_index: &mut u64,
    next_block_end: &mut u64,
    boundary_at: impl Fn(u64) -> u64,
) -> Result<bool, MediaError> {
    let initial_index = *block_index;
    while total_frames >= *next_block_end {
        if total_frames == u64::MAX || *block_index == u64::MAX {
            return Err(MediaError::Decode("peak sample count overflow".to_owned()));
        }
        *block_index += 1;
        *next_block_end = boundary_at(block_index.saturating_add(1));
    }
    Ok(*block_index != initial_index)
}

/// Exact cumulative sample boundary before block `block_index` (rounded half-up, monotonic).
fn block_boundary(block_index: u64, sample_rate: u32, step_ms: u32) -> u64 {
    if block_index == 0 {
        return 0;
    }
    let index = u128::from(block_index);
    let computed = (index * u128::from(sample_rate) * u128::from(step_ms) + 500) / 1000;
    u64::try_from(computed.max(index)).unwrap_or(u64::MAX)
}

/// Samples per channel in one peak block for `sample_rate`/`step_ms` (rounded, minimum 1).
#[must_use]
pub fn block_samples(sample_rate: u32, step_ms: u32) -> u64 {
    block_boundary(1, sample_rate, step_ms)
}

fn duration_from_samples(total_frames: u64, sample_rate: u32) -> TimeUs {
    if sample_rate == 0 {
        return 0;
    }
    let frames = i128::from(total_frames);
    let rate = i128::from(sample_rate);
    TimeUs::try_from(frames * 1_000_000 / rate).unwrap_or(TimeUs::MAX)
}

#[cfg(test)]
mod tests {
    use super::{
        PEAKS_HEADER_SIZE, PEAKS_MAGIC, PEAKS_VERSION, PeaksHeader, PeaksPool, advance_peak_blocks,
        block_boundary, block_samples, dequantize_peak_sample, duration_from_samples,
        load_peaks_cache, load_peaks_header, load_peaks_level, peaks_cache_path_in_cache_dir,
        peaks_path_hash, quantize_peak_sample, run_guarded_peaks_job, save_peaks_cache,
        select_peaks_level_for_viewport, write_binary_peaks_file,
    };
    use crate::contract::MediaError;
    use kerframe_core::AssetId;
    use kerframe_core::frames::{AudioPeak, AudioPeaks};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn peak_blocks_advance_past_repeated_boundaries_and_error_at_saturation()
    -> Result<(), MediaError> {
        let boundary_at = |index| match index {
            0 => 0,
            1..=3 => 1,
            _ => 4,
        };
        let mut index = 0;
        let mut end = boundary_at(1);
        assert!(advance_peak_blocks(2, &mut index, &mut end, boundary_at)?);
        assert_eq!((index, end), (3, 4));
        assert!(!advance_peak_blocks(2, &mut index, &mut end, boundary_at)?);

        let mut last_end = u64::MAX;
        assert!(matches!(
            advance_peak_blocks(u64::MAX, &mut index, &mut last_end, boundary_at),
            Err(MediaError::Decode(_))
        ));
        let mut last_index = u64::MAX;
        assert!(matches!(
            advance_peak_blocks(4, &mut last_index, &mut end, boundary_at),
            Err(MediaError::Decode(_))
        ));
        Ok(())
    }

    fn temp_dir(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kerframe-media-peaks-{name}-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn computes_block_sizes_and_durations() {
        assert_eq!(block_samples(48_000, 10), 480);
        assert_eq!(block_samples(44_100, 10), 441);
        assert_eq!(block_samples(48_000, 0), 1);
        assert_eq!(duration_from_samples(48_000, 48_000), 1_000_000);
        assert_eq!(duration_from_samples(1, 0), 0);
    }

    fn sample_peaks() -> Vec<AudioPeak> {
        vec![
            AudioPeak {
                min: -0.2,
                max: 0.3,
            },
            AudioPeak {
                min: -0.8,
                max: 0.4,
            },
            AudioPeak {
                min: -0.1,
                max: 0.9,
            },
            AudioPeak {
                min: -0.5,
                max: 0.2,
            },
            AudioPeak { min: 0.0, max: 0.1 },
        ]
    }

    fn write_sample_binary_peaks(
        dir: &Path,
    ) -> Result<(PathBuf, Vec<AudioPeak>), Box<dyn std::error::Error>> {
        let source_a = dir.join("clip.wav");
        let samples = sample_peaks();
        let peaks = AudioPeaks {
            asset_id: AssetId::from("a"),
            step_ms: 10,
            duration_us: 50_000,
            peaks: samples.clone(),
        };
        let file_path = dir.join("test.peaks");
        write_binary_peaks_file(
            &file_path,
            &peaks,
            peaks_path_hash(&source_a),
            None,
            2,
            48_000,
            2400,
        )?;
        Ok((file_path, samples))
    }

    fn assert_corrupted_header_rejected(
        file_path: &Path,
        raw: &[u8],
        patch: impl FnOnce(&mut Vec<u8>),
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut bytes = raw.to_vec();
        patch(&mut bytes);
        std::fs::write(file_path, &bytes)?;
        assert!(matches!(
            load_peaks_header(file_path),
            Err(MediaError::InvalidData(_))
        ));
        Ok(())
    }

    #[test]
    fn quantized_binary_v1_header_and_luma_level_roundtrip()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("mipmap")?;
        let source_a = dir.join("clip.wav");
        let source_b = dir.join("clip.s2");
        let cache_a = peaks_cache_path_in_cache_dir(&dir, &source_a, 0);
        let cache_b = peaks_cache_path_in_cache_dir(&dir, &source_b, 0);
        let cache_s2 = peaks_cache_path_in_cache_dir(&dir, &source_a, 2);
        assert_ne!(cache_a, cache_b);
        assert_ne!(cache_a, cache_s2);
        assert!(cache_s2.to_string_lossy().ends_with("-s2.peaks"));

        let (file_path, samples) = write_sample_binary_peaks(&dir)?;
        let header = load_peaks_header(&file_path)?;
        assert_eq!(header.version, PEAKS_VERSION);
        assert_eq!(header.header_size, PEAKS_HEADER_SIZE);
        assert_eq!(header.count, 5);
        // Counts across levels: 5 -> 3 -> 2 -> 1 (4 levels total)
        assert_eq!(header.level_count, 4);
        assert_eq!(header.channels, 2);
        assert_eq!(header.sample_rate, 48_000);
        assert_eq!(header.total_samples, 2400);

        let raw = std::fs::read(&file_path)?;
        assert_eq!(&raw[0..4], &PEAKS_MAGIC);
        // Header (72) + (5 + 3 + 2 + 1) * 4 = 72 + 44 = 116 bytes
        assert_eq!(raw.len(), 116);

        let (_, lvl0) = load_peaks_level(&file_path, 0)?;
        assert_eq!(lvl0.len(), 5);
        for (got, expected) in lvl0.iter().zip(&samples) {
            assert!((got.min - expected.min).abs() <= 1e-4);
            assert!((got.max - expected.max).abs() <= 1e-4);
        }

        let (_, lvl_root) = load_peaks_level(&file_path, 3)?;
        assert_eq!(lvl_root.len(), 1);
        assert_eq!(
            quantize_peak_sample(lvl_root[0].min),
            quantize_peak_sample(-0.8)
        );
        assert_eq!(
            quantize_peak_sample(lvl_root[0].max),
            quantize_peak_sample(0.9)
        );
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn mipmap_levels_preserve_min_max_across_odd_tails() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("mipmap-levels")?;
        let (file_path, _) = write_sample_binary_peaks(&dir)?;

        assert_eq!(select_peaks_level_for_viewport(5, 10), (0, 5));
        assert_eq!(select_peaks_level_for_viewport(5, 3), (1, 3));
        assert_eq!(select_peaks_level_for_viewport(5, 2), (2, 2));
        assert_eq!(select_peaks_level_for_viewport(5, 1), (3, 1));
        assert_eq!(select_peaks_level_for_viewport(0, 100), (0, 0));
        assert_eq!(select_peaks_level_for_viewport(100, 0), (7, 1));

        // Intermediate mipmap levels preserve min/max across odd tails (5 -> 3 -> 2 -> 1).
        let (_, lvl1) = load_peaks_level(&file_path, 1)?;
        assert_eq!(lvl1.len(), 3);
        assert_eq!(
            quantize_peak_sample(lvl1[0].min),
            quantize_peak_sample(-0.8)
        );
        assert_eq!(quantize_peak_sample(lvl1[0].max), quantize_peak_sample(0.4));
        assert_eq!(
            quantize_peak_sample(lvl1[1].min),
            quantize_peak_sample(-0.5)
        );
        assert_eq!(quantize_peak_sample(lvl1[1].max), quantize_peak_sample(0.9));
        assert_eq!(quantize_peak_sample(lvl1[2].min), quantize_peak_sample(0.0));
        assert_eq!(quantize_peak_sample(lvl1[2].max), quantize_peak_sample(0.1));

        let (_, lvl2) = load_peaks_level(&file_path, 2)?;
        assert_eq!(lvl2.len(), 2);
        assert_eq!(
            quantize_peak_sample(lvl2[0].min),
            quantize_peak_sample(-0.8)
        );
        assert_eq!(quantize_peak_sample(lvl2[0].max), quantize_peak_sample(0.9));
        assert_eq!(quantize_peak_sample(lvl2[1].min), quantize_peak_sample(0.0));
        assert_eq!(quantize_peak_sample(lvl2[1].max), quantize_peak_sample(0.1));

        assert!(matches!(
            load_peaks_level(&file_path, 4),
            Err(MediaError::InvalidData(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn peaks_cache_roundtrips_step_aligned_and_unaligned_durations()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("cache-roundtrip")?;
        let (file_path, samples) = write_sample_binary_peaks(&dir)?;
        let (_, lvl0) = load_peaks_level(&file_path, 0)?;

        let loaded = load_peaks_cache(&file_path)?;
        assert_eq!(loaded.step_ms, 10);
        assert_eq!(loaded.duration_us, 50_000);
        assert_eq!(loaded.peaks, lvl0);

        // Non-step-aligned duration roundtrips cleanly via save_peaks_cache -> load_peaks_cache.
        let unaligned_path = dir.join("unaligned.peaks");
        let unaligned = AudioPeaks {
            asset_id: AssetId::from("u"),
            step_ms: 10,
            duration_us: 43_210,
            peaks: samples,
        };
        save_peaks_cache(&unaligned_path, &unaligned)?;
        let loaded_unaligned = load_peaks_cache(&unaligned_path)?;
        assert_eq!(loaded_unaligned.duration_us, 43_210);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rejects_corrupt_binary_peaks_headers_and_truncation()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("corrupt")?;
        let (file_path, _) = write_sample_binary_peaks(&dir)?;
        let raw = std::fs::read(&file_path)?;

        assert_corrupted_header_rejected(&file_path, &raw, |bytes| {
            bytes[4..6].copy_from_slice(&2u16.to_le_bytes());
        })?;
        assert_corrupted_header_rejected(&file_path, &raw, |bytes| {
            bytes[6..8].copy_from_slice(&64u16.to_le_bytes());
        })?;
        assert_corrupted_header_rejected(&file_path, &raw, |bytes| {
            bytes[8..12].copy_from_slice(&0u32.to_le_bytes());
        })?;
        assert_corrupted_header_rejected(&file_path, &raw, |bytes| {
            bytes[16..18].copy_from_slice(&99u16.to_le_bytes());
        })?;
        assert_corrupted_header_rejected(&file_path, &raw, |bytes| {
            bytes.extend_from_slice(b"junk");
        })?;
        assert_corrupted_header_rejected(&file_path, &raw, |bytes| {
            bytes[0] = b'X';
        })?;

        // Corrupt bytes / bad magic / truncated file are rejected without panic.
        std::fs::write(&file_path, &raw[..raw.len() - 4])?;
        assert!(matches!(
            load_peaks_level(&file_path, 0),
            Err(MediaError::InvalidData(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn quantization_is_symmetric_and_clamps_out_of_range_and_non_finite() {
        assert_eq!(quantize_peak_sample(0.0), 0);
        assert_eq!(dequantize_peak_sample(0), 0.0);
        assert_eq!(quantize_peak_sample(1.0), 32767);
        assert_eq!(quantize_peak_sample(-1.0), -32767);
        assert_eq!(quantize_peak_sample(f32::NAN), 0);
        assert_eq!(quantize_peak_sample(2.5), 32767);
        assert_eq!(quantize_peak_sample(-2.5), -32767);
    }

    #[test]
    fn header_round_trips_negative_mtime() -> Result<(), MediaError> {
        let header = PeaksHeader {
            version: PEAKS_VERSION,
            header_size: PEAKS_HEADER_SIZE,
            step_ms: 10,
            count: 0,
            level_count: 0,
            channels: 1,
            sample_rate: 48_000,
            path_hash: [1, 2, 3, 4, 5, 6, 7, 8],
            file_size: 4096,
            mtime_ns: -123_456,
            dev: 9,
            ino: 77,
            total_samples: 0,
        };
        let bytes = header.to_bytes();
        assert_eq!(PeaksHeader::from_bytes(&bytes)?, header);
        Ok(())
    }

    #[test]
    fn save_peaks_cache_writes_empty_and_non_empty_binary_v1()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("empty")?;
        let file = dir.join("empty.peaks");
        let empty = AudioPeaks {
            asset_id: AssetId::from("e"),
            step_ms: 20,
            duration_us: 0,
            peaks: Vec::new(),
        };
        save_peaks_cache(&file, &empty)?;
        let loaded = load_peaks_cache(&file)?;
        assert!(loaded.peaks.is_empty());
        assert_eq!(loaded.step_ms, 20);
        assert_eq!(std::fs::metadata(&file)?.len(), 72);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn guarded_worker_converts_panics_to_errors() {
        let result = run_guarded_peaks_job(|| panic!("intentional test panic"));
        assert!(matches!(result, Err(MediaError::Other(message)) if message.contains("panicked")));
    }

    #[test]
    fn computes_exact_non_divisible_block_boundaries() {
        let mut previous = 0u64;
        let mut lengths = Vec::new();
        for block in 1..=10u64 {
            let boundary = block_boundary(block, 44_100, 25);
            lengths.push(boundary - previous);
            previous = boundary;
        }
        assert_eq!(
            lengths,
            vec![1103, 1102, 1103, 1102, 1103, 1102, 1103, 1102, 1103, 1102]
        );
        assert_eq!(previous, 11_025);
        assert_eq!(block_samples(44_100, 25), 1103);
    }

    #[test]
    fn worker_pool_bounds_concurrent_jobs() -> Result<(), Box<dyn std::error::Error>> {
        let pool = PeaksPool::new(2);
        let (started_tx, started_rx) = crossbeam_channel::unbounded::<()>();
        let (release_tx, release_rx) = crossbeam_channel::unbounded::<()>();
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        for _ in 0..6 {
            let started = started_tx.clone();
            let release = release_rx.clone();
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            if pool
                .submit(Box::new(move || {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(current, Ordering::SeqCst);
                    let _ = started.send(());
                    let _ = release.recv();
                    active.fetch_sub(1, Ordering::SeqCst);
                }))
                .is_err()
            {
                return Err("pool rejected job".into());
            }
        }
        started_rx.recv_timeout(Duration::from_secs(2))?;
        started_rx.recv_timeout(Duration::from_secs(2))?;
        assert!(matches!(
            started_rx.try_recv(),
            Err(crossbeam_channel::TryRecvError::Empty)
        ));
        for _ in 0..6 {
            release_tx.send(())?;
        }
        for _ in 0..4 {
            started_rx.recv_timeout(Duration::from_secs(2))?;
        }
        assert!(active.load(Ordering::SeqCst) <= 2);
        assert!(max_active.load(Ordering::SeqCst) <= 2);
        let _ = Path::new(".");
        Ok(())
    }
}
