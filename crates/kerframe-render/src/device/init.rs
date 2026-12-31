//! Headless `wgpu` device ownership for offscreen export, MCP `render_frame` and golden tests.
//!
//! [`RenderDevice`] creates its own `wgpu::Instance`, picks a high-performance adapter (with
//! graceful fallbacks), and exposes the resulting `Device`/`Queue` plus the [`wgpu::AdapterInfo`]
//! for diagnostics and HUD telemetry. The GUI preview instead passes `Device`/`Queue` owned by
//! `iced_wgpu` directly into [`crate::Compositor`]; the compositor itself holds no globals.
//!
//! ```
//! use kerframe_render::RenderDevice;
//!
//! if let Ok(render_device) = RenderDevice::new_headless() {
//!     assert!(!render_device.info.name.is_empty());
//!     assert!(render_device.device.limits().max_texture_dimension_2d >= 2048);
//! }
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::RenderError;

/// Callback invoked when the owned `wgpu` device is lost.
pub type DeviceLostHandler = Arc<dyn Fn(wgpu::DeviceLostReason, String) + Send + Sync>;

/// Owned headless `wgpu` device, queue and adapter description.
///
/// Used by background export, MCP `render_frame` and headless golden tests. Log the adapter
/// name and backend from [`RenderDevice::info`] at startup for diagnostics.
pub struct RenderDevice {
    /// The offscreen `wgpu` device.
    pub device: wgpu::Device,
    /// The queue paired with [`RenderDevice::device`].
    pub queue: wgpu::Queue,
    /// Adapter name, backend and device type selected during creation.
    pub info: wgpu::AdapterInfo,
    /// Adapter supports Tier-1 direct `texture_storage_2d` writes to `R8Unorm` + `Rg8Unorm`.
    pub nv12_storage_supported: bool,
    /// Adapter supports Tier-1 direct `texture_storage_2d` writes to `R16Unorm` + `Rg16Unorm`.
    pub p010_storage_supported: bool,
    /// Adapter supports Tier-2 GPU planar copy of separate `R8Unorm` + `Rg8Unorm` planes.
    pub tier2_nv12_supported: bool,
    /// Adapter supports Tier-2 GPU planar copy of separate `R16Unorm` + `Rg16Unorm` planes.
    pub tier2_p010_supported: bool,
    lost: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
}

impl RenderDevice {
    /// Flags shared by window and offscreen instances that can initialize DX12.
    #[must_use]
    pub fn dx12_instance_flags() -> wgpu::InstanceFlags {
        // Enabling the process-wide debug layer invalidates existing D3D12 devices.
        wgpu::InstanceFlags::default().with_env()
            - (wgpu::InstanceFlags::VALIDATION | wgpu::InstanceFlags::GPU_BASED_VALIDATION)
    }

