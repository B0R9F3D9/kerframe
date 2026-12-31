//! Neutral integration hooks for sharing the window compositor's `wgpu` device.
//!
//! `iced_wgpu` itself does not depend on Kerframe or any host crate. A host installs a
//! [`CompositorHooks`] bundle before running an application: the compositor selects an
//! adapter according to [`AdapterPolicy`], asks the [`DeviceFactory`] for the shared
//! `(Device, Queue)` pair and calls the [`PostPresentHook`] after every successful present.
//! Dropping the returned [`HooksGuard`] clears only the generation it installed, so window
//! restarts cannot clear hooks installed by a newer run.

use std::sync::{Arc, Mutex, OnceLock};

/// Adapter selection policy applied before the surface-compatible adapter is chosen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AdapterPolicy {
    /// Prefer a discrete GPU, then an integrated/virtual GPU, then any remaining adapter.
    #[default]
    AutoHighPerformance,
    /// Prefer the adapter matching `(vendor_id, device_id)`; falls back to
    /// [`AdapterPolicy::AutoHighPerformance`] with a warning when unavailable.
    AdapterId {
        vendor_id: u32,
        device_id: u32,
        name: String,
    },
    /// Prefer a CPU software adapter (WARP/llvmpipe); falls back with a warning when unavailable.
    SoftwareFallback,
}

/// Neutral device factory invoked after adapter selection.
///
/// The callback receives the wgpu instance and surface-compatible adapter together with the
/// UI feature/limit requirements reported by `iced_wgpu`, and returns the device and queue the
/// compositor should use for both UI rendering and any host-side GPU work.
pub type DeviceFactory = Arc<
    dyn Fn(
            &wgpu::Instance,
            &wgpu::Adapter,
            wgpu::Features,
            wgpu::Limits,
        ) -> Result<(wgpu::Device, wgpu::Queue), String>
        + Send
        + Sync,
>;

/// Hook invoked after a window frame has been presented to the surface.
pub type PostPresentHook = Arc<dyn Fn() + Send + Sync>;

/// Gives the host access to its concrete native window on the event loop thread.
pub type WindowHook = Arc<dyn Fn(&dyn std::any::Any) + Send + Sync>;

/// Optional hooks installed by the host before running an iced application.
#[derive(Clone, Default)]
pub struct CompositorHooks {
    /// Invoked when the native window is bound to the rendering surface.
    pub window_bound: Option<WindowHook>,
    /// Instance backends used when WGPU_BACKEND is unset.
    pub default_backends: Option<wgpu::Backends>,
    /// Flags for any instance that initializes the process-wide D3D12 runtime.
    pub dx12_flags: Option<wgpu::InstanceFlags>,
    /// A lost device cannot present or discard acquired frames.
    pub is_device_lost: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Separate instance to try if the default backend fails.
    pub fallback_backend: Option<wgpu::Backends>,
    /// Notify waiters only after all initialization attempts fail.
    pub on_init_error: Option<Arc<dyn Fn(String) + Send + Sync>>,
    /// Adapter selection policy.
    pub adapter_policy: AdapterPolicy,
    /// Custom shared-device factory; `None` keeps the standard `iced_wgpu` device request path.
    pub device_factory: Option<DeviceFactory>,
    /// Callback executed after each successful `SurfaceTexture::present`.
    pub post_present: Option<PostPresentHook>,
    /// Runs on the window thread after surface creation, before first presentation.
    #[cfg(target_os = "macos")]
    pub surface_ready: Option<fn(&dyn wgpu::rwh::HasWindowHandle)>,
}

struct HookState {
    generation: u64,
    hooks: CompositorHooks,
}

fn hook_state() -> &'static Mutex<HookState> {
    static HOOKS: OnceLock<Mutex<HookState>> = OnceLock::new();
    HOOKS.get_or_init(|| {
        Mutex::new(HookState {
            generation: 0,
            hooks: CompositorHooks::default(),
        })
    })
}

/// Removes installed hooks when dropped. Only the generation it installed is cleared.
pub struct HooksGuard {
    generation: u64,
}

impl Drop for HooksGuard {
    fn drop(&mut self) {
        let mut state = hook_state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.generation == self.generation {
            state.generation = state.generation.wrapping_add(1);
            state.hooks = CompositorHooks::default();
        }
    }
}

