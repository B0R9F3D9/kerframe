//! Fingerprinted, chunk-addressable planar audio cache. Reads use positional
//! I/O; the decoder and all writes stay on audio preparation workers.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use directories::ProjectDirs;
use kerframe_core::frames::{AudioChunk, AudioPeaks};
use kerframe_core::{
    APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER, Asset, TimeUs, us_to_sample,
};

use crate::audio::peaks::{
    compute_peaks_from_file_observed, load_or_compute_peaks_in_cache_dir,
    peaks_cache_path_in_cache_dir, peaks_path_hash, submit_audio_job, write_binary_peaks_file,
};
use crate::audio::{PcmFrame, decode_audio_chunk_in};
use crate::contract::MediaError;
use crate::paths::{SourceFingerprint, ensure_online, fingerprint_file, resolve_asset_file_in};

const MAGIC: [u8; 4] = *b"KFCF";
const VERSION: u16 = 1;
const HEADER_BYTES: usize = 64;
const CHUNK_US: TimeUs = 10_000_000;
const CHUNK_SECONDS: u32 = 10;
const LONG_AUDIO_US: TimeUs = 15 * 60 * 1_000_000;
const MAX_CHANNELS: u16 = 64;
const MAX_SAMPLE_RATE: u32 = 384_000;
const MAX_CHUNKS: u64 = 1_000_000;
const BITMAP_BYTES: u64 = MAX_CHUNKS.div_ceil(8);
const DATA_BASE: u64 = HEADER_BYTES as u64 + BITMAP_BYTES;
const MAX_READ_BYTES: u64 = 512 * 1024 * 1024;
static PATH_LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn with_path_lock<T>(
    path: &Path,
    job: impl FnOnce() -> Result<T, MediaError>,
) -> Result<T, MediaError> {
    let lock = {
        let map = PATH_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
        let mut map = map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = map.get(path).and_then(Weak::upgrade) {
            existing
        } else {
            let lock = Arc::new(Mutex::new(()));
            map.insert(path.to_path_buf(), Arc::downgrade(&lock));
            lock
        }
    };
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    job()
}

/// On-disk sample representation. PCM 24-bit or wider is retained as f32.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConformEncoding {
    I16,
    F32,
}

impl ConformEncoding {
    fn size(self) -> u64 {
        match self {
            Self::I16 => 2,
            Self::F32 => 4,
        }
    }

