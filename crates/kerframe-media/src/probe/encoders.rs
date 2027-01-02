//! Native one-frame encoder probes, isolated per candidate by the app process.

use crate::util::summarize_stderr;
use kerframe_core::export::is_422_profile;
use std::ffi::{CStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use kerframe_core::export::{
    EncoderCapabilities, EncoderInfo, EncoderKind, ExportPixelFormat, RateControlKind,
};
use rsmpeg::ffi;
use serde::{Deserialize, Serialize};

use crate::probe::{encoder_options, native_codec};
use crate::util::isolated_reply_cancellable;

/// Bounded runtime for one candidate encode probe.
const ENCODER_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum concurrent encoder probe workers/child processes.
const MAX_PROBE_WORKERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Candidate {
    id: &'static str,
    codec: &'static str,
    kind: EncoderKind,
    pixel_formats: &'static [ExportPixelFormat],
    rate_controls: &'static [RateControlKind],
    max_width: u32,
    max_height: u32,
}

impl Candidate {
    fn capabilities(self) -> EncoderCapabilities {
        let id = self.id;
        let (supports_b_frames, supports_lookahead, supports_aq) =
            if matches!(id, "libopenh264" | "prores_ks" | "dnxhd" | "libvpx-vp9") {
                (false, false, false)
            } else if id.ends_with("_videotoolbox")
                || id.ends_with("_vaapi")
                || id.ends_with("_vulkan")
            {
                (true, false, false)
            } else if id == "libsvtav1" {
                (true, true, false)
            } else {
                (true, true, true)
            };
        EncoderCapabilities {
            supported_pixel_formats: self.pixel_formats.to_vec(),
            supported_rate_controls: self.rate_controls.to_vec(),
            max_width: self.max_width,
            max_height: self.max_height,
            supports_alpha: matches!(id, "prores_ks" | "libvpx-vp9"),
            supported_profiles: encoder_options::x26x_profiles(id)
                .iter()
                .copied()
                .map(str::to_owned)
                .collect(),
            supported_levels: if matches!(id, "libx264" | "libx265") {
                encoder_options::H264_HEVC_LEVELS
                    .iter()
                    .copied()
                    .map(str::to_owned)
                    .collect()
            } else {
                Vec::new()
            },
            supports_b_frames,
            supports_lookahead,
            supports_aq,
        }
    }
}

const H264_HW_PIXELS: &[ExportPixelFormat] = &[ExportPixelFormat::Nv12, ExportPixelFormat::Yuv420p];
const HEVC_AV1_HW_PIXELS: &[ExportPixelFormat] = &[
    ExportPixelFormat::Nv12,
    ExportPixelFormat::P010le,
    ExportPixelFormat::Yuv420p,
    ExportPixelFormat::Yuv420p10le,
];
const ALL_RATES: &[RateControlKind] = &[
    RateControlKind::Cbr,
    RateControlKind::Crf,
    RateControlKind::Vbr,
    RateControlKind::Cqp,
];
const HW_RATES: &[RateControlKind] = &[
    RateControlKind::Cbr,
    RateControlKind::Vbr,
    RateControlKind::Cqp,
    RateControlKind::Crf,
];
const BITRATE_CQP_RATES: &[RateControlKind] = &[
    RateControlKind::Cbr,
    RateControlKind::Vbr,
    RateControlKind::Cqp,
];
const X26X_PIXELS: &[ExportPixelFormat] = &[
    ExportPixelFormat::Yuv420p,
    ExportPixelFormat::Yuv420p10le,
    ExportPixelFormat::Yuv422p10le,
];
const SW_10BIT_PIXELS: &[ExportPixelFormat] =
    &[ExportPixelFormat::Yuv420p, ExportPixelFormat::Yuv420p10le];

const CANDIDATES: &[Candidate] = &[
    Candidate {
        id: "h264_nvenc",
        codec: "h264",
        kind: EncoderKind::Hardware,
        pixel_formats: H264_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 4096,
        max_height: 4096,
    },
    Candidate {
        id: "hevc_nvenc",
        codec: "hevc",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 8192,
    },
    Candidate {
        id: "av1_nvenc",
        codec: "av1",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 8192,
    },
    Candidate {
        id: "h264_amf",
        codec: "h264",
        kind: EncoderKind::Hardware,
        pixel_formats: H264_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 4096,
        max_height: 4096,
    },
    Candidate {
        id: "hevc_amf",
        codec: "hevc",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "av1_amf",
        codec: "av1",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "h264_qsv",
        codec: "h264",
        kind: EncoderKind::Hardware,
        pixel_formats: H264_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 4096,
        max_height: 4096,
    },
    Candidate {
        id: "hevc_qsv",
        codec: "hevc",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "av1_qsv",
        codec: "av1",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "h264_videotoolbox",
        codec: "h264",
        kind: EncoderKind::Hardware,
        pixel_formats: H264_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 4096,
        max_height: 4096,
    },
    Candidate {
        id: "hevc_videotoolbox",
        codec: "hevc",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "av1_videotoolbox",
        codec: "av1",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "h264_vaapi",
        codec: "h264",
        kind: EncoderKind::Hardware,
        pixel_formats: H264_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 4096,
        max_height: 4096,
    },
    Candidate {
        id: "hevc_vaapi",
        codec: "hevc",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "av1_vaapi",
        codec: "av1",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "h264_vulkan",
        codec: "h264",
        kind: EncoderKind::Hardware,
        pixel_formats: H264_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 4096,
        max_height: 4096,
    },
    Candidate {
        id: "hevc_vulkan",
        codec: "hevc",
        kind: EncoderKind::Hardware,
        pixel_formats: HEVC_AV1_HW_PIXELS,
        rate_controls: HW_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "libx264",
        codec: "h264",
        kind: EncoderKind::Software,
        pixel_formats: X26X_PIXELS,
        rate_controls: ALL_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "libx265",
        codec: "hevc",
        kind: EncoderKind::Software,
        pixel_formats: X26X_PIXELS,
        rate_controls: ALL_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "libopenh264",
        codec: "h264",
        kind: EncoderKind::Software,
        pixel_formats: &[ExportPixelFormat::Yuv420p],
        rate_controls: BITRATE_CQP_RATES,
        max_width: 4096,
        max_height: 2304,
    },
    Candidate {
        id: "libsvtav1",
        codec: "av1",
        kind: EncoderKind::Software,
        pixel_formats: SW_10BIT_PIXELS,
        rate_controls: ALL_RATES,
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "prores_ks",
        codec: "prores",
        kind: EncoderKind::Software,
        pixel_formats: &[ExportPixelFormat::Yuv420p],
        rate_controls: &[RateControlKind::Vbr],
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "dnxhd",
        codec: "dnxhr",
        kind: EncoderKind::Software,
        pixel_formats: &[ExportPixelFormat::Yuv420p],
        rate_controls: &[RateControlKind::Vbr],
        max_width: 8192,
        max_height: 4320,
    },
    Candidate {
        id: "libvpx-vp9",
        codec: "vp9",
        kind: EncoderKind::Software,
        pixel_formats: &[ExportPixelFormat::Yuv420p],
        rate_controls: &[
            RateControlKind::Crf,
            RateControlKind::Vbr,
            RateControlKind::Cbr,
        ],
        max_width: 8192,
        max_height: 4320,
    },
];

/// Returns static encoder capabilities for a known encoder identifier.
#[must_use]
pub fn encoder_capabilities(id: &str) -> Option<EncoderCapabilities> {
    let trimmed = id.trim();
    CANDIDATES
        .iter()
        .find(|candidate| candidate.id.eq_ignore_ascii_case(trimmed))
        .map(|candidate| candidate.capabilities())
}

static ENCODER_CACHE: RwLock<Option<Vec<EncoderInfo>>> = RwLock::new(None);

pub(crate) fn install_encoder_snapshot(encoders: &[EncoderInfo]) {
    *ENCODER_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(encoders.to_vec());
}

/// Cached probe result. Without an installed snapshot this computes the safe
/// software probe once; the asynchronous isolated snapshot replaces it later.
pub fn detect_encoders() -> Vec<EncoderInfo> {
    if let Some(cached) = ENCODER_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        return cached;
    }
    let fresh = detect_software_encoders();
    let mut guard = ENCODER_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_none() {
        *guard = Some(fresh.clone());
    }
    guard.as_ref().cloned().unwrap_or(fresh)
}

