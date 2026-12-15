//! `.peaks` waveform generation and cache helpers.
//!
//! [`compute_peaks`] decodes the selected audio stream through [`crate::audio`] (`rsmpeg`, never
//! an FFmpeg CLI) into `f32` PCM and folds it into min/max [`AudioPeak`] blocks of `step_ms`.
//! Cache files live next to the source (`<file>.peaks` for stream 0 and `<file>.sN.peaks` for
//! other streams; stream 0 is the historical default) and contain a JSON envelope with the
//! source file fingerprint (size, mtime, device/inode) plus the public [`AudioPeaks`] DTO.
//! Corrupt, stale or mismatched cache files are logged and recomputed without panicking.
//! Writes are atomic (temp file + fsync + rename, with temp cleanup on error).
//! [`spawn_peaks_generation`] runs generation on a background OS thread, catches panics and
//! reports the result through a bounded crossbeam channel.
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
use std::io::Write as _;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use kerframe_core::{Asset, AudioPeak, AudioPeaks, TimeUs};
use serde::{Deserialize, Serialize};

use crate::audio::decode_audio_frames;
use crate::contract::MediaError;
use crate::paths::{SourceFingerprint, ensure_online, fingerprint_file, resolve_asset_file_in};

static PEAKS_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Serialize, Deserialize)]
struct PeaksCacheEnvelope {
    #[serde(default)]
    fingerprint: Option<SourceFingerprint>,
    peaks: AudioPeaks,
}

/// Computes waveform peaks for `stream_index` (real `ffprobe` index) with `step_ms` resolution.
///
/// `step_ms` must be positive. The returned `duration_us` is derived from the decoded sample
/// count at the source sample rate. Silent audio produces zero-valued peaks; a missing stream
/// returns [`MediaError::AudioStreamNotFound`].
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
    compute_peaks_from_file(asset, &path, stream_index, step_ms)
}

fn compute_peaks_from_file(
    asset: &Asset,
    path: &Path,
    stream_index: u32,
    step_ms: u32,
) -> Result<AudioPeaks, MediaError> {
    let mut peaks: Vec<AudioPeak> = Vec::new();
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
        let channel_count = usize::from(frame.channels.max(1));
        for frame_values in frame.samples.chunks_exact(channel_count) {
            while total_frames >= next_block_end {
                if block_frames > 0 {
                    peaks.push(AudioPeak {
                        min: block_min,
                        max: block_max,
                    });
                    block_min = f32::INFINITY;
                    block_max = f32::NEG_INFINITY;
                    block_frames = 0;
                }
                block_index = block_index.saturating_add(1);
                next_block_end = block_boundary(block_index + 1, sample_rate, step_ms);
            }
            for &raw_sample in frame_values {
                let value = if raw_sample.is_finite() {
                    raw_sample
                } else {
                    0.0
                };
                if value < block_min {
                    block_min = value;
                }
                if value > block_max {
                    block_max = value;
                }
            }
            block_frames = block_frames.saturating_add(1);
            total_frames = total_frames.saturating_add(1);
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
    let duration_us = duration_from_samples(total_frames, sample_rate);
    Ok(AudioPeaks::new(
        asset.id.clone(),
        step_ms,
        duration_us,
        peaks,
    ))
}

/// Cache path for the default audio stream (stream index 0): `<resolved-file>.peaks`.
pub fn peaks_cache_path(asset: &Asset) -> Option<PathBuf> {
    peaks_cache_path_in(asset, None, 0)
}

/// Cache path for a specific audio stream index.
pub fn peaks_cache_path_for(asset: &Asset, stream_index: u32) -> Option<PathBuf> {
    peaks_cache_path_in(asset, None, stream_index)
}

/// Project-dir-aware cache path for a specific audio stream index.
pub fn peaks_cache_path_in(
    asset: &Asset,
    project_dir: Option<&Path>,
    stream_index: u32,
) -> Option<PathBuf> {
    let file = resolve_asset_file_in(asset, project_dir)?;
    Some(append_peaks_suffix(&file, stream_index))
}

/// Reads and parses a `.peaks` JSON cache file (new envelope or legacy raw `AudioPeaks`).
/// Corrupt files return [`MediaError::Json`].
pub fn load_peaks_cache(path: &Path) -> Result<AudioPeaks, MediaError> {
    load_peaks_cache_envelope(path).map(|(peaks, _)| peaks)
}

fn load_peaks_cache_envelope(
    path: &Path,
) -> Result<(AudioPeaks, Option<SourceFingerprint>), MediaError> {
    let text = std::fs::read_to_string(path)?;
    if let Ok(envelope) = serde_json::from_str::<PeaksCacheEnvelope>(&text) {
        return Ok((envelope.peaks, envelope.fingerprint));
    }
    let legacy = serde_json::from_str::<AudioPeaks>(&text).map_err(|err| {
        MediaError::Json(format!("corrupt peaks cache {}: {err}", path.display()))
    })?;
    Ok((legacy, None))
}

/// Atomically writes a `.peaks` JSON cache file (temp file in the same directory + fsync +
/// rename), deriving the source fingerprint from the sibling source path when available.
pub fn save_peaks_cache(path: &Path, peaks: &AudioPeaks) -> Result<(), MediaError> {
    let fingerprint =
        source_path_from_cache_path(path).and_then(|source| fingerprint_file(&source));
    save_peaks_cache_with_fingerprint(path, peaks, fingerprint.as_ref())
}

fn save_peaks_cache_with_fingerprint(
    path: &Path,
    peaks: &AudioPeaks,
    fingerprint: Option<&SourceFingerprint>,
) -> Result<(), MediaError> {
    let envelope = PeaksCacheEnvelope {
        fingerprint: fingerprint.cloned(),
        peaks: peaks.clone(),
    };
    let json = serde_json::to_string(&envelope)
        .map_err(|err| MediaError::Json(format!("failed to serialize peaks: {err}")))?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let sequence = PEAKS_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp_os = path.as_os_str().to_os_string();
    temp_os.push(format!(".tmp-{}-{sequence}", std::process::id()));
    let temp_path = PathBuf::from(temp_os);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp_path)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp_path, path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && let Ok(directory) = std::fs::File::open(parent)
        {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(MediaError::Io(err));
    }
    Ok(())
}