    fn from_codec(codec: &str) -> Self {
        if [
            "pcm_f32", "pcm_f64", "pcm_s24", "pcm_u24", "pcm_s32", "pcm_u32", "pcm_s64",
        ]
        .iter()
        .any(|prefix| codec.starts_with(prefix))
        {
            Self::F32
        } else {
            Self::I16
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Header {
    encoding: ConformEncoding,
    header_size: u16,
    chunk_frames: u32,
    rate: u32,
    channels: u16,
    frames: u64,
    stream: u32,
    fingerprint: [u8; 32],
}

impl Header {
    fn chunk_frames(self) -> u64 {
        u64::from(self.chunk_frames)
    }

    fn chunks(self) -> u64 {
        if self.chunk_frames == 0 {
            0
        } else {
            self.frames.div_ceil(self.chunk_frames())
        }
    }

    fn layout(self) -> Result<u64, MediaError> {
        if self.header_size != HEADER_BYTES as u16
            || self.rate == 0
            || self.rate > MAX_SAMPLE_RATE
            || self.chunk_frames == 0
            || self.chunk_frames != self.rate.saturating_mul(CHUNK_SECONDS)
            || self.channels == 0
            || self.channels > MAX_CHANNELS
        {
            return Err(invalid("invalid Conform Cache geometry"));
        }
        let chunks = self.chunks();
        if chunks > MAX_CHUNKS {
            return Err(invalid("invalid Conform Cache geometry"));
        }
        let data = chunks
            .checked_mul(self.chunk_frames())
            .and_then(|v| v.checked_mul(u64::from(self.channels)))
            .and_then(|v| v.checked_mul(self.encoding.size()))
            .ok_or_else(|| invalid("Conform Cache span overflow"))?;
        DATA_BASE
            .checked_add(data)
            .ok_or_else(|| invalid("Conform Cache span overflow"))
    }

    fn encode(self) -> [u8; HEADER_BYTES] {
        let mut bytes = [0; HEADER_BYTES];
        bytes[0..4].copy_from_slice(&MAGIC);
        bytes[4..6].copy_from_slice(&VERSION.to_le_bytes());
        bytes[6] = self.encoding.size() as u8;
        bytes[8..10].copy_from_slice(&self.channels.to_le_bytes());
        bytes[10..12].copy_from_slice(&self.header_size.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.rate.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.frames.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.stream.to_le_bytes());
        bytes[28..32].copy_from_slice(&self.chunk_frames.to_le_bytes());
        bytes[32..64].copy_from_slice(&self.fingerprint);
        bytes
    }

    fn decode(bytes: &[u8; HEADER_BYTES]) -> Result<Self, MediaError> {
        if bytes[..4] != MAGIC || bytes[4..6] != VERSION.to_le_bytes() {
            return Err(invalid("unknown Conform Cache format"));
        }
        let encoding = match bytes[6] {
            2 => ConformEncoding::I16,
            4 => ConformEncoding::F32,
            _ => return Err(invalid("invalid Conform Cache sample encoding")),
        };
        let mut fingerprint = [0; 32];
        fingerprint.copy_from_slice(&bytes[32..64]);
        let header = Self {
            encoding,
            header_size: u16::from_le_bytes([bytes[10], bytes[11]]),
            chunk_frames: u32::from_le_bytes(
                bytes[28..32]
                    .try_into()
                    .map_err(|_| invalid("invalid chunk size"))?,
            ),
            fingerprint,
            channels: u16::from_le_bytes([bytes[8], bytes[9]]),
            rate: u32::from_le_bytes(
                bytes[12..16]
                    .try_into()
                    .map_err(|_| invalid("invalid rate"))?,
            ),
            frames: u64::from_le_bytes(
                bytes[16..24]
                    .try_into()
                    .map_err(|_| invalid("invalid frame count"))?,
            ),
            stream: u32::from_le_bytes(
                bytes[24..28]
                    .try_into()
                    .map_err(|_| invalid("invalid stream"))?,
            ),
        };
        header.layout()?;
        Ok(header)
    }

    /// Planar data is stored as full per-chunk planes:
    /// `[Chunk0: Ch0 | Ch1][Chunk1: Ch0 | Ch1]...` so each 10 s chunk
    /// reads both channels from adjacent offsets.
    fn plane_offset(self, channel: u16, frame: u64) -> Result<u64, MediaError> {
        if channel >= self.channels || frame > self.frames {
            return Err(invalid("Conform Cache offset outside plane"));
        }
        if frame == self.frames {
            return self.layout();
        }
        let chunk_frames = self.chunk_frames();
        let chunk_index = frame / chunk_frames;
        let in_chunk = frame % chunk_frames;
        let chunk_stride = chunk_frames
            .checked_mul(u64::from(self.channels))
            .and_then(|v| v.checked_mul(self.encoding.size()))
            .ok_or_else(|| invalid("Conform Cache chunk stride overflow"))?;
        let plane_stride = chunk_frames
            .checked_mul(self.encoding.size())
            .ok_or_else(|| invalid("Conform Cache plane stride overflow"))?;
        DATA_BASE
            .checked_add(
                chunk_index
                    .checked_mul(chunk_stride)
                    .ok_or_else(|| invalid("Conform Cache chunk offset overflow"))?,
            )
            .and_then(|v| v.checked_add(u64::from(channel).checked_mul(plane_stride)?))
            .and_then(|v| v.checked_add(in_chunk.checked_mul(self.encoding.size())?))
            .ok_or_else(|| invalid("Conform Cache sample position overflow"))
    }

    fn frame_range(self, start: TimeUs, duration: TimeUs) -> (u64, u64) {
        let start = start.max(0);
        let end = start.saturating_add(duration.max(0));
        let to_frame = |time| (us_to_sample(time, self.rate).max(0) as u64).min(self.frames);
        (to_frame(start), to_frame(end))
    }
}

/// One open, validated conform file. A missing bitmap range is a cache miss
/// rather than authored silence; a cached gap contains explicit zero samples.
pub struct ConformedAudio {
    file: File,
    header: Header,
}

impl ConformedAudio {
    #[must_use]
    pub fn encoding(&self) -> ConformEncoding {
        self.header.encoding
    }

    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.header.rate
    }

    #[must_use]
    pub fn channels(&self) -> u16 {
        self.header.channels
    }

    #[must_use]
    pub fn total_frames(&self) -> u64 {
        self.header.frames
    }

    fn is_complete(&self) -> Result<bool, MediaError> {
        for index in 0..self.header.chunks() {
            if !chunk_ready(&self.file, index)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Returns only published chunks, with absolute sample boundaries.
    pub fn read_range(
        &self,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<Option<AudioChunk>, MediaError> {
        let (start, end) = self.header.frame_range(start_us, duration_us);
        let stride =
            usize::try_from(end - start).map_err(|_| invalid("Conform Cache read too large"))?;
        if end > start {
            for index in start / self.header.chunk_frames()..=(end - 1) / self.header.chunk_frames()
            {
                if !chunk_ready(&self.file, index)? {
                    return Ok(None);
                }
            }
        }
        let bytes = (end - start)
            .checked_mul(self.header.encoding.size())
            .ok_or_else(|| invalid("Conform Cache read overflows"))?;
        if bytes.saturating_mul(u64::from(self.header.channels)) > MAX_READ_BYTES {
            return Err(invalid("Conform Cache read exceeds limit"));
        }
        let count = stride
            .checked_mul(usize::from(self.header.channels))
            .ok_or_else(|| invalid("Conform Cache read overflows"))?;
        let mut packed = Vec::new();
        packed
            .try_reserve_exact(count)
            .map_err(|err| invalid(&format!("cannot reserve PCM: {err}")))?;
        packed.resize(count, 0.0f32);
        if stride > 0 {
            let mut scratch = Vec::new();
            let size = self.header.encoding.size();
            let chunk_frames = self.header.chunk_frames();
            for channel in 0..self.header.channels {
                let base = usize::from(channel)
                    .checked_mul(stride)
                    .ok_or_else(|| invalid("Conform Cache plane slice overflow"))?;
                for index in start / chunk_frames..=(end - 1) / chunk_frames {
                    let chunk_start = index * chunk_frames;
                    let segment_start = start.max(chunk_start);
                    let segment_end = end.min(chunk_start + chunk_frames);
                    if segment_end <= segment_start {
                        continue;
                    }
                    let frames = usize::try_from(segment_end - segment_start)
                        .map_err(|_| invalid("Conform Cache segment too large"))?;
                    let byte_len = frames
                        .checked_mul(usize::try_from(size).unwrap_or(usize::MAX))
                        .ok_or_else(|| invalid("Conform Cache segment overflows"))?;
                    scratch.clear();
                    scratch
                        .try_reserve_exact(byte_len)
                        .map_err(|err| invalid(&format!("cannot reserve PCM: {err}")))?;
                    scratch.resize(byte_len, 0);
                    read_at(
                        &self.file,
                        &mut scratch,
                        self.header.plane_offset(channel, segment_start)?,
                    )?;
                    let dst_start = base
                        + usize::try_from(segment_start - start)
                            .map_err(|_| invalid("Conform Cache sample offset overflow"))?;
                    decode_plane(
                        self.header.encoding,
                        &scratch,
                        &mut packed[dst_start..dst_start + frames],
                    );
                }
            }
        }
        Ok(Some(AudioChunk {
            sample_rate: self.header.rate,
            channels: self.header.channels,
            start_us: start_us.max(0),
            channel_stride: stride,
            samples: packed.into(),
        }))
    }
}

fn decode_plane(encoding: ConformEncoding, bytes: &[u8], dst: &mut [f32]) {
    match encoding {
        ConformEncoding::I16 => {
            const SCALE: f32 = 1.0 / 32_767.0;
            for (out, pair) in dst.iter_mut().zip(bytes.as_chunks::<2>().0) {
                *out = f32::from(i16::from_le_bytes([pair[0], pair[1]])) * SCALE;
            }
        }
        ConformEncoding::F32 => {
            for (out, quad) in dst.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *out = finite(f32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]]));
            }
        }
    }
}

/// Files live under `cache_root/conform`; path identity and the source stat
/// fingerprint invalidate the cache after relinks or replacements.
#[derive(Clone, Debug)]
pub struct AudioConformCache {
    root: PathBuf,
}

impl AudioConformCache {
    pub fn new(cache_root: impl Into<PathBuf>) -> Self {
        Self {
            root: cache_root.into(),
        }
    }

