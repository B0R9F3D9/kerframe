//! Hardware-accelerated video decoder setup with automatic CPU fallback.
//!
//! Candidate order follows `docs/MEDIA_AND_RENDER.md` §1.1:
//! - macOS: `VideoToolbox` → CPU;
//! - Windows: `D3D11VA` → `CUDA` → CPU;
//! - Linux: `VAAPI` → `CUDA` → CPU.
//!
//! A hardware device context is never created unless the codec advertises a matching
//! `AVCodecHWConfig` (pixel format + device type + `HW_DEVICE_CTX` method). Device contexts are
//! cached in [`HwDeviceCache`] and shared between sessions through
//! FFmpeg reference-counted `AVBufferRef`s; each session attaches a `av_buffer_ref` clone, so
//! closing one session never frees another session's device.
//!
//! Hardware setup failures (missing FFmpeg hwaccel, failed device creation, failed decoder open)
//! are logged via `tracing::warn!` and the next candidate or the plain CPU decoder is used.
#![expect(
    unsafe_code,
    reason = "hardware decoder negotiation requires FFmpeg get_format/device FFI isolated in kerframe-media"
)]

use crate::ffmpeg_util::is_hwaccel_descriptor;
use crate::util::within_frame_budget;
use std::ffi::CStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use kerframe_core::settings::{HardwareSettings, HwDecodeBackend, HwDecodePolicy};

use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avutil::{AVHWDeviceContext, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rustc_hash::FxHashMap;

use crate::contract::MediaError;

static REJECTED_DECODERS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Replaces the decoder ids that recent codec probes marked unavailable.
pub(crate) fn install_decoder_rejections(ids: impl IntoIterator<Item = String>) {
    *REJECTED_DECODERS
        .write()
        .unwrap_or_else(PoisonError::into_inner) = ids.into_iter().collect();
}

/// Returns whether the latest codec probe rejected `id`.
pub(crate) fn decoder_was_rejected(id: &str) -> bool {
    REJECTED_DECODERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|rejected| rejected == id)
}

/// An opened video decoder plus the hardware device that was attached, if any.
pub(crate) struct OpenedDecoder {
    pub context: AVCodecContext,
    pub hw_name: Option<&'static str>,
    pub fallback_reason: Option<&'static str>,
}

/// Process-wide bounded hardware decoder session limiter.
///
/// The full `ResourceBroker` arrives in ROADMAP 6.6/6.8; this concrete atomic limiter
/// already enforces `hardware.hw_decode_sessions` and returns `None` to spill secondary
/// streams onto the CPU decoder without blocking the UI. A lease is released when its
/// decoder session is dropped or when a hardware attempt fails and the session is removed.
#[derive(Debug)]
pub struct HwDecodeLimiter {
    limit: usize,
    active: AtomicUsize,
}

/// RAII hardware decode session lease.
#[derive(Debug)]
pub struct HwDecodeLease {
    limiter: Arc<HwDecodeLimiter>,
}

impl Drop for HwDecodeLease {
    fn drop(&mut self) {
        self.limiter.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl HwDecodeLimiter {
    pub fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            active: AtomicUsize::new(0),
        }
    }

    pub fn from_settings(settings: &HardwareSettings) -> Self {
        let limit = match settings.hw_decode_sessions {
            kerframe_core::settings::SessionLimit::Limit(limit) => {
                usize::try_from(limit).unwrap_or(usize::MAX).max(1)
            }
            kerframe_core::settings::SessionLimit::Auto => 4,
        };
        Self::new(limit)
    }

    pub fn try_acquire(self: &Arc<Self>) -> Option<HwDecodeLease> {
        loop {
            let active = self.active.load(Ordering::Acquire);
            if active >= self.limit {
                return None;
            }
            if self
                .active
                .compare_exchange_weak(active, active + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(HwDecodeLease {
                    limiter: Arc::clone(self),
                });
            }
        }
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub fn limit(&self) -> usize {
        self.limit
    }
}

/// Device contexts stay on the worker owning the decoder sessions.
#[derive(Default)]
pub(crate) struct HwDeviceCache {
    devices: FxHashMap<ffi::AVHWDeviceType, AVHWDeviceContext>,
}

impl HwDeviceCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns a reference-counted clone of the cached device for `device_type`, creating it on
    /// first use. `AVHWDeviceContext::clone` calls `av_buffer_ref`, so dropping the returned
    /// handle only releases its own reference.
    fn device_for(
        &mut self,
        device_type: ffi::AVHWDeviceType,
    ) -> Result<AVHWDeviceContext, RsmpegError> {
        if let Some(existing) = self.devices.get(&device_type) {
            return Ok(existing.clone());
        }
        let created = AVHWDeviceContext::create(device_type, None, None, 0)?;
        let handle = created.clone();
        self.devices.insert(device_type, created);
        Ok(handle)
    }
}

