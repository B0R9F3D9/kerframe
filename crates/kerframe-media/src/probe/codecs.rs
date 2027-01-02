//! App-side codec smoke-probe cache. All driver calls occur in self-spawned
//! short-lived workers, not in this background coordinator.

use crate::probe::encoders::encoder_candidate_ids;
use crate::probe::encoders::encoder_capabilities;
use crate::video::hwaccel::install_decoder_rejections;
use crate::video::hwaccel::probe_hardware_decoder;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kerframe_core::export::EncoderInfo;
use serde::{Deserialize, Serialize};

use crate::probe::encoders::{
    ffmpeg_runtime_info, install_encoder_snapshot, probe_encoders_cancellable,
};
use crate::util::{isolated_reply_cancellable, summarize_stderr};

const CACHE_SCHEMA: u32 = 5;
const CACHE_LIMIT_BYTES: u64 = 512 * 1024;
const DECODER_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_DECODER_PROBE_WORKERS: usize = 4;
static PROBE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_probe_slot(cancel: &AtomicBool) -> Option<std::sync::MutexGuard<'static, ()>> {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match PROBE_LOCK.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                return Some(poisoned.into_inner());
            }
            Err(std::sync::TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

const DECODERS: &[&str] = &[
    "videotoolbox",
    "d3d12va",
    "d3d11va",
    "vulkan",
    "cuda",
    "vaapi",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecoderProbeInfo {
    pub id: String,
    pub available: bool,
    pub reason: Option<String>,
    pub measured_ms: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecProbeIdentity {
    pub kerframe_version: String,
    pub ffmpeg_version: String,
    pub gpu_adapter_id: String,
    pub gpu_driver_version: String,
}

impl CodecProbeIdentity {
    #[must_use]
    pub fn new(
        kerframe_version: impl Into<String>,
        adapter_id: impl Into<String>,
        driver_version: impl Into<String>,
    ) -> Self {
        let linked = ffmpeg_runtime_info();
        let version = kerframe_version.into();
        Self {
            kerframe_version: format!("{version}+{}", candidate_catalog_digest()),
            ffmpeg_version: format!(
                "{}/{}/{}/{}",
                linked.avcodec, linked.avformat, linked.avutil, linked.build_type
            ),
            gpu_adapter_id: adapter_id.into(),
            gpu_driver_version: driver_version.into(),
        }
    }
}

fn candidate_catalog_digest() -> String {
    let mut content = String::new();
    for id in encoder_candidate_ids() {
        content.push_str(id);
        content.push('\0');
    }
    content.push('\x1f');
    for id in DECODERS {
        content.push_str(id);
        content.push('\0');
    }
    let hash = blake3::hash(content.as_bytes()).to_hex();
    hash.as_str().chars().take(16).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodecProbeReport {
    pub encoders: Vec<EncoderInfo>,
    pub decoders: Vec<DecoderProbeInfo>,
    #[serde(skip)]
    pub from_cache: bool,
}

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    schema: u32,
    identity: CodecProbeIdentity,
    report: CodecProbeReport,
}

pub fn decoder_candidate_ids() -> impl Iterator<Item = &'static str> {
    DECODERS.iter().copied()
}

/// Worker-only entry point: probe one actual synthetic hardware decode.
#[must_use]
pub fn detect_decoder_candidate(id: &str) -> Option<DecoderProbeInfo> {
    let id = DECODERS
        .iter()
        .copied()
        .find(|known| known.eq_ignore_ascii_case(id.trim()))?;
    let started = Instant::now();
    let result = probe_hardware_decoder(id);
    Some(DecoderProbeInfo {
        id: id.to_owned(),
        available: result.is_ok(),
        reason: result
            .err()
            .map(|why| summarize_stderr(&why, "decoder unavailable")),
        measured_ms: started.elapsed().as_secs_f32() * 1000.0,
    })
}

/// Probes hardware decoders in parallel bounded child workers.
pub fn probe_decoders(executable: &Path) -> Vec<DecoderProbeInfo> {
    probe_decoders_with_timeout(executable, DECODER_TIMEOUT, None)
}

fn probe_decoders_with_timeout(
    executable: &Path,
    timeout: Duration,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<DecoderProbeInfo> {
    let (job_tx, jobs) = crossbeam_channel::bounded(DECODERS.len());
    let (results, result_rx) = crossbeam_channel::bounded(DECODERS.len());
    for (index, id) in DECODERS.iter().copied().enumerate() {
        let _ = job_tx.send((index, id));
    }
    drop(job_tx);
    let worker_count = MAX_DECODER_PROBE_WORKERS.min(DECODERS.len()).max(1);
    let mut handles = Vec::new();
    for index in 1..worker_count {
        let jobs = jobs.clone();
        let results = results.clone();
        let executable = executable.to_path_buf();
        let worker_cancel = cancel.clone();
        match thread::Builder::new()
            .name(format!("kerframe-decoder-probe-{index}"))
            .spawn(move || {
                decoder_probe_worker(
                    &jobs,
                    &results,
                    &executable,
                    timeout,
                    worker_cancel.as_deref(),
                );
            }) {
            Ok(handle) => handles.push(handle),
            Err(error) => tracing::warn!(error = %error, "failed to spawn decoder probe worker"),
        }
    }
    decoder_probe_worker(&jobs, &results, executable, timeout, cancel.as_deref());
    drop(cancel);
    drop(results);
    for handle in handles {
        if handle.join().is_err() {
            tracing::warn!("decoder probe worker panicked");
        }
    }
    let mut ordered: Vec<Option<DecoderProbeInfo>> = (0..DECODERS.len()).map(|_| None).collect();
    for (index, info) in result_rx.try_iter() {
        if let Some(slot) = ordered.get_mut(index) {
            *slot = Some(info);
        }
    }
    DECODERS
        .iter()
        .zip(ordered)
        .map(|(&id, info)| {
            info.unwrap_or_else(|| DecoderProbeInfo {
                id: id.to_owned(),
                available: false,
                reason: Some("decoder probe worker did not report".to_owned()),
                measured_ms: 0.0,
            })
        })
        .collect()
}

fn decoder_probe_worker(
    jobs: &crossbeam_channel::Receiver<(usize, &'static str)>,
    results: &crossbeam_channel::Sender<(usize, DecoderProbeInfo)>,
    executable: &Path,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) {
    while let Ok((index, id)) = jobs.recv() {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        let info = probe_decoder_one(executable, id, timeout, cancel);
        let _ = results.send((index, info));
    }
}

fn probe_decoder_one(
    executable: &Path,
    id: &str,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> DecoderProbeInfo {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return DecoderProbeInfo {
            id: id.to_owned(),
            available: false,
            reason: Some("codec worker cancelled".to_owned()),
            measured_ms: 0.0,
        };
    }
    let started = Instant::now();
    let reply: Result<Vec<DecoderProbeInfo>, _> = isolated_reply_cancellable(
        executable,
        ["--internal-probe-decoders", "--candidate", id],
        timeout,
        cancel,
    );
    let reason = match reply {
        Ok(mut values) if values.len() == 1 && values[0].id == id => {
            return values.remove(0);
        }
        Ok(_) => "codec worker returned an unexpected decoder".to_owned(),
        Err(reason) => reason,
    };
    DecoderProbeInfo {
        id: id.to_owned(),
        available: false,
        reason: Some(summarize_stderr(&reason, "decoder unavailable")),
        measured_ms: started.elapsed().as_secs_f32() * 1000.0,
    }
}

/// Handle for the background codec probe. Dropping it cancels running children
/// and waits for the coordinator thread to observe cancellation and reap them.
pub struct CodecProbeTask {
    receiver: Receiver<CodecProbeReport>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl CodecProbeTask {
    pub fn recv(&self) -> Result<CodecProbeReport, mpsc::RecvError> {
        self.receiver.recv()
    }

    pub fn try_recv(&self) -> Result<CodecProbeReport, mpsc::TryRecvError> {
        self.receiver.try_recv()
    }
}

impl Drop for CodecProbeTask {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Synchronously installs a valid warm cache snapshot before planning an
/// encoder. Native worker launches still happen asynchronously.
pub fn preload_codec_cache(identity: &CodecProbeIdentity, cache_path: &Path) -> bool {
    let Some(report) = read_cache(cache_path, identity) else {
        return false;
    };
    install_encoder_snapshot(&report.encoders);
    install_decoder_rejections(
        report
            .decoders
            .iter()
            .filter(|decoder| !decoder.available)
            .map(|decoder| decoder.id.clone()),
    );
    true
}

/// Call after the application's adapter/window is known. Cache reads and
/// native child launches all occur off the caller's thread.
pub fn spawn_codec_probe(
    executable: PathBuf,
    identity: CodecProbeIdentity,
    cache_path: PathBuf,
) -> std::io::Result<CodecProbeTask> {
    spawn_codec_probe_with_refresh(executable, identity, cache_path, false)
}

/// Refreshes both codec catalogs on disk when requested, preserving the previous cache until completion.
pub fn spawn_codec_probe_with_refresh(
    executable: PathBuf,
    identity: CodecProbeIdentity,
    cache_path: PathBuf,
    refresh: bool,
) -> std::io::Result<CodecProbeTask> {
    let (send, receive) = mpsc::sync_channel(1);
    let cancel = Arc::new(AtomicBool::new(false));
    let thread_cancel = Arc::clone(&cancel);
    let worker = thread::Builder::new()
        .name("kerframe-codec-probes".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let Some(_probe_slot) = lock_probe_slot(thread_cancel.as_ref()) else {
                return;
            };
            let report = cached_or_probe_cancellable(
                &cache_path,
                identity,
                refresh,
                Some(&thread_cancel),
                || {
                    let encoders =
                        probe_encoders_cancellable(&executable, Some(Arc::clone(&thread_cancel)));
                    let decoders = if thread_cancel.load(Ordering::Relaxed) {
                        Vec::new()
                    } else {
                        probe_decoders_with_timeout(
                            &executable,
                            DECODER_TIMEOUT,
                            Some(Arc::clone(&thread_cancel)),
                        )
                    };
                    CodecProbeReport {
                        encoders,
                        decoders,
                        from_cache: false,
                    }
                },
            );
            let Some(report) = report else {
                return;
            };
            if thread_cancel.load(Ordering::Relaxed) {
                return;
            }
            install_encoder_snapshot(&report.encoders);
            install_decoder_rejections(
                report
                    .decoders
                    .iter()
                    .filter(|decoder| !decoder.available)
                    .map(|decoder| decoder.id.clone()),
            );
            tracing::debug!(
                from_cache = report.from_cache,
                encoders = ?report.encoders,
                decoders = ?report.decoders,
                "native codec probe complete"
            );
            tracing::info!(
                cache_hit = report.from_cache,
                encoders = report.encoders.len(),
                decoders = report.decoders.len(),
                elapsed_ms = started.elapsed().as_millis(),
                "codecs_ready"
            );
            let _ = send.send(report);
        })?;
    Ok(CodecProbeTask {
        receiver: receive,
        cancel,
        worker: Some(worker),
    })
}

#[cfg(test)]
fn cached_or_probe(
    path: &Path,
    identity: CodecProbeIdentity,
    probe: impl FnOnce() -> CodecProbeReport,
) -> CodecProbeReport {
    cached_or_probe_cancellable(path, identity, false, None, probe)
        .expect("uncancelled probe always returns a report")
}

fn cached_or_probe_cancellable(
    path: &Path,
    identity: CodecProbeIdentity,
    refresh: bool,
    cancel: Option<&AtomicBool>,
    probe: impl FnOnce() -> CodecProbeReport,
) -> Option<CodecProbeReport> {
    if !refresh && let Some(report) = read_cache(path, &identity) {
        return Some(report);
    }
    let report = probe();
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return None;
    }
    if let Err(error) = write_cache(path, identity, &report) {
        tracing::debug!(error = %error, "codec probe cache could not be saved");
    }
    Some(report)
}

fn read_cache(path: &Path, identity: &CodecProbeIdentity) -> Option<CodecProbeReport> {
    let entry = read_entry(path)?;
    if entry.identity != *identity {
        return None;
    }
    let mut report = entry.report;
    report.from_cache = true;
    Some(report)
}

/// Only include known, validated codec fields in diagnostic archives.
pub fn diagnostic_cache_json(path: &Path) -> Option<String> {
    serde_json::to_string_pretty(&read_entry(path)?).ok()
}

fn read_entry(path: &Path) -> Option<CacheEntry> {
    let info = path.metadata().ok()?;
    if !info.is_file() || info.len() > CACHE_LIMIT_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let entry: CacheEntry =
        serde_json::from_reader(BufReader::new(std::io::Read::take(file, CACHE_LIMIT_BYTES)))
            .ok()?;
    if entry.schema != CACHE_SCHEMA || !report_matches_catalog(&entry.report) {
        return None;
    }
    Some(entry)
}

fn report_matches_catalog(report: &CodecProbeReport) -> bool {
    let encoder_ids: Vec<&str> = encoder_candidate_ids().collect();
    let encoders_match = report.encoders.len() == encoder_ids.len()
        && report
            .encoders
            .iter()
            .zip(encoder_ids)
            .all(|(info, expected)| {
                let Some(mut static_caps) = encoder_capabilities(expected) else {
                    return false;
                };
                let mut actual = info.capabilities.clone();
                // Profiles and levels depend on which codec variants FFmpeg linked.
                static_caps.supported_profiles.clear();
                static_caps.supported_levels.clear();
                actual.supported_profiles.clear();
                actual.supported_levels.clear();
                info.id == expected && static_caps == actual
            });
    let decoders_match = report.decoders.len() == DECODERS.len()
        && report
            .decoders
            .iter()
            .zip(DECODERS)
            .all(|(info, &expected)| info.id == expected);
    encoders_match && decoders_match
}

fn write_cache(
    path: &Path,
    identity: CodecProbeIdentity,
    report: &CodecProbeReport,
) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| std::io::Error::other("codec cache must have a parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let entry = CacheEntry {
        schema: CACHE_SCHEMA,
        identity,
        report: report.clone(),
    };
    serde_json::to_writer(temp.as_file_mut(), &entry)?;
    temp.write_all(b"\n")?;
    temp.as_file_mut().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::cached_or_probe_cancellable;
    use super::preload_codec_cache;
    use super::spawn_codec_probe;
    use crate::probe::encoders::detect_encoders;
    use crate::probe::encoders::encoder_candidate_ids;
    use crate::probe::encoders::encoder_capabilities;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[cfg(unix)]
    use std::time::Duration;

    use kerframe_core::export::{EncoderInfo, EncoderKind};

    use super::{
        CACHE_LIMIT_BYTES, CACHE_SCHEMA, CacheEntry, CodecProbeIdentity, CodecProbeReport,
        DecoderProbeInfo, cached_or_probe, decoder_candidate_ids, read_cache, write_cache,
    };
    #[cfg(unix)]
    use super::{DECODERS, probe_decoders_with_timeout};
    use crate::video::hwaccel::{decoder_was_rejected, install_decoder_rejections};

    fn valid_report() -> CodecProbeReport {
        CodecProbeReport {
            encoders: encoder_candidate_ids()
                .map(|id| EncoderInfo {
                    id: id.to_owned(),
                    codec: "h264".to_owned(),
                    kind: EncoderKind::Software,
                    available: false,
                    reason: Some("test".to_owned()),
                    measured_ms: Some(0.0),
                    capabilities: encoder_capabilities(id).unwrap(),
                })
                .collect(),
            decoders: decoder_candidate_ids()
                .map(|id| DecoderProbeInfo {
                    id: id.to_owned(),
                    available: false,
                    reason: Some("test".to_owned()),
                    measured_ms: 0.0,
                })
                .collect(),
            from_cache: false,
        }
    }

    #[test]
    fn cache_does_not_run_child_again_until_adapter_or_driver_key_changes()
    -> Result<(), std::io::Error> {
        let work = tempfile::tempdir()?;
        let cache = work.path().join("encoder_cache.json");
        let first = CodecProbeIdentity::new("0.1.0", "gpu 1", "driver 1");
        assert!(!cached_or_probe(&cache, first.clone(), valid_report).from_cache);
        let second = cached_or_probe(&cache, first.clone(), || {
            panic!("cache must avoid calling worker")
        });
        assert!(second.from_cache);
        let third = CodecProbeIdentity {
            gpu_driver_version: "driver 2".to_owned(),
            ..first
        };
        assert!(!cached_or_probe(&cache, third.clone(), valid_report).from_cache);
        assert!(cached_or_probe(&cache, third, || panic!("updated key must hit")).from_cache);
        Ok(())
    }

    #[test]
    fn refresh_replaces_a_valid_cache_for_the_same_identity() -> Result<(), std::io::Error> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("encoder_cache.json");
        let id = CodecProbeIdentity::new("0.1.0", "gpu", "driver");
        write_cache(&path, id.clone(), &valid_report())?;
        let result = cached_or_probe_cancellable(&path, id.clone(), true, None, || {
            let mut report = valid_report();
            report.encoders[0].measured_ms = Some(42.);
            report
        });
        assert!(result.is_some_and(|r| !r.from_cache));
        let cached = cached_or_probe(&path, id, || panic!("expected refreshed cache"));
        assert_eq!(cached.encoders[0].measured_ms, Some(42.));
        Ok(())
    }

    #[test]
    fn invalid_cache_entries_fall_back_to_a_fresh_probe() -> Result<(), std::io::Error> {
        let work = tempfile::tempdir()?;
        let cache = work.path().join("encoder_cache.json");
        let identity = CodecProbeIdentity::new("0.1.0", "gpu", "driver");
        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let probe = move || {
            count.fetch_add(1, Ordering::Relaxed);
            valid_report()
        };
        assert!(
            !cached_or_probe(&cache, identity.clone(), probe)
                .encoders
                .is_empty()
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        std::fs::write(&cache, b"{not json")?;
        assert!(read_cache(&cache, &identity).is_none());
        let retry_count = Arc::clone(&calls);
        assert!(
            !cached_or_probe(&cache, identity.clone(), move || {
                retry_count.fetch_add(1, Ordering::Relaxed);
                valid_report()
            })
            .from_cache
        );
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        std::fs::write(&cache, vec![b' '; CACHE_LIMIT_BYTES as usize + 1])?;
        assert!(read_cache(&cache, &identity).is_none());
        write_cache(&cache, identity.clone(), &valid_report())?;
        let mut tampered: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cache)?)?;
        tampered["schema"] = serde_json::json!(CACHE_SCHEMA - 1);
        std::fs::write(&cache, serde_json::to_vec(&tampered)?)?;
        assert!(
            read_cache(&cache, &identity).is_none(),
            "previous encoder cache schema must be regenerated"
        );
        tampered["schema"] = serde_json::json!(2);
        std::fs::write(&cache, serde_json::to_vec(&tampered)?)?;
        assert!(read_cache(&cache, &identity).is_none());
        let refreshed = cached_or_probe(&cache, identity.clone(), valid_report);
        assert!(!refreshed.from_cache);
        assert!(read_cache(&cache, &identity).is_some());
        let mut stale = valid_report();
        stale.encoders[0]
            .capabilities
            .supported_rate_controls
            .retain(|kind| *kind != kerframe_core::export::RateControlKind::Cbr);
        write_cache(&cache, identity.clone(), &stale)?;
        assert!(read_cache(&cache, &identity).is_none());
        tampered["schema"] = serde_json::json!(CACHE_SCHEMA + 1);
        std::fs::write(&cache, serde_json::to_vec(&tampered)?)?;
        assert!(read_cache(&cache, &identity).is_none());
        let mut missing = valid_report();
        missing.encoders.pop();
        write_cache(&cache, identity.clone(), &missing)?;
        assert!(read_cache(&cache, &identity).is_none());

        let variants = [
            CodecProbeIdentity {
                kerframe_version: "other".to_owned(),
                ..identity.clone()
            },
            CodecProbeIdentity {
                ffmpeg_version: "other".to_owned(),
                ..identity.clone()
            },
            CodecProbeIdentity {
                gpu_adapter_id: "other".to_owned(),
                ..identity.clone()
            },
            CodecProbeIdentity {
                gpu_driver_version: "other".to_owned(),
                ..identity
            },
        ];
        write_cache(
            &cache,
            CodecProbeIdentity::new("0.1.0", "gpu", "driver"),
            &valid_report(),
        )?;
        for changed in variants {
            assert!(read_cache(&cache, &changed).is_none());
        }
        Ok(())
    }

    #[test]
    fn cache_entry_rejects_non_catalog_shapes() -> Result<(), std::io::Error> {
        let work = tempfile::tempdir()?;
        let cache = work.path().join("encoder_cache.json");
        let identity = CodecProbeIdentity::new("0.1.0", "gpu", "driver");
        let entry = CacheEntry {
            schema: CACHE_SCHEMA,
            identity: identity.clone(),
            report: CodecProbeReport {
                encoders: Vec::new(),
                decoders: Vec::new(),
                from_cache: false,
            },
        };
        std::fs::write(&cache, serde_json::to_vec(&entry)?)?;
        assert!(read_cache(&cache, &identity).is_none());
        Ok(())
    }

    #[test]
    fn decoder_rejections_are_replaced_by_later_snapshots() {
        let rejected = DecoderProbeInfo {
            id: "test-rejected-decoder".to_owned(),
            available: false,
            reason: Some("rejected".to_owned()),
            measured_ms: 1.0,
        };
        install_decoder_rejections(std::iter::once(rejected.id));
        assert!(decoder_was_rejected("test-rejected-decoder"));
        install_decoder_rejections(std::iter::empty());
        assert!(!decoder_was_rejected("test-rejected-decoder"));
    }

    #[test]
    fn preload_installs_warm_cache_for_detect_encoders() -> Result<(), std::io::Error> {
        let work = tempfile::tempdir()?;
        let cache = work.path().join("encoder_cache.json");
        let identity = CodecProbeIdentity::new("0.1.0", "gpu", "preload-driver");
        let mut report = valid_report();
        report.encoders[0].available = true;
        report.encoders[0].reason = None;
        write_cache(&cache, identity.clone(), &report)?;
        assert!(preload_codec_cache(&identity, &cache));
        let detected = detect_encoders();
        assert_eq!(detected[0].id, report.encoders[0].id);
        assert!(detected[0].available);
        let other = CodecProbeIdentity {
            gpu_driver_version: "different".to_owned(),
            ..identity
        };
        let missing = work.path().join("missing.json");
        assert!(!preload_codec_cache(&other, &missing));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn parallel_decoder_probes_respect_timeout() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let work = tempfile::tempdir()?;
        let worker = work.path().join("slow-worker");
        std::fs::write(&worker, "#!/bin/sh\nexec sleep 5\n")?;
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755))?;
        let results = probe_decoders_with_timeout(&worker, Duration::from_millis(100), None);
        assert_eq!(results.len(), DECODERS.len());
        for info in &results {
            assert!(!info.available);
            assert!(
                info.reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("timed out"))
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn dropping_task_cancels_workers_without_leaving_cache()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let work = tempfile::tempdir()?;
        let worker = work.path().join("slow-worker");
        std::fs::write(&worker, "#!/bin/sh\nexec sleep 5\n")?;
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755))?;
        let cache = work.path().join("encoder_cache.json");
        let identity = CodecProbeIdentity::new("0.1.0", "gpu", "driver");
        let task = spawn_codec_probe(worker, identity, cache.clone())?;
        drop(task);
        assert!(!cache.exists());
        Ok(())
    }
}