    #[must_use]
    pub fn user() -> Option<Self> {
        ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_APPLICATION)
            .map(|dirs| Self::new(dirs.cache_dir().to_path_buf()))
    }

    #[must_use]
    pub fn cache_path(&self, source: &Path, stream: u32) -> PathBuf {
        let hash = u64::from_be_bytes(peaks_path_hash(source));
        self.root
            .join("conform")
            .join(format!("{hash:016x}-s{stream}.conform"))
    }

    pub fn cached_rms(
        &self,
        asset: &Asset,
        project_dir: Option<&Path>,
        stream: u32,
    ) -> Result<Option<super::rms::RmsEnvelope>, MediaError> {
        let path = source_path(asset, project_dir)?;
        let Some(info) = asset
            .metadata
            .audio_streams
            .iter()
            .find(|s| s.stream_index == stream)
        else {
            return Ok(None);
        };
        let fingerprint =
            fingerprint_file(&path).ok_or_else(|| invalid("cannot fingerprint audio source"))?;
        let target = peaks_cache_path_in_cache_dir(&self.root.join("peaks"), &path, stream)
            .with_extension("rms");
        let source = super::rms::Source {
            path_hash: peaks_path_hash(&path),
            path: &path,
            fingerprint: &fingerprint,
            stream,
            rate: info.sample_rate,
            channels: info.channels,
        };

        Ok(source.load(&target))
    }