    /// Whether the device was lost since creation.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Returns the shared flag set by the device-lost callback.
    #[must_use]
    pub fn lost_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.lost)
    }

    /// Marks an explicit teardown: a `Destroyed` callback caused by this shutdown is logged
    /// as lifecycle cleanup instead of being reported as a crash/recovery device loss.
    pub fn begin_shutdown(&self) {
        self.closing.store(true, Ordering::Release);
    }

    /// Returns the shared lifecycle shutdown flag.
    #[must_use]
    pub fn closing_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.closing)
    }

    /// Creates a headless device using the preferred native backend for this platform (or
    /// `WGPU_BACKEND` when set). Set `KERFRAME_FORCE_SOFTWARE_ADAPTER=1` to force the
    /// software fallback adapter (`WARP` on DX12, `llvmpipe` on Vulkan).
    ///
    /// Adapter preference: high performance first, then power-neutral, then a software
    /// fallback adapter so headless CI environments still work.
    ///
    /// `Features::TEXTURE_FORMAT_16BIT_NORM` is requested whenever the chosen adapter supports
    /// it so P010 planes can upload directly as `R16Unorm`/`Rg16Unorm` with hardware bilinear
    /// chroma. Devices provided from outside (e.g. `iced_wgpu`) without the feature take the
    /// `R16Uint`/`Rg16Uint` shader fallback instead.
    pub fn new_headless() -> Result<Self, RenderError> {
        Self::headless_with(false, None)
    }
    /// Enables pass-boundary timing when supported by the adapter.
    pub fn new_benchmark() -> Result<Self, RenderError> {
        Self::headless_with(true, None)
    }
    /// Creates an isolated headless device honoring the configured adapter policy.
    pub fn new_headless_for_policy(
        policy: &kerframe_core::settings::GpuAdapterPolicy,
    ) -> Result<Self, RenderError> {
        match policy {
            kerframe_core::settings::GpuAdapterPolicy::SoftwareFallback => {
                Self::headless_with(false, Some(true))
            }
            kerframe_core::settings::GpuAdapterPolicy::AutoHighPerformance => {
                Self::headless_with(false, None)
            }
            kerframe_core::settings::GpuAdapterPolicy::AdapterId {
                vendor_id,
                device_id,
                name,
            } => {
                let backends = wgpu::Backends::from_env().unwrap_or_else(preferred_backends);
                let instance = headless_instance(backends);
                let selected = instance
                    .enumerate_adapters(backends)
                    .into_iter()
                    .find(|adapter| {
                        let info = adapter.get_info();
                        info.vendor == *vendor_id
                            && info.device == *device_id
                            && (name.is_empty() || info.name == *name)
                    });
                match selected {
                    Some(adapter) => Self::from_headless_adapter(&adapter, false),
                    None => {
                        tracing::warn!(
                            vendor_id,
                            device_id,
                            name = %name,
                            "configured export GPU adapter not found; using automatic selection"
                        );
                        Self::headless_with(false, None)
                    }
                }
            }
        }
    }
    fn headless_with(
        timing: bool,
        force_software_override: Option<bool>,
    ) -> Result<Self, RenderError> {
        let backends = wgpu::Backends::from_env().unwrap_or_else(preferred_backends);
        let force_software = force_software_override
            .unwrap_or_else(|| env_flag_enabled("KERFRAME_FORCE_SOFTWARE_ADAPTER"));
        let instance = headless_instance(backends);

        let mut last_error = String::new();
        let attempts = adapter_attempts(force_software);
        let mut adapter = None;
        for &(power_preference, force_fallback_adapter) in attempts {
            let options = wgpu::RequestAdapterOptions {
                power_preference,
                force_fallback_adapter,
                compatible_surface: None,
            };
            match pollster::block_on(instance.request_adapter(&options)) {
                Ok(found) => {
                    adapter = Some(found);
                    break;
                }
                Err(error) => {
                    last_error = error.to_string();
                }
            }
        }
        let adapter = adapter
            .ok_or_else(|| RenderError::DeviceUnavailable(format!("{backends:?}: {last_error}")))?;
        Self::from_headless_adapter(&adapter, timing)
    }

    fn from_headless_adapter(adapter: &wgpu::Adapter, timing: bool) -> Result<Self, RenderError> {
        let info = adapter.get_info();
        let ui_limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        let render_device = Self::from_adapter(
            adapter,
            if timing {
                adapter.features() & wgpu::Features::TIMESTAMP_QUERY
            } else {
                wgpu::Features::empty()
            },
            &ui_limits,
            "kerframe-render-headless",
            None,
        )?;
        tracing::info!(
            adapter = ?info.name,
            backend = ?info.backend,
            device_type = ?info.device_type,
            p010_unorm = render_device
                .device
                .features()
                .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            nv12_storage_supported = render_device.nv12_storage_supported,
            p010_storage_supported = render_device.p010_storage_supported,
            tier2_nv12_supported = render_device.tier2_nv12_supported,
            tier2_p010_supported = render_device.tier2_p010_supported,
            "created headless render device"
        );
        Ok(render_device)
    }

    /// Creates a render device from an adapter already selected by a windowing compositor.
    ///
    /// Features are the union of the renderer's desired features and `ui_features`, intersected
    /// with what the adapter supports: missing optional features degrade gracefully (P010 falls
    /// back to the `Uint` shader path without `TEXTURE_FORMAT_16BIT_NORM`, zero-copy video
    /// interop is disabled without external texture/multiplanar features). Limits are the
    /// adapter's supported limits so the device covers both `ui_limits` and full-resolution
    /// render resources.
    pub fn from_adapter(
        adapter: &wgpu::Adapter,
        ui_features: wgpu::Features,
        ui_limits: &wgpu::Limits,
        label: &str,
        on_device_lost: Option<DeviceLostHandler>,
    ) -> Result<Self, RenderError> {
        let info = adapter.get_info();
        let required_features = resolve_adapter_features(adapter, info.backend, ui_features)?;
        let adapter_limits = adapter.limits();
        if !ui_limits.check_limits(&adapter_limits) {
            tracing::warn!(
                adapter = ?info.name,
                "ui_limits exceed adapter limits; using adapter-supported device limits"
            );
        }
        let required_limits = adapter_limits;

        let has_adapter_format_features =
            required_features.contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);
        let supports_storage = |format: wgpu::TextureFormat| -> bool {
            has_adapter_format_features
                && adapter
                    .get_texture_format_features(format)
                    .allowed_usages
                    .contains(wgpu::TextureUsages::STORAGE_BINDING)
        };
        let nv12_storage_supported = supports_storage(wgpu::TextureFormat::R8Unorm)
            && supports_storage(wgpu::TextureFormat::Rg8Unorm);
        let p010_storage_supported = required_features
            .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
            && supports_storage(wgpu::TextureFormat::R16Unorm)
            && supports_storage(wgpu::TextureFormat::Rg16Unorm);
        let backend = info.backend;
        let (tier2_nv12_supported, tier2_p010_supported) = tier2_support_flags(
            backend,
            required_features.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            supports_storage(wgpu::TextureFormat::R8Unorm)
                && supports_storage(wgpu::TextureFormat::Rg8Unorm),
            supports_storage(wgpu::TextureFormat::R16Unorm)
                && supports_storage(wgpu::TextureFormat::Rg16Unorm),
        );

        let memory_hints = wgpu::MemoryHints::Performance;
        let (device, queue) = open_adapter_device(
            adapter,
            required_features,
            &required_limits,
            &memory_hints,
            label,
        )?;
        let (lost, closing) = install_lost_handler(&device, on_device_lost);

        tracing::debug!(
            adapter = ?info.name,
            backend = ?info.backend,
            device_type = ?info.device_type,
            external_texture = device.features().contains(wgpu::Features::EXTERNAL_TEXTURE),
            texture_format_nv12 = device.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12),
            texture_format_p010 = device.features().contains(wgpu::Features::TEXTURE_FORMAT_P010),
            p010_unorm = device
                .features()
                .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            pipeline_cache_supported = device.features().contains(wgpu::Features::PIPELINE_CACHE),
            nv12_storage_supported,
            p010_storage_supported,
            tier2_nv12_supported,
            tier2_p010_supported,
            "created render device"
        );
        Ok(Self {
            device,
            queue,
            info,
            nv12_storage_supported,
            p010_storage_supported,
            tier2_nv12_supported,
            tier2_p010_supported,
            lost,
            closing,
        })
    }
}

