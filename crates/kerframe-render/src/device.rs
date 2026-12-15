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
}

impl RenderDevice {
    /// Creates a headless device using the preferred native backend for this platform.
    ///
    /// Backend selection: Metal on macOS, DX12/Vulkan on Windows, Vulkan/GLES on Linux/other.
    /// Adapter preference: high performance first, then power-neutral, then a software
    /// fallback adapter so headless CI environments still work.
    ///
    /// `Features::TEXTURE_FORMAT_16BIT_NORM` is requested whenever the chosen adapter supports
    /// it so P010 planes can upload directly as `R16Unorm`/`Rg16Unorm` with hardware bilinear
    /// chroma. Devices provided from outside (e.g. `iced_wgpu`) without the feature take the
    /// `R16Uint`/`Rg16Uint` shader fallback instead.
    pub fn new_headless() -> Result<Self, RenderError> {
        let backends = preferred_backends();
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::default()
        });

        let mut last_error = String::new();
        let attempts = [
            (wgpu::PowerPreference::HighPerformance, false),
            (wgpu::PowerPreference::None, false),
            (wgpu::PowerPreference::None, true),
        ];
        let mut adapter = None;
        for (power_preference, force_fallback_adapter) in attempts {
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
        let required_features = adapter.features() & wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kerframe-render-headless"),
            required_features,
            required_limits,
            memory_hints: wgpu::MemoryHints::Performance,
            ..wgpu::DeviceDescriptor::default()
        }))
        .map_err(|error| RenderError::DeviceRequest(error.to_string()))?;

        tracing::info!(
            adapter = %info.name,
            backend = ?info.backend,
            device_type = ?info.device_type,
            p010_unorm = device
                .features()
                .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            "created headless render device"
        );
        Ok(Self {
            device,
            queue,
            info,
        })
    }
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
