//! Connect a window with a renderer.
use crate::core::Color;
use crate::graphics::color;
use crate::graphics::compositor;
use crate::graphics::error;
use crate::graphics::{self, Shell, Viewport};
use crate::settings::{self, Settings};
use crate::{Engine, Renderer};

/// A window graphics backend for iced powered by `wgpu`.
pub struct Compositor {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    engine: Engine,
    settings: Settings,
}

/// A compositor error.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// The surface creation failed.
    #[error("the surface creation failed: {0}")]
    SurfaceCreationFailed(#[from] wgpu::CreateSurfaceError),
    /// The surface is not compatible.
    #[error("the surface is not compatible")]
    IncompatibleSurface,
    /// No adapter was found for the options requested.
    #[error("no adapter was found for the options requested: {0:?}")]
    NoAdapterFound(String),
    /// No device request succeeded.
    #[error("no device request succeeded: {0:?}")]
    RequestDeviceFailed(Vec<(wgpu::Limits, wgpu::RequestDeviceError)>),
    /// The host-provided device factory failed.
    #[error("device factory failed: {0}")]
    DeviceFactoryFailed(String),
    /// The selected adapter supports none of the compositor UI limits sets.
    #[error("the selected adapter does not support any required UI limits")]
    UnsupportedUILimits,
}

const UI_MAX_BIND_GROUPS: u32 = 2;
const UI_MAX_NON_SAMPLER_BINDINGS: u32 = 2048;

