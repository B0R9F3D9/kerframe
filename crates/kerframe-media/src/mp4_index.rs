//! ISO BMFF presentation timestamps from sample tables. The file reader skips
//! media payloads by box size and never scans mdat or invokes libavformat.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use kerframe_core::TimeUs;
use rsmpeg::avutil::AVRational;

use crate::timeline::{normalized_pts_us, stream_ts_to_us, tick_us};

pub(crate) const MAX_INDEX_FRAMES: usize = 2_000_000;
const MAX_MOOV_BYTES: usize = 96 * 1024 * 1024;
const MAX_EDIT_COUNT: usize = 64;
const MAX_CHILD_BOXES: usize = 4096;
const VFR_PREVIEW_RUNS: usize = 512;

type Point = (TimeUs, bool);

struct BoxSlice<'a> {
    kind: [u8; 4],
    body: &'a [u8],
}

struct Boxes<'a> {
    remaining: &'a [u8],
}

impl<'a> Iterator for Boxes<'a> {
    type Item = BoxSlice<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.remaining;
        self.remaining = &[];
        let size = u32_at(bytes, 0)?;
        let kind = bytes.get(4..8)?.try_into().ok()?;
        let (header, size) = match size {
            0 => (8, bytes.len()),
            1 => (16, usize::try_from(u64_at(bytes, 8)?).ok()?),
            ordinary => (8, ordinary as usize),
        };
        let body = bytes.get(header..size)?;
        self.remaining = bytes.get(size..)?;
        Some(BoxSlice { kind, body })
    }
}

fn children(bytes: &[u8]) -> Boxes<'_> {
    Boxes { remaining: bytes }
}

fn find(bytes: &[u8], kind: [u8; 4]) -> Option<&[u8]> {
    children(bytes)
        .find(|atom| atom.kind == kind)
        .map(|atom| atom.body)
}

#[derive(Clone, Copy)]
struct FileBox {
    kind: [u8; 4],
    body_start: u64,
    body_end: u64,
}

fn read_file_box(file: &mut File, position: u64, limit: u64) -> io::Result<Option<FileBox>> {
    if limit.saturating_sub(position) < 8 {
        return Ok(None);
    }
    let mut header = [0u8; 16];
    file.seek(SeekFrom::Start(position))?;
    file.read_exact(&mut header[..8])?;
    let Some(short_size) = u32_at(&header, 0) else {
        return Ok(None);
    };
    let Some(kind) = header.get(4..8).and_then(|bytes| bytes.try_into().ok()) else {
        return Ok(None);
    };
    let (header_len, size) = match short_size {
        0 => (8u64, limit.saturating_sub(position)),
        1 => {
            if limit.saturating_sub(position) < 16 {
                return Ok(None);
            }
            file.read_exact(&mut header[8..16])?;
            let mut size_bytes = [0u8; 8];
            size_bytes.copy_from_slice(&header[8..16]);
            (16u64, u64::from_be_bytes(size_bytes))
        }
        ordinary => (8u64, u64::from(ordinary)),
    };
    let Some(end) = position
        .checked_add(size)
        .filter(|&end| size >= header_len && end <= limit)
    else {
        return Ok(None);
    };
    let body_start = position.saturating_add(header_len);
    Ok(Some(FileBox {
        kind,
        body_start,
        body_end: end,
    }))
}

fn find_child(file: &mut File, parent: FileBox, kind: [u8; 4]) -> io::Result<Option<FileBox>> {
    let mut position = parent.body_start;
    let mut headers = 0usize;
    while headers < MAX_CHILD_BOXES {
        let Some(child) = read_file_box(file, position, parent.body_end)? else {
            return Ok(None);
        };
        if child.kind == kind {
            return Ok(Some(child));
        }
        position = child.body_end;
        headers += 1;
    }
    Ok(None)
}

