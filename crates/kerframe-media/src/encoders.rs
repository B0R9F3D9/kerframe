//! Honest parallel one-frame encoder autodetect against the active `ffmpeg` from `PATH`.
//!
//! Every candidate in `docs/MEDIA_AND_RENDER.md` §1.2 is probed with a real one-frame encode of
//! a synthetic 256×256 black clip into the null muxer:
//! `ffmpeg -hide_banner -loglevel error -nostdin -f lavfi -i color=c=black:s=256x256:d=0.1
//! -frames:v 1 -c:v <candidate> -f null -`.
//! VAAPI candidates probe discovered `/dev/dri/renderD*` nodes in sorted order until one
//! succeeds (all nodes are discovered once per autodetect run); when no render node is present
//! they report an explicit unavailable reason without pretending the software probe was valid.
//! Probe concurrency is bounded to four workers and same-vendor NVIDIA (`*_nvenc`) candidates are
//! serialized so NVENC session limits do not produce false unavailable results. Every child
//! process uses the supplied timeout and is killed/reaped on expiry.
//!
//! There are no hardcoded license bans: the active FFmpeg is tested as-is and the actual result
//! is reported. Unavailable candidates carry a compact stderr reason; available candidates carry
//! the measured one-frame latency in milliseconds. Results are cached in a `OnceLock` so repeated
//! [`detect_encoders`] calls are fast.
//!
//! ```no_run
//! use kerframe_media::detect_encoders;
//!
//! let encoders = detect_encoders();
//! let available: Vec<_> = encoders.iter().filter(|info| info.available).collect();
//! println!("{} encoders available", available.len());
//! ```
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use kerframe_core::{EncoderInfo, EncoderKind};

use crate::util::{CommandError, run_command_with_timeout, summarize_stderr};

/// Bounded runtime for one candidate encode probe.
const ENCODER_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum concurrent encoder probe workers/child processes.
const MAX_PROBE_WORKERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Candidate {
    id: &'static str,
    codec: &'static str,
    kind: EncoderKind,
}

const CANDIDATES: &[Candidate] = &[
    Candidate {
        id: "h264_nvenc",
        codec: "h264",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "hevc_nvenc",
        codec: "hevc",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "av1_nvenc",
        codec: "av1",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "h264_amf",
        codec: "h264",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "hevc_amf",
        codec: "hevc",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "h264_qsv",
        codec: "h264",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "hevc_qsv",
        codec: "hevc",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "h264_videotoolbox",
        codec: "h264",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "hevc_videotoolbox",
        codec: "hevc",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "h264_vaapi",
        codec: "h264",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "hevc_vaapi",
        codec: "hevc",
        kind: EncoderKind::Hardware,
    },
    Candidate {
        id: "libopenh264",
        codec: "h264",
        kind: EncoderKind::Software,
    },
    Candidate {
        id: "libsvtav1",
        codec: "av1",
        kind: EncoderKind::Software,
    },
    Candidate {
        id: "libx264",
        codec: "h264",
        kind: EncoderKind::Software,
    },
    Candidate {
        id: "libx265",
        codec: "hevc",
        kind: EncoderKind::Software,
    },
];

static ENCODER_CACHE: OnceLock<Vec<EncoderInfo>> = OnceLock::new();

/// Returns the cached encoder autodetect result for the `ffmpeg` executable from `PATH`.
pub fn detect_encoders() -> Vec<EncoderInfo> {
    ENCODER_CACHE
        .get_or_init(|| probe_encoders(Path::new("ffmpeg")))
        .clone()
}

/// Runs the parallel one-frame probe with an explicit `ffmpeg` executable without caching.
pub fn probe_encoders(ffmpeg: &Path) -> Vec<EncoderInfo> {
    probe_encoders_with_timeout(ffmpeg, ENCODER_PROBE_TIMEOUT)
}