fn resolve_adapter_features(
    adapter: &wgpu::Adapter,
    backend: wgpu::Backend,
    ui_features: wgpu::Features,
) -> Result<wgpu::Features, RenderError> {
    let available_features = adapter.features();
    let desired_features = desired_features(backend);
    let missing_optional = desired_features - available_features;
    if !missing_optional.is_empty() {
        tracing::debug!(
            missing = ?missing_optional,
            "optional wgpu render features unavailable; using documented fallbacks"
        );
    }
    if !available_features.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
        tracing::warn!(
            "TEXTURE_FORMAT_16BIT_NORM unavailable; P010 uses R16Uint/Rg16Uint shader fallback"
        );
    }
    if !available_features.intersects(
        wgpu::Features::EXTERNAL_TEXTURE
            | wgpu::Features::TEXTURE_FORMAT_NV12
            | wgpu::Features::TEXTURE_FORMAT_P010,
    ) {
        tracing::warn!(
            "external texture/multiplanar video features unavailable; zero-copy video input falls back to RAM frames"
        );
    }
    let experimental_requested =
        (desired_features | ui_features) & wgpu::Features::all_experimental_mask();
    if !experimental_requested.is_empty() {
        return Err(RenderError::DeviceRequest(format!(
            "experimental wgpu features {experimental_requested:?} are disabled (ExperimentalFeatures::disabled())"
        )));
    }
    let missing_ui_features = ui_features - available_features;
    if !missing_ui_features.is_empty() {
        return Err(RenderError::DeviceRequest(format!(
            "adapter does not support requested UI features: {missing_ui_features:?}"
        )));
    }
    Ok((desired_features & available_features) | ui_features)
}