fn find_top_box(file: &mut File, limit: u64, kind: [u8; 4]) -> io::Result<Option<FileBox>> {
    let mut position = 0u64;
    let mut headers = 0usize;
    while headers < MAX_CHILD_BOXES {
        let Some(atom) = read_file_box(file, position, limit)? else {
            return Ok(None);
        };
        if atom.kind == kind {
            return Ok(Some(atom));
        }
        position = atom.body_end;
        headers += 1;
    }
    Ok(None)
}

fn read_prefix(file: &mut File, atom: FileBox, max_len: usize) -> io::Result<Vec<u8>> {
    let available = atom.body_end.saturating_sub(atom.body_start);
    let length = usize::try_from(available).unwrap_or(max_len).min(max_len);
    let mut bytes = vec![0u8; length];
    file.seek(SeekFrom::Start(atom.body_start))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn read(
    path: &Path,
    track_id: u32,
    container_base: TimeUs,
) -> io::Result<Option<(Vec<Point>, u32)>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let Some(moov) = find_top_box(&mut file, len, *b"moov")? else {
        return Ok(None);
    };
    let length = moov.body_end.saturating_sub(moov.body_start);
    let Some(length) = usize::try_from(length)
        .ok()
        .filter(|&n| n <= MAX_MOOV_BYTES)
    else {
        return Ok(None);
    };
    let mut body = Vec::new();
    body.try_reserve_exact(length).map_err(io::Error::other)?;
    body.resize(length, 0);
    file.seek(SeekFrom::Start(moov.body_start))?;
    file.read_exact(&mut body)?;
    Ok(parse_moov(&body, track_id, container_base))
}
fn parse_moov(moov: &[u8], track_id: u32, base: TimeUs) -> Option<(Vec<Point>, u32)> {
    if find(moov, *b"mvex").is_some() {
        // Fragmented and hybrid MP4s carry further samples in moof boxes.
        return None;
    }
    let movie_scale = time_scale(find(moov, *b"mvhd")?)?;
    let track = children(moov)
        .find(|atom| atom.kind == *b"trak" && video_id(atom.body) == Some(track_id))?
        .body;
    let media = find(track, *b"mdia")?;
    let media_scale = time_scale(find(media, *b"mdhd")?)?;
    let table = find(find(media, *b"minf")?, *b"stbl")?;
    let stts = find(table, *b"stts")?;
    let samples = stts_points(stts, find(table, *b"ctts"), find(table, *b"stss"))?;
    let edits = find(track, *b"edts").and_then(|edts| find(edts, *b"elst"));
    let points = match edits {
        Some(edits) => apply_edits(&samples, edits, movie_scale, media_scale, base)?,
        None => {
            let mut converted = Vec::new();
            converted.try_reserve_exact(samples.len()).ok()?;
            for (pts, key) in samples {
                converted.push((ticks_to_us(i128::from(pts), media_scale, base)?, key));
            }
            converted
        }
    };
    Some((points, media_scale))
}

fn video_id(track: &[u8]) -> Option<u32> {
    let handler = find(find(track, *b"mdia")?, *b"hdlr")?;
    if handler.get(8..12)? != b"vide" {
        return None;
    }
    let hdr = find(track, *b"tkhd")?;
    u32_at(hdr, version_offset(hdr)?)
}

// mvhd/mdhd timescale and tkhd track ID have the same location in v0/v1.
fn version_offset(body: &[u8]) -> Option<usize> {
    match *body.first()? {
        0 => Some(12),
        1 => Some(20),
        _ => None,
    }
}

fn time_scale(body: &[u8]) -> Option<u32> {
    Some(u32_at(body, version_offset(body)?)?).filter(|&value| value != 0)
}