/// Runs the bounded-parallel one-frame probe with an explicit `ffmpeg` executable and
/// per-candidate process timeout, without caching.
pub fn probe_encoders_with_timeout(ffmpeg: &Path, timeout: Duration) -> Vec<EncoderInfo> {
    if CANDIDATES.is_empty() {
        return Vec::new();
    }
    let devices = Arc::new(discover_vaapi_devices());
    let (job_tx, job_rx) = crossbeam_channel::unbounded::<(usize, Candidate)>();
    for (index, candidate) in CANDIDATES.iter().copied().enumerate() {
        let _ = job_tx.send((index, candidate));
    }
    drop(job_tx);
    let (result_tx, result_rx) = crossbeam_channel::unbounded::<(usize, EncoderInfo)>();
    let nvenc_lock = Arc::new(Mutex::new(()));
    let worker_count = MAX_PROBE_WORKERS.min(CANDIDATES.len()).max(1);
    let mut handles = Vec::new();
    for index in 1..worker_count {
        let jobs = job_rx.clone();
        let results = result_tx.clone();
        let executable = ffmpeg.to_path_buf();
        let worker_devices = Arc::clone(&devices);
        let nvenc = Arc::clone(&nvenc_lock);
        match std::thread::Builder::new()
            .name(format!("kerframe-encoder-probe-{index}"))
            .spawn(move || {
                probe_worker(
                    &jobs,
                    &results,
                    &executable,
                    timeout,
                    worker_devices.as_slice(),
                    &nvenc,
                );
            }) {
            Ok(handle) => handles.push(handle),
            Err(err) => tracing::warn!(error = %err, "failed to spawn encoder probe worker"),
        }
    }
    probe_worker(
        &job_rx,
        &result_tx,
        ffmpeg,
        timeout,
        devices.as_slice(),
        &nvenc_lock,
    );
    drop(result_tx);
    for handle in handles {
        if handle.join().is_err() {
            tracing::warn!("encoder probe worker thread panicked");
        }
    }
    let mut outputs: Vec<Option<EncoderInfo>> = CANDIDATES.iter().map(|_| None).collect();
    for (index, info) in result_rx.try_iter() {
        if let Some(slot) = outputs.get_mut(index) {
            *slot = Some(info);
        }
    }
    CANDIDATES
        .iter()
        .copied()
        .zip(outputs)
        .map(|(candidate, slot)| {
            slot.unwrap_or_else(|| {
                unavailable(candidate, "encoder probe thread panicked".to_owned(), None)
            })
        })
        .collect()
}

fn probe_worker(
    jobs: &crossbeam_channel::Receiver<(usize, Candidate)>,
    results: &crossbeam_channel::Sender<(usize, EncoderInfo)>,
    ffmpeg: &Path,
    timeout: Duration,
    devices: &[PathBuf],
    nvenc_lock: &Mutex<()>,
) {
    while let Ok((index, candidate)) = jobs.recv() {
        let info = if candidate.id.ends_with("_nvenc") {
            let _guard = match nvenc_lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            probe_candidate_with_devices(ffmpeg, candidate, timeout, devices)
        } else {
            probe_candidate_with_devices(ffmpeg, candidate, timeout, devices)
        };
        let _ = results.send((index, info));
    }
}

fn is_vaapi_candidate(candidate: &Candidate) -> bool {
    candidate.id.ends_with("_vaapi")
}

/// Discovers all `/dev/dri/renderD*` nodes sorted by render-node number. Returns an empty list
/// on hosts without such nodes (for example macOS/Windows or Linux without a DRM render device).
pub(crate) fn discover_vaapi_devices() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return Vec::new();
    };
    let mut devices: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let number = name.strip_prefix("renderD")?.parse::<u32>().ok()?;
            Some((number, entry.path()))
        })
        .collect();
    devices.sort_by_key(|(number, _)| *number);
    devices.into_iter().map(|(_, path)| path).collect()
}

/// Builds the ffmpeg probe arguments for one candidate.
fn build_probe_args(
    candidate: &Candidate,
    vaapi_device: Option<&Path>,
) -> Result<Vec<String>, String> {
    if is_vaapi_candidate(candidate) {
        let Some(device) = vaapi_device else {
            return Err(
                "VAAPI render node under /dev/dri/renderD* not found (not available on this host)"
                    .to_owned(),
            );
        };
        let device = device
            .to_str()
            .ok_or_else(|| "VAAPI device path is not valid UTF-8".to_owned())?
            .to_owned();
        return Ok([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-vaapi_device",
            device.as_str(),
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.1",
            "-vf",
            "format=nv12,hwupload",
            "-frames:v",
            "1",
            "-c:v",
            candidate.id,
            "-f",
            "null",
            "-",
        ]
        .iter()
        .map(|value| (*value).to_owned())
        .collect());
    }
    Ok([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=256x256:d=0.1",
        "-frames:v",
        "1",
        "-c:v",
        candidate.id,
        "-f",
        "null",
        "-",
    ]
    .iter()
    .map(|value| (*value).to_owned())
    .collect())
}