/// Returns cached peaks when a valid cache for `(asset_id, source fingerprint, step_ms)` exists,
/// otherwise computes them and best-effort writes the cache file.
///
/// Online status is checked before touching the cache, so a missing asset never returns stale
/// peaks. Caches are shared safely between different asset ids pointing at the same source.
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
    let fingerprint = fingerprint_file(&source_path);
    let cache_path = append_peaks_suffix(&source_path, stream_index);
    if cache_path.is_file() {
        match load_peaks_cache_envelope(&cache_path) {
            Ok((mut cached, cached_fingerprint)) if cached.step_ms == step_ms => {
                let fingerprint_matches = match (cached_fingerprint.as_ref(), fingerprint.as_ref())
                {
                    (Some(cached), Some(current)) => cached.same_content_identity(current),
                    _ => false,
                };
                if fingerprint_matches {
                    cached.asset_id = asset.id.clone();
                    return Ok(cached);
                }
                tracing::warn!(
                    path = %cache_path.display(),
                    "peaks cache source fingerprint is missing or stale; recomputing"
                );
            }
            Ok(_) => {
                tracing::warn!(
                    path = %cache_path.display(),
                    "peaks cache does not match step_ms; recomputing"
                );
            }
            Err(err) => {
                tracing::warn!(path = %cache_path.display(), error = %err, "corrupt peaks cache; recomputing");
            }
        }
    }
    let peaks = compute_peaks_from_file(asset, &source_path, stream_index, step_ms)?;
    if let Err(err) = save_peaks_cache_with_fingerprint(&cache_path, &peaks, fingerprint.as_ref()) {
        tracing::warn!(path = %cache_path.display(), error = %err, "failed to write peaks cache");
    }
    Ok(peaks)
}

/// Maximum concurrent background peaks worker threads.
const MAX_PEAKS_WORKERS: usize = 4;

type PeaksJob = Box<dyn FnOnce() + Send + 'static>;

struct PeaksPool {
    sender: crossbeam_channel::Sender<PeaksJob>,
    workers: usize,
}

