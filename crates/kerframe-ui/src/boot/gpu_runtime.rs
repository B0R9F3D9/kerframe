//! Shared GUI GPU runtime: `iced_wgpu` hooks, device factory bridge and `DeviceLost` monitor.

use std::sync::{Arc, Mutex, PoisonError};

use kerframe_core::settings::GpuAdapterPolicy;
use kerframe_render::GpuContext;
use std::time::Duration;
use tokio::sync::Notify;

/// Device-lost information delivered to the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceLostInfo {
    pub reason: String,
    pub message: String,
}

/// Composition-root callback invoked once when the UI GPU device is lost (writes the crash /
/// recovery dump and decides whether the process should be restarted).
pub type DeviceLostHandler = Arc<dyn Fn(&DeviceLostInfo) + Send + Sync>;

/// Shared slot filled by the `iced_wgpu` `DeviceFactory` once a surface-compatible adapter has
/// been selected and the shared `wgpu::Device`/`Queue` created.
#[derive(Default)]
pub struct GpuContextSlot {
    window: Mutex<std::sync::Weak<winit::window::Window>>,
    state: Mutex<Option<Result<Arc<GpuContext>, String>>>,
    notify: Notify,
}

fn display_interval(millihertz: Option<u32>) -> Duration {
    let Some(rate) = millihertz.filter(|rate| *rate > 0) else {
        return kerframe_session::DEFAULT_VSYNC_INTERVAL;
    };

    Duration::from_nanos(1_000_000_000_000_u64.div_ceil(u64::from(rate)))
}

impl GpuContextSlot {
    pub(crate) fn frame_interval(&self) -> Duration {
        let window = self
            .window
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade();
        let mhz = window
            .and_then(|w| w.current_monitor())
            .and_then(|m| m.refresh_rate_millihertz());

        display_interval(mhz)
    }

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(&self, result: Result<Arc<GpuContext>, String>) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
        self.notify.notify_waiters();
    }

    /// Returns the created context, waiting asynchronously until the factory publishes it.
    pub async fn wait(&self) -> Result<Arc<GpuContext>, String> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // Register interest before checking the stored state: `notify_waiters()` does not
            // retain a permit, so enabling first closes the publish/check race.
            notified.as_mut().enable();
            if let Some(result) = self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
            {
                return result;
            }
            notified.await;
        }
    }

    #[must_use]
    pub fn current(&self) -> Option<Arc<GpuContext>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .cloned()
    }
}

/// Stored device-lost event. The event stays available to every waiter and late subscriber
/// until the UI handles it, so an early `application.run()` error cannot drop the only report.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StoredDeviceLost {
    id: u64,
    info: DeviceLostInfo,
}

#[derive(Default)]
struct DeviceLostState {
    reported: bool,
    event: Option<StoredDeviceLost>,
    next_id: u64,
}

/// Listener for UI device loss; the subscription wakes the UI without polling.
#[derive(Default)]
pub struct DeviceLostMonitor {
    state: Mutex<DeviceLostState>,
    notify: Notify,
}

impl DeviceLostMonitor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the first device-lost report and wakes every current and future waiter. Repeated
    /// callbacks from the same loss are ignored so the recovery handler runs exactly once.
    pub fn report(&self, reason: String, message: String) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.reported {
                return;
            }
            state.reported = true;
            state.next_id = state.next_id.wrapping_add(1).max(1);
            state.event = Some(StoredDeviceLost {
                id: state.next_id,
                info: DeviceLostInfo { reason, message },
            });
        }
        self.notify.notify_waiters();
    }

    #[must_use]
    pub fn pending(&self) -> Option<DeviceLostInfo> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .event
            .as_ref()
            .map(|stored| stored.info.clone())
    }

    /// Removes and returns the pending unhandled device-lost report, if any. The UI calls this
    /// after processing `Message::DeviceLost`; post-run recovery uses it when the event loop
    /// exited before the message was handled.
    pub fn take_pending(&self) -> Option<DeviceLostInfo> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .event
            .take()
            .map(|stored| stored.info)
    }

    /// Marks the pending report handled so late subscribers do not replay it.
    pub fn acknowledge(&self, info: &DeviceLostInfo) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .event
            .as_ref()
            .is_some_and(|stored| &stored.info == info)
        {
            state.event = None;
        }
    }

    /// Waits for a stored device-lost event whose id differs from `last_seen`, waking all
    /// waiters through broadcast notification without polling.
    pub(crate) async fn wait_event_after(&self, last_seen: Option<u64>) -> (u64, DeviceLostInfo) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(stored) = state.event.as_ref()
                    && Some(stored.id) != last_seen
                {
                    return (stored.id, stored.info.clone());
                }
            }
            notified.await;
        }
    }

    /// Waits until a device-lost report is available and returns a copy without consuming it.
    pub async fn wait_event(&self) -> DeviceLostInfo {
        self.wait_event_after(None).await.1
    }
}