/// Fresh library-only codec probe. Hardware results require an isolated app worker.
pub fn detect_software_encoders() -> Vec<EncoderInfo> {
    CANDIDATES
        .iter()
        .copied()
        .map(|candidate| {
            if candidate.kind == EncoderKind::Software {
                native(candidate, None)
            } else {
                unavailable(
                    candidate,
                    "isolated codec probe worker not available",
                    Some(0.0),
                )
            }
        })
        .collect()
}

/// Native worker entry point: use only in the same disposable process that
/// received --internal-probe-encoders.
#[must_use]
pub fn detect_encoder_candidate(id: &str) -> Option<EncoderInfo> {
    detect_encoder_candidate_with_device(id, None)
}

/// Worker entry point that pins one VAAPI render node so a crashed node only
/// terminates its own disposable process.
#[must_use]
pub fn detect_encoder_candidate_with_device(
    id: &str,
    vaapi_device: Option<&Path>,
) -> Option<EncoderInfo> {
    find_candidate(id).map(|candidate| native(candidate, vaapi_device))
}

pub fn encoder_candidate_ids() -> impl Iterator<Item = &'static str> {
    CANDIDATES.iter().map(|candidate| candidate.id)
}

fn find_candidate(id: &str) -> Option<Candidate> {
    CANDIDATES
        .iter()
        .copied()
        .find(|candidate| candidate.id.eq_ignore_ascii_case(id.trim()))
}