    pub fn cached_peaks(
        &self,
        asset: &Asset,
        project_dir: Option<&Path>,
        stream: u32,
        step_ms: u32,
        select: impl FnOnce(TimeUs) -> (u16, std::ops::Range<TimeUs>),
    ) -> Result<Option<AudioPeaks>, MediaError> {
        let source = source_path(asset, project_dir)?;
        let path = peaks_cache_path_in_cache_dir(&self.root.join("peaks"), &source, stream);

        Ok(super::peaks::cached_waveform(
            &path, &source, &asset.id, step_ms, select,
        ))
    }

    /// No decoder is opened for a cache hit.
    pub fn open(
        &self,
        asset: &Asset,
        project_dir: Option<&Path>,
        stream: u32,
    ) -> Result<Option<ConformedAudio>, MediaError> {
        let source = source_path(asset, project_dir)?;
        let key = fingerprint_key(&source)?;
        let path = self.cache_path(&source, stream);
        open_file(&path, key, stream)
    }

    /// Populate only the 10-second chunks intersecting a requested range.
    /// A sparse cache is created atomically, then a chunk is made visible only
    /// after all its planes have been written and synced.
    pub fn ensure_range(
        &self,
        asset: &Asset,
        project_dir: Option<&Path>,
        stream: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<ConformedAudio, MediaError> {
        let source = source_path(asset, project_dir)?;
        if asset.metadata.duration_us <= 0 {
            return Err(invalid("audio duration is unavailable for Conform Cache"));
        }
        let key = fingerprint_key(&source)?;
        let path = self.cache_path(&source, stream);
        with_path_lock(&path, || {
            let first = start_us.max(0) / CHUNK_US;
            let mut decoded = None;
            let mut cache = match open_file(&path, key, stream)? {
                Some(file) => file,
                None => {
                    let _ = std::fs::remove_file(&path);
                    let frame = decode_audio_chunk_in(
                        asset,
                        project_dir,
                        stream,
                        first * CHUNK_US,
                        CHUNK_US,
                    )?;
                    let frames = u64::try_from(
                        us_to_sample(asset.metadata.duration_us, frame.sample_rate).max(0),
                    )
                    .map_err(|_| invalid("Conform Cache frame count overflow"))?;
                    if frames == 0 {
                        return Err(invalid("audio duration is shorter than one sample"));
                    }
                    let header = make_header(
                        asset,
                        stream,
                        key,
                        frame.sample_rate,
                        frame.channels,
                        frames,
                    )?;
                    let (guard, file) = temporary_file(&path, header, true)?;
                    commit_file(&guard, file, &path, &source, key, stream)?;
                    decoded = Some(frame);
                    open_file(&path, key, stream)?
                        .ok_or_else(|| invalid("Conform Cache changed before reopening"))?
                }
            };
            let header = cache.header;
            let (start, end) = header.frame_range(start_us, duration_us);
            if end == start {
                return Ok(cache);
            }
            let chunk_frames = header.chunk_frames();
            let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
            let mut scratch = Vec::new();
            for index in start / chunk_frames..=(end - 1) / chunk_frames {
                if chunk_ready(&file, index)? {
                    continue;
                }
                let at = TimeUs::try_from(index)
                    .map_err(|_| invalid("Conform Cache chunk time overflow"))?
                    .checked_mul(CHUNK_US)
                    .ok_or_else(|| invalid("Conform Cache chunk time overflow"))?;
                let frame = if index == first as u64 && decoded.is_some() {
                    decoded
                        .take()
                        .ok_or_else(|| invalid("missing initialized Conform Cache chunk"))?
                } else {
                    decode_audio_chunk_in(asset, project_dir, stream, at, CHUNK_US)?
                };
                if frame.sample_rate != header.rate || frame.channels != header.channels {
                    return Err(invalid("decoded format changed during lazy audio conform"));
                }
                let begin = index * chunk_frames;
                let count = (header.frames - begin).min(chunk_frames) as usize;
                for channel in 0..header.channels {
                    let samples = frame
                        .channel(usize::from(channel))
                        .ok_or_else(|| invalid("missing Conform Cache source plane"))?;
                    let valid = samples.len().min(count);
                    write_plane(
                        &mut file,
                        header,
                        channel,
                        begin,
                        &samples[..valid],
                        count - valid,
                        &mut scratch,
                    )?;
                }
                ensure_fingerprint(&source, key)?;
                file.sync_data()?;
                publish_chunk(&mut file, index)?;
            }
            cache.file = file;
            Ok(cache)
        })
    }
}

#[derive(Debug)]
pub struct AudioPreparation {
    pub peaks: AudioPeaks,
    /// Long files are populated on demand, so preparation has no Conform path.
    pub conform_path: Option<PathBuf>,
}

/// Short files feed peaks and Conform from the same native decoder traversal;
/// long files prepare peaks and reserve Conform work for requested ranges.
pub fn prepare_audio(
    cache: &AudioConformCache,
    asset: &Asset,
    project_dir: Option<&Path>,
    stream: u32,
    peak_step_ms: u32,
) -> Result<AudioPreparation, MediaError> {
    let source = source_path(asset, project_dir)?;
    let peak_dir = cache.root.join("peaks");
    let conform_path = cache.cache_path(&source, stream);
    let long = asset.metadata.duration_us >= LONG_AUDIO_US;
    let complete = !long
        && match cache.open(asset, project_dir, stream)? {
            Some(file) => file.is_complete()?,
            None => false,
        };
    if (long || complete) && cache.cached_rms(asset, project_dir, stream)?.is_some() {
        let peaks = load_or_compute_peaks_in_cache_dir(
            asset,
            project_dir,
            &peak_dir,
            stream,
            peak_step_ms,
        )?;
        let conform_path = complete.then_some(conform_path);
        return Ok(AudioPreparation {
            peaks,
            conform_path,
        });
    }
    let identity =
        fingerprint_file(&source).ok_or_else(|| invalid("cannot fingerprint audio source"))?;
    let key = hash_fingerprint(&identity);
    let mut pending = None;
    let peaks = compute_peaks_from_file_observed(asset, &source, stream, peak_step_ms, |frame| {
        // The playback mixer handles >2 channel sources through the native
        // decoder fold-down; a multichannel Conform file would never be read.
        if long || complete || frame.channels == 0 || frame.channels > 2 {
            return Ok(());
        }
        if pending.is_none() {
            let header = make_header(asset, stream, key, frame.sample_rate, frame.channels, 0)?;
            let (guard, file) = temporary_file(&conform_path, header, false)?;
            pending = Some(ShortWrite {
                file,
                guard,
                header,
                scratch: Vec::new(),
            });
        }
        if let Some(write) = pending.as_mut() {
            write.append(frame)?;
        }
        Ok(())
    })?;
    let mut saved = complete.then(|| conform_path.clone());
    if let Some(pending) = pending {
        let target = conform_path.as_path();
        let source_ref = source.as_path();
        with_path_lock(target, move || {
            let existing = open_file(target, key, stream)?;
            let complete = match &existing {
                Some(file) => file.is_complete()?,
                None => false,
            };
            if complete {
                let ShortWrite { file, guard, .. } = pending;
                drop(file);
                drop(guard);
                return Ok(());
            }
            if existing.is_none() {
                let _ = std::fs::remove_file(target);
            }
            drop(existing);
            pending.finish(target, source_ref, key, stream)
        })?;
        saved = Some(conform_path);
    }
    ensure_fingerprint(&source, key)?;
    let peak_path = peaks_cache_path_in_cache_dir(&peak_dir, &source, stream);
    peaks.save_rms(&peak_path, &source, &identity, stream)?;
    write_binary_peaks_file(
        &peak_path,
        &peaks.peaks,
        peaks_path_hash(&source),
        Some(&identity),
        peaks.channels,
        peaks.sample_rate,
        peaks.total_samples,
    )?;
    Ok(AudioPreparation {
        peaks: peaks.peaks,
        conform_path: saved,
    })
}

/// Dispatches preparation on the bounded background audio worker pool.
pub fn spawn_audio_prepare(
    cache: AudioConformCache,
    asset: Asset,
    project_dir: Option<PathBuf>,
    stream: u32,
    peak_step_ms: u32,
) -> crossbeam_channel::Receiver<Result<AudioPreparation, MediaError>> {
    let (send, receive) = crossbeam_channel::bounded(1);
    let rejected = send.clone();
    if submit_audio_job(Box::new(move || {
        let result = match std::panic::catch_unwind(AssertUnwindSafe(|| {
            prepare_audio(&cache, &asset, project_dir.as_deref(), stream, peak_step_ms)
        })) {
            Ok(result) => result,
            Err(payload) => Err(MediaError::Other(format!(
                "audio preparation worker panicked: {}",
                crate::util::panic_message(payload.as_ref())
            ))),
        };
        let _ = send.send(result);
    }))
    .is_err()
    {
        let _ = rejected.send(Err(MediaError::Other(
            "audio preparation worker unavailable".to_owned(),
        )));
    }
    receive
}

struct ShortWrite {
    file: File,
    guard: PendingFile,
    header: Header,
    scratch: Vec<u8>,
}

impl ShortWrite {
    fn append(&mut self, frame: &PcmFrame) -> Result<(), MediaError> {
        if frame.sample_rate != self.header.rate || frame.channels != self.header.channels {
            return Err(invalid("decoded format changed during audio preparation"));
        }
        let start = i128::from(frame.start_sample);
        let end = start + frame.frame_count() as i128;
        let first = start.max(0);
        let next = end.max(0);
        if next <= first {
            return Ok(());
        }
        let first_u =
            u64::try_from(first).map_err(|_| invalid("audio frame offset outside plane"))?;
        let next_u = u64::try_from(next).map_err(|_| invalid("audio frame count outside plane"))?;
        self.header.frames = self.header.frames.max(next_u);
        self.header.layout()?;
        let offset = usize::try_from(first - start)
            .map_err(|_| invalid("audio frame offset outside plane"))?;
        let count = usize::try_from(next - first)
            .map_err(|_| invalid("audio frame count outside plane"))?;
        for (channel, plane) in frame.planes().enumerate() {
            let channel = u16::try_from(channel)
                .map_err(|_| invalid("audio channel index outside Conform Cache"))?;
            if channel >= self.header.channels {
                return Err(invalid("audio channel index outside Conform Cache"));
            }
            let slice = plane
                .get(offset..offset + count)
                .ok_or_else(|| invalid("audio frame slice outside plane"))?;
            write_plane(
                &mut self.file,
                self.header,
                channel,
                first_u,
                slice,
                0,
                &mut self.scratch,
            )?;
        }
        Ok(())
    }