/// Maps the persisted hardware adapter policy onto the neutral `iced_wgpu` hook policy.
#[must_use]
pub fn map_adapter_policy(policy: &GpuAdapterPolicy) -> iced_wgpu::hooks::AdapterPolicy {
    match policy {
        GpuAdapterPolicy::AutoHighPerformance => {
            iced_wgpu::hooks::AdapterPolicy::AutoHighPerformance
        }
        GpuAdapterPolicy::AdapterId {
            vendor_id,
            device_id,
            name,
        } => iced_wgpu::hooks::AdapterPolicy::AdapterId {
            vendor_id: *vendor_id,
            device_id: *device_id,
            name: name.clone(),
        },
        GpuAdapterPolicy::SoftwareFallback => iced_wgpu::hooks::AdapterPolicy::SoftwareFallback,
    }
}

static BOOT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub fn start_boot_timer() {
    BOOT.get_or_init(std::time::Instant::now);
}

pub fn since_start_ms() -> u128 {
    BOOT.get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis()
}

/// Installs the GUI hooks for one editor run; dropping the guard clears them.
#[must_use]
pub fn install_gpu_hooks(
    policy: &GpuAdapterPolicy,
    slot: Arc<GpuContextSlot>,
    monitor: &Arc<DeviceLostMonitor>,
) -> iced_wgpu::HooksGuard {
    let adapter_policy = map_adapter_policy(policy);
    let factory_slot = Arc::clone(&slot);
    let factory_monitor = Arc::clone(monitor);
    let factory: iced_wgpu::DeviceFactory = Arc::new(
        move |instance, adapter, ui_features, ui_limits| {
            let started = std::time::Instant::now();
            let info = adapter.get_info();
            let _ = instance;
            if info.device_type == wgpu::DeviceType::Cpu {
                tracing::warn!(adapter = ?info.name, backend = ?info.backend,
                    "CPU rendering selected; preview may be slow. Check GPU drivers and adapter settings");
            }
            tracing::debug!(
                adapter = ?info.name,
                vendor = %format_args!("{:#06x}",info.vendor),
                device = %format_args!("{:#06x}",info.device),
                backend = ?info.backend,
                device_type = ?info.device_type,
                "iced_wgpu selected surface-compatible adapter; creating shared GpuContext"
            );
            let lost_monitor = Arc::clone(&factory_monitor);
            let on_lost: kerframe_render::device::DeviceLostHandler =
                Arc::new(move |reason, message| {
                    lost_monitor.report(format!("{reason:?}"), message);
                });
            let result = GpuContext::from_adapter(adapter, ui_features, &ui_limits, Some(on_lost));
            match result {
                Ok(context) => {
                    tracing::info!(
                        adapter = ?info.name,
                        vendor = %format_args!("{:#06x}",info.vendor),
                        device = %format_args!("{:#06x}",info.device),
                        backend = ?info.backend,
                        driver = ?info.driver_info,
                        elapsed_ms = started.elapsed().as_millis(),
                        since_start_ms = since_start_ms(),
                        "gpu_ready"
                    );
                    let context = Arc::new(context);
                    factory_slot.publish(Ok(Arc::clone(&context)));
                    Ok((context.device().clone(), context.queue().clone()))
                }
                Err(error) => Err(error.to_string()),
            }
        },
    );
    let error_slot = Arc::clone(&slot);
    let first = std::sync::atomic::AtomicBool::new(true);
    let loss_slot = Arc::clone(&slot);
    let window_slot = Arc::clone(&slot);
    let post_present: iced_wgpu::PostPresentHook = Arc::new(move || {
        if first.swap(false, std::sync::atomic::Ordering::Relaxed) {
            let since_start_ms = since_start_ms();
            if since_start_ms > 500 {
                tracing::warn!(since_start_ms, slow_boot = true, "first_frame_presented");
            } else {
                tracing::info!(since_start_ms, "first_frame_presented");
            }
        }
        if let Some(context) = slot.current() {
            context.record_presented();
        }
    });
    iced_wgpu::hooks::set_hooks(iced_wgpu::CompositorHooks {
        window_bound: Some(Arc::new(move |handle| {
            if let Some(window) = handle.downcast_ref::<Arc<winit::window::Window>>() {
                *window_slot
                    .window
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(window);
            }
        })),
        dx12_flags: Some(kerframe_render::RenderDevice::dx12_instance_flags()),
        is_device_lost: Some(Arc::new(move || {
            loss_slot.current().is_some_and(|gpu| gpu.is_lost())
        })),
        default_backends: Some(editor_backends()),
        fallback_backend: cfg!(target_os = "windows").then_some(wgpu::Backends::VULKAN),
        on_init_error: Some(Arc::new(move |message| {
            if cfg!(target_os = "linux") && std::env::var_os("WGPU_BACKEND").is_none() {
                tracing::error!(%message, "Vulkan initialization failed. Check your Vulkan driver or try WGPU_BACKEND=gl. NVIDIA EGL may crash on Wayland during shutdown");
            }
            error_slot.publish(Err(message));
        })),
        adapter_policy,
        device_factory: Some(factory),
        post_present: Some(post_present),
        #[cfg(target_os = "macos")]
        surface_ready: Some(crate::boot::platform::surface_ready),
    })
}