fn native(candidate: Candidate, vaapi_device: Option<&Path>) -> EncoderInfo {
    let start = Instant::now();
    let result = native_codec::probe_encoder(
        candidate.id,
        candidate.codec,
        candidate.pixel_formats,
        vaapi_device,
    );
    let elapsed = Some(start.elapsed().as_secs_f32() * 1000.0);
    match result {
        Ok(probed) => {
            let mut capabilities = candidate.capabilities();
            capabilities.supported_profiles = probed.supported_profiles;
            capabilities.supported_levels = probed.supported_levels;
            if matches!(candidate.id, "libx264" | "libx265") {
                capabilities.supported_pixel_formats.retain(|format| {
                    let profiles = &capabilities.supported_profiles;
                    match format {
                        ExportPixelFormat::Yuv420p10le => profiles
                            .iter()
                            .any(|p| matches!(p.as_str(), "high10" | "main10")),
                        ExportPixelFormat::Yuv422p10le => {
                            profiles.iter().any(|p| is_422_profile(p.as_str()))
                        }
                        _ => true,
                    }
                });
            }
            EncoderInfo {
                id: candidate.id.to_owned(),
                codec: candidate.codec.to_owned(),
                kind: candidate.kind,
                available: true,
                reason: None,
                measured_ms: elapsed,
                capabilities,
            }
        }
        Err(reason) => unavailable(candidate, &reason, elapsed),
    }
}

/// Fresh probe against the Kerframe executable, not ffmpeg. Results are returned in
/// candidate order regardless of completion order.
pub fn probe_encoders(executable: &Path) -> Vec<EncoderInfo> {
    probe_encoders_with_timeout(executable, ENCODER_PROBE_TIMEOUT)
}