/// Installs `hooks` for subsequent compositor creation and presents.
///
/// Returns a guard that clears the hooks on drop. Installing new hooks invalidates any older
/// guard, so an old window closing cannot clear a restarted window's hooks.
pub fn set_hooks(hooks: CompositorHooks) -> HooksGuard {
    let mut state = hook_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.generation = state.generation.wrapping_add(1);
    state.hooks = hooks;
    HooksGuard {
        generation: state.generation,
    }
}

/// Clears all installed hooks immediately.
pub fn clear_hooks() {
    let mut state = hook_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.generation = state.generation.wrapping_add(1);
    state.hooks = CompositorHooks::default();
}

/// Returns a snapshot of the currently installed hooks.
#[must_use]
pub fn current_hooks() -> CompositorHooks {
    let state = hook_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.hooks.clone()
}

pub(crate) fn device_loss_hook() -> Option<Arc<dyn Fn() -> bool + Send + Sync>> {
    let state = hook_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.hooks.is_device_lost.clone()
}

/// Invokes the installed post-present hook, if any.
pub fn notify_post_present() {
    let hook = {
        let state = hook_state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.hooks.post_present.clone()
    };
    if let Some(hook) = hook {
        hook();
    }
}

pub(crate) const fn device_type_rank(device_type: wgpu::DeviceType) -> u8 {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Cpu => 3,
        wgpu::DeviceType::Other => 4,
    }
}

