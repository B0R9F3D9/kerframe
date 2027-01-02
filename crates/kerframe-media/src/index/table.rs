//! Exact presentation-time lookup for one video stream. MP4/MOV sample tables
//! are preferred; other/fragmented containers use only demuxed packet headers.

use crate::ffmpeg_util::packet_is_keyframe;
use crate::paths::persist_temp;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use kerframe_core::{TimeUs, frame_pts_le_target, frame_target_ceiling};
use rsmpeg::avformat::{AVFormatContextInput, AVStreamRef};
use rsmpeg::avutil::AVRational;
use rsmpeg::ffi;
use serde::{Deserialize, Serialize};

use crate::MediaError;
use crate::index::mp4_index::{self, MAX_INDEX_FRAMES};
use crate::paths::{SourceFingerprint, fingerprint_file, open_media_input};
use crate::util::{
    container_base_us, is_vfr_pts, normalized_pts_us, stream_start_us, stream_ts_to_us, tick_us,
};

const CACHE_MAGIC: &[u8; 8] = b"KFPSIX01";
const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_HEADER: usize = 64 * 1024;
/// Adaptive forward-coalescing penalties from `MEDIA_AND_RENDER.md` 1.1.
pub const CPU_SEEK_PENALTY_FRAMES: usize = 14;
pub const HW_SEEK_PENALTY_FRAMES: usize = 36;
/// Backwards-compatible default penalty for callers without decoder mode information.
pub const SEEK_PENALTY_FRAMES: usize = CPU_SEEK_PENALTY_FRAMES;

/// Selects the adaptive `SEEK_PENALTY_FRAMES` threshold for a decoder mode.
#[must_use]
pub const fn adaptive_seek_penalty_frames(hardware_decode: bool) -> usize {
    if hardware_decode {
        HW_SEEK_PENALTY_FRAMES
    } else {
        CPU_SEEK_PENALTY_FRAMES
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PtsIndexSource {
    Mp4SampleTables,
    PacketHeaders,
    CachedPacketHeaders,
}

/// Sorted PTS and sync-sample ordinals, normalized to the shared container timeline.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FramePtsIndex {
    pts: Vec<TimeUs>,
    keyframes: Vec<usize>,
    source: PtsIndexSource,
    quantum_us: TimeUs,
}

#[derive(Clone, Copy)]
pub(crate) struct IndexStream {
    pub index: i32,
    pub track_id: i32,
    pub base: TimeUs,
    pub time_base: AVRational,
    pub video_delay: i32,
}

pub(crate) fn video_stream<'a>(
    streams: &'a [AVStreamRef<'a>],
    requested: Option<u32>,
) -> Option<&'a AVStreamRef<'a>> {
    match requested {
        Some(index) => streams.iter().find(|stream| {
            u32::try_from(stream.index).ok() == Some(index)
                && stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO
        }),
        None => select_video_stream(streams),
    }
}

/// Selects the primary visual stream consistently for probe, indexing and decoding.
pub(crate) fn select_video_stream<'a>(
    streams: &'a [AVStreamRef<'a>],
) -> Option<&'a AVStreamRef<'a>> {
    let is_video =
        |stream: &AVStreamRef<'a>| stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO;
    let is_attached = |stream: &AVStreamRef<'a>| {
        (i64::from(stream.disposition) & i64::from(ffi::AV_DISPOSITION_ATTACHED_PIC)) != 0
    };
    streams
        .iter()
        .find(|stream| is_video(stream) && !is_attached(stream))
        .or_else(|| streams.iter().find(|stream| is_video(stream)))
}

/// Resolves the primary stream index and metadata for a chosen video stream
/// without opening a decoder.
pub(crate) fn resolve_stream(
    path: &Path,
    requested_stream: Option<u32>,
) -> Result<(u32, IndexStream), MediaError> {
    let format = open_media_input(path)?;
    resolve_stream_in_format(&format, requested_stream)
}