fn open_adapter_device(
    adapter: &wgpu::Adapter,
    required_features: wgpu::Features,
    required_limits: &wgpu::Limits,
    memory_hints: &wgpu::MemoryHints,
    label: &str,
) -> Result<(wgpu::Device, wgpu::Queue), RenderError> {
    let backend = adapter.get_info().backend;
    match open_device_via_hal(adapter, required_features, required_limits, memory_hints) {
        Ok(pair) => Ok(pair),
        Err(error) => {
            tracing::warn!(
                %error,
                backend = ?backend,
                "wgpu::hal device creation failed; falling back to adapter.request_device"
            );
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some(label),
                required_features,
                required_limits: required_limits.clone(),
                memory_hints: memory_hints.clone(),
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            }))
            .map_err(|error| RenderError::DeviceRequest(error.to_string()))
        }
    }
}

fn install_lost_handler(
    device: &wgpu::Device,
    on_device_lost: Option<DeviceLostHandler>,
) -> (Arc<AtomicBool>, Arc<AtomicBool>) {
    let lost = Arc::new(AtomicBool::new(false));
    let closing = Arc::new(AtomicBool::new(false));
    device.on_uncaptured_error(Arc::new(|error: wgpu::Error| {
        tracing::error!(error = %error, "wgpu uncaptured GPU error");
    }));
    let lost_flag = Arc::clone(&lost);
    let closing_flag = Arc::clone(&closing);
    device.set_device_lost_callback(move |reason, message| {
        if reason == wgpu::DeviceLostReason::Destroyed && closing_flag.load(Ordering::Acquire) {
            tracing::debug!(
                ?reason,
                "wgpu device destroyed during explicit teardown; ignoring crash recovery"
            );
            return;
        }
        lost_flag.store(true, Ordering::Release);
        tracing::error!(?reason, %message, "wgpu GPU device lost");
        if let Some(handler) = on_device_lost.as_ref() {
            handler(reason, message);
        }
    });
    (lost, closing)
}

/// Tier-2 GPU planar copy support is derived independently per output format from backend
/// support plus that format's own plane storage-write capabilities. P010 additionally needs
/// `TEXTURE_FORMAT_16BIT_NORM`; it must not be gated on NV12's 8-bit format support.
fn tier2_support_flags(
    backend: wgpu::Backend,
    has_16bit_norm: bool,
    nv12_storage_supported: bool,
    p010_storage_supported: bool,
) -> (bool, bool) {
    let backend_supported = matches!(
        backend,
        wgpu::Backend::Metal | wgpu::Backend::Dx12 | wgpu::Backend::Vulkan
    );
    let tier2_nv12 = backend_supported && nv12_storage_supported;
    let tier2_p010 = backend_supported && has_16bit_norm && p010_storage_supported;
    (tier2_nv12, tier2_p010)
}