    fn finish(
        mut self,
        path: &Path,
        source: &Path,
        key: [u8; 32],
        stream: u32,
    ) -> Result<(), MediaError> {
        self.header.layout()?;
        let chunks = self.header.chunks();
        let mut bitmap = Vec::new();
        bitmap
            .try_reserve_exact(usize::try_from(BITMAP_BYTES).unwrap_or(usize::MAX))
            .map_err(|err| invalid(&format!("cannot reserve Conform bitmap: {err}")))?;
        bitmap.resize(usize::try_from(BITMAP_BYTES).unwrap_or(usize::MAX), 0);
        for index in 0..chunks {
            let index = usize::try_from(index).map_err(|_| invalid("bitmap index overflow"))?;
            bitmap[index / 8] |= 1 << (index % 8);
        }
        self.file.seek(SeekFrom::Start(HEADER_BYTES as u64))?;
        self.file.write_all(&bitmap)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&self.header.encode())?;
        self.file.set_len(self.header.layout()?)?;
        commit_file(&self.guard, self.file, path, source, key, stream)
    }
}

fn make_header(
    asset: &Asset,
    stream: u32,
    fingerprint: [u8; 32],
    rate: u32,
    channels: u16,
    frames: u64,
) -> Result<Header, MediaError> {
    let codec = asset
        .metadata
        .audio_streams
        .iter()
        .find(|desc| desc.stream_index == stream)
        .map_or("", |desc| desc.codec.as_str());
    let header = Header {
        encoding: ConformEncoding::from_codec(codec),
        header_size: HEADER_BYTES as u16,
        chunk_frames: rate
            .checked_mul(CHUNK_SECONDS)
            .ok_or_else(|| invalid("Conform Cache chunk size overflow"))?,
        channels,
        rate,
        stream,
        fingerprint,
        frames,
    };
    header.layout()?;
    Ok(header)
}