struct HwCandidate {
    name: &'static str,
    device_name: &'static CStr,
    pix_fmt: ffi::AVPixelFormat,
    select: unsafe extern "C" fn(
        *mut ffi::AVCodecContext,
        *const ffi::AVPixelFormat,
    ) -> ffi::AVPixelFormat,
}

#[cfg(target_os = "macos")]
const HW_CANDIDATES: &[HwCandidate] = &[HwCandidate {
    name: "videotoolbox",
    device_name: c"videotoolbox",
    pix_fmt: ffi::AV_PIX_FMT_VIDEOTOOLBOX,
    select: select_videotoolbox,
}];

#[cfg(target_os = "windows")]
const HW_CANDIDATES: &[HwCandidate] = &[
    HwCandidate {
        name: "d3d12va",
        device_name: c"d3d12va",
        pix_fmt: ffi::AV_PIX_FMT_D3D12,
        select: select_d3d12va,
    },
    HwCandidate {
        name: "d3d11va",
        device_name: c"d3d11va",
        pix_fmt: ffi::AV_PIX_FMT_D3D11,
        select: select_d3d11va,
    },
    HwCandidate {
        name: "cuda",
        device_name: c"cuda",
        pix_fmt: ffi::AV_PIX_FMT_CUDA,
        select: select_cuda,
    },
];

#[cfg(target_os = "linux")]
const HW_CANDIDATES: &[HwCandidate] = &[
    HwCandidate {
        name: "vulkan",
        device_name: c"vulkan",
        pix_fmt: ffi::AV_PIX_FMT_VULKAN,
        select: select_vulkan,
    },
    HwCandidate {
        name: "cuda",
        device_name: c"cuda",
        pix_fmt: ffi::AV_PIX_FMT_CUDA,
        select: select_cuda,
    },
    HwCandidate {
        name: "vaapi",
        device_name: c"vaapi",
        pix_fmt: ffi::AV_PIX_FMT_VAAPI,
        select: select_vaapi,
    },
];

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
const HW_CANDIDATES: &[HwCandidate] = &[];

fn codec_supports_candidate(
    codec: &AVCodec,
    candidate: &HwCandidate,
    device_type: ffi::AVHWDeviceType,
) -> bool {
    let required_method = i64::from(ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX);
    let mut index = 0usize;
    loop {
        let Some(config) = codec.hw_config(index) else {
            return false;
        };
        if config.device_type == device_type
            && config.pix_fmt == candidate.pix_fmt
            && (i64::from(config.methods) & required_method) != 0
        {
            return true;
        }
        index += 1;
    }
}

#[cfg(target_os = "linux")]
fn candidate_runtime_available(name: &str) -> bool {
    static VAAPI_RUNTIME_OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

    if name != "vaapi" {
        return true;
    }
    *VAAPI_RUNTIME_OK.get_or_init(|| {
        // BtbN FFmpeg builds call abort() via implib-gen if libva-drm.so.2 is missing when
        // creating a VAAPI device; probe DRM render nodes and dlopen cleanly first.
        let ok = has_drm_render_node()
            && shared_library_loadable(c"libva.so.2")
            && shared_library_loadable(c"libva-drm.so.2");
        if !ok {
            tracing::warn!(
                candidate = "vaapi",
                "VAAPI skipped: DRM render node or libva-drm.so.2/libva.so.2 unavailable"
            );
        }
        ok
    })
}

#[cfg(not(target_os = "linux"))]
fn candidate_runtime_available(_name: &str) -> bool {
    true
}

#[cfg(target_os = "linux")]
fn has_drm_render_node() -> bool {
    std::fs::read_dir("/dev/dri").is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
    })
}