pub(crate) const fn backend_rank(backend: wgpu::Backend) -> u8 {
    #[cfg(target_os = "windows")]
    {
        match backend {
            wgpu::Backend::Dx12 => 0,
            wgpu::Backend::Vulkan => 1,
            wgpu::Backend::Gl => 2,
            _ => 3,
        }
    }
    #[cfg(target_os = "macos")]
    {
        match backend {
            wgpu::Backend::Metal => 0,
            wgpu::Backend::Vulkan => 1,
            wgpu::Backend::Gl => 2,
            _ => 3,
        }
    }
    #[cfg(target_os = "linux")]
    {
        match backend {
            wgpu::Backend::Vulkan => 0,
            wgpu::Backend::Gl => 1,
            _ => 2,
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        match backend {
            wgpu::Backend::Vulkan | wgpu::Backend::Metal => 1,
            wgpu::Backend::Dx12 => 2,
            wgpu::Backend::Gl => 3,
            _ => 4,
        }
    }
}

const fn backend_tiebreak(backend: wgpu::Backend) -> u8 {
    match backend {
        wgpu::Backend::Noop => 0,
        wgpu::Backend::Vulkan => 1,
        wgpu::Backend::Metal => 2,
        wgpu::Backend::Dx12 => 3,
        wgpu::Backend::Gl => 4,
        wgpu::Backend::BrowserWebGpu => 5,
    }
}

fn adapter_priority(info: &wgpu::AdapterInfo) -> (u8, u8, u8, &str, u32, u32, &str, &str) {
    (
        device_type_rank(info.device_type),
        backend_rank(info.backend),
        backend_tiebreak(info.backend),
        info.name.as_str(),
        info.vendor,
        info.device,
        info.driver.as_str(),
        info.driver_info.as_str(),
    )
}

fn best_adapter_index(
    infos: &[wgpu::AdapterInfo],
    predicate: impl Fn(&wgpu::AdapterInfo) -> bool,
) -> Option<usize> {
    infos
        .iter()
        .enumerate()
        .filter(|(_, info)| predicate(info))
        .min_by(|(_, left), (_, right)| adapter_priority(left).cmp(&adapter_priority(right)))
        .map(|(index, _)| index)
}

/// Pure adapter policy resolution over surface-compatible adapter infos.
///
/// Returns `(selected_index, warning)` where `warning` is set when an explicit adapter
/// (by id or software fallback) was unavailable and the policy fell back to
/// `AutoHighPerformance`.
pub(crate) fn choose_adapter_index(
    infos: &[wgpu::AdapterInfo],
    policy: &AdapterPolicy,
) -> (Option<usize>, Option<String>) {
    let mut warning = None;
    match policy {
        AdapterPolicy::AdapterId {
            vendor_id,
            device_id,
            name,
        } => {
            let matches_id = |info: &wgpu::AdapterInfo| {
                info.vendor == *vendor_id && info.device == *device_id
            };
            let found = if name.is_empty() {
                best_adapter_index(infos, matches_id)
            } else {
                best_adapter_index(infos, |info| {
                    matches_id(info) && info.name == *name
                })
                .or_else(|| best_adapter_index(infos, matches_id))
            };
            if let Some(index) = found {
                return (Some(index), None);
            }
            warning = Some(format!(
                "configured GPU adapter {vendor_id:#06x}:{device_id:#06x} ({name}) is unavailable for the window surface; falling back to AutoHighPerformance"
            ));
        }
        AdapterPolicy::SoftwareFallback => {
            if let Some(index) = best_adapter_index(infos, |info| {
                info.device_type == wgpu::DeviceType::Cpu
            }) {
                return (Some(index), None);
            }
            warning = Some(
                "software GPU adapter is unavailable for the window surface; falling back to AutoHighPerformance"
                    .to_owned(),
            );
        }
        AdapterPolicy::AutoHighPerformance => {}
    }
    (best_adapter_index(infos, |_| true), warning)
}

/// Tests for hook generation isolation and cleanup.
#[cfg(test)]
mod tests {
    use super::{
        AdapterPolicy, CompositorHooks, HooksGuard, clear_hooks, current_hooks,
        notify_post_present, set_hooks,
    };
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Both tests need exclusive access to the process-wide hooks across multiple calls.
    static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn guard_drop_clears_only_its_own_generation() {
        let _lock = HOOK_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        clear_hooks();
        let first = set_hooks(CompositorHooks {
            adapter_policy: AdapterPolicy::SoftwareFallback,
            ..CompositorHooks::default()
        });
        assert_eq!(
            current_hooks().adapter_policy,
            AdapterPolicy::SoftwareFallback
        );
        let second = set_hooks(CompositorHooks {
            adapter_policy: AdapterPolicy::AdapterId {
                vendor_id: 1,
                device_id: 2,
                name: "gpu".to_owned(),
            },
            ..CompositorHooks::default()
        });
        drop(first);
        assert_eq!(
            current_hooks().adapter_policy,
            AdapterPolicy::AdapterId {
                vendor_id: 1,
                device_id: 2,
                name: "gpu".to_owned(),
            },
            "an older window guard must not clear a newer hook generation"
        );
        drop(second);
        assert_eq!(
            current_hooks().adapter_policy,
            AdapterPolicy::AutoHighPerformance
        );
    }

    #[test]
    fn post_present_hook_runs_and_is_removed_with_guard() {
        let _lock = HOOK_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        clear_hooks();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let guard: HooksGuard = set_hooks(CompositorHooks {
            post_present: Some(Arc::new(move || {
                let _ = counter.fetch_add(1, Ordering::Relaxed);
            })),
            ..CompositorHooks::default()
        });
        notify_post_present();
        notify_post_present();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        drop(guard);
        notify_post_present();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::{AdapterPolicy, backend_rank, choose_adapter_index};

    fn info(name: &str, vendor: u32, device: u32, kind: wgpu::DeviceType) -> wgpu::AdapterInfo {
        info_on(
            name,
            vendor,
            device,
            kind,
            wgpu::Backend::Metal,
        )
    }

    fn info_on(
        name: &str,
        vendor: u32,
        device: u32,
        kind: wgpu::DeviceType,
        backend: wgpu::Backend,
    ) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.to_owned(),
            vendor,
            device,
            device_type: kind,
            driver: String::new(),
            driver_info: String::new(),
            backend,
        }
    }

    fn selected_info<'a>(
        infos: &'a [wgpu::AdapterInfo],
        policy: &AdapterPolicy,
    ) -> Option<&'a wgpu::AdapterInfo> {
        let (index, warning) = choose_adapter_index(infos, policy);
        assert!(warning.is_none());
        index.map(|index| &infos[index])
    }

    fn permutations(count: usize) -> Vec<Vec<usize>> {
        fn extend(prefix: &mut Vec<usize>, remaining: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
            if remaining.is_empty() {
                out.push(prefix.clone());
                return;
            }
            for index in 0..remaining.len() {
                let value = remaining.remove(index);
                prefix.push(value);
                extend(prefix, remaining, out);
                let _ = prefix.pop();
                remaining.insert(index, value);
            }
        }
        let mut out = Vec::new();
        extend(&mut Vec::new(), &mut (0..count).collect(), &mut out);
        out
    }

    #[test]
    fn backend_rank_matches_platform_priority_order() {
        #[cfg(target_os = "windows")]
        {
            assert!(backend_rank(wgpu::Backend::Dx12) < backend_rank(wgpu::Backend::Vulkan));
            assert!(backend_rank(wgpu::Backend::Vulkan) < backend_rank(wgpu::Backend::Gl));
        }
        #[cfg(target_os = "macos")]
        {
            assert!(backend_rank(wgpu::Backend::Metal) < backend_rank(wgpu::Backend::Vulkan));
            assert!(backend_rank(wgpu::Backend::Vulkan) < backend_rank(wgpu::Backend::Gl));
        }
        #[cfg(target_os = "linux")]
        {
            assert!(backend_rank(wgpu::Backend::Vulkan) < backend_rank(wgpu::Backend::Gl));
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            assert!(backend_rank(wgpu::Backend::Vulkan) < backend_rank(wgpu::Backend::Gl));
        }
    }

    #[test]
    fn auto_high_performance_prefers_discrete_gpu() {
        let infos = [
            info("integrated", 1, 1, wgpu::DeviceType::IntegratedGpu),
            info("discrete", 2, 2, wgpu::DeviceType::DiscreteGpu),
            info("software", 0, 0, wgpu::DeviceType::Cpu),
        ];
        assert_eq!(
            choose_adapter_index(&infos, &AdapterPolicy::AutoHighPerformance),
            (Some(1), None)
        );
    }

    #[test]
    fn auto_high_performance_uses_type_then_platform_backend_deterministically() {
        let infos = [
            info_on(
                "integrated-metal",
                1,
                1,
                wgpu::DeviceType::IntegratedGpu,
                wgpu::Backend::Metal,
            ),
            info_on(
                "discrete-vulkan",
                2,
                2,
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Vulkan,
            ),
            info_on(
                "discrete-gl",
                3,
                3,
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Gl,
            ),
            info_on(
                "discrete-metal",
                4,
                4,
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Metal,
            ),
            info_on(
                "discrete-dx12",
                5,
                5,
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Dx12,
            ),
        ];
        let expected = if cfg!(target_os = "macos") {
            "discrete-metal"
        } else if cfg!(target_os = "windows") {
            "discrete-dx12"
        } else {
            "discrete-vulkan"
        };
        let selected = selected_info(&infos, &AdapterPolicy::AutoHighPerformance)
            .ok_or("auto policy selected an adapter")
            .unwrap();
        assert_eq!(selected.name, expected);
        // Duplicates and every input permutation select the same adapter info.
        let mut with_duplicate = infos.to_vec();
        with_duplicate.insert(0, selected.clone());
        for order in permutations(with_duplicate.len()) {
            let ordered: Vec<_> = order
                .into_iter()
                .map(|index| with_duplicate[index].clone())
                .collect();
            let picked = selected_info(&ordered, &AdapterPolicy::AutoHighPerformance)
                .ok_or("permuted auto policy selected an adapter")
                .unwrap();
            assert_eq!(
                picked.name, expected,
                "permutation changed adapter selection"
            );
            assert_eq!(picked.backend, selected.backend);
        }
    }

    #[test]
    fn explicit_adapter_matches_id_and_falls_back_when_missing() {
        let infos = [
            info("integrated", 0x106b, 0x1, wgpu::DeviceType::IntegratedGpu),
            info("discrete", 0x10de, 0x2204, wgpu::DeviceType::DiscreteGpu),
        ];
        let policy = AdapterPolicy::AdapterId {
            vendor_id: 0x10de,
            device_id: 0x2204,
            name: "discrete".to_owned(),
        };
        assert_eq!(choose_adapter_index(&infos, &policy), (Some(1), None));
        let missing = AdapterPolicy::AdapterId {
            vendor_id: 0x1002,
            device_id: 0x73bf,
            name: "missing".to_owned(),
        };
        let (index, warning) = choose_adapter_index(&infos, &missing);
        assert_eq!(
            index,
            Some(1),
            "missing explicit adapter falls back to high perf"
        );
        assert!(warning.is_some(), "fallback must log a warning");
    }

    #[test]
    fn adapter_id_prefers_exact_name_then_rank_then_backend_among_matching_ids() {
        let infos = [
            info_on(
                "Selected",
                0x1002,
                0x7000,
                wgpu::DeviceType::IntegratedGpu,
                wgpu::Backend::Gl,
            ),
            info_on(
                "Other",
                0x1002,
                0x7000,
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Metal,
            ),
            info_on(
                "Unrelated",
                0x10de,
                0x2204,
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Metal,
            ),
            info_on(
                "NoNameLowerRank",
                0x1002,
                0x7000,
                wgpu::DeviceType::VirtualGpu,
                wgpu::Backend::Vulkan,
            ),
        ];
        let named = AdapterPolicy::AdapterId {
            vendor_id: 0x1002,
            device_id: 0x7000,
            name: "Selected".to_owned(),
        };
        assert_eq!(
            selected_info(&infos, &named).map(|info| info.name.as_str()),
            Some("Selected"),
            "exact configured name wins over a higher-ranked GPU with the same IDs"
        );

        let missing_name = AdapterPolicy::AdapterId {
            vendor_id: 0x1002,
            device_id: 0x7000,
            name: "Missing".to_owned(),
        };
        assert_eq!(
            selected_info(&infos, &missing_name).map(|info| info.name.as_str()),
            Some("Other"),
            "missing configured name falls back to the best ranked matching ID"
        );

        let empty_name = AdapterPolicy::AdapterId {
            vendor_id: 0x1002,
            device_id: 0x7000,
            name: String::new(),
        };
        assert_eq!(
            selected_info(&infos, &empty_name).map(|info| info.name.as_str()),
            Some("Other"),
            "empty configured name ranks matching IDs by device type"
        );

        let same_rank = [
            info_on(
                "matching-metal",
                0x8086,
                0x1234,
                wgpu::DeviceType::IntegratedGpu,
                wgpu::Backend::Metal,
            ),
            info_on(
                "matching-vulkan",
                0x8086,
                0x1234,
                wgpu::DeviceType::IntegratedGpu,
                wgpu::Backend::Vulkan,
            ),
            info_on(
                "matching-gl",
                0x8086,
                0x1234,
                wgpu::DeviceType::IntegratedGpu,
                wgpu::Backend::Gl,
            ),
        ];
        let expected_backend = if cfg!(target_os = "macos") {
            "matching-metal"
        } else {
            "matching-vulkan"
        };
        let policy = AdapterPolicy::AdapterId {
            vendor_id: 0x8086,
            device_id: 0x1234,
            name: String::new(),
        };
        for order in permutations(same_rank.len()) {
            let ordered: Vec<_> = order
                .into_iter()
                .map(|index| same_rank[index].clone())
                .collect();
            assert_eq!(
                selected_info(&ordered, &policy).map(|info| info.name.as_str()),
                Some(expected_backend)
            );
        }
    }

    #[test]
    fn software_policy_chooses_cpu_and_warns_when_absent() {
        let with_cpu = [
            info("discrete", 2, 2, wgpu::DeviceType::DiscreteGpu),
            info("software", 0, 0, wgpu::DeviceType::Cpu),
        ];
        assert_eq!(
            choose_adapter_index(&with_cpu, &AdapterPolicy::SoftwareFallback),
            (Some(1), None)
        );
        let without_cpu = [info("discrete", 2, 2, wgpu::DeviceType::DiscreteGpu)];
        let (index, warning) = choose_adapter_index(&without_cpu, &AdapterPolicy::SoftwareFallback);
        assert_eq!(index, Some(0));
        assert!(warning.is_some());
        assert_eq!(
            choose_adapter_index(&[], &AdapterPolicy::AutoHighPerformance),
            (None, None)
        );
        let (index, warning) = choose_adapter_index(&[], &AdapterPolicy::SoftwareFallback);
        assert_eq!(index, None);
        assert!(warning.is_some());
        let (index, warning) = choose_adapter_index(
            &[],
            &AdapterPolicy::AdapterId {
                vendor_id: 1,
                device_id: 2,
                name: "gpu".to_owned(),
            },
        );
        assert_eq!(index, None);
        assert!(warning.is_some());
    }

    #[test]
    fn software_policy_picks_cpu_by_platform_backend_deterministically() {
        let cpus = [
            info_on(
                "cpu-metal",
                0,
                0,
                wgpu::DeviceType::Cpu,
                wgpu::Backend::Metal,
            ),
            info_on(
                "cpu-vulkan",
                0,
                0,
                wgpu::DeviceType::Cpu,
                wgpu::Backend::Vulkan,
            ),
            info_on(
                "cpu-gl",
                0,
                0,
                wgpu::DeviceType::Cpu,
                wgpu::Backend::Gl,
            ),
            info_on(
                "gpu-discrete",
                1,
                1,
                wgpu::DeviceType::DiscreteGpu,
                wgpu::Backend::Metal,
            ),
        ];
        let expected = if cfg!(target_os = "macos") {
            "cpu-metal"
        } else {
            "cpu-vulkan"
        };
        for order in permutations(cpus.len()) {
            let ordered: Vec<_> = order
                .into_iter()
                .map(|index| cpus[index].clone())
                .collect();
            let selected =
                selected_info(&ordered, &AdapterPolicy::SoftwareFallback).ok_or("cpu selected").unwrap();
            assert_eq!(selected.name, expected);
            assert_eq!(selected.device_type, wgpu::DeviceType::Cpu);
        }
    }
}