fn desired_features(backend: wgpu::Backend) -> wgpu::Features {
    let mut features = wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
        | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
        | wgpu::Features::PIPELINE_CACHE
        | wgpu::Features::EXTERNAL_TEXTURE
        | wgpu::Features::TEXTURE_FORMAT_NV12
        | wgpu::Features::TEXTURE_FORMAT_P010;
    // `VULKAN_EXTERNAL_MEMORY_WIN32` is a regular (non-experimental) native feature in
    // wgpu-types 27, supported only by Vulkan, and only meaningful on Windows.
    if cfg!(target_os = "windows") && matches!(backend, wgpu::Backend::Vulkan) {
        features |= wgpu::Features::VULKAN_EXTERNAL_MEMORY_WIN32;
    }
    features
}

/// Opens the `wgpu::Device`/`Queue` from the adapter's HAL handle on the active backend.
///
/// The adapter was selected by the windowing compositor with surface compatibility; this is
/// the platform HAL interop point required by `ARCHITECTURE.md` 5.1 so the shared device can
/// later import external video memory (IOSurface/D3D12VA/Vulkan Video) without cross-device
/// copies.
fn open_device_via_hal(
    adapter: &wgpu::Adapter,
    features: wgpu::Features,
    limits: &wgpu::Limits,
    memory_hints: &wgpu::MemoryHints,
) -> Result<(wgpu::Device, wgpu::Queue), String> {
    let experimental_features = features & wgpu::Features::all_experimental_mask();
    if !experimental_features.is_empty() {
        return Err(format!(
            "experimental features {experimental_features:?} are disallowed while ExperimentalFeatures::disabled()"
        ));
    }
    let available_features = adapter.features();
    let missing_features = features - available_features;
    if !missing_features.is_empty() {
        return Err(format!(
            "requested features are not supported by the adapter: {missing_features:?}"
        ));
    }
    let adapter_limits = adapter.limits();
    if !limits.check_limits(&adapter_limits) {
        return Err(format!(
            "requested limits exceed adapter limits: requested {limits:?}, adapter {adapter_limits:?}"
        ));
    }
    match adapter.get_info().backend {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        wgpu::Backend::Metal => open_device_with_hal_api::<wgpu::hal::api::Metal>(
            adapter,
            features,
            limits,
            memory_hints,
        ),
        #[cfg(target_os = "windows")]
        wgpu::Backend::Dx12 => open_device_with_hal_api::<wgpu::hal::api::Dx12>(
            adapter,
            features,
            limits,
            memory_hints,
        ),
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        wgpu::Backend::Vulkan => open_device_with_hal_api::<wgpu::hal::api::Vulkan>(
            adapter,
            features,
            limits,
            memory_hints,
        ),
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        wgpu::Backend::Gl => open_device_with_hal_api::<wgpu::hal::api::Gles>(
            adapter,
            features,
            limits,
            memory_hints,
        ),
        other => Err(format!(
            "HAL device creation is not implemented for the {other:?} backend"
        )),
    }
}