fn source_path(asset: &Asset, project_dir: Option<&Path>) -> Result<PathBuf, MediaError> {
    ensure_online(asset)?;
    resolve_asset_file_in(asset, project_dir)
        .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))
}

fn fingerprint_key(source: &Path) -> Result<[u8; 32], MediaError> {
    fingerprint_file(source)
        .as_ref()
        .map(hash_fingerprint)
        .ok_or_else(|| invalid("cannot fingerprint audio source"))
}

fn hash_fingerprint(identity: &SourceFingerprint) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&identity.size.to_le_bytes());
    h.update(&identity.mtime_ns.to_le_bytes());
    h.update(&identity.dev.to_le_bytes());
    h.update(&identity.ino.to_le_bytes());
    *h.finalize().as_bytes()
}

fn ensure_fingerprint(source: &Path, expected: [u8; 32]) -> Result<(), MediaError> {
    if fingerprint_key(source)? == expected {
        Ok(())
    } else {
        Err(invalid("audio source changed during Conform Cache write"))
    }
}

fn open_file(
    path: &Path,
    fingerprint: [u8; 32],
    stream: u32,
) -> Result<Option<ConformedAudio>, MediaError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = [0; HEADER_BYTES];
    if let Err(error) = read_at(&file, &mut bytes, 0) {
        return if error.kind() == io::ErrorKind::UnexpectedEof {
            Ok(None)
        } else {
            Err(error.into())
        };
    }
    let Ok(header) = Header::decode(&bytes) else {
        return Ok(None);
    };
    if header.fingerprint != fingerprint
        || header.stream != stream
        || file.metadata()?.len() != header.layout()?
    {
        return Ok(None);
    }
    Ok(Some(ConformedAudio { file, header }))
}