fn with_ui_limits(limits: wgpu::Limits) -> wgpu::Limits {
    wgpu::Limits {
        max_bind_groups: UI_MAX_BIND_GROUPS,
        max_non_sampler_bindings: UI_MAX_NON_SAMPLER_BINDINGS,
        ..limits
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn ui_limits_candidates(_adapter_limits: &wgpu::Limits) -> [wgpu::Limits; 2] {
    [
        with_ui_limits(wgpu::Limits::default()),
        with_ui_limits(wgpu::Limits::downlevel_defaults()),
    ]
}

#[cfg(target_arch = "wasm32")]
fn ui_limits_candidates(adapter_limits: &wgpu::Limits) -> [wgpu::Limits; 1] {
    [with_ui_limits(
        wgpu::Limits::downlevel_webgl2_defaults().using_resolution(*adapter_limits),
    )]
}

fn supported_ui_limits(adapter_limits: &wgpu::Limits) -> Vec<wgpu::Limits> {
    ui_limits_candidates(adapter_limits)
        .into_iter()
        .filter(|limits| limits.check_limits(adapter_limits))
        .collect()
}

fn select_ui_limits(adapter_limits: &wgpu::Limits) -> Option<wgpu::Limits> {
    supported_ui_limits(adapter_limits).into_iter().next()
}

fn ui_required_features() -> wgpu::Features {
    wgpu::Features::empty()
}

impl From<Error> for graphics::Error {
    fn from(error: Error) -> Self {
        Self::GraphicsAdapterNotFound {
            backend: "wgpu",
            reason: error::Reason::RequestFailed(error.to_string()),
        }
    }
}

impl Compositor {
    /// Requests a new [`Compositor`] with the given [`Settings`].
    ///
    /// Returns `None` if no compatible graphics adapter could be found.
    pub async fn request<W: compositor::Window>(
        settings: Settings,
        compatible_window: Option<W>,
        shell: Shell,
    ) -> Result<Self, Error> {
        let hooks = crate::hooks::current_hooks();
        let flags = hooks
            .dx12_flags
            .filter(|_| settings.backends.contains(wgpu::Backends::DX12))
            .unwrap_or_else(|| {
                if cfg!(feature = "strict-assertions") {
                    wgpu::InstanceFlags::debugging()
                } else {
                    wgpu::InstanceFlags::empty()
                }
                .with_env()
            });
        let instance = wgpu::util::new_instance_with_webgpu_detection(
            &wgpu::InstanceDescriptor {
                backends: settings.backends,
                flags,
                ..Default::default()
            },
        )
        .await;

        log::info!("{settings:#?}");

        #[cfg(not(target_arch = "wasm32"))]
        if log::max_level() >= log::LevelFilter::Info {
            let available_adapters: Vec<_> = instance
                .enumerate_adapters(settings.backends)
                .iter()
                .map(wgpu::Adapter::get_info)
                .collect();
            log::info!("Available adapters: {available_adapters:#?}");
        }

        #[allow(unsafe_code)]
        let compatible_surface = compatible_window
            .and_then(|window| instance.create_surface(window).ok());

        let adapter = request_adapter_with_policy(
            &instance,
            compatible_surface.as_ref(),
            settings.backends,
            &hooks.adapter_policy,
        )
        .await?;

        log::info!("Selected: {:#?}", adapter.get_info());

        let (format, alpha_mode) = compatible_surface
            .as_ref()
            .and_then(|surface| {
                let capabilities = surface.get_capabilities(&adapter);

                let formats = capabilities.formats.iter().copied();

                log::info!("Available formats: {formats:#?}");

                let mut formats = formats.filter(|format| {
                    format.required_features() == wgpu::Features::empty()
                });

                let format = if color::GAMMA_CORRECTION {
                    formats.find(wgpu::TextureFormat::is_srgb)
                } else {
                    formats.find(|format| !wgpu::TextureFormat::is_srgb(format))
                };

                let format = format.or_else(|| {
                    log::warn!("No format found!");

                    capabilities.formats.first().copied()
                });

                let alpha_modes = capabilities.alpha_modes;

                log::info!("Available alpha modes: {alpha_modes:#?}");

                let preferred_alpha = if alpha_modes
                    .contains(&wgpu::CompositeAlphaMode::PostMultiplied)
                {
                    wgpu::CompositeAlphaMode::PostMultiplied
                } else if alpha_modes
                    .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
                {
                    wgpu::CompositeAlphaMode::PreMultiplied
                } else {
                    wgpu::CompositeAlphaMode::Auto
                };

                format.zip(Some(preferred_alpha))
            })
            .ok_or(Error::IncompatibleSurface)?;

        log::info!(
            "Selected format: {format:?} with alpha mode: {alpha_mode:?}"
        );

        let adapter_limits = adapter.limits();
        let ui_features = ui_required_features();

        if let Some(factory) = hooks.device_factory.as_ref() {
            let ui_limits = select_ui_limits(&adapter_limits)
                .ok_or(Error::UnsupportedUILimits)?;
            let (device, queue) = factory(
                &instance,
                &adapter,
                ui_features,
                ui_limits,
            )
            .map_err(Error::DeviceFactoryFailed)?;
            let engine = Engine::new(
                &adapter,
                device,
                queue,
                format,
                settings.antialiasing,
                shell,
            );
            return Ok(Compositor {
                instance,
                adapter,
                format,
                alpha_mode,
                engine,
                settings,
            });
        }

        let supported_limits = supported_ui_limits(&adapter_limits);
        if supported_limits.is_empty() {
            return Err(Error::UnsupportedUILimits);
        }
        let mut errors = Vec::new();

        for required_limits in supported_limits {
            let result = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    label: Some(
                        "iced_wgpu::window::compositor device descriptor",
                    ),
                    required_features: ui_features,
                    required_limits: required_limits.clone(),
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                    trace: wgpu::Trace::Off,
                    experimental_features: wgpu::ExperimentalFeatures::disabled(
                    ),
                })
                .await;

            match result {
                Ok((device, queue)) => {
                    let engine = Engine::new(
                        &adapter,
                        device,
                        queue,
                        format,
                        settings.antialiasing,
                        shell,
                    );

                    return Ok(Compositor {
                        instance,
                        adapter,
                        format,
                        alpha_mode,
                        engine,
                        settings,
                    });
                }
                Err(error) => {
                    errors.push((required_limits, error));
                }
            }
        }

        Err(Error::RequestDeviceFailed(errors))
    }
}

async fn request_adapter_with_policy(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
    backends: wgpu::Backends,
    policy: &crate::hooks::AdapterPolicy,
) -> Result<wgpu::Adapter, Error> {
    if matches!(policy, crate::hooks::AdapterPolicy::SoftwareFallback) {
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::None,
            compatible_surface: surface,
            force_fallback_adapter: true,
        };
        if let Ok(adapter) = instance.request_adapter(&options).await {
            return Ok(adapter);
        }
        // A failed forced-software request is not a policy warning yet: the enumerated
        // surface-compatible adapter list gets a chance to resolve a CPU adapter under the
        // original SoftwareFallback policy first.
    }

    let surface_supported = |adapter: &wgpu::Adapter| {
        surface.is_none_or(|surface| adapter.is_surface_supported(surface))
    };
    let mut compatible: Vec<wgpu::Adapter> = instance
        .enumerate_adapters(backends)
        .into_iter()
        .filter(surface_supported)
        .collect();

    let infos: Vec<wgpu::AdapterInfo> = compatible
        .iter()
        .map(wgpu::Adapter::get_info)
        .collect();
    let (selected, warning) = crate::hooks::choose_adapter_index(&infos, policy);
    if let Some(warning) = warning {
        log::warn!("{warning}");
    }
    if let Some(index) = selected
        && index < compatible.len()
    {
        return Ok(compatible.swap_remove(index));
    }

    let mut last_error = String::new();
    for (power_preference, force_fallback_adapter) in [
        (wgpu::PowerPreference::HighPerformance, false),
        (wgpu::PowerPreference::None, false),
        (wgpu::PowerPreference::None, true),
    ] {
        let options = wgpu::RequestAdapterOptions {
            power_preference,
            compatible_surface: surface,
            force_fallback_adapter,
        };
        match instance.request_adapter(&options).await {
            Ok(adapter) => return Ok(adapter),
            Err(error) => last_error = error.to_string(),
        }
    }
    Err(Error::NoAdapterFound(format!(
        "policy={policy:?}: {last_error}"
    )))
}