#[expect(
    unsafe_code,
    reason = "wgpu 27 creation from a platform HAL OpenDevice is an unsafe adapter interop"
)]
fn open_device_with_hal_api<A: wgpu::hal::Api>(
    adapter: &wgpu::Adapter,
    features: wgpu::Features,
    limits: &wgpu::Limits,
    memory_hints: &wgpu::MemoryHints,
) -> Result<(wgpu::Device, wgpu::Queue), String> {
    // SAFETY: `adapter` is a valid wgpu adapter created by the active instance; `as_hal`
    // returns `None` for a mismatched backend instead of manufacturing a handle.
    let hal_adapter = unsafe { adapter.as_hal::<A>() }
        .ok_or_else(|| format!("adapter has no {} HAL handle", A::VARIANT as u8))?;
    // SAFETY: the HAL adapter guard was produced by `as_hal::<A>()` for this adapter, and the
    // requested features/limits were intersected with `adapter.features()/limits()` above.
    let hal_device = {
        use wgpu::hal::Adapter as _;
        // SAFETY: `hal_adapter` dereferences to the live backend adapter for `A`; `features`
        // and `limits` were validated against the adapter before opening.
        unsafe { hal_adapter.open(features, limits, memory_hints) }
            .map_err(|error| format!("wgpu-hal adapter.open failed: {error:?}"))?
    };
    drop(hal_adapter);
    let descriptor = wgpu::DeviceDescriptor {
        label: Some("kerframe-render"),
        required_features: features,
        required_limits: limits.clone(),
        memory_hints: memory_hints.clone(),
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
    };
    // SAFETY: `hal_device` was opened from this exact adapter and its device was created with
    // `features`, which is a subset of the adapter's supported features; `descriptor` repeats
    // the same feature/limit set.
    unsafe { adapter.create_device_from_hal::<A>(hal_device, &descriptor) }
        .map_err(|error| format!("wgpu create_device_from_hal failed: {error}"))
}

const HW_ADAPTER_ATTEMPTS: [(wgpu::PowerPreference, bool); 3] = [
    (wgpu::PowerPreference::HighPerformance, false),
    (wgpu::PowerPreference::None, false),
    (wgpu::PowerPreference::None, true),
];
const SW_ADAPTER_ATTEMPTS: [(wgpu::PowerPreference, bool); 1] =
    [(wgpu::PowerPreference::None, true)];

fn adapter_attempts(force_software: bool) -> &'static [(wgpu::PowerPreference, bool)] {
    if force_software {
        &SW_ADAPTER_ATTEMPTS
    } else {
        &HW_ADAPTER_ATTEMPTS
    }
}

fn env_flag_enabled(name: &str) -> bool {
    parse_env_flag(std::env::var(name).ok().as_deref())
}

fn parse_env_flag(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        let trimmed = raw.trim();
        trimmed == "1"
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("yes")
    })
}

fn headless_instance(backends: wgpu::Backends) -> wgpu::Instance {
    let flags = if backends.contains(wgpu::Backends::DX12) {
        RenderDevice::dx12_instance_flags()
    } else {
        wgpu::InstanceFlags::default().with_env()
    };

    wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        flags,
        ..Default::default()
    })
}