#[cfg(target_os = "linux")]
fn shared_library_loadable(soname: &CStr) -> bool {
    use std::os::raw::{c_char, c_int, c_void};
    const RTLD_LAZY: c_int = 1;
    #[cfg_attr(target_env = "gnu", link(name = "dl"))]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }
    // SAFETY: `soname` is a NUL-terminated static C string; `RTLD_LAZY` only tests resolution
    // of the optional system library before FFmpeg touches its VA-API stubs.
    let handle = unsafe { dlopen(soname.as_ptr(), RTLD_LAZY) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: `handle` came from the preceding non-null `dlopen` call.
    unsafe {
        dlclose(handle);
    }
    true
}

fn backend_matches(backend: HwDecodeBackend, name: &str) -> bool {
    matches!(
        (backend, name),
        (HwDecodeBackend::D3d12va, "d3d12va")
            | (HwDecodeBackend::D3d11va, "d3d11va")
            | (HwDecodeBackend::Cuda, "cuda")
            | (HwDecodeBackend::VideoToolbox, "videotoolbox")
            | (HwDecodeBackend::Vulkan, "vulkan")
            | (HwDecodeBackend::Vaapi, "vaapi")
    )
}

/// Maps a codec id to the `hardware.hw_decode_by_codec` key.
pub(crate) fn codec_family_key(codec_id: ffi::AVCodecID) -> Option<&'static str> {
    match codec_id {
        ffi::AV_CODEC_ID_H264 => Some("h264"),
        ffi::AV_CODEC_ID_HEVC => Some("hevc"),
        ffi::AV_CODEC_ID_AV1 => Some("av1"),
        _ => None,
    }
}

/// Resolves the effective hardware policy for one codec: per-codec overrides take precedence
/// over the global `hardware.hw_decode`, and `allow_hw == false` or alpha video forces CPU.
pub(crate) fn resolve_hw_policy(
    hardware: &HardwareSettings,
    codec_id: ffi::AVCodecID,
    allow_hw: bool,
    has_alpha: bool,
) -> HwDecodePolicy {
    if !allow_hw || has_alpha {
        return HwDecodePolicy::CpuOnly;
    }
    codec_family_key(codec_id)
        .and_then(|family| hardware.hw_decode_by_codec.get(family).copied())
        .unwrap_or(hardware.hw_decode)
}

fn fallback_priority(reason: &'static str) -> u8 {
    match reason {
        "hardware decode failed; software fallback" => 9,
        "hardware decode session limit reached" => 8,
        "hardware decoder previously failed" => 7,
        "hardware decoder open failed" => 6,
        "hardware device creation failed" => 5,
        "codec has no matching hardware configuration" => 4,
        "hardware decoder rejected by probe" => 3,
        "hardware device type unavailable" => 2,
        "hardware decoder runtime unavailable" => 1,
        _ => 0,
    }
}

pub(crate) fn merge_fallback_reason(
    current: Option<&'static str>,
    candidate: &'static str,
) -> &'static str {
    match current {
        Some(existing) if fallback_priority(existing) >= fallback_priority(candidate) => existing,
        _ => candidate,
    }
}

fn record_fallback(slot: &mut Option<&'static str>, reason: &'static str) {
    *slot = Some(merge_fallback_reason(*slot, reason));
}

/// Opens a video decoder, trying platform hardware acceleration first when `allow_hw` is set.
///
/// Candidates whose name appears in `excluded` are skipped (used after a runtime hardware
/// failure to try the next hardware candidate before CPU fallback). Returns
/// [`MediaError::Decode`] only when even the CPU decoder cannot be opened.
struct HardwareProbe<'a> {
    codec: &'a AVCodec,
    codecpar: &'a AVCodecParameters,
    time_base: AVRational,
    backend_filter: Option<HwDecodeBackend>,
    devices: &'a mut HwDeviceCache,
    excluded: &'a [&'a str],
    fallback_reason: Option<&'static str>,
}