fn stts_points(stts: &[u8], ctts: Option<&[u8]>, stss: Option<&[u8]>) -> Option<Vec<Point>> {
    if *stts.first()? != 0 {
        return None;
    }
    let durations = table_rows(stts, 8)?;
    if durations.is_empty() {
        // Fragmented/OBS hybrid MP4s may have no sample tables in moov.
        return None;
    }
    let count = durations
        .as_chunks::<8>()
        .0
        .iter()
        .try_fold(0usize, |total, row| {
            let run = u32_at(row, 0)? as usize;
            if run == 0 {
                return None;
            }
            total.checked_add(run).filter(|&n| n <= MAX_INDEX_FRAMES)
        })?;
    let mut offsets = match ctts {
        Some(table) => {
            let offsets = Composition::new(table)?;
            offsets.has_more().then_some(offsets)
        }
        None => None,
    };
    let allowed_keys = match stss {
        Some(table) if *table.first()? == 0 => Some(table_rows(table, 4)?),
        Some(_) => return None,
        None => None,
    };
    let mut key_order = allowed_keys.map(|table| {
        table
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&row| u32::from_be_bytes(row) as usize)
            .peekable()
    });
    let mut out = Vec::new();
    out.try_reserve_exact(count).ok()?;
    let mut decode_time = 0i64;
    let mut ordinal = 1usize;
    for run in durations.as_chunks::<8>().0 {
        let run_samples = u32_at(run, 0)?;
        let duration = i64::from(u32_at(run, 4)?);
        for _ in 0..run_samples {
            let offset = match &mut offsets {
                Some(offsets) => offsets.next()?,
                None => 0,
            };
            let key = if let Some(keys) = &mut key_order {
                match keys.peek().copied() {
                    Some(index) if index == ordinal => {
                        keys.next();
                        true
                    }
                    Some(index) if index < ordinal => return None,
                    _ => false,
                }
            } else {
                // In the absence of stss, every sample is a sync sample.
                true
            };
            out.push((decode_time.checked_add(offset)?, key));
            ordinal += 1;
            decode_time = decode_time.checked_add(duration)?;
        }
    }
    if key_order.is_some_and(|mut keys| keys.next().is_some())
        || offsets.is_some_and(|offsets| offsets.has_more())
    {
        return None;
    }
    out.sort_by_key(|&(pts, _)| pts);
    Some(out)
}

struct Composition<'a> {
    rows: &'a [u8],
    remaining: u32,
    current: i64,
}

impl<'a> Composition<'a> {
    fn new(table: &'a [u8]) -> Option<Self> {
        let version = *table.first()?;
        if version > 1 {
            return None;
        }
        let rows = table_rows(table, 8)?;
        Some(Self {
            rows,
            remaining: 0,
            current: 0,
        })
    }

    fn has_more(&self) -> bool {
        self.remaining > 0
            || self
                .rows
                .as_chunks::<8>()
                .0
                .iter()
                .any(|row| u32_at(row, 0).is_some_and(|count| count > 0))
    }

    fn next(&mut self) -> Option<i64> {
        loop {
            if self.remaining == 0 {
                if self.rows.is_empty() {
                    return None;
                }
                let count = u32_at(self.rows, 0)?;
                let raw = u32_at(self.rows, 4)?;
                self.rows = self.rows.get(8..)?;
                if count == 0 {
                    continue;
                }
                self.remaining = count;
                // FFmpeg's mov_read_ctts reads the 32-bit field as a signed int in v0 too,
                // covering QuickTime files with negative composition offsets.
                self.current = i64::from(raw as i32);
            }
            self.remaining -= 1;
            return Some(self.current);
        }
    }
}

fn rescale_ticks(value: i128, to_scale: u32, from_scale: u32) -> Option<i128> {
    let numerator = value.checked_mul(i128::from(to_scale))?;
    let denominator = i128::from(from_scale);
    if numerator >= 0 {
        Some((numerator + denominator / 2) / denominator)
    } else {
        Some(-((-numerator + denominator / 2) / denominator))
    }
}

fn ticks_to_us(ticks: i128, media_scale: u32, base: TimeUs) -> Option<TimeUs> {
    let ticks = i64::try_from(ticks).ok()?;
    let den = i32::try_from(media_scale).ok()?;
    let raw = stream_ts_to_us(ticks, AVRational { num: 1, den });
    Some(normalized_pts_us(raw, base))
}