fn preferred_backends() -> wgpu::Backends {
    if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else if cfg!(target_os = "windows") {
        wgpu::Backends::DX12
    } else {
        wgpu::Backends::VULKAN | wgpu::Backends::GL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dx12_instances_never_enable_process_wide_validation() {
        let flags = RenderDevice::dx12_instance_flags();

        assert!(!flags.intersects(
            wgpu::InstanceFlags::VALIDATION | wgpu::InstanceFlags::GPU_BASED_VALIDATION
        ));
    }

    #[test]
    fn preferred_backends_matches_host_platform() {
        let backends = preferred_backends();
        if cfg!(target_os = "macos") {
            assert!(backends.contains(wgpu::Backends::METAL));
        } else if cfg!(target_os = "windows") {
            assert_eq!(backends, wgpu::Backends::DX12);
        } else {
            assert!(backends.contains(wgpu::Backends::VULKAN));
        }
    }

    #[test]
    fn parse_env_flag_accepts_truthy_values_and_rejects_others() {
        for truthy in ["1", " 1 ", "true", "TRUE", "True", "yes", " YES "] {
            assert!(parse_env_flag(Some(truthy)), "expected truthy for {truthy}");
        }
        for falsy in ["", "0", "false", "no", "on", "2"] {
            assert!(!parse_env_flag(Some(falsy)), "expected falsy for {falsy}");
        }
        assert!(!parse_env_flag(None));
    }

    #[test]
    fn hal_device_creation_requests_supported_features_and_routes_device_lost()
    -> Result<(), Box<dyn std::error::Error>> {
        let backends = preferred_backends();
        let instance = headless_instance(backends);
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
            }))
        else {
            return Ok(());
        };
        let adapter_features = adapter.features();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reason_slot = Arc::new(std::sync::Mutex::new(None));
        let calls_handler = Arc::clone(&calls);
        let reason_handler = Arc::clone(&reason_slot);
        let handler: DeviceLostHandler = Arc::new(move |reason, message| {
            calls_handler.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut slot) = reason_handler.lock() {
                *slot = Some((reason, message));
            }
        });
        let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        let render_device = RenderDevice::from_adapter(
            &adapter,
            wgpu::Features::empty(),
            &limits,
            "hal-test",
            Some(handler),
        )?;
        assert!(
            render_device.info.name == adapter.get_info().name,
            "device must be created from the selected adapter"
        );
        assert_eq!(
            render_device
                .device
                .features()
                .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            adapter_features.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            "TEXTURE_FORMAT_16BIT_NORM must be requested exactly when supported"
        );
        assert_eq!(
            render_device
                .device
                .features()
                .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES),
            adapter_features.contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
        );
        // Trigger a real device-lost notification through the wgpu device callback.
        render_device.device.destroy();
        let deadline = crate::test_support::deadline(std::time::Duration::from_secs(3));
        while calls.load(Ordering::Relaxed) == 0 {
            let _ = render_device.device.poll(wgpu::PollType::Poll);
            if deadline.expired() {
                return Err("device-lost callback did not fire after destroy".into());
            }
            crate::test_support::pause(std::time::Duration::from_millis(5));
        }
        assert!(render_device.is_lost());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(
            reason_slot
                .lock()
                .map_err(|_| "handler mutex poisoned")?
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn export_device_without_handler_does_not_call_ui_recovery()
    -> Result<(), Box<dyn std::error::Error>> {
        let backends = preferred_backends();
        let instance = headless_instance(backends);
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
            }))
        else {
            return Ok(());
        };
        let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        // Isolated export / headless contexts pass no UI handler: losing them only marks the
        // context lost and never triggers the UI recovery/restart path.
        let render_device = RenderDevice::from_adapter(
            &adapter,
            wgpu::Features::empty(),
            &limits,
            "export-test",
            None,
        )?;
        render_device.device.destroy();
        let deadline = crate::test_support::deadline(std::time::Duration::from_secs(3));
        while !render_device.is_lost() {
            let _ = render_device.device.poll(wgpu::PollType::Poll);
            if deadline.expired() {
                return Err("isolated device lost flag did not update".into());
            }
            crate::test_support::pause(std::time::Duration::from_millis(5));
        }
        Ok(())
    }

    #[test]
    fn adapter_attempts_restricts_to_fallback_when_software_forced() {
        assert_eq!(
            adapter_attempts(true),
            &[(wgpu::PowerPreference::None, true)]
        );
        assert_eq!(
            adapter_attempts(false),
            &[
                (wgpu::PowerPreference::HighPerformance, false),
                (wgpu::PowerPreference::None, false),
                (wgpu::PowerPreference::None, true),
            ]
        );
    }

    #[test]
    fn desired_features_respects_backend_and_experimental_policy() {
        let metal = desired_features(wgpu::Backend::Metal);
        let dx12 = desired_features(wgpu::Backend::Dx12);
        let vulkan = desired_features(wgpu::Backend::Vulkan);
        assert!(metal.intersects(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM));
        assert!(dx12.intersects(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM));
        assert!(vulkan.intersects(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM));
        assert!(!metal.contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_WIN32));
        assert!(!dx12.contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_WIN32));
        if cfg!(target_os = "windows") {
            assert!(vulkan.contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_WIN32));
        } else {
            assert!(!vulkan.contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_WIN32));
        }
        for backend in [
            wgpu::Backend::Metal,
            wgpu::Backend::Dx12,
            wgpu::Backend::Vulkan,
            wgpu::Backend::Gl,
        ] {
            let features = desired_features(backend);
            assert!(
                (features & wgpu::Features::all_experimental_mask()).is_empty(),
                "desired features must not request experimental bits for {backend:?}"
            );
        }
    }

    #[test]
    fn tier2_p010_support_is_independent_from_nv12_format_support() {
        assert_eq!(
            tier2_support_flags(wgpu::Backend::Metal, true, false, true),
            (false, true),
            "P010 must not be gated on NV12 storage support"
        );
        assert_eq!(
            tier2_support_flags(wgpu::Backend::Dx12, false, true, true),
            (true, false),
            "P010 requires TEXTURE_FORMAT_16BIT_NORM"
        );
        assert_eq!(
            tier2_support_flags(wgpu::Backend::Dx12, true, true, false),
            (true, false)
        );
        assert_eq!(
            tier2_support_flags(wgpu::Backend::Gl, true, true, true),
            (false, false),
            "GL is not a Tier-2 backend"
        );
        assert_eq!(
            tier2_support_flags(wgpu::Backend::Vulkan, true, true, true),
            (true, true)
        );
    }

    #[test]
    fn explicit_shutdown_suppresses_destroyed_callback_but_not_live_loss()
    -> Result<(), Box<dyn std::error::Error>> {
        let backends = preferred_backends();
        let instance = headless_instance(backends);
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
            }))
        else {
            return Ok(());
        };
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_handler = Arc::clone(&calls);
        let handler: DeviceLostHandler = Arc::new(move |_reason, _message| {
            calls_handler.fetch_add(1, Ordering::Relaxed);
        });
        let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        let render_device = RenderDevice::from_adapter(
            &adapter,
            wgpu::Features::empty(),
            &limits,
            "teardown-test",
            Some(handler),
        )?;
        render_device.begin_shutdown();
        render_device.device.destroy();
        for _ in 0..20 {
            let _ = render_device.device.poll(wgpu::PollType::Poll);
            crate::test_support::pause(std::time::Duration::from_millis(2));
        }
        assert_eq!(
            calls.load(Ordering::Relaxed),
            0,
            "normal teardown Destroyed must not trigger recovery handler"
        );
        assert!(!render_device.is_lost());
        Ok(())
    }

    #[test]
    fn open_device_via_hal_validates_features_and_limits_before_opening()
    -> Result<(), Box<dyn std::error::Error>> {
        let backends = preferred_backends();
        let instance = headless_instance(backends);
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
            }))
        else {
            return Ok(());
        };
        let hints = wgpu::MemoryHints::Performance;
        let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        let experimental = open_device_via_hal(
            &adapter,
            wgpu::Features::EXPERIMENTAL_RAY_QUERY,
            &limits,
            &hints,
        );
        assert!(
            matches!(experimental, Err(ref error) if error.contains("experimental")),
            "experimental features must be rejected before HAL open: {experimental:?}"
        );
        let mut too_large = limits.clone();
        too_large.max_texture_dimension_2d = too_large.max_texture_dimension_2d.saturating_add(1);
        let bad_limits = open_device_via_hal(&adapter, wgpu::Features::empty(), &too_large, &hints);
        assert!(
            matches!(bad_limits, Err(ref error) if error.contains("limits exceed")),
            "adapter limits must be validated before HAL open: {bad_limits:?}"
        );
        // from_adapter rejects unsupported/experimental UI feature requests before opening.
        let rejected = RenderDevice::from_adapter(
            &adapter,
            wgpu::Features::EXPERIMENTAL_RAY_QUERY,
            &limits,
            "feature-test",
            None,
        );
        assert!(
            matches!(rejected.err(), Some(RenderError::DeviceRequest(ref error)) if error.contains("experimental")),
            "from_adapter must reject experimental UI features"
        );
        Ok(())
    }
}