/// Resolves the primary stream index and metadata using an already opened demuxer.
pub(crate) fn resolve_stream_in_format(
    format: &AVFormatContextInput,
    requested_stream: Option<u32>,
) -> Result<(u32, IndexStream), MediaError> {
    let format_start_time = format.start_time;
    let streams = format.streams();
    let (primary_index, chosen) = {
        let primary = select_video_stream(streams).ok_or_else(|| {
            MediaError::Unsupported("no selected visual stream to index".to_owned())
        })?;
        let primary_index = u32::try_from(primary.index)
            .map_err(|_| MediaError::Unsupported("video stream index is negative".to_owned()))?;
        let chosen = match requested_stream {
            Some(index) => streams
                .iter()
                .find(|stream| {
                    u32::try_from(stream.index).ok() == Some(index)
                        && stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO
                })
                .ok_or_else(|| {
                    MediaError::Unsupported("no selected visual stream to index".to_owned())
                })?,
            None => primary,
        };
        (primary_index, chosen)
    };
    let stream = IndexStream {
        index: chosen.index,
        track_id: chosen.id,
        base: container_base_us(
            format_start_time,
            streams
                .iter()
                .map(|stream| stream_start_us(stream.start_time, stream.time_base)),
        ),
        time_base: chosen.time_base,
        video_delay: chosen.codecpar().video_delay,
    };
    Ok((primary_index, stream))
}

impl FramePtsIndex {
    #[cfg(test)]
    pub(crate) fn test_index(points: Vec<(TimeUs, bool)>) -> Result<Self, MediaError> {
        Self::from_points(points, PtsIndexSource::PacketHeaders, 1)
    }

    /// Opens the primary or explicitly requested video stream. Slow indexes
    /// are cached if the caller provides a directory.
    pub fn open(
        path: &Path,
        stream_index: Option<u32>,
        cache_dir: Option<&Path>,
    ) -> Result<Self, MediaError> {
        let fingerprint = fingerprint_file(path).ok_or_else(|| {
            MediaError::InvalidData("cannot fingerprint indexed media".to_owned())
        })?;
        let (_, stream) = resolve_stream(path, stream_index)?;
        Self::for_stream(path, &fingerprint, stream, cache_dir, None)
    }

    /// Reads only the MP4/MOV sample tables for the track's container ID. Returns
    /// None for fragmented files, incomplete tables and unsupported edits.
    pub fn from_mp4_track(
        path: &Path,
        track_id: u32,
        container_base_us: TimeUs,
    ) -> Result<Option<Self>, MediaError> {
        let Some((points, media_scale)) = mp4_index::read(path, track_id, container_base_us)?
        else {
            return Ok(None);
        };
        let quantum = tick_us(1, i64::from(media_scale));
        let index = Self::from_points(points, PtsIndexSource::Mp4SampleTables, quantum)?;
        Ok(Some(index))
    }

    /// Loads an index directly from MP4 sample tables or a valid on-disk cache.
    pub(crate) fn load_indexed(
        path: &Path,
        fingerprint: &SourceFingerprint,
        stream: IndexStream,
        cache_dir: Option<&Path>,
    ) -> Result<Option<Self>, MediaError> {
        if likely_mp4(path)
            && let Ok(track) = u32::try_from(stream.track_id)
            && let Some(index) = Self::from_mp4_track(path, track, stream.base)?
        {
            return Ok(Some(index));
        }
        if let Some(cache) = cache_dir.map(|dir| cache_path(dir, fingerprint, stream.index))
            && let Some(index) = read_cache(&cache, fingerprint, stream)
        {
            return Ok(Some(index));
        }
        Ok(None)
    }