fn apply_edits(
    points: &[Point],
    table: &[u8],
    movie_scale: u32,
    media_scale: u32,
    base: TimeUs,
) -> Option<Vec<Point>> {
    let wide = match *table.first()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let size = if wide { 20 } else { 12 };
    let rows = table_rows(table, size)?;
    if rows.len() / size > MAX_EDIT_COUNT {
        return None;
    }
    if rows.is_empty() {
        return points
            .iter()
            .map(|&(pts, key)| Some((ticks_to_us(i128::from(pts), media_scale, base)?, key)))
            .collect();
    }
    let mut cursor_media = 0i128;
    let mut non_empty_edits = 0usize;
    let mut output = Vec::new();
    let row_count = rows.len() / size;
    for (row_index, edit) in rows.chunks_exact(size).enumerate() {
        let (duration, source, rate) = if wide {
            (
                i128::from(u64_at(edit, 0)?),
                match u64_at(edit, 8)? {
                    u64::MAX => -1,
                    value => i64::try_from(value).ok()?,
                },
                u32_at(edit, 16)?,
            )
        } else {
            (
                i128::from(u32_at(edit, 0)?),
                i64::from(u32_at(edit, 4)? as i32),
                u32_at(edit, 8)?,
            )
        };
        if rate != 0x0001_0000 || source < -1 {
            return None;
        }
        let is_last = row_index + 1 == row_count;
        if duration == 0 && !is_last {
            return None;
        }
        let duration_media = rescale_ticks(duration, media_scale, movie_scale)?;
        if source == -1 {
            if non_empty_edits > 0 {
                return None;
            }
            cursor_media = cursor_media.checked_add(duration_media)?;
            continue;
        }
        non_empty_edits += 1;
        if non_empty_edits > 1 {
            // Complex multi-edit timelines fall back to packet-header indexing.
            return None;
        }
        let first = points.partition_point(|&(pts, _)| i128::from(pts) < i128::from(source));
        if cursor_media > 0 && first > 0 && points.get(first).is_none_or(|&(pts, _)| pts > source) {
            return None;
        }
        let stop = if duration == 0 {
            points.len()
        } else {
            let end = i128::from(source).checked_add(duration_media)?;
            points.partition_point(|&(pts, _)| i128::from(pts) < end)
        };
        let selected = points.get(first..stop)?;
        if output.len().checked_add(selected.len())? > MAX_INDEX_FRAMES {
            return None;
        }
        output.try_reserve(selected.len()).ok()?;
        for &(pts, key) in selected {
            let delta = i128::from(pts).checked_sub(i128::from(source))?;
            let ticks = cursor_media.checked_add(delta)?;
            output.push((ticks_to_us(ticks, media_scale, base)?, key));
        }
        cursor_media = cursor_media.checked_add(duration_media)?;
    }
    (!output.is_empty()).then_some(output)
}

/// Lightweight VFR preview that reads only the first `stts` runs without building an index.
pub(crate) fn vfr_preview(path: &Path, track_id: u32) -> io::Result<Option<bool>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let Some(moov) = find_top_box(&mut file, len, *b"moov")? else {
        return Ok(None);
    };
    if find_child(&mut file, moov, *b"mvex")?.is_some() {
        return Ok(None);
    }
    let mut position = moov.body_start;
    let mut headers = 0usize;
    while headers < MAX_CHILD_BOXES {
        let Some(trak) = read_file_box(&mut file, position, moov.body_end)? else {
            return Ok(None);
        };
        headers += 1;
        if trak.kind == *b"trak" && is_video_track(&mut file, trak, track_id)? {
            let Some(mdia) = find_child(&mut file, trak, *b"mdia")? else {
                return Ok(None);
            };
            let Some(mdhd) = find_child(&mut file, mdia, *b"mdhd")? else {
                return Ok(None);
            };
            let mdhd_prefix = read_prefix(&mut file, mdhd, 24)?;
            let Some(media_scale) = time_scale(&mdhd_prefix) else {
                return Ok(None);
            };
            let Some(minf) = find_child(&mut file, mdia, *b"minf")? else {
                return Ok(None);
            };
            let Some(stbl) = find_child(&mut file, minf, *b"stbl")? else {
                return Ok(None);
            };
            let Some(stts) = find_child(&mut file, stbl, *b"stts")? else {
                return Ok(None);
            };
            let Some(is_vfr) = stts_preview(&mut file, stts, media_scale)? else {
                return Ok(None);
            };
            return Ok(Some(is_vfr));
        }
        position = trak.body_end;
    }
    Ok(None)
}