struct PendingFile(PathBuf);
impl Drop for PendingFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn temporary_file(
    path: &Path,
    header: Header,
    preallocate: bool,
) -> Result<(PendingFile, File), MediaError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let suffix = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".tmp-{}-{suffix}", std::process::id()));
    let name = PathBuf::from(name);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&name)?;
    let guard = PendingFile(name);
    if let Err(error) = mark_sparse(&file) {
        tracing::debug!(%error, "cannot mark Conform Cache file sparse");
    }
    if preallocate {
        file.set_len(header.layout()?)?;
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header.encode())?;
    Ok((guard, file))
}

fn commit_file(
    guard: &PendingFile,
    file: File,
    path: &Path,
    source: &Path,
    key: [u8; 32],
    stream: u32,
) -> Result<(), MediaError> {
    file.sync_all()?;
    ensure_fingerprint(source, key)?;
    drop(file);
    match std::fs::rename(&guard.0, path) {
        Ok(()) => {
            sync_parent(path);
            Ok(())
        }
        Err(error) => {
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
            ) && open_file(path, key, stream)?.is_some()
            {
                // Windows cannot replace a cache file that another reader
                // still has open. The existing file already matches this
                // source fingerprint and stream, so keep it.
                return Ok(());
            }
            Err(error.into())
        }
    }
}