/// Tests a named candidate in a bounded child of the Kerframe executable.
#[must_use]
pub fn probe_encoder_candidate(
    executable: &Path,
    id: &str,
    timeout: Duration,
) -> Option<EncoderInfo> {
    find_candidate(id).map(|candidate| isolated(executable, candidate, timeout, None))
}

fn isolated(
    executable: &Path,
    candidate: Candidate,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> EncoderInfo {
    let start = Instant::now();
    if candidate.id.ends_with("_vaapi") {
        return isolated_vaapi(executable, candidate, timeout, cancel, Some(start));
    }
    isolated_worker(executable, candidate, timeout, cancel, Some(start))
}

fn isolated_worker(
    executable: &Path,
    candidate: Candidate,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    start: Option<Instant>,
) -> EncoderInfo {
    let reply: Result<Vec<EncoderInfo>, _> = isolated_reply_cancellable(
        executable,
        ["--internal-probe-encoders", "--candidate", candidate.id],
        timeout,
        cancel,
    );
    let elapsed = start.map(|start| start.elapsed().as_secs_f32() * 1000.0);
    match reply {
        Ok(mut values) if values.len() == 1 && values[0].id == candidate.id => values.remove(0),
        Ok(_) => unavailable(
            candidate,
            "codec worker returned an unexpected candidate",
            elapsed,
        ),
        Err(reason) => unavailable(candidate, &reason, elapsed),
    }
}

fn isolated_vaapi(
    executable: &Path,
    candidate: Candidate,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    start: Option<Instant>,
) -> EncoderInfo {
    isolated_vaapi_with_nodes(
        executable,
        candidate,
        timeout,
        cancel,
        start,
        native_codec::vaapi_nodes(),
    )
}

fn isolated_vaapi_with_nodes(
    executable: &Path,
    candidate: Candidate,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    start: Option<Instant>,
    nodes: Vec<PathBuf>,
) -> EncoderInfo {
    if nodes.is_empty() {
        return isolated_worker(executable, candidate, timeout, cancel, start);
    }
    let mut last_reason = "VAAPI probe failed on every render node".to_owned();
    for path in nodes {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return unavailable(
                candidate,
                "codec worker cancelled",
                start.map(|start| start.elapsed().as_secs_f32() * 1000.0),
            );
        }
        let args: [OsString; 5] = [
            "--internal-probe-encoders".into(),
            "--candidate".into(),
            candidate.id.into(),
            "--vaapi-device".into(),
            path.as_os_str().to_os_string(),
        ];
        let reply: Result<Vec<EncoderInfo>, _> =
            isolated_reply_cancellable(executable, args, timeout, cancel);
        match reply {
            Ok(mut values) if values.len() == 1 && values[0].id == candidate.id => {
                let info = values.remove(0);
                if info.available {
                    return info;
                }
                last_reason = format!(
                    "{} ({})",
                    info.reason
                        .unwrap_or_else(|| "VAAPI encoder unavailable".to_owned()),
                    path.display()
                );
            }
            Ok(_) => {
                last_reason = format!(
                    "codec worker returned an unexpected candidate ({})",
                    path.display()
                );
            }
            Err(reason) => {
                last_reason = format!("{reason} ({})", path.display());
            }
        }
    }
    unavailable(
        candidate,
        &last_reason,
        start.map(|start| start.elapsed().as_secs_f32() * 1000.0),
    )
}

/// Bounded parallel codec probes. NVENC candidates are serialized to avoid
/// consuming simultaneous driver sessions merely because of probe concurrency.
pub fn probe_encoders_with_timeout(executable: &Path, timeout: Duration) -> Vec<EncoderInfo> {
    probe_encoders_with_timeout_cancellable(executable, timeout, None)
}

