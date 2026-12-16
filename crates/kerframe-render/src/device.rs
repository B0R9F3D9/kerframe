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

use crate::error::RenderError;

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
}

impl RenderDevice {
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
        let backends = wgpu::Backends::from_env().unwrap_or_else(preferred_backends);
        let force_software = env_flag_enabled("KERFRAME_FORCE_SOFTWARE_ADAPTER");
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::default()
        });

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

        let info = adapter.get_info();
        let required_limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        let desired_features = wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
            | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
        let required_features = adapter.features() & desired_features;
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

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kerframe-render-headless"),
            required_features,
            required_limits,
            memory_hints: wgpu::MemoryHints::Performance,
            ..wgpu::DeviceDescriptor::default()
        }))
        .map_err(|error| RenderError::DeviceRequest(error.to_string()))?;

        device.on_uncaptured_error(std::sync::Arc::new(|error: wgpu::Error| {
            tracing::error!(error = %error, "wgpu uncaptured GPU error");
        }));
        device.set_device_lost_callback(|reason, message| {
            tracing::error!(?reason, %message, "wgpu GPU device lost");
        });

        tracing::info!(
            adapter = %info.name,
            backend = ?info.backend,
            device_type = ?info.device_type,
            p010_unorm = device
                .features()
                .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            nv12_storage_supported,
            p010_storage_supported,
            "created headless render device"
        );
        Ok(Self {
            device,
            queue,
            info,
            nv12_storage_supported,
            p010_storage_supported,
        })
    }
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

fn preferred_backends() -> wgpu::Backends {
    if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else if cfg!(target_os = "windows") {
        wgpu::Backends::DX12 | wgpu::Backends::VULKAN
    } else {
        wgpu::Backends::VULKAN | wgpu::Backends::GL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferred_backends_matches_host_platform() {
        let backends = preferred_backends();
        if cfg!(target_os = "macos") {
            assert!(backends.contains(wgpu::Backends::METAL));
        } else if cfg!(target_os = "windows") {
            assert!(backends.contains(wgpu::Backends::DX12));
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
}