/// Creates a [`Compositor`] with the given [`Settings`] and window.
pub async fn new<W: compositor::Window>(
    settings: Settings,
    compatible_window: W,
    shell: Shell,
) -> Result<Compositor, Error> {
    Compositor::request(settings, Some(compatible_window), shell).await
}

/// Presents the given primitives with the given [`Compositor`].
pub fn present(
    renderer: &mut Renderer,
    surface: &mut wgpu::Surface<'static>,
    viewport: &Viewport,
    background_color: Color,
    on_pre_present: impl FnOnce(),
) -> Result<(), compositor::SurfaceError> {
    let lost = crate::hooks::device_loss_hook();
    let device_lost = || lost.as_ref().is_some_and(|check| check());
    if device_lost() {
        return Ok(());
    }

    match surface.get_current_texture() {
        Ok(frame) => {
            let view = &frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());

            let _submission = renderer.present(
                Some(background_color),
                frame.texture.format(),
                view,
                viewport,
            );

            on_pre_present();
            if device_lost() {
                // wgpu 27 also panics in SurfaceTexture::drop on a lost device.
                // Keep this last frame until process exit during recovery.
                std::mem::forget(frame);
                return Ok(());
            }

            frame.present();
            crate::hooks::notify_post_present();

            Ok(())
        }
        Err(error) => match error {
            wgpu::SurfaceError::Timeout => {
                Err(compositor::SurfaceError::Timeout)
            }
            wgpu::SurfaceError::Outdated => {
                Err(compositor::SurfaceError::Outdated)
            }
            wgpu::SurfaceError::Lost => Err(compositor::SurfaceError::Lost),
            wgpu::SurfaceError::OutOfMemory => {
                Err(compositor::SurfaceError::OutOfMemory)
            }
            wgpu::SurfaceError::Other => Err(compositor::SurfaceError::Other),
        },
    }
}

impl graphics::Compositor for Compositor {
    type Renderer = Renderer;
    type Surface = wgpu::Surface<'static>;

    async fn with_backend(
        settings: graphics::Settings,
        _display: impl compositor::Display,
        compatible_window: impl compositor::Window,
        shell: Shell,
        backend: Option<&str>,
    ) -> Result<Self, graphics::Error> {
        match backend {
            None | Some("wgpu") => {
                let mut settings = Settings::from(settings);

                let hooks = crate::hooks::current_hooks();
                let explicit = wgpu::Backends::from_env();
                if let Some(backends) = explicit.or(hooks.default_backends)
                {
                    settings.backends = backends;
                }

                if let Some(present_mode) = settings::present_mode_from_env() {
                    settings.present_mode = present_mode;
                }

                let window = std::sync::Arc::new(compatible_window);
                let mut result = new(settings, window.clone(), shell.clone()).await;
                if let (Err(error), None, Some(fallback)) =
                    (&result, explicit, hooks.fallback_backend)
                {
                    log::warn!(
                        "{:?} initialization failed: {error}; retrying with {fallback:?}",
                        settings.backends
                    );
                    settings.backends = fallback;
                    result = new(settings, window, shell).await;
                }
                if let (Err(error), Some(report)) = (&result, hooks.on_init_error) {
                    report(error.to_string());
                }
                Ok(result?)
            }
            Some(backend) => Err(graphics::Error::GraphicsAdapterNotFound {
                backend: "wgpu",
                reason: error::Reason::DidNotMatch {
                    preferred_backend: backend.to_owned(),
                },
            }),
        }
    }

    fn create_renderer(&self) -> Self::Renderer {
        Renderer::new(
            self.engine.clone(),
            self.settings.default_font,
            self.settings.default_text_size,
        )
    }