pub(crate) fn probe_encoders_cancellable(
    executable: &Path,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<EncoderInfo> {
    probe_encoders_with_timeout_cancellable(executable, ENCODER_PROBE_TIMEOUT, cancel)
}

fn probe_encoders_with_timeout_cancellable(
    executable: &Path,
    timeout: Duration,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<EncoderInfo> {
    let (job_tx, jobs) = crossbeam_channel::bounded(CANDIDATES.len());
    let (results, result_rx) = crossbeam_channel::bounded(CANDIDATES.len());
    for (index, candidate) in CANDIDATES.iter().copied().enumerate() {
        let _ = job_tx.send((index, candidate));
    }
    drop(job_tx);
    let nvenc_lock = Arc::new(Mutex::new(()));
    let mut handles = Vec::new();
    for index in 1..MAX_PROBE_WORKERS.min(CANDIDATES.len()) {
        let jobs = jobs.clone();
        let results = results.clone();
        let executable = executable.to_path_buf();
        let nvenc = Arc::clone(&nvenc_lock);
        let worker_cancel = cancel.clone();
        if let Ok(worker) = std::thread::Builder::new()
            .name(format!("kerframe-encoder-probe-{index}"))
            .spawn(move || {
                probe_worker(
                    &jobs,
                    &results,
                    &executable,
                    timeout,
                    &nvenc,
                    worker_cancel.as_deref(),
                )
            })
        {
            handles.push(worker);
        }
    }
    probe_worker(
        &jobs,
        &results,
        executable,
        timeout,
        &nvenc_lock,
        cancel.as_deref(),
    );
    drop(cancel);
    drop(results);
    for worker in handles {
        if worker.join().is_err() {
            tracing::warn!("encoder probe worker panicked");
        }
    }
    let mut ordered = vec![None; CANDIDATES.len()];
    for (index, info) in result_rx.try_iter() {
        ordered[index] = Some(info);
    }
    CANDIDATES
        .iter()
        .copied()
        .zip(ordered)
        .map(|(candidate, info)| {
            info.unwrap_or_else(|| {
                unavailable(candidate, "encoder probe worker did not report", None)
            })
        })
        .collect()
}

fn probe_worker(
    jobs: &crossbeam_channel::Receiver<(usize, Candidate)>,
    results: &crossbeam_channel::Sender<(usize, EncoderInfo)>,
    executable: &Path,
    timeout: Duration,
    nvenc: &Mutex<()>,
    cancel: Option<&AtomicBool>,
) {
    while let Ok((index, candidate)) = jobs.recv() {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        let info = if candidate.id.ends_with("_nvenc") {
            let _guard = nvenc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            isolated(executable, candidate, timeout, cancel)
        } else {
            isolated(executable, candidate, timeout, cancel)
        };
        let _ = results.send((index, info));
    }
}

fn unavailable(candidate: Candidate, reason: &str, measured_ms: Option<f32>) -> EncoderInfo {
    EncoderInfo {
        id: candidate.id.to_owned(),
        codec: candidate.codec.to_owned(),
        kind: candidate.kind,
        available: false,
        reason: Some(summarize_stderr(reason, "encoder unavailable")),
        measured_ms,
        capabilities: candidate.capabilities(),
    }
}

/// Linked FFmpeg library versions and active build license metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FfmpegRuntimeInfo {
    /// Linked `libavcodec` version (`major.minor.micro`).
    pub avcodec: String,
    /// Linked `libavformat` version (`major.minor.micro`).
    pub avformat: String,
    /// Linked `libavutil` version (`major.minor.micro`).
    pub avutil: String,
    /// Linked `libswscale` version (`major.minor.micro`).
    pub swscale: String,
    /// Linked `libswresample` version (`major.minor.micro`).
    pub swresample: String,
    /// License string returned by `avcodec_license()`.
    pub license: String,
    /// Build flavor inferred from [`Self::license`] (`"GPL"` or `"LGPL"`).
    pub build_type: String,
}

fn format_ffmpeg_version(packed: u32) -> String {
    let major = packed >> 16;
    let minor = (packed >> 8) & 0xFF;
    let micro = packed & 0xFF;
    format!("{major}.{minor}.{micro}")
}

#[expect(
    unsafe_code,
    reason = "reading static FFmpeg license string requires FFI isolated in kerframe-media"
)]
fn read_license_string() -> String {
    // SAFETY: `avcodec_license()` returns a static NUL-terminated ASCII string in libavcodec.
    let ptr = unsafe { ffi::avcodec_license() };
    if ptr.is_null() {
        return "unknown".to_owned();
    }
    // SAFETY: Non-null static string returned by `avcodec_license()` is valid for `'static`.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .trim()
        .to_owned()
}