#[cfg(unix)]
fn sync_parent(path: &Path) {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if let Ok(directory) = File::open(parent) {
        let _ = directory.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) {}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "FSCTL_SET_SPARSE marks Conform Cache temp files sparse before sizing their chunk layout"
)]
fn mark_sparse(file: &File) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: *mut c_void,
            code: u32,
            in_buffer: *mut c_void,
            in_size: u32,
            out_buffer: *mut c_void,
            out_size: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    let mut returned = 0u32;
    // SAFETY: `file` owns a valid handle for the duration of the call; all other
    // pointers are null or the stack output word, and DeviceIoControl retains none.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle().cast(),
            FSCTL_SET_SPARSE,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn mark_sparse(_file: &File) -> io::Result<()> {
    Ok(())
}

fn write_plane(
    file: &mut File,
    header: Header,
    channel: u16,
    at: u64,
    samples: &[f32],
    zeros: usize,
    scratch: &mut Vec<u8>,
) -> Result<(), MediaError> {
    if channel >= header.channels {
        return Err(invalid("Conform Cache channel outside plane"));
    }
    let count = samples
        .len()
        .checked_add(zeros)
        .ok_or_else(|| invalid("Conform Cache chunk size overflow"))?;
    if count == 0 {
        return Ok(());
    }
    let end = at
        .checked_add(u64::try_from(count).map_err(|_| invalid("Conform Cache count overflow"))?)
        .ok_or_else(|| invalid("Conform Cache chunk range overflow"))?;
    if end > header.frames {
        return Err(invalid("Conform Cache write outside sample plane"));
    }
    let size = usize::try_from(header.encoding.size())
        .map_err(|_| invalid("Conform Cache sample size overflow"))?;
    let chunk_frames = header.chunk_frames();
    let mut written = 0usize;
    while written < count {
        let position = at
            .checked_add(
                u64::try_from(written).map_err(|_| invalid("Conform Cache range overflow"))?,
            )
            .ok_or_else(|| invalid("Conform Cache chunk range overflow"))?;
        let chunk_start = (position / chunk_frames) * chunk_frames;
        let room = usize::try_from((chunk_start + chunk_frames) - position)
            .map_err(|_| invalid("Conform Cache chunk span overflow"))?;
        let segment = room.min(count - written);
        let source_count = samples.len().saturating_sub(written).min(segment);
        let zero_count = segment - source_count;
        let needed = segment
            .checked_mul(size)
            .ok_or_else(|| invalid("Conform Cache chunk size overflow"))?;
        scratch.clear();
        scratch
            .try_reserve_exact(needed)
            .map_err(|err| invalid(&format!("cannot reserve Conform Cache buffer: {err}")))?;
        if source_count > 0 {
            let source = &samples[written..written + source_count];
            match header.encoding {
                ConformEncoding::I16 => {
                    for &sample in source {
                        scratch.extend_from_slice(
                            &((finite(sample).clamp(-1.0, 1.0) * 32_767.0).round() as i16)
                                .to_le_bytes(),
                        );
                    }
                }
                ConformEncoding::F32 => {
                    for &sample in source {
                        scratch.extend_from_slice(&finite(sample).to_le_bytes());
                    }
                }
            }
        }
        if zero_count > 0 {
            scratch.resize(scratch.len() + zero_count * size, 0);
        }
        file.seek(SeekFrom::Start(header.plane_offset(channel, position)?))?;
        file.write_all(scratch)?;
        written += segment;
    }
    Ok(())
}

fn chunk_ready(file: &File, index: u64) -> Result<bool, MediaError> {
    let mut byte = [0u8];
    read_at(file, &mut byte, HEADER_BYTES as u64 + index / 8)?;
    Ok(byte[0] & (1 << (index % 8)) != 0)
}

fn publish_chunk(file: &mut File, index: u64) -> Result<(), MediaError> {
    let pos = HEADER_BYTES as u64 + index / 8;
    let mut byte = [0u8];
    read_at(file, &mut byte, pos)?;
    byte[0] |= 1 << (index % 8);
    file.seek(SeekFrom::Start(pos))?;
    file.write_all(&byte)?;
    file.sync_data()?;
    Ok(())
}

#[cfg(unix)]
fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(bytes, offset)
}

#[cfg(windows)]
fn read_at(file: &File, mut bytes: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !bytes.is_empty() {
        let n = file.seek_read(bytes, offset)?;
        if n == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        bytes = &mut bytes[n..];
        offset += n as u64;
    }
    Ok(())
}

fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}
fn invalid(message: &str) -> MediaError {
    MediaError::InvalidData(message.to_owned())
}