fn is_video_track(file: &mut File, trak: FileBox, track_id: u32) -> io::Result<bool> {
    let Some(mdia) = find_child(file, trak, *b"mdia")? else {
        return Ok(false);
    };
    let Some(hdlr) = find_child(file, mdia, *b"hdlr")? else {
        return Ok(false);
    };
    let handler = read_prefix(file, hdlr, 12)?;
    if handler.get(8..12) != Some(b"vide") {
        return Ok(false);
    }
    let Some(tkhd) = find_child(file, trak, *b"tkhd")? else {
        return Ok(false);
    };
    let header = read_prefix(file, tkhd, 24)?;
    let Some(offset) = version_offset(&header) else {
        return Ok(false);
    };
    Ok(u32_at(&header, offset) == Some(track_id))
}

fn stts_preview(file: &mut File, stts: FileBox, media_scale: u32) -> io::Result<Option<bool>> {
    let body_len = stts.body_end.saturating_sub(stts.body_start);
    if body_len < 8 {
        return Ok(None);
    }
    let header = read_prefix(file, stts, 8)?;
    if header.first() != Some(&0) {
        return Ok(None);
    }
    let Some(entries) = u32_at(&header, 4).map(|v| v as usize) else {
        return Ok(None);
    };
    if entries == 0 {
        return Ok(None);
    }
    let available_rows = usize::try_from((body_len - 8) / 8).unwrap_or(0);
    let rows_to_read = entries.min(available_rows).min(VFR_PREVIEW_RUNS);
    if rows_to_read == 0 {
        return Ok(None);
    }
    let mut rows = vec![0u8; rows_to_read * 8];
    file.seek(SeekFrom::Start(stts.body_start.saturating_add(8)))?;
    file.read_exact(&mut rows)?;
    Ok(stts_preview_vfr(
        &rows,
        media_scale,
        entries <= rows_to_read,
    ))
}

fn stts_preview_vfr(rows: &[u8], media_scale: u32, complete_table: bool) -> Option<bool> {
    let den = i32::try_from(media_scale).ok()?;
    let chunks = rows.as_chunks::<8>().0;
    let row_count = chunks.len();
    let mut min_ticks: Option<u32> = None;
    let mut max_ticks = 0u32;
    for (row_index, row) in chunks.iter().enumerate() {
        let run = u32_at(row, 0)?;
        let duration = u32_at(row, 4)?;
        if run == 0 {
            continue;
        }
        let is_trailing_single = complete_table && row_index + 1 == row_count && run == 1;
        if is_trailing_single {
            continue;
        }
        min_ticks = Some(min_ticks.map_or(duration, |min| min.min(duration)));
        max_ticks = max_ticks.max(duration);
    }
    let min_ticks = min_ticks?;
    let time_base = AVRational { num: 1, den };
    let min_us = stream_ts_to_us(i64::from(min_ticks), time_base);
    let max_us = stream_ts_to_us(i64::from(max_ticks), time_base);
    let quantum = tick_us(1, i64::from(media_scale));
    let tolerance = quantum.min(min_us / 4).saturating_add(2);
    Some(max_us.saturating_sub(min_us) > tolerance)
}
fn table_rows(bytes: &[u8], width: usize) -> Option<&[u8]> {
    let count = usize::try_from(u32_at(bytes, 4)?).ok()?;
    bytes.get(8..8usize.checked_add(width.checked_mul(count)?)?)
}