/// Queries versions of the FFmpeg libraries linked into `kerframe-media`.
#[must_use]
#[expect(
    unsafe_code,
    reason = "reading static FFmpeg library version integers requires FFI isolated in kerframe-media"
)]
pub fn ffmpeg_runtime_info() -> FfmpegRuntimeInfo {
    // SAFETY: FFmpeg version accessors are parameterless pure reads.
    let avcodec = format_ffmpeg_version(unsafe { ffi::avcodec_version() });
    // SAFETY: FFmpeg version accessors are parameterless pure reads.
    let avformat = format_ffmpeg_version(unsafe { ffi::avformat_version() });
    // SAFETY: FFmpeg version accessors are parameterless pure reads.
    let avutil = format_ffmpeg_version(unsafe { ffi::avutil_version() });
    // SAFETY: FFmpeg version accessors are parameterless pure reads.
    let swscale = format_ffmpeg_version(unsafe { ffi::swscale_version() });
    // SAFETY: FFmpeg version accessors are parameterless pure reads.
    let swresample = format_ffmpeg_version(unsafe { ffi::swresample_version() });
    let license = read_license_string();
    let lower = license.to_ascii_lowercase();
    let build_type = if lower.contains("gpl") && !lower.contains("lgpl") {
        "GPL".to_owned()
    } else if lower.contains("lgpl") {
        "LGPL".to_owned()
    } else {
        "unknown".to_owned()
    };
    FfmpegRuntimeInfo {
        avcodec,
        avformat,
        avutil,
        swscale,
        swresample,
        license,
        build_type,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::probe_encoders_with_timeout;
    use crate::probe::encoders::detect_encoder_candidate;
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::time::Duration;

    use kerframe_core::export::{EncoderKind, ExportPixelFormat, RateControlKind};

    use super::{
        CANDIDATES, detect_software_encoders, encoder_candidate_ids, encoder_capabilities,
        ffmpeg_runtime_info, format_ffmpeg_version, probe_encoder_candidate, probe_encoders,
    };
    #[cfg(unix)]
    use super::{find_candidate, isolated_vaapi_with_nodes};

    #[test]
    fn catalog_has_unique_ids_and_conservative_capabilities() {
        assert_eq!(
            encoder_candidate_ids().collect::<BTreeSet<_>>().len(),
            CANDIDATES.len()
        );
        assert!(
            CANDIDATES
                .iter()
                .all(|c| !c.pixel_formats.is_empty() && !c.rate_controls.is_empty())
        );
        for candidate in CANDIDATES {
            let caps = candidate.capabilities();
            assert!(!caps.supported_pixel_formats.is_empty());
            assert!(!caps.supported_rate_controls.is_empty());
            assert!(caps.max_width >= 4096 && caps.max_height >= 2304);
        }
        let caps = encoder_capabilities("libopenh264").expect("known candidate");
        assert_eq!(
            caps.supported_pixel_formats,
            vec![ExportPixelFormat::Yuv420p]
        );
        assert!(!caps.supported_rate_controls.contains(&RateControlKind::Crf));
        assert_eq!(format_ffmpeg_version(62 << 16 | 11 << 8 | 100), "62.11.100");
    }

    #[test]
    fn linked_software_encoders_expose_validated_profiles_and_levels() {
        let software = detect_software_encoders();
        let find = |id: &str| software.iter().find(|info| info.id == id);
        if let Some(info) = find("libopenh264").filter(|info| info.available) {
            assert!(
                info.capabilities
                    .supported_profiles
                    .iter()
                    .any(|profile| profile == "main")
            );
            assert!(
                info.capabilities
                    .supported_profiles
                    .iter()
                    .any(|profile| profile == "high")
            );
            assert!(
                !info
                    .capabilities
                    .supported_profiles
                    .iter()
                    .any(|profile| profile.contains("444"))
            );
            assert!(
                info.capabilities
                    .supported_levels
                    .iter()
                    .any(|level| level == "4.1")
            );
        }
        if let Some(info) = find("libsvtav1").filter(|info| info.available) {
            assert_eq!(info.capabilities.supported_profiles, ["main"]);
            assert!(
                info.capabilities
                    .supported_levels
                    .iter()
                    .any(|level| level == "5.1")
            );
            assert!(
                !info
                    .capabilities
                    .supported_levels
                    .iter()
                    .any(|level| level == "7.0")
            );
        }
        if let Some(info) = find("libvpx-vp9").filter(|info| info.available) {
            assert!(info.capabilities.supported_levels.is_empty());
        }
    }

    #[test]
    fn linked_prores_dnxhd_and_nvenc_expose_validated_profiles_and_levels() {
        let software = detect_software_encoders();
        let find = |id: &str| software.iter().find(|info| info.id == id);
        if let Some(info) = find("prores_ks").filter(|info| info.available) {
            for expected in ["proxy", "lt", "standard", "hq", "4444"] {
                assert!(
                    info.capabilities
                        .supported_profiles
                        .iter()
                        .any(|profile| profile == expected),
                    "prores_ks missing {expected}"
                );
            }
            assert!(
                !info
                    .capabilities
                    .supported_profiles
                    .iter()
                    .any(|profile| profile == "4444xq")
            );
            assert!(info.capabilities.supported_levels.is_empty());
        }
        if let Some(info) = find("dnxhd").filter(|info| info.available) {
            for expected in ["dnxhr_lb", "dnxhr_sq", "dnxhr_hq"] {
                assert!(
                    info.capabilities
                        .supported_profiles
                        .iter()
                        .any(|profile| profile == expected),
                    "dnxhd missing {expected}"
                );
            }
            assert!(
                !info
                    .capabilities
                    .supported_profiles
                    .iter()
                    .any(|profile| profile == "dnxhr_hqx")
            );
        }
        for (id, expected_profile) in [("h264_nvenc", "main"), ("hevc_nvenc", "main10")] {
            if let Some(info) = detect_encoder_candidate(id)
                && info.available
            {
                assert!(
                    info.capabilities
                        .supported_profiles
                        .iter()
                        .any(|profile| profile == expected_profile),
                    "{id} missing profile {expected_profile}"
                );
                assert!(
                    info.capabilities
                        .supported_levels
                        .iter()
                        .any(|level| level == "4.1"),
                    "{id} missing level 4.1"
                );
            }
        }
    }

    #[test]
    fn runtime_info_reports_linked_ffmpeg_versions() {
        let info = ffmpeg_runtime_info();
        assert!(!info.avcodec.is_empty());
        assert!(!info.avformat.is_empty());
        assert!(!info.avutil.is_empty());
        assert!(!info.swscale.is_empty());
        assert!(!info.swresample.is_empty());
        assert!(!info.license.is_empty());
        assert_eq!(info.build_type, "GPL");
    }

    #[test]
    fn detects_software_without_external_tool_and_never_opens_hardware_here() {
        let results = detect_software_encoders();
        assert_eq!(results.len(), CANDIDATES.len());
        assert!(
            results
                .iter()
                .any(|info| info.available && info.kind == EncoderKind::Software)
        );
        assert!(
            results
                .iter()
                .filter(|info| info.kind == EncoderKind::Software)
                .all(|info| info
                    .reason
                    .as_deref()
                    .is_none_or(|reason| !reason.contains("isolated")))
        );
        assert!(
            results
                .iter()
                .filter(|info| info.kind == EncoderKind::Hardware)
                .all(|info| !info.available
                    && info
                        .reason
                        .as_deref()
                        .is_some_and(|s| s.contains("isolated")))
        );
    }

    #[test]
    fn missing_app_worker_has_a_reason_for_each_candidate() {
        let worker = Path::new("/nonexistent/kerframe-codec-worker");
        assert!(probe_encoder_candidate(worker, "unknown", Duration::from_secs(1)).is_none());
        let normalized = probe_encoder_candidate(worker, "H264_AMF", Duration::from_secs(1))
            .expect("known candidate must be isolated even for non-host hardware");
        assert_eq!(normalized.id, "h264_amf");
        assert!(!normalized.available);
        let results = probe_encoders(worker);
        assert_eq!(results.len(), CANDIDATES.len());
        assert!(results.iter().all(|info| {
            !info.available
                && info
                    .reason
                    .as_deref()
                    .is_some_and(|s| s.contains("failed to start"))
        }));
    }

    #[cfg(unix)]
    #[test]
    fn nvenc_candidates_are_serialized() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;

        let work = tempfile::tempdir()?;
        let worker = work.path().join("nvenc-worker");
        let lock = work.path().join("nvenc.lock");
        let marker = work.path().join("concurrent");
        let script = format!(
            "#!/bin/sh\ncand=\"$3\"\ncase \"$cand\" in\n  *_nvenc)\n    if ! mkdir '{lock}' 2>/dev/null; then touch '{marker}'; fi\n    sleep 0.05\n    rmdir '{lock}' 2>/dev/null\n    ;;\nesac\nprintf '\\nKERFRAME_JSON:[{{\"id\":\"%s\",\"codec\":\"h264\",\"kind\":\"hardware\",\"available\":false,\"reason\":\"test\",\"measured_ms\":1.0,\"capabilities\":{{}}}}]\\n' \"$cand\"\n",
            lock = lock.display(),
            marker = marker.display()
        );
        std::fs::write(&worker, script)?;
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700))?;
        let results = probe_encoders_with_timeout(&worker, Duration::from_secs(3));
        assert_eq!(results.len(), CANDIDATES.len());
        assert!(!marker.exists(), "NVENC probes overlapped");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn vaapi_tries_next_node_after_unavailable_or_crashed_driver()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;

        let work = tempfile::tempdir()?;
        let worker = work.path().join("vaapi-worker");
        let available = serde_json::json!([{
            "id": "h264_vaapi",
            "codec": "h264",
            "kind": "hardware",
            "available": true,
            "reason": null,
            "measured_ms": 1.0,
            "capabilities": {}
        }]);
        let rejected = serde_json::json!([{
            "id": "h264_vaapi",
            "codec": "h264",
            "kind": "hardware",
            "available": false,
            "reason": "node rejected",
            "measured_ms": 1.0,
            "capabilities": {}
        }]);
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n  *vaapi-crash*) kill -SEGV $$ ;;\n  *vaapi-first*) printf '\\nKERFRAME_JSON:%s\\n' '{}' ;;\n  *vaapi-second*) printf '\\nKERFRAME_JSON:%s\\n' '{}' ;;\nesac\n",
            rejected, available
        );
        std::fs::write(&worker, script)?;
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700))?;
        let candidate = find_candidate("h264_vaapi").expect("known VAAPI candidate");
        for first in ["vaapi-first", "vaapi-crash"] {
            let nodes = vec![
                std::path::PathBuf::from(format!("/tmp/{first}")),
                std::path::PathBuf::from("/tmp/vaapi-second"),
            ];
            let info = isolated_vaapi_with_nodes(
                &worker,
                candidate,
                Duration::from_secs(2),
                None,
                None,
                nodes,
            );
            assert!(info.available, "second node must be tried: {info:?}");
        }
        Ok(())
    }
}