    pub(crate) fn for_stream(
        path: &Path,
        fingerprint: &SourceFingerprint,
        stream: IndexStream,
        cache_dir: Option<&Path>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Self, MediaError> {
        if let Some(index) = Self::load_indexed(path, fingerprint, stream, cache_dir)? {
            return Ok(index);
        }
        let index = read_packets(path, stream, || {
            cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
        })?;
        if let Some(cache) = cache_dir.map(|dir| cache_path(dir, fingerprint, stream.index))
            && fingerprint_file(path).is_some_and(|new| new.same_content_identity(fingerprint))
            && let Err(error) = write_cache(&cache, fingerprint, stream, &index)
        {
            tracing::debug!(error = %error, "could not save PTS index cache");
        }
        Ok(index)
    }

    fn from_points(
        points: Vec<(TimeUs, bool)>,
        source: PtsIndexSource,
        quantum_us: TimeUs,
    ) -> Result<Self, MediaError> {
        let mut points: Vec<_> = points.into_iter().filter(|&(pts, _)| pts >= 0).collect();
        if points.is_empty() {
            return Err(index_error("no non-negative presentation timestamps"));
        }
        if points.len() > MAX_INDEX_FRAMES {
            return Err(index_error("frame count is above the indexing budget"));
        }
        if !points.is_sorted_by_key(|&(pts, _)| pts) {
            points.sort_by_key(|&(pts, _)| pts);
        }
        let mut pts = Vec::new();
        pts.try_reserve_exact(points.len())
            .map_err(std::io::Error::other)?;
        let mut keyframes = Vec::new();
        for (i, (time, key)) in points.into_iter().enumerate() {
            pts.push(time);
            if key {
                keyframes.push(i);
            }
        }
        Ok(Self {
            pts,
            keyframes,
            source,
            quantum_us: quantum_us.max(1),
        })
    }

    #[must_use]
    pub const fn source(&self) -> PtsIndexSource {
        self.source
    }

    #[must_use]
    pub fn pts_us(&self) -> &[TimeUs] {
        &self.pts
    }

    #[must_use]
    pub fn keyframe_indices(&self) -> &[usize] {
        &self.keyframes
    }

    /// Presentation timestamp at frame ordinal `idx`.
    #[must_use]
    pub fn frame_pts(&self, idx: usize) -> Option<TimeUs> {
        self.pts.get(idx).copied()
    }

    /// Presentation timestamp of keyframe ordinal `kf_idx`.
    #[must_use]
    pub fn keyframe_pts(&self, kf_idx: usize) -> Option<TimeUs> {
        self.keyframes
            .get(kf_idx)
            .and_then(|&idx| self.frame_pts(idx))
    }

    /// Clamps `target_us` to the indexed frame at or before it, or the first indexed frame.
    #[must_use]
    pub fn resolve_pts(&self, target_us: TimeUs) -> Option<TimeUs> {
        self.index_at(target_us)
            .and_then(|index| self.frame_pts(index))
            .or_else(|| self.pts.first().copied())
    }

    /// Presentation timestamp of the nearest keyframe at or before `target_us`.
    #[must_use]
    pub fn nearest_keyframe_pts_le(&self, target_us: TimeUs) -> Option<TimeUs> {
        let ordinal = self.index_at(target_us).unwrap_or(0);
        let keyframe = self
            .previous_keyframe(ordinal)
            .or_else(|| self.keyframes.first().copied())?;
        self.frame_pts(keyframe)
    }

    /// Last presentation index at or before target; no assumption about CFR.
    #[must_use]
    pub fn index_at(&self, target_us: TimeUs) -> Option<usize> {
        let ceiling = frame_target_ceiling(target_us);
        self.pts
            .partition_point(|&time| time <= ceiling)
            .checked_sub(1)
    }

    #[must_use]
    pub fn at(&self, target_us: TimeUs) -> Option<TimeUs> {
        self.index_at(target_us).map(|index| self.pts[index])
    }

    #[must_use]
    pub fn nearest_with_offset(&self, target_us: TimeUs, offset: i32) -> Option<TimeUs> {
        if self.pts.is_empty() {
            return None;
        }
        let index = self.index_at(target_us).unwrap_or(0);
        let index = (index as i64 + i64::from(offset)).clamp(0, self.pts.len() as i64 - 1) as usize;
        self.pts.get(index).copied()
    }

    #[must_use]
    pub fn previous_keyframe(&self, index: usize) -> Option<usize> {
        self.keyframes
            .partition_point(|&key| key <= index)
            .checked_sub(1)
            .map(|slot| self.keyframes[slot])
    }

    /// Cost-based forward-coalescing with an explicit adaptive penalty.
    pub(crate) fn should_continue_with_penalty(
        &self,
        cursor: TimeUs,
        target: TimeUs,
        seek_penalty_frames: usize,
    ) -> bool {
        if !frame_pts_le_target(cursor, target) {
            return false;
        }
        let (Some(from), Some(to)) = (self.index_at(cursor), self.index_at(target)) else {
            return false;
        };
        let Some(keyframe) = self.previous_keyframe(to) else {
            // The edit list cut the preceding sync sample out of the displayed range. Continuing
            // from the current cursor avoids re-seeking to a pre-edit keyframe; seeking backward
            // from the target would decode at least as many frames.
            return true;
        };
        let to_keyframe = to.saturating_sub(keyframe);
        to.saturating_sub(from) <= to_keyframe.saturating_add(seek_penalty_frames)
    }

    #[cfg(test)]
    pub(crate) fn should_continue(&self, cursor: TimeUs, target: TimeUs) -> bool {
        self.should_continue_with_penalty(cursor, target, SEEK_PENALTY_FRAMES)
    }

    /// Adjacent intervals differing only by container timebase rounding are still CFR.
    #[must_use]
    pub fn is_vfr(&self) -> bool {
        is_vfr_pts(&self.pts, self.quantum_us)
    }
}

/// Data-probed MP4/MOV extension plus magic check so renamed containers still use moov tables.
pub(crate) fn likely_mp4(path: &Path) -> bool {
    if path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|value| {
            ["mp4", "mov", "m4v", "m4s", "3gp", "3g2"]
                .iter()
                .any(|ending| value.eq_ignore_ascii_case(ending))
        })
    {
        return true;
    }
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 8];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    matches!(
        &header[4..8],
        b"ftyp" | b"moov" | b"wide" | b"free" | b"mdat" | b"styp"
    )
}