impl HardwareProbe<'_> {
    fn open(&mut self) -> Result<Option<OpenedDecoder>, MediaError> {
        let codec_name = self.codec.name().to_string_lossy().into_owned();
        let mut matched_backend_candidate = self.backend_filter.is_none();
        for candidate in HW_CANDIDATES {
            if let Some(backend) = self.backend_filter
                && !backend_matches(backend, candidate.name)
            {
                continue;
            }
            if self.backend_filter.is_some() {
                matched_backend_candidate = true;
            }
            if let Some(opened) = self.try_candidate(&codec_name, candidate)? {
                return Ok(Some(opened));
            }
        }
        if !matched_backend_candidate && let Some(backend) = self.backend_filter {
            record_fallback(
                &mut self.fallback_reason,
                "hardware decoder backend unavailable",
            );
            tracing::warn!(
                codec = %codec_name,
                ?backend,
                "requested hardware decode backend is unavailable on this platform; falling back to CPU"
            );
        }
        Ok(None)
    }

    fn reject_unavailable_candidate(
        &mut self,
        codec_name: &str,
        candidate: &HwCandidate,
        fallback_reason: &'static str,
        warning: &'static str,
    ) {
        if let Some(backend) = self.backend_filter
            && backend_matches(backend, candidate.name)
        {
            tracing::warn!(
                codec = %codec_name,
                ?backend,
                candidate = candidate.name,
                "{warning}"
            );
        }
        record_fallback(&mut self.fallback_reason, fallback_reason);
    }

    fn candidate_is_available(&mut self, codec_name: &str, candidate: &HwCandidate) -> bool {
        if self.excluded.contains(&candidate.name) {
            self.reject_unavailable_candidate(
                codec_name,
                candidate,
                "hardware decoder previously failed",
                "requested hardware decode backend previously failed; falling back to CPU",
            );
            return false;
        }
        if decoder_was_rejected(candidate.name) {
            self.reject_unavailable_candidate(
                codec_name,
                candidate,
                "hardware decoder rejected by probe",
                "requested hardware decode backend was rejected by probe; falling back to CPU",
            );
            return false;
        }
        if !candidate_runtime_available(candidate.name) {
            self.reject_unavailable_candidate(
                codec_name,
                candidate,
                "hardware decoder runtime unavailable",
                "requested hardware decode backend runtime is unavailable; falling back to CPU",
            );
            return false;
        }
        true
    }

    fn resolve_candidate(
        &mut self,
        codec_name: &str,
        candidate: &HwCandidate,
    ) -> Option<ffi::AVHWDeviceType> {
        if !self.candidate_is_available(codec_name, candidate) {
            return None;
        }
        // SAFETY: `device_name` is a valid static NUL-terminated C string.
        let device_type =
            unsafe { ffi::av_hwdevice_find_type_by_name(candidate.device_name.as_ptr()) };
        if device_type == ffi::AV_HWDEVICE_TYPE_NONE {
            tracing::warn!(
                candidate = candidate.name,
                "hardware device type is unavailable in this FFmpeg build; trying next candidate"
            );
            record_fallback(
                &mut self.fallback_reason,
                "hardware device type unavailable",
            );
            return None;
        }
        if !codec_supports_candidate(self.codec, candidate, device_type) {
            tracing::debug!(
                candidate = candidate.name,
                codec = %self.codec.name().to_string_lossy(),
                "codec has no matching hardware configuration; skipping candidate"
            );
            record_fallback(
                &mut self.fallback_reason,
                "codec has no matching hardware configuration",
            );
            return None;
        }
        Some(device_type)
    }

    fn try_candidate(
        &mut self,
        codec_name: &str,
        candidate: &HwCandidate,
    ) -> Result<Option<OpenedDecoder>, MediaError> {
        let Some(device_type) = self.resolve_candidate(codec_name, candidate) else {
            return Ok(None);
        };
        let device = match self.devices.device_for(device_type) {
            Ok(device) => device,
            Err(err) => {
                tracing::warn!(
                    candidate = candidate.name,
                    error = %err,
                    "hardware device creation failed; falling back to next candidate / CPU"
                );
                record_fallback(&mut self.fallback_reason, "hardware device creation failed");
                return Ok(None);
            }
        };
        let mut context = base_context(self.codec, self.codecpar, self.time_base, 1)?;
        context.set_hw_device_ctx(device);
        context.set_get_format(Some(candidate.select));
        match context.open(None) {
            Ok(_) => Ok(Some(OpenedDecoder {
                context,
                hw_name: Some(candidate.name),
                fallback_reason: None,
            })),
            Err(err) => {
                tracing::warn!(
                    candidate = candidate.name,
                    error = %err,
                    "hardware decoder open failed; falling back to next candidate / CPU"
                );
                record_fallback(&mut self.fallback_reason, "hardware decoder open failed");
                Ok(None)
            }
        }
    }
}