fn u32_at(bytes: &[u8], index: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(index..index.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn u64_at(bytes: &[u8], index: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        bytes.get(index..index.checked_add(8)?)?.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::{apply_edits, parse_moov, stts_points, stts_preview_vfr};

    fn table(version: u8, rows: &[[u32; 2]]) -> Vec<u8> {
        let mut bytes = vec![version, 0, 0, 0];
        bytes.extend_from_slice(&(rows.len() as u32).to_be_bytes());
        for row in rows {
            for field in row {
                bytes.extend_from_slice(&field.to_be_bytes());
            }
        }
        bytes
    }

    #[test]
    fn vfr_and_signed_composition_are_sorted_in_presentation_order() {
        let stts = table(0, &[[1, 100], [2, 200], [1, 100]]);
        let ctts = table(1, &[[1, 0], [1, 200], [1, (-150_i32) as u32], [1, 0]]);
        let stss = [0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 4];
        let index = stts_points(&stts, Some(&ctts), Some(&stss));
        assert_eq!(
            index,
            Some(vec![(0, true), (150, false), (300, false), (500, true)])
        );
    }

    #[test]
    fn version_zero_ctts_uses_signed_quicktime_offsets() {
        let stts = table(0, &[[2, 100]]);
        let ctts = table(0, &[[1, 50], [1, (-30_i32) as u32]]);
        let index = stts_points(&stts, Some(&ctts), None);
        assert_eq!(index, Some(vec![(50, true), (70, true)]));
    }

    #[test]
    fn empty_composition_table_is_treated_as_no_offsets() {
        let stts = table(0, &[[2, 100]]);
        let ctts = table(0, &[]);
        assert_eq!(
            stts_points(&stts, Some(&ctts), None),
            Some(vec![(0, true), (100, true)])
        );
    }

    #[test]
    fn missing_stss_marks_every_sample_as_sync() {
        let stts = table(0, &[[3, 100]]);
        assert_eq!(
            stts_points(&stts, None, None),
            Some(vec![(0, true), (100, true), (200, true)])
        );
    }

    #[test]
    fn reconstruction_rejects_mvex_fragmented_moov() {
        // moov{mvhd, mvex, trak{tkhd, mdia{hdlr, mdhd, minf{stbl{stts}}}}}
        let mut mvhd = vec![0u8; 20];
        mvhd[12..16].copy_from_slice(&100u32.to_be_bytes());
        let mvex = vec![0u8; 8];
        let mut tkhd = vec![0u8; 24];
        tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
        let mut hdlr = vec![0u8; 12];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut mdhd = vec![0u8; 20];
        mdhd[12..16].copy_from_slice(&1_000u32.to_be_bytes());
        let stts = table(0, &[[2, 100]]);
        let stbl = atom(*b"stbl", atom(*b"stts", stts));
        let minf = atom(*b"minf", stbl);
        let mdia = atom(
            *b"mdia",
            [atom(*b"hdlr", hdlr), atom(*b"mdhd", mdhd), minf].concat(),
        );
        let trak = atom(*b"trak", [atom(*b"tkhd", tkhd), mdia].concat());
        let with_mvex = [
            atom(*b"mvhd", mvhd.clone()),
            atom(*b"mvex", mvex),
            trak.clone(),
        ]
        .concat();
        assert!(parse_moov(&with_mvex, 1, 0).is_none());
        let without_mvex = [atom(*b"mvhd", mvhd), trak].concat();
        assert!(parse_moov(&without_mvex, 1, 0).is_some());
    }

    fn atom(kind: [u8; 4], body: impl AsRef<[u8]>) -> Vec<u8> {
        let body = body.as_ref();
        let size = 8 + body.len();
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&(size as u32).to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn largesize_boxes_are_parsed_through_stts_tables() {
        let mut mvhd = vec![0u8; 20];
        mvhd[12..16].copy_from_slice(&100u32.to_be_bytes());
        let mut tkhd = vec![0u8; 24];
        tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
        let mut hdlr = vec![0u8; 12];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut mdhd = vec![0u8; 20];
        mdhd[12..16].copy_from_slice(&1_000u32.to_be_bytes());
        let stts = table(0, &[[2, 100]]);
        let stbl = atom(*b"stbl", atom(*b"stts", stts));
        let minf = atom(*b"minf", stbl);
        let mdia = atom(
            *b"mdia",
            [atom(*b"hdlr", hdlr), atom(*b"mdhd", mdhd), minf].concat(),
        );
        let trak = atom(*b"trak", [atom(*b"tkhd", tkhd), mdia].concat());
        let moov_body = [atom_largesize(*b"mvhd", mvhd), trak].concat();
        assert_eq!(
            parse_moov(&moov_body, 1, 0),
            Some((vec![(0, true), (100_000, true)], 1_000))
        );
    }

    fn atom_largesize(kind: [u8; 4], body: impl AsRef<[u8]>) -> Vec<u8> {
        let body = body.as_ref();
        let size = 16 + body.len();
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(&(size as u64).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn stts_preview_checks_vfr_after_many_leading_samples() {
        let rows = table(0, &[[300, 1_500], [1, 4_500], [10, 1_500]]);
        let body = table_rows_payload(&rows);
        assert_eq!(stts_preview_vfr(body, 90_000, true), Some(true));
        let cfr = table(0, &[[300, 3_753], [300, 3_754]]);
        assert_eq!(
            stts_preview_vfr(table_rows_payload(&cfr), 90_000, true),
            Some(false)
        );
    }

    fn table_rows_payload(table: &[u8]) -> &[u8] {
        &table[8..]
    }

    #[test]
    fn edit_cutting_inside_first_sample_after_empty_edit_falls_back() {
        let samples = [(100, true), (200, false), (300, false)];
        // Empty edit 10 movie ticks, then media edit source=150 inside [100, 200).
        let edits = [
            0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 10, 255, 255, 255, 255, 0, 1, 0, 0, 0, 0, 0, 25, 0, 0,
            0, 150, 0, 1, 0, 0,
        ];
        assert_eq!(apply_edits(&samples, &edits, 100, 1_000, 0), None);
    }

    #[test]
    fn the_edit_list_rebases_authored_lead_and_cuts_priming() {
        let samples = [(0, true), (100, false), (180, false), (300, true)];
        let edits = [
            0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 15, 255, 255, 255, 255, 0, 1, 0, 0, 0, 0, 0, 25, 0, 0,
            0, 100, 0, 1, 0, 0,
        ];
        assert_eq!(
            apply_edits(&samples, &edits, 100, 1_000, 0),
            Some(vec![(150_000, false), (230_000, false), (350_000, true)])
        );
    }

    #[test]
    fn edit_duration_is_rescaled_before_selecting_samples() {
        let samples = [(0, true), (100, false), (180, false), (300, true)];
        // Movie scale 100 with one 20-tick media edit at media_time 90, media scale 1000:
        // rescale(20, 1000, 100) = 200 ticks -> selects 100,180; output starts at 10 + delta.
        let edits = [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 20, 0, 0, 0, 90, 0, 1, 0, 0];
        assert_eq!(
            apply_edits(&samples, &edits, 100, 1_000, 0),
            Some(vec![(10_000, false), (90_000, false)])
        );
    }

    #[test]
    fn non_final_zero_duration_edit_is_rejected() {
        let samples = [(0, true), (100, false)];
        // two media edits; first has zero duration
        let edits = [
            0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 10, 0, 0, 0, 0, 0,
            1, 0, 0,
        ];
        assert_eq!(apply_edits(&samples, &edits, 100, 1_000, 0), None);
    }
}