fn stream_quantum(time_base: AVRational) -> TimeUs {
    tick_us(i64::from(time_base.num), i64::from(time_base.den))
}

pub(super) fn read_packets(
    path: &Path,
    stream: IndexStream,
    mut cancelled: impl FnMut() -> bool,
) -> Result<FramePtsIndex, MediaError> {
    let mut format = open_media_input(path)?;
    let target_index = stream.index;
    for candidate in format.streams_mut() {
        if candidate.index != target_index {
            candidate.set_discard(ffi::AVDISCARD_ALL);
        }
    }
    let mut frames = Vec::new();
    let mut total_packets = 0usize;
    let mut missing_pts = 0usize;
    while let Some(packet) = format
        .read_packet()
        .map_err(|error| index_error(format!("read packet header: {error}")))?
    {
        if cancelled() {
            return Err(index_error("index build cancelled"));
        }
        if packet.stream_index != stream.index {
            continue;
        }
        if (i64::from(packet.flags) & i64::from(ffi::AV_PKT_FLAG_DISCARD)) != 0 {
            continue;
        }
        total_packets += 1;
        if frames.len() >= MAX_INDEX_FRAMES {
            return Err(index_error("packet PTS budget exceeded"));
        }
        let timestamp = if packet.pts != ffi::AV_NOPTS_VALUE {
            packet.pts
        } else if packet.dts != ffi::AV_NOPTS_VALUE && stream.video_delay == 0 {
            packet.dts
        } else {
            missing_pts += 1;
            continue;
        };
        let raw = stream_ts_to_us(timestamp, stream.time_base);
        let pts = normalized_pts_us(raw, stream.base);
        let sync = packet_is_keyframe(packet.flags);
        frames.push((pts, sync));
    }
    if missing_pts > 0 && (missing_pts > 16 || missing_pts.saturating_mul(100) > total_packets) {
        return Err(index_error(format!(
            "too many video packets without presentation timestamps ({missing_pts}/{total_packets})"
        )));
    }
    let quantum = stream_quantum(stream.time_base);
    FramePtsIndex::from_points(frames, PtsIndexSource::PacketHeaders, quantum)
}

pub(super) fn cache_path(dir: &Path, fingerprint: &SourceFingerprint, stream: i32) -> PathBuf {
    let hash = blake3::hash(fingerprint.path.as_bytes());
    dir.join(format!(
        "{}-s{stream}.ptsidx",
        &hash.to_hex().as_str()[..24]
    ))
}

#[derive(Serialize, Deserialize)]
struct CacheHeader<'a> {
    fingerprint: std::borrow::Cow<'a, SourceFingerprint>,
    stream: i32,
    base: TimeUs,
    time_base_num: i32,
    time_base_den: i32,
}