/// Opens a video decoder, trying platform hardware acceleration first when `allow_hw` is set.
///
/// Candidates whose name appears in `excluded` are skipped (used after a runtime hardware
/// failure to try the next hardware candidate before CPU fallback). Returns
/// [`MediaError::Decode`] only when even the CPU decoder cannot be opened.
pub(crate) fn open_video_decoder(
    codec: &AVCodec,
    codecpar: &AVCodecParameters,
    time_base: AVRational,
    allow_hw: bool,
    backend_filter: Option<HwDecodeBackend>,
    cpu_threads: i32,
    devices: &mut HwDeviceCache,
    excluded: &[&str],
) -> Result<OpenedDecoder, MediaError> {
    let mut probe = HardwareProbe {
        codec,
        codecpar,
        time_base,
        backend_filter,
        devices,
        excluded,
        fallback_reason: if allow_hw {
            None
        } else {
            Some("hardware decode disabled")
        },
    };
    if allow_hw && let Some(opened) = probe.open()? {
        return Ok(opened);
    }
    let mut context = base_context(codec, codecpar, time_base, cpu_threads)?;
    context
        .open(None)
        .map_err(|err| MediaError::Decode(format!("failed to open video decoder: {err}")))?;
    Ok(OpenedDecoder {
        context,
        hw_name: None,
        fallback_reason: probe
            .fallback_reason
            .or(Some("no hardware decoder candidate available")),
    })
}

/// Opens a CPU-only decoder with a single thread for strict single-frame thumbnail decoding.
pub(crate) fn open_cpu_video_decoder_single_thread(
    codec: &AVCodec,
    codecpar: &AVCodecParameters,
    time_base: AVRational,
) -> Result<AVCodecContext, MediaError> {
    let mut context = base_context(codec, codecpar, time_base, 1)?;
    // SAFETY: context is owned, not yet opened and not shared; avcodec_open2 reads thread_count.
    unsafe {
        (*context.as_mut_ptr()).thread_count = 1;
    }
    context
        .open(None)
        .map_err(|err| MediaError::Decode(format!("failed to open video decoder: {err}")))?;
    Ok(context)
}