#[cfg(test)]
fn probe_candidate_with_timeout(
    ffmpeg: &Path,
    candidate: Candidate,
    timeout: Duration,
) -> EncoderInfo {
    let devices = discover_vaapi_devices();
    probe_candidate_with_devices(ffmpeg, candidate, timeout, &devices)
}

fn probe_candidate_with_devices(
    ffmpeg: &Path,
    candidate: Candidate,
    timeout: Duration,
    vaapi_devices: &[PathBuf],
) -> EncoderInfo {
    let started = Instant::now();
    if is_vaapi_candidate(&candidate) {
        if vaapi_devices.is_empty() {
            // Detect a missing ffmpeg executable and timeouts with the same timeout budget.
            let measured_ms = Some(started.elapsed().as_secs_f32() * 1000.0);
            return match run_command_with_timeout(ffmpeg, ["-version"], timeout) {
                Ok(_) => unavailable(
                    candidate,
                    "VAAPI render node under /dev/dri/renderD* not found (not available on this host)"
                        .to_owned(),
                    measured_ms,
                ),
                Err(err) => encoder_result(&candidate, Err(err), measured_ms),
            };
        }
        let mut last_info = None;
        for device in vaapi_devices {
            let args = match build_probe_args(&candidate, Some(device)) {
                Ok(args) => args,
                Err(reason) => {
                    return unavailable(
                        candidate,
                        reason,
                        Some(started.elapsed().as_secs_f32() * 1000.0),
                    );
                }
            };
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let output = run_command_with_timeout(ffmpeg, arg_refs, timeout);
            let measured_ms = Some(started.elapsed().as_secs_f32() * 1000.0);
            let info = encoder_result(&candidate, output, measured_ms);
            if info.available {
                return info;
            }
            last_info = Some((device, info));
        }
        if let Some((device, mut info)) = last_info {
            if let Some(reason) = info.reason.take() {
                info.reason = Some(format!("{} ({})", reason, device.display()));
            }
            return info;
        }
        return unavailable(
            candidate,
            "VAAPI render node under /dev/dri/renderD* not found (not available on this host)"
                .to_owned(),
            Some(started.elapsed().as_secs_f32() * 1000.0),
        );
    }
    let args = match build_probe_args(&candidate, None) {
        Ok(args) => args,
        Err(reason) => {
            return unavailable(
                candidate,
                reason,
                Some(started.elapsed().as_secs_f32() * 1000.0),
            );
        }
    };
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run_command_with_timeout(ffmpeg, arg_refs, timeout);
    let measured_ms = Some(started.elapsed().as_secs_f32() * 1000.0);
    encoder_result(&candidate, output, measured_ms)
}

fn encoder_result(
    candidate: &Candidate,
    output: Result<crate::util::CommandOutput, CommandError>,
    measured_ms: Option<f32>,
) -> EncoderInfo {
    match output {
        Ok(output) if output.status.success() => EncoderInfo {
            id: candidate.id.to_owned(),
            codec: candidate.codec.to_owned(),
            kind: candidate.kind,
            available: true,
            reason: None,
            measured_ms,
        },
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let fallback = format!("ffmpeg exited with status {}", output.status);
            unavailable(candidate, summarize_stderr(&stderr, &fallback), measured_ms)
        }
        Err(CommandError::Spawn(err)) => unavailable(
            candidate,
            format!("failed to start ffmpeg: {err}"),
            measured_ms,
        ),
        Err(CommandError::Wait(err)) => unavailable(
            candidate,
            format!("failed to wait for ffmpeg: {err}"),
            measured_ms,
        ),
        Err(CommandError::Timeout { timeout, stderr }) => {
            let stderr_text = String::from_utf8_lossy(&stderr);
            let fallback = format!("ffmpeg probe timed out after {}ms", timeout.as_millis());
            let detail = summarize_stderr(&stderr_text, &fallback);
            let reason = if detail.contains("timed out") {
                detail
            } else {
                format!("{}: {detail}", fallback)
            };
            unavailable(candidate, reason, measured_ms)
        }
    }
}