impl PeaksPool {
    fn new(max_workers: usize) -> Self {
        let (sender, receiver) = crossbeam_channel::unbounded::<PeaksJob>();
        let mut workers = 0usize;
        for index in 0..max_workers.max(1) {
            let jobs = receiver.clone();
            match std::thread::Builder::new()
                .name(format!("kerframe-peaks-{index}"))
                .spawn(move || {
                    while let Ok(job) = jobs.recv() {
                        job();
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
        self.sender.send(job).map_err(|err| err.0)
    }
}

static PEAKS_POOL: OnceLock<PeaksPool> = OnceLock::new();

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
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let error_sender = sender.clone();
    let job: PeaksJob = Box::new(move || {
        let result = run_guarded_peaks_job(|| {
            load_or_compute_peaks_in(&asset, project_dir.as_deref(), stream_index, step_ms)
        });
        let _ = sender.send(result);
    });
    let pool = PEAKS_POOL.get_or_init(|| PeaksPool::new(MAX_PEAKS_WORKERS));
    if pool.submit(job).is_err() {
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

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_owned()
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

fn append_peaks_suffix(file: &Path, stream_index: u32) -> PathBuf {
    let mut os = file.as_os_str().to_os_string();
    if stream_index == 0 {
        os.push(".peaks");
    } else {
        os.push(format!(".s{stream_index}.peaks"));
    }
    PathBuf::from(os)
}

fn source_path_from_cache_path(cache_path: &Path) -> Option<PathBuf> {
    let file_name = cache_path.file_name()?.to_str()?;
    let base = file_name.strip_suffix(".peaks")?;
    let resolve = |name: &str| match cache_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    };
    let base_path = resolve(base);
    if base_path.is_file() {
        return Some(base_path);
    }
    if let Some((prefix, stream)) = base.rsplit_once(".s")
        && !prefix.is_empty()
        && !stream.is_empty()
        && stream.bytes().all(|byte| byte.is_ascii_digit())
    {
        let stripped = resolve(prefix);
        if stripped.is_file() || stripped.extension().is_some() {
            return Some(stripped);
        }
    }
    Some(base_path)
}

#[cfg(test)]
mod tests {
    use super::{
        PeaksPool, append_peaks_suffix, block_boundary, block_samples, duration_from_samples,
        run_guarded_peaks_job, source_path_from_cache_path,
    };
    use crate::contract::MediaError;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn computes_block_sizes_and_durations() {
        assert_eq!(block_samples(48_000, 10), 480);
        assert_eq!(block_samples(44_100, 10), 441);
        assert_eq!(block_samples(48_000, 0), 1);
        assert_eq!(duration_from_samples(48_000, 48_000), 1_000_000);
        assert_eq!(duration_from_samples(1, 0), 0);
    }

    #[test]
    fn appends_stream_specific_cache_suffixes() {
        let source = Path::new("/tmp/clip.wav");
        assert_eq!(
            append_peaks_suffix(source, 0),
            std::path::PathBuf::from("/tmp/clip.wav.peaks")
        );
        assert_eq!(
            append_peaks_suffix(source, 2),
            std::path::PathBuf::from("/tmp/clip.wav.s2.peaks")
        );
        assert_eq!(
            source_path_from_cache_path(Path::new("/tmp/clip.wav.peaks")),
            Some(std::path::PathBuf::from("/tmp/clip.wav"))
        );
        assert_eq!(
            source_path_from_cache_path(Path::new("/tmp/clip.wav.s12.peaks")),
            Some(std::path::PathBuf::from("/tmp/clip.wav"))
        );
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
    fn resolves_extensionless_source_paths_before_stream_suffix()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "kerframe-media-peaks-source-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let dotted = dir.join("clip.s2");
        std::fs::write(&dotted, b"x")?;
        assert_eq!(
            source_path_from_cache_path(&dir.join("clip.s2.peaks")),
            Some(dotted.clone())
        );
        let plain = dir.join("clip");
        std::fs::write(&plain, b"x")?;
        assert_eq!(
            source_path_from_cache_path(&dir.join("clip.s2.peaks")),
            Some(dotted)
        );
        // When clip.s2 does not exist, stripping .s2 resolves the extensionless plain source.
        std::fs::remove_file(dir.join("clip.s2"))?;
        assert_eq!(
            source_path_from_cache_path(&dir.join("clip.s2.peaks")),
            Some(plain)
        );
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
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
        Ok(())
    }
}