fn base_context(
    codec: &AVCodec,
    codecpar: &AVCodecParameters,
    time_base: AVRational,
    thread_count: i32,
) -> Result<AVCodecContext, MediaError> {
    if codecpar.width > 0
        && codecpar.height > 0
        && !within_frame_budget(i64::from(codecpar.width), i64::from(codecpar.height))
    {
        return Err(MediaError::Decode(
            "codec dimensions exceed the frame budget".to_owned(),
        ));
    }
    let mut context = AVCodecContext::new(codec);
    context
        .apply_codecpar(codecpar)
        .map_err(|err| MediaError::Decode(format!("failed to apply codec parameters: {err}")))?;
    context.set_pkt_timebase(time_base);
    // SAFETY: context is an owned, initialized AVCodecContext and has not
    // been opened or shared. The limit is checked by FFmpeg before frame allocation.
    let raw = unsafe { &mut *context.as_mut_ptr() };
    raw.max_pixels = crate::util::MAX_VIDEO_PIXELS;
    raw.thread_count = thread_count.max(1);
    Ok(context)
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn select_videotoolbox(
    _context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes a NUL-terminated (`AV_PIX_FMT_NONE`) pixel-format list valid for the
    // duration of the get_format callback.
    unsafe { pick_format(formats, ffi::AV_PIX_FMT_VIDEOTOOLBOX) }
}

#[cfg(target_os = "windows")]
unsafe extern "C" fn select_d3d12va(
    _context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes a NUL-terminated (`AV_PIX_FMT_NONE`) pixel-format list valid for the
    // duration of the get_format callback.
    unsafe { pick_format(formats, ffi::AV_PIX_FMT_D3D12) }
}

#[cfg(target_os = "windows")]
unsafe extern "C" fn select_d3d11va(
    _context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes a NUL-terminated (`AV_PIX_FMT_NONE`) pixel-format list valid for the
    // duration of the get_format callback.
    unsafe { pick_format(formats, ffi::AV_PIX_FMT_D3D11) }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
unsafe extern "C" fn select_cuda(
    _context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes a NUL-terminated (`AV_PIX_FMT_NONE`) pixel-format list valid for the
    // duration of the get_format callback.
    unsafe { pick_format(formats, ffi::AV_PIX_FMT_CUDA) }
}

#[cfg(target_os = "linux")]
unsafe extern "C" fn select_vulkan(
    _context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes a NUL-terminated (`AV_PIX_FMT_NONE`) pixel-format list valid for the
    // duration of the get_format callback.
    unsafe { pick_format(formats, ffi::AV_PIX_FMT_VULKAN) }
}

#[cfg(target_os = "linux")]
unsafe extern "C" fn select_vaapi(
    _context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes a NUL-terminated (`AV_PIX_FMT_NONE`) pixel-format list valid for the
    // duration of the get_format callback.
    unsafe { pick_format(formats, ffi::AV_PIX_FMT_VAAPI) }
}

/// Picks `target` when offered, otherwise the first software format in the list.
///
/// Hardware pixel formats offered by FFmpeg must never be selected as a "software fallback":
/// when the requested hardware format is absent, returning another hwaccel format (for example
/// `vulkan` while a VideoToolbox device is attached) makes `avcodec_open2`/decode fail later.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
unsafe fn pick_format(
    formats: *const ffi::AVPixelFormat,
    target: ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    if formats.is_null() {
        return ffi::AV_PIX_FMT_NONE;
    }
    let mut first_software = ffi::AV_PIX_FMT_NONE;
    for index in 0..64isize {
        // SAFETY: `formats` is a NUL-terminated array and index is bounded by 64 entries; the loop
        // stops at the terminator or after 64 entries, whichever comes first.
        let candidate_ptr = unsafe { formats.offset(index) };
        // SAFETY: `candidate_ptr` points at the current entry of the valid formats array.
        let candidate = unsafe { *candidate_ptr };
        if candidate == ffi::AV_PIX_FMT_NONE {
            break;
        }
        if candidate == target {
            return target;
        }
        if first_software == ffi::AV_PIX_FMT_NONE && !is_hwaccel_format(candidate) {
            first_software = candidate;
        }
    }
    first_software
}

fn is_hwaccel_format(format: ffi::AVPixelFormat) -> bool {
    // SAFETY: `av_pix_fmt_desc_get` accepts any pixel format id and returns null or a pointer to
    // a static immutable descriptor owned by libavutil.
    let descriptor = unsafe { ffi::av_pix_fmt_desc_get(format) };
    if descriptor.is_null() {
        return false;
    }
    // SAFETY: `descriptor` is non-null and points to a valid static descriptor.
    let descriptor = unsafe { &*descriptor };
    is_hwaccel_descriptor(descriptor)
}

#[cfg(all(
    test,
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
mod tests {
    #[cfg(target_os = "linux")]
    use super::shared_library_loadable;
    use super::{HwDecodeLimiter, base_context, pick_format, resolve_hw_policy};
    use kerframe_core::settings::{HardwareSettings, HwDecodeBackend, HwDecodePolicy};
    use rsmpeg::avcodec::{AVCodec, AVCodecParameters};
    use rsmpeg::avutil::AVRational;
    use rsmpeg::ffi;
    use std::sync::Arc;

    #[test]
    fn pick_format_skips_hwaccel_formats_in_software_fallback() {
        let formats = [
            ffi::AV_PIX_FMT_VIDEOTOOLBOX,
            ffi::AV_PIX_FMT_YUV444P,
            ffi::AV_PIX_FMT_NONE,
        ];
        // SAFETY: the array is NUL-terminated and lives for the call.
        let picked = unsafe { pick_format(formats.as_ptr(), ffi::AV_PIX_FMT_VAAPI) };
        assert_eq!(picked, ffi::AV_PIX_FMT_YUV444P);

        // SAFETY: the array is NUL-terminated and lives for the call.
        let target = unsafe { pick_format(formats.as_ptr(), ffi::AV_PIX_FMT_VIDEOTOOLBOX) };
        assert_eq!(target, ffi::AV_PIX_FMT_VIDEOTOOLBOX);

        let only_hw = [ffi::AV_PIX_FMT_VIDEOTOOLBOX, ffi::AV_PIX_FMT_NONE];
        // SAFETY: the array is NUL-terminated and lives for the call.
        let none = unsafe { pick_format(only_hw.as_ptr(), ffi::AV_PIX_FMT_VAAPI) };
        assert_eq!(none, ffi::AV_PIX_FMT_NONE);

        // SAFETY: null input is explicitly handled.
        let null = unsafe { pick_format(std::ptr::null(), ffi::AV_PIX_FMT_VAAPI) };
        assert_eq!(null, ffi::AV_PIX_FMT_NONE);

        #[cfg(target_os = "linux")]
        assert!(!shared_library_loadable(
            c"libkerframe_nonexistent_va_drm.so.99"
        ));
    }

    #[test]
    fn limiter_spills_over_when_hw_sessions_are_full_and_releases_on_drop() {
        let limiter = Arc::new(HwDecodeLimiter::new(2));
        let first = limiter.try_acquire().expect("first session");
        let second = limiter.try_acquire().expect("second session");
        assert_eq!(limiter.active(), 2);
        assert!(limiter.try_acquire().is_none(), "limit was not enforced");
        drop(first);
        assert_eq!(limiter.active(), 1);
        let third = limiter.try_acquire().expect("released lease");
        assert!(limiter.try_acquire().is_none());
        drop(second);
        drop(third);
        assert_eq!(limiter.active(), 0);
    }

    #[test]
    fn per_codec_hw_override_applies_when_global_policy_is_cpu_only() {
        let hardware = HardwareSettings {
            hw_decode: HwDecodePolicy::CpuOnly,
            hw_decode_by_codec: [
                ("h264".to_owned(), HwDecodePolicy::Auto),
                (
                    "hevc".to_owned(),
                    HwDecodePolicy::Backend(HwDecodeBackend::Vaapi),
                ),
            ]
            .into_iter()
            .collect(),
            ..HardwareSettings::default()
        };
        assert_eq!(
            resolve_hw_policy(&hardware, ffi::AV_CODEC_ID_H264, true, false),
            HwDecodePolicy::Auto
        );
        assert_eq!(
            resolve_hw_policy(&hardware, ffi::AV_CODEC_ID_HEVC, true, false),
            HwDecodePolicy::Backend(HwDecodeBackend::Vaapi)
        );
        assert_eq!(
            resolve_hw_policy(&hardware, ffi::AV_CODEC_ID_VP9, true, false),
            HwDecodePolicy::CpuOnly
        );
        assert_eq!(
            resolve_hw_policy(&hardware, ffi::AV_CODEC_ID_H264, false, false),
            HwDecodePolicy::CpuOnly
        );
        assert_eq!(
            resolve_hw_policy(&hardware, ffi::AV_CODEC_ID_H264, true, true),
            HwDecodePolicy::CpuOnly
        );
    }

    #[test]
    fn base_context_rejects_codec_dimensions_over_frame_budget() {
        let Some(codec) = AVCodec::find_decoder(ffi::AV_CODEC_ID_H264) else {
            return;
        };
        let mut params = AVCodecParameters::new();
        // SAFETY: freshly allocated, exclusively owned codec parameter set.
        let raw = unsafe { &mut *params.as_mut_ptr() };
        raw.codec_type = ffi::AVMEDIA_TYPE_VIDEO;
        raw.codec_id = ffi::AV_CODEC_ID_H264;
        raw.width = 16_385;
        raw.height = 1;
        let result = base_context(&codec, &params, AVRational { num: 1, den: 30 }, 1);
        assert!(result.is_err());
    }
}

/// Static baseline H.264 Annex-B IDR frame (256×256, black YUV420P).
/// Decoding it needs no runtime encoder, so hardware decoder probes still work
/// when the linked FFmpeg has no libx264/libopenh264.
const HW_H264_REFERENCE: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x0d, 0xda, 0x04, 0x02, 0x1b, 0x01, 0x10, 0x00, 0x00,
    0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x20, 0xf1, 0x42, 0xaa, 0x00, 0x00, 0x00, 0x01, 0x68,
    0xce, 0x0f, 0xc8, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x3a, 0x26, 0x28, 0x00, 0x09, 0x02, 0xc9,
    0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xd7, 0x5d,
    0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
    0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d,
    0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
    0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d,
    0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
    0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d,
    0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75,
    0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xe0,
];

pub(crate) fn h264_reference() -> Result<(AVCodecParameters, AVPacket, AVRational), String> {
    let extradata = &HW_H264_REFERENCE[0..35];
    let packet_data = HW_H264_REFERENCE;
    let mut params = AVCodecParameters::new();
    // SAFETY: `params` is a freshly allocated, exclusively owned codec parameter set.
    let raw = unsafe { &mut *params.as_mut_ptr() };
    raw.codec_type = ffi::AVMEDIA_TYPE_VIDEO;
    raw.codec_id = ffi::AV_CODEC_ID_H264;
    raw.width = 256;
    raw.height = 256;
    raw.format = ffi::AV_PIX_FMT_YUV420P;
    raw.profile = ffi::AV_PROFILE_H264_CONSTRAINED_BASELINE as i32;
    raw.level = 13;
    raw.field_order = ffi::AV_FIELD_PROGRESSIVE;
    raw.chroma_location = ffi::AVCHROMA_LOC_LEFT;
    raw.sample_aspect_ratio = AVRational { num: 1, den: 1 };
    raw.framerate = AVRational { num: 30, den: 1 };
    let padded = extradata.len() + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
    // SAFETY: `av_mallocz` allocates `padded` zeroed bytes and returns null on failure.
    let buffer = unsafe { ffi::av_mallocz(padded) };
    if buffer.is_null() {
        return Err("H.264 reference extradata allocation failed".to_owned());
    }
    // SAFETY: `buffer` has `extradata.len()` writable bytes and does not overlap extradata.
    unsafe {
        std::ptr::copy_nonoverlapping(extradata.as_ptr(), buffer.cast::<u8>(), extradata.len());
    }
    raw.extradata = buffer.cast::<u8>();
    raw.extradata_size = extradata.len() as i32;
    let mut packet = AVPacket::new();
    let packet_ptr = packet.as_mut_ptr();
    // SAFETY: `packet` is unconsumed and `av_new_packet` allocates a writable buffer of
    // exactly `packet_data.len()` bytes.
    let result = unsafe { ffi::av_new_packet(packet_ptr, packet_data.len() as i32) };
    if result < 0 {
        return Err(format!(
            "H.264 reference packet allocation failed: {result}"
        ));
    }
    // SAFETY: `av_new_packet` succeeded, so `packet_ptr` is a valid initialized packet.
    let packet_raw = unsafe { &mut *packet_ptr };
    // SAFETY: `packet_raw.data` has `packet_data.len()` writable bytes and is disjoint from input.
    unsafe {
        std::ptr::copy_nonoverlapping(packet_data.as_ptr(), packet_raw.data, packet_data.len());
    }
    packet_raw.pts = 0;
    packet_raw.dts = 0;
    packet_raw.duration = 1;
    packet_raw.flags |= ffi::AV_PKT_FLAG_KEY as i32;
    Ok((params, packet, AVRational { num: 1, den: 30 }))
}

/// Probe a genuine hardware decode of a synthetic H.264 reference packet in
/// the disposable process. The CPU fallback during setup is not a success.
pub(crate) fn probe_hardware_decoder(name: &str) -> Result<(), String> {
    let candidate = HW_CANDIDATES
        .iter()
        .find(|candidate| candidate.name == name)
        .ok_or_else(|| format!("{name} decoder is not available on this platform"))?;
    if !candidate_runtime_available(candidate.name) {
        return Err(format!("{name} decoder runtime is not available"));
    }
    let (params, packet, time_base) = h264_reference()?;
    let codec = AVCodec::find_decoder(params.codec_id)
        .ok_or_else(|| "linked FFmpeg has no H.264 reference decoder".to_owned())?;
    let mut devices = HwDeviceCache::new();
    let excluded: Vec<_> = HW_CANDIDATES
        .iter()
        .map(|candidate| candidate.name)
        .filter(|&other| other != name)
        .collect();
    let mut opened = open_video_decoder(
        &codec,
        &params,
        time_base,
        true,
        None,
        1,
        &mut devices,
        &excluded,
    )
    .map_err(|error| error.to_string())?;
    if opened.hw_name != Some(candidate.name) {
        return Err(format!(
            "{name} hardware decode setup failed; only the software decoder opened"
        ));
    }
    opened
        .context
        .send_packet(Some(&packet))
        .map_err(|error| format!("{name} probe packet submission failed: {error}"))?;
    let frame = match opened.context.receive_frame() {
        Err(RsmpegError::DecoderDrainError) => {
            opened
                .context
                .send_packet(None)
                .map_err(|error| format!("{name} hardware decoder flush failed: {error}"))?;
            opened.context.receive_frame()
        }
        result => result,
    }
    .map_err(|error| format!("{name} hardware decode produced no frame: {error}"))?;
    if frame.format != candidate.pix_fmt || frame.width != 256 || frame.height != 256 {
        return Err(format!(
            "{name} probe did not produce the expected hardware frame"
        ));
    }
    let mut software = rsmpeg::avutil::AVFrame::new();
    software
        .hwframe_transfer_data(&frame)
        .map_err(|error| format!("{name} hardware-to-software transfer failed: {error}"))?;
    if software.width != 256
        || software.height != 256
        || software.data[0].is_null()
        || software.linesize[0] <= 0
    {
        return Err(format!(
            "{name} probe hardware transfer produced an invalid software frame"
        ));
    }
    Ok(())
}