fn unavailable(
    candidate: impl std::borrow::Borrow<Candidate>,
    reason: String,
    measured_ms: Option<f32>,
) -> EncoderInfo {
    let candidate = candidate.borrow();
    EncoderInfo {
        id: candidate.id.to_owned(),
        codec: candidate.codec.to_owned(),
        kind: candidate.kind,
        available: false,
        reason: Some(reason),
        measured_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CANDIDATES, build_probe_args, discover_vaapi_devices, probe_candidate_with_timeout,
        probe_encoders, probe_encoders_with_timeout,
    };
    use kerframe_core::EncoderKind;
    use std::path::Path;
    use std::time::Duration;

    #[test]
    fn candidate_list_is_complete_and_unique() {
        assert_eq!(CANDIDATES.len(), 15);
        let ids: Vec<&str> = CANDIDATES.iter().map(|candidate| candidate.id).collect();
        for expected in [
            "h264_nvenc",
            "hevc_nvenc",
            "av1_nvenc",
            "h264_amf",
            "hevc_amf",
            "h264_qsv",
            "hevc_qsv",
            "h264_videotoolbox",
            "hevc_videotoolbox",
            "h264_vaapi",
            "hevc_vaapi",
            "libopenh264",
            "libsvtav1",
            "libx264",
            "libx265",
        ] {
            assert!(ids.contains(&expected), "missing candidate {expected}");
        }
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len());
        assert!(
            CANDIDATES
                .iter()
                .any(|candidate| candidate.kind == EncoderKind::Hardware)
        );
        assert!(
            CANDIDATES
                .iter()
                .any(|candidate| candidate.kind == EncoderKind::Software)
        );
    }

    #[test]
    fn builds_software_and_vaapi_probe_arguments_per_candidate()
    -> Result<(), Box<dyn std::error::Error>> {
        let device = Path::new("/dev/dri/renderD129");
        for candidate in CANDIDATES {
            let args = build_probe_args(candidate, Some(device)).map_err(std::io::Error::other)?;
            assert!(args.windows(2).any(|pair| pair == ["-c:v", candidate.id]));
            assert_eq!(args.last().map(String::as_str), Some("-"));
            assert!(args.iter().any(|arg| arg.contains("256x256")));
            if candidate.id.ends_with("_vaapi") {
                assert!(
                    args.windows(2)
                        .any(|pair| pair == ["-vaapi_device", "/dev/dri/renderD129"])
                );
                assert!(
                    args.windows(2)
                        .any(|pair| pair == ["-vf", "format=nv12,hwupload"])
                );
            } else {
                assert!(!args.iter().any(|arg| arg == "-vaapi_device"));
                assert!(!args.iter().any(|arg| arg == "format=nv12,hwupload"));
            }
        }
        let vaapi = CANDIDATES
            .iter()
            .find(|candidate| candidate.id == "h264_vaapi")
            .copied();
        if let Some(vaapi) = vaapi {
            let Err(error) = build_probe_args(&vaapi, None) else {
                return Err("VAAPI probe args must require a device".into());
            };
            assert!(error.contains("/dev/dri/renderD*"));
            assert!(error.contains("not found"));
        }
        Ok(())
    }

    #[test]
    fn vaapi_discovery_is_deterministic_and_sorted_by_number() {
        let devices = discover_vaapi_devices();
        let mut numbers: Vec<u64> = devices
            .iter()
            .filter_map(|path| {
                path.file_name()?
                    .to_str()?
                    .strip_prefix("renderD")?
                    .parse::<u64>()
                    .ok()
            })
            .collect();
        let sorted = numbers.clone();
        numbers.sort_unstable();
        assert_eq!(numbers, sorted);
    }

    #[test]
    fn reports_missing_ffmpeg_for_every_candidate() {
        let results = probe_encoders(Path::new("/nonexistent/kerframe-ffmpeg"));
        assert_eq!(results.len(), CANDIDATES.len());
        for info in &results {
            assert!(!info.available);
            let reason = info.reason.as_deref().unwrap_or("");
            assert!(reason.contains("failed to start ffmpeg"), "{reason}");
        }
    }

    #[test]
    fn timeout_budget_is_forwarded_to_all_candidates() {
        let started = std::time::Instant::now();
        let results = probe_encoders_with_timeout(
            Path::new("/nonexistent/kerframe-ffmpeg"),
            Duration::from_millis(150),
        );
        assert_eq!(results.len(), CANDIDATES.len());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn slow_encoder_probe_is_killed_and_reports_timeout() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!(
            "kerframe-media-encoder-timeout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let script = dir.join("slow-ffmpeg");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 5\n")?;
        let mut permissions = std::fs::metadata(&script)?.permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions)?;
        let candidate = CANDIDATES[0];
        let started = std::time::Instant::now();
        let info = probe_candidate_with_timeout(&script, candidate, Duration::from_millis(200));
        assert!(!info.available);
        let reason = info.reason.as_deref().unwrap_or("");
        assert!(reason.contains("timed out"), "{reason}");
        assert!(started.elapsed() < Duration::from_millis(1500));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