pub(super) fn read_cache(
    path: &Path,
    fingerprint: &SourceFingerprint,
    stream: IndexStream,
) -> Option<FramePtsIndex> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_CACHE_BYTES {
        return None;
    }
    let mut file = BufReader::new(File::open(path).ok()?);
    let mut magic = [0; 8];
    let mut bytes = [0; 4];
    file.read_exact(&mut magic).ok()?;
    if &magic != CACHE_MAGIC {
        return None;
    }
    file.read_exact(&mut bytes).ok()?;
    let header_len = u32::from_le_bytes(bytes) as usize;
    if header_len > MAX_HEADER {
        return None;
    }
    let mut header = vec![0; header_len];
    file.read_exact(&mut header).ok()?;
    let header: CacheHeader<'_> = serde_json::from_slice(&header).ok()?;
    if !header.fingerprint.same_content_identity(fingerprint)
        || header.fingerprint.path != fingerprint.path
        || header.stream != stream.index
        || header.base != stream.base
        || header.time_base_num != stream.time_base.num
        || header.time_base_den != stream.time_base.den
    {
        return None;
    }
    let mut zipped = Vec::new();
    file.take(MAX_CACHE_BYTES).read_to_end(&mut zipped).ok()?;
    let raw = u32::from_le_bytes(zipped.get(..4)?.try_into().ok()?) as u64;
    if raw > MAX_CACHE_BYTES {
        return None;
    }
    let flat = lz4_flex::decompress_size_prepended(&zipped).ok()?;
    if flat.len() as u64 != raw || flat.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    decode_index(&flat, stream_quantum(stream.time_base))
}

pub(super) fn write_cache(
    path: &Path,
    fingerprint: &SourceFingerprint,
    stream: IndexStream,
    index: &FramePtsIndex,
) -> Result<(), MediaError> {
    let parent = path
        .parent()
        .ok_or_else(|| index_error("cache requires a parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let header = serde_json::to_vec(&CacheHeader {
        fingerprint: std::borrow::Cow::Borrowed(fingerprint),
        stream: stream.index,
        base: stream.base,
        time_base_num: stream.time_base.num,
        time_base_den: stream.time_base.den,
    })
    .map_err(|error| index_error(error.to_string()))?;
    if header.len() > MAX_HEADER {
        return Err(index_error("cache header exceeds its size budget"));
    }
    let raw = encode_index(index);
    if raw.len() as u64 > MAX_CACHE_BYTES {
        return Err(index_error(
            "encoded PTS index exceeds the cache size budget",
        ));
    }
    let compressed = lz4_flex::compress_prepend_size(&raw);
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        writer.write_all(CACHE_MAGIC)?;
        writer.write_all(&(header.len() as u32).to_le_bytes())?;
        writer.write_all(&header)?;
        writer.write_all(&compressed)?;
        writer.flush()?;
    }
    temp.as_file_mut().sync_all()?;
    persist_temp(temp.into_temp_path(), path)?;
    #[cfg(unix)]
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub(super) fn encode_index(index: &FramePtsIndex) -> Vec<u8> {
    let mut raw = Vec::new();
    write_var(&mut raw, index.pts.len() as u64);
    let first = index.pts[0];
    write_var(&mut raw, ((first as u64) << 1) ^ ((first >> 63) as u64));
    for pair in index.pts.windows(2) {
        write_var(&mut raw, pair[1].abs_diff(pair[0]));
    }
    write_var(&mut raw, index.keyframes.len() as u64);
    let mut previous = 0;
    for &keyframe in &index.keyframes {
        write_var(&mut raw, (keyframe - previous) as u64);
        previous = keyframe;
    }
    raw
}

pub(super) fn decode_index(mut raw: &[u8], quantum_us: TimeUs) -> Option<FramePtsIndex> {
    let count = usize::try_from(read_var(&mut raw)?).ok()?;
    if !(1..=MAX_INDEX_FRAMES).contains(&count) {
        return None;
    }
    let first = read_var(&mut raw)?;
    let mut current = ((first >> 1) as i64) ^ -((first & 1) as i64);
    if current < 0 {
        return None;
    }
    let mut pts = Vec::new();
    pts.try_reserve_exact(count).ok()?;
    pts.push(current);
    for _ in 1..count {
        let delta = read_var(&mut raw)?;
        current = i64::try_from(i128::from(current) + i128::from(delta)).ok()?;
        pts.push(current);
    }
    let keys = usize::try_from(read_var(&mut raw)?).ok()?;
    if keys > count {
        return None;
    }
    let mut current = 0usize;
    let mut keyframes = Vec::new();
    keyframes.try_reserve_exact(keys).ok()?;
    for ordinal in 0..keys {
        let step = usize::try_from(read_var(&mut raw)?).ok()?;
        if ordinal != 0 && step == 0 {
            return None;
        }
        current = current
            .checked_add(step)
            .filter(|&keyframe| keyframe < count)?;
        keyframes.push(current);
    }
    if !raw.is_empty() {
        return None;
    }
    Some(FramePtsIndex {
        pts,
        keyframes,
        source: PtsIndexSource::CachedPacketHeaders,
        quantum_us: quantum_us.max(1),
    })
}