    fn create_surface<W: compositor::Window + Clone>(
        &mut self,
        window: W,
        width: u32,
        height: u32,
    ) -> Self::Surface {
        #[cfg(target_os = "macos")]
        let handle = window.clone();
        if let Some(bound) = crate::hooks::current_hooks().window_bound {
            bound(&window);
        }
        let mut surface = self
            .instance
            .create_surface(window)
            .expect("Create surface");

        if width > 0 && height > 0 {
            self.configure_surface(&mut surface, width, height);
        }

        #[cfg(target_os = "macos")]
        if let Some(ready) = crate::hooks::current_hooks().surface_ready {
            ready(&handle);
        }

        surface
    }

    fn configure_surface(
        &mut self,
        surface: &mut Self::Surface,
        width: u32,
        height: u32,
    ) {
        if crate::hooks::device_loss_hook().is_some_and(|check| check()) {
            return;
        }
        surface.configure(
            &self.engine.device,
            &wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: self.format,
                present_mode: wgpu::PresentMode::Fifo,
                width,
                height,
                alpha_mode: self.alpha_mode,
                view_formats: vec![],
                desired_maximum_frame_latency: 1,
            },
        );
    }

    fn information(&self) -> compositor::Information {
        let information = self.adapter.get_info();

        compositor::Information {
            adapter: information.name,
            backend: format!("{:?}", information.backend),
        }
    }

    fn present(
        &mut self,
        renderer: &mut Self::Renderer,
        surface: &mut Self::Surface,
        viewport: &Viewport,
        background_color: Color,
        on_pre_present: impl FnOnce(),
    ) -> Result<(), compositor::SurfaceError> {
        present(
            renderer,
            surface,
            viewport,
            background_color,
            on_pre_present,
        )
    }

    fn screenshot(
        &mut self,
        renderer: &mut Self::Renderer,
        viewport: &Viewport,
        background_color: Color,
    ) -> Vec<u8> {
        renderer.screenshot(viewport, background_color)
    }
}


#[cfg(test)]
mod tests {
    use super::{
        UI_MAX_BIND_GROUPS, UI_MAX_NON_SAMPLER_BINDINGS, select_ui_limits,
        supported_ui_limits, ui_required_features,
    };

    #[test]
    fn ui_limits_select_first_supported_set_and_keep_ui_features_empty() {
        assert_eq!(ui_required_features(), wgpu::Features::empty());

        let full = wgpu::Limits::default();
        let supported = supported_ui_limits(&full);
        assert_eq!(supported.len(), 2, "modern adapter supports both UI sets");
        let selected = select_ui_limits(&full).ok_or("full limits select a set").unwrap();
        assert_eq!(selected.max_bind_groups, UI_MAX_BIND_GROUPS);
        assert_eq!(
            selected.max_non_sampler_bindings,
            UI_MAX_NON_SAMPLER_BINDINGS
        );
        assert_eq!(
            selected,
            wgpu::Limits {
                max_bind_groups: UI_MAX_BIND_GROUPS,
                max_non_sampler_bindings: UI_MAX_NON_SAMPLER_BINDINGS,
                ..wgpu::Limits::default()
            },
            "default limits must be chosen first when supported"
        );

        // Only downlevel limits are supported by this synthetic adapter.
        let downlevel = wgpu::Limits::downlevel_defaults();
        let selected = select_ui_limits(&downlevel).ok_or("downlevel limits select a set").unwrap();
        assert_eq!(
            selected,
            wgpu::Limits {
                max_bind_groups: UI_MAX_BIND_GROUPS,
                max_non_sampler_bindings: UI_MAX_NON_SAMPLER_BINDINGS,
                ..wgpu::Limits::downlevel_defaults()
            },
            "downlevel defaults must be used when default limits do not fit"
        );
        assert_eq!(
            supported_ui_limits(&downlevel).len(),
            1,
            "default set must be filtered out on a downlevel-only adapter"
        );

        let too_few_bind_groups = wgpu::Limits {
            max_bind_groups: UI_MAX_BIND_GROUPS - 1,
            ..wgpu::Limits::downlevel_defaults()
        };
        assert!(select_ui_limits(&too_few_bind_groups).is_none());
        let too_few_bindings = wgpu::Limits {
            max_non_sampler_bindings: UI_MAX_NON_SAMPLER_BINDINGS - 1,
            ..wgpu::Limits::downlevel_defaults()
        };
        assert!(select_ui_limits(&too_few_bindings).is_none());
        let too_small_texture = wgpu::Limits {
            max_texture_dimension_2d: 1024,
            ..wgpu::Limits::downlevel_defaults()
        };
        assert!(select_ui_limits(&too_small_texture).is_none());
        assert!(supported_ui_limits(&too_small_texture).is_empty());
    }
}