// Each enabled backend initializes native driver state even when another adapter wins.
fn editor_backends() -> wgpu::Backends {
    if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else if cfg!(target_os = "windows") {
        wgpu::Backends::DX12
    } else if cfg!(target_os = "linux") {
        wgpu::Backends::VULKAN
    } else {
        wgpu::Backends::PRIMARY
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn display_interval_preserves_fractional_refresh_and_defaults_to_sixty_hz() {
        assert_eq!(
            super::display_interval(None),
            Duration::from_nanos(16_666_667)
        );
        assert_eq!(
            super::display_interval(Some(0)),
            super::display_interval(None)
        );
        assert_eq!(
            super::display_interval(Some(59_940)),
            Duration::from_nanos(16_683_351)
        );
        assert_eq!(
            super::display_interval(Some(360_000)),
            Duration::from_nanos(2_777_778)
        );
    }

    #[test]
    fn editor_uses_native_backend_only() {
        let backends = super::editor_backends();
        #[cfg(target_os = "linux")]
        assert_eq!(backends, wgpu::Backends::VULKAN);
        #[cfg(target_os = "windows")]
        assert_eq!(backends, wgpu::Backends::DX12);
        #[cfg(target_os = "macos")]
        assert_eq!(backends, wgpu::Backends::METAL);
        assert!(!backends.is_empty());
    }

    use std::sync::Arc;
    use std::time::Duration;

    use super::{
        DeviceLostInfo, DeviceLostMonitor, GpuContextSlot, install_gpu_hooks, map_adapter_policy,
    };
    use kerframe_core::settings::GpuAdapterPolicy;

    #[test]
    fn adapter_policy_mapping_preserves_id_and_software_fallback() {
        assert_eq!(
            map_adapter_policy(&GpuAdapterPolicy::AutoHighPerformance),
            iced_wgpu::hooks::AdapterPolicy::AutoHighPerformance
        );
        assert_eq!(
            map_adapter_policy(&GpuAdapterPolicy::SoftwareFallback),
            iced_wgpu::hooks::AdapterPolicy::SoftwareFallback
        );
        assert_eq!(
            map_adapter_policy(&GpuAdapterPolicy::AdapterId {
                vendor_id: 0x10de,
                device_id: 0x2204,
                name: "RTX".to_owned(),
            }),
            iced_wgpu::hooks::AdapterPolicy::AdapterId {
                vendor_id: 0x10de,
                device_id: 0x2204,
                name: "RTX".to_owned(),
            }
        );
    }

    #[tokio::test]
    async fn gpu_context_slot_broadcasts_and_keeps_state_for_late_waiters()
    -> Result<(), Box<dyn std::error::Error>> {
        let slot = Arc::new(GpuContextSlot::new());
        let first_slot = Arc::clone(&slot);
        let second_slot = Arc::clone(&slot);
        let first = tokio::spawn(async move { first_slot.wait().await });
        let second = tokio::spawn(async move { second_slot.wait().await });
        tokio::task::yield_now().await;
        slot.publish(Err("no adapter".to_owned()));
        for waiter in [first, second] {
            let result = tokio::time::timeout(Duration::from_secs(2), waiter)
                .await
                .map_err(|_| "slot waiter timed out")?
                .map_err(|_| "slot waiter panicked")?;
            assert_eq!(result.err().as_deref(), Some("no adapter"));
        }
        // A late subscriber immediately sees the stored result without another publish.
        let late = tokio::time::timeout(Duration::from_secs(2), slot.wait())
            .await
            .map_err(|_| "late slot waiter timed out")?;
        assert_eq!(late.err().as_deref(), Some("no adapter"));
        assert!(slot.current().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn device_lost_monitor_broadcasts_stores_event_and_ignores_duplicates()
    -> Result<(), Box<dyn std::error::Error>> {
        let monitor = Arc::new(DeviceLostMonitor::new());
        let first_monitor = Arc::clone(&monitor);
        let second_monitor = Arc::clone(&monitor);
        let first = tokio::spawn(async move { first_monitor.wait_event().await });
        let second = tokio::spawn(async move { second_monitor.wait_event().await });
        tokio::task::yield_now().await;
        monitor.report("Lost".to_owned(), "device removed".to_owned());
        let expected = DeviceLostInfo {
            reason: "Lost".to_owned(),
            message: "device removed".to_owned(),
        };
        for waiter in [first, second] {
            let info = tokio::time::timeout(Duration::from_secs(2), waiter)
                .await
                .map_err(|_| "device lost waiter timed out")?
                .map_err(|_| "device lost waiter panicked")?;
            assert_eq!(info, expected);
        }
        // Late subscriber sees the stored report; duplicates do not replace it.
        monitor.report("Lost".to_owned(), "duplicate callback".to_owned());
        let late = tokio::time::timeout(Duration::from_secs(2), monitor.wait_event())
            .await
            .map_err(|_| "late device lost waiter timed out")?;
        assert_eq!(late, expected);
        assert_eq!(monitor.pending().as_ref(), Some(&expected));
        assert_eq!(monitor.take_pending(), Some(expected));
        assert!(monitor.pending().is_none());
        assert!(monitor.take_pending().is_none());
        // The monitor latches the first report for the lifetime of the run.
        monitor.report("Lost".to_owned(), "after handling".to_owned());
        assert!(monitor.pending().is_none());
        Ok(())
    }

    #[test]
    fn install_gpu_hooks_calls_factory_and_post_present_then_clears_guard()
    -> Result<(), Box<dyn std::error::Error>> {
        let backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY);
        let _gpu_guard = crate::test_support::gpu_test_guard();
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            #[cfg(windows)]
            flags: kerframe_render::RenderDevice::dx12_instance_flags(),
            ..wgpu::InstanceDescriptor::default()
        });
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
            }))
        else {
            return Ok(());
        };
        let slot = Arc::new(GpuContextSlot::new());
        let monitor = Arc::new(DeviceLostMonitor::new());
        let guard = install_gpu_hooks(
            &GpuAdapterPolicy::AutoHighPerformance,
            Arc::clone(&slot),
            &monitor,
        );
        let hooks = iced_wgpu::hooks::current_hooks();
        let lost = hooks.is_device_lost.ok_or("device loss hook installed")?;
        assert_eq!(
            hooks.dx12_flags,
            Some(kerframe_render::RenderDevice::dx12_instance_flags())
        );
        let factory = hooks.device_factory.ok_or("factory hook installed")?;
        let post_present = hooks.post_present.ok_or("post-present hook installed")?;
        let ui_limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        let (device, queue) = factory(&instance, &adapter, wgpu::Features::empty(), ui_limits)?;
        assert!(
            device.limits().max_texture_dimension_2d >= 2048,
            "max texture dim {}",
            device.limits().max_texture_dimension_2d
        );
        let context = slot.current().ok_or("factory published GpuContext")?;
        // Queue/device returned to the hook are clones of the same shared handles.
        assert_eq!(context.device(), &device);
        assert_eq!(context.queue(), &queue);
        assert_eq!(context.info().name, adapter.get_info().name);
        assert_eq!(context.presented_epoch(), 0);
        post_present();
        assert_eq!(context.presented_epoch(), 1);
        assert!(!lost());

        device.destroy();
        let _ = device.poll(wgpu::PollType::wait_indefinitely());

        assert!(lost());
        drop(guard);
        let cleared = iced_wgpu::hooks::current_hooks();
        assert!(cleared.device_factory.is_none());
        assert!(cleared.post_present.is_none());
        assert!(cleared.is_device_lost.is_none());
        Ok(())
    }
}