pub(super) fn write_var(bytes: &mut Vec<u8>, mut number: u64) {
    while number >= 128 {
        bytes.push((number as u8 & 0x7f) | 0x80);
        number >>= 7;
    }
    bytes.push(number as u8);
}

pub(super) fn read_var(bytes: &mut &[u8]) -> Option<u64> {
    let mut output = 0u64;
    for shift in (0..=63).step_by(7) {
        let (&part, rest) = bytes.split_first()?;
        *bytes = rest;
        if shift == 63 && part > 1 {
            return None;
        }
        output |= u64::from(part & 0x7f) << shift;
        if part < 128 {
            return Some(output);
        }
    }
    None
}

pub(super) fn index_error(error: impl std::fmt::Display) -> MediaError {
    MediaError::InvalidData(format!("video PTS index: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{
        FramePtsIndex, IndexStream, PtsIndexSource, decode_index, encode_index, index_error,
        read_cache, write_cache,
    };
    use crate::paths::SourceFingerprint;
    use crate::util::stream_ts_to_us;
    use kerframe_core::TimeUs;
    use rsmpeg::avutil::AVRational;

    #[test]
    fn exact_floor_offsets_and_cache_reconstruction() -> Result<(), crate::MediaError> {
        let index = FramePtsIndex::from_points(
            vec![
                (-50_000, true),
                (0, false),
                (50_000, true),
                (100_000, false),
                (400_000, true),
            ],
            PtsIndexSource::PacketHeaders,
            1,
        )?;
        assert_eq!(index.pts_us(), &[0, 50_000, 100_000, 400_000]);
        assert_eq!(index.at(98_000), Some(50_000));
        assert_eq!(index.at(-50_001), None);
        assert_eq!(index.nearest_with_offset(98_000, 1), Some(100_000));
        assert_eq!(index.nearest_with_offset(98_000, -1), Some(0));
        assert_eq!(index.nearest_with_offset(-1, 0), Some(0));
        assert_eq!(index.nearest_with_offset(-1, 1), Some(50_000));
        let shifted = FramePtsIndex::from_points(
            vec![(50_000, true), (100_000, false)],
            PtsIndexSource::PacketHeaders,
            12,
        )?;
        assert_eq!(shifted.nearest_with_offset(0, 0), Some(50_000));
        assert_eq!(shifted.nearest_with_offset(0, 1), Some(100_000));
        assert_eq!(index.previous_keyframe(3), Some(3));
        assert!(index.is_vfr());
        let restored = decode_index(&encode_index(&index), index.quantum_us)
            .ok_or_else(|| index_error("test cache lost data"))?;
        assert_eq!(restored.pts, index.pts);
        assert_eq!(restored.keyframes, index.keyframes);
        assert_eq!(restored.source(), PtsIndexSource::CachedPacketHeaders);
        Ok(())
    }

    #[test]
    fn cache_rejects_negative_first_timestamp() {
        assert!(decode_index(&[1, 1, 0], 1).is_none());
    }

    #[test]
    fn negative_priming_timestamps_are_filtered_out() -> Result<(), crate::MediaError> {
        let index = FramePtsIndex::from_points(
            vec![(-100_000, true), (-1, true), (0, false), (33_333, false)],
            PtsIndexSource::PacketHeaders,
            12,
        )?;
        assert_eq!(index.pts_us(), &[0, 33_333]);
        assert!(index.keyframe_indices().is_empty());
        Ok(())
    }

    #[test]
    fn coalescing_compares_index_distance_to_previous_keyframe() -> Result<(), crate::MediaError> {
        let index = FramePtsIndex::from_points(
            (0..400).map(|i| (i * 100_000, i % 100 == 0)).collect(),
            PtsIndexSource::PacketHeaders,
            12,
        )?;
        assert!(index.should_continue(100_000, 9_900_000)); // same GOP, forward.
        assert!(!index.should_continue(100_000, 10_000_000)); // seek at new keyframe.
        assert!(index.should_continue(9_000_000, 10_000_000)); // close enough across GOP.
        assert!(!index.should_continue(10_000_000, 9_000_000));
        assert!(index.should_continue(8_600_000, 10_000_000)); // exact 14-frame penalty boundary.
        assert!(!index.should_continue(8_500_000, 10_000_000));
        Ok(())
    }

    #[test]
    fn boundary_tolerance_selects_fractional_frame_without_duplicate_or_skip()
    -> Result<(), crate::MediaError> {
        let index = FramePtsIndex::from_points(
            vec![(0, true), (16_684, false), (33_367, false), (50_051, false)],
            PtsIndexSource::PacketHeaders,
            16,
        )?;
        // 16_684 is the rounded 59.94 frame #1 PTS at a 1/60000 timescale; the +2 us rule picks
        // it at the rounded frame #1 boundary 16_683 instead of duplicating frame #0.
        assert_eq!(index.index_at(16_683), Some(1));
        assert_eq!(index.resolve_pts(16_683), Some(16_684));
        assert_eq!(index.index_at(16_661), Some(0));
        assert_eq!(index.index_at(33_364), Some(1));
        assert_eq!(index.index_at(33_367), Some(2));
        assert_eq!(index.nearest_with_offset(16_683, -1), Some(0));
        assert_eq!(index.nearest_with_offset(16_683, 1), Some(33_367));
        Ok(())
    }

    #[test]
    fn adaptive_seek_penalty_distinguishes_hardware_and_cpu_thresholds()
    -> Result<(), crate::MediaError> {
        use super::{CPU_SEEK_PENALTY_FRAMES, HW_SEEK_PENALTY_FRAMES};
        assert_eq!(CPU_SEEK_PENALTY_FRAMES, 14);
        assert_eq!(HW_SEEK_PENALTY_FRAMES, 36);
        let index = FramePtsIndex::from_points(
            (0..200).map(|i| (i * 33_333, i % 120 == 0)).collect(),
            PtsIndexSource::PacketHeaders,
            16,
        )?;
        let target = index
            .frame_pts(125)
            .ok_or_else(|| index_error("missing target"))?;
        let cpu_edge = index
            .frame_pts(120 - 14)
            .ok_or_else(|| index_error("missing cpu edge"))?;
        let cpu_fail = index
            .frame_pts(120 - 15)
            .ok_or_else(|| index_error("missing cpu fail"))?;
        let hw_edge = index
            .frame_pts(120 - 36)
            .ok_or_else(|| index_error("missing hw edge"))?;
        let hw_fail = index
            .frame_pts(120 - 37)
            .ok_or_else(|| index_error("missing hw fail"))?;
        assert!(index.should_continue_with_penalty(cpu_edge, target, CPU_SEEK_PENALTY_FRAMES));
        assert!(!index.should_continue_with_penalty(cpu_fail, target, CPU_SEEK_PENALTY_FRAMES));
        assert!(index.should_continue_with_penalty(hw_edge, target, HW_SEEK_PENALTY_FRAMES));
        assert!(!index.should_continue_with_penalty(hw_fail, target, HW_SEEK_PENALTY_FRAMES));
        Ok(())
    }

    #[test]
    fn one_hour_sixty_fps_index_compresses_to_a_small_cache() -> Result<(), crate::MediaError> {
        let points = (0_i64..216_000)
            .map(|i| (i * 1_000_000 / 60, i % 120 == 0))
            .collect();
        let index = FramePtsIndex::from_points(points, PtsIndexSource::PacketHeaders, 17)?;
        let compressed = lz4_flex::compress_prepend_size(&encode_index(&index));
        assert!(
            compressed.len() < 100 * 1024,
            "cache bytes: {}",
            compressed.len()
        );
        let raw = lz4_flex::decompress_size_prepended(&compressed).map_err(index_error)?;
        let restored =
            decode_index(&raw, 17).ok_or_else(|| index_error("cannot restore long index"))?;
        assert_eq!(restored.pts, index.pts);
        assert_eq!(restored.keyframes, index.keyframes);
        Ok(())
    }

    struct CacheFixture {
        dir: tempfile::TempDir,
        fingerprint: SourceFingerprint,
        stream: IndexStream,
        path: std::path::PathBuf,
        index: FramePtsIndex,
    }

    fn cache_fixture() -> Result<CacheFixture, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fingerprint = SourceFingerprint {
            path: "/virtual/source.mkv".to_owned(),
            size: 42,
            mtime_ns: 100,
            dev: 1,
            ino: 2,
        };
        let stream = IndexStream {
            index: 0,
            track_id: 1,
            base: 0,
            time_base: AVRational { num: 1, den: 1_000 },
            video_delay: 0,
        };
        let index = FramePtsIndex::from_points(
            vec![(0, true), (33_000, false), (66_000, false)],
            PtsIndexSource::PacketHeaders,
            1_000,
        )?;
        let path = dir.path().join("fixture.ptsidx");
        write_cache(&path, &fingerprint, stream, &index)?;
        Ok(CacheFixture {
            dir,
            fingerprint,
            stream,
            path,
            index,
        })
    }

    #[test]
    fn cache_roundtrip_and_corruption_fall_back_cleanly() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = cache_fixture()?;
        let restored = read_cache(&fixture.path, &fixture.fingerprint, fixture.stream)
            .ok_or("valid cache did not load")?;
        assert_eq!(restored.pts_us(), fixture.index.pts_us());
        assert_eq!(restored.source(), PtsIndexSource::CachedPacketHeaders);

        let original = std::fs::read(&fixture.path)?;
        let bad_magic = fixture.dir.path().join("bad-magic.ptsidx");
        let mut wrong = original.clone();
        wrong[0] = b'X';
        std::fs::write(&bad_magic, &wrong)?;
        assert!(read_cache(&bad_magic, &fixture.fingerprint, fixture.stream).is_none());

        let truncated = fixture.dir.path().join("truncated.ptsidx");
        std::fs::write(&truncated, &original[..original.len() - 5])?;
        assert!(read_cache(&truncated, &fixture.fingerprint, fixture.stream).is_none());

        let wrong_rate = IndexStream {
            time_base: AVRational { num: 1, den: 900 },
            ..fixture.stream
        };
        assert!(read_cache(&fixture.path, &fixture.fingerprint, wrong_rate).is_none());

        let mut wrong_fingerprint = fixture.fingerprint.clone();
        wrong_fingerprint.size += 1;
        assert!(read_cache(&fixture.path, &wrong_fingerprint, fixture.stream).is_none());
        Ok(())
    }

    #[test]
    fn cache_rejects_oversized_declared_raw_length() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = cache_fixture()?;
        let mut bytes = std::fs::read(&fixture.path)?;
        let header_len = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
        let zipped_start = 12 + header_len;
        bytes[zipped_start..zipped_start + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let path = fixture.dir.path().join("oversized.ptsidx");
        std::fs::write(&path, bytes)?;
        assert!(read_cache(&path, &fixture.fingerprint, fixture.stream).is_none());
        Ok(())
    }

    #[test]
    fn cfr_timebase_quantization_is_not_vfr() -> Result<(), crate::MediaError> {
        // 23.976 fps in 1/90000: durations alternate 3753/3754 ticks -> 41_700/41_711 us.
        let mut pts = Vec::new();
        let mut tick: TimeUs = 0;
        for i in 0..30 {
            let us = stream_ts_to_us(
                tick,
                AVRational {
                    num: 1,
                    den: 90_000,
                },
            );
            pts.push((us, i % 12 == 0));
            tick += if i % 4 == 3 { 3753 } else { 3754 };
        }
        let index = FramePtsIndex::from_points(pts, PtsIndexSource::PacketHeaders, 12)?;
        assert!(!index.is_vfr());
        // 30 fps in 1/1000: 33_000/34_000 us.
        let cfr_ms = (0..20)
            .map(|i| ((i * 1000 + 15) / 30) * 1_000)
            .collect::<Vec<_>>();
        let points = cfr_ms
            .iter()
            .enumerate()
            .map(|(i, &t)| (t as TimeUs, i % 10 == 0))
            .collect();
        let index = FramePtsIndex::from_points(points, PtsIndexSource::PacketHeaders, 1_000)?;
        assert!(!index.is_vfr());
        Ok(())
    }
}
