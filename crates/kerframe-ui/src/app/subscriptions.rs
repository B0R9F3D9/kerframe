//! Iced subscription streams and window/application entry points.

use crate::LeftTab;
use crate::app::App;
use crate::app::EditorOptions;
use crate::app::MAX_COLOR_SPACE_ATTEMPTS;
use crate::app::Message;
use crate::app::PlaybackFactory;
use crate::app::update;
use crate::boot::gpu_runtime::DeviceLostHandler;
use crate::boot::gpu_runtime::DeviceLostInfo;
use crate::boot::gpu_runtime::DeviceLostMonitor;
use crate::boot::gpu_runtime::GpuContextSlot;
use crate::boot::gpu_runtime::install_gpu_hooks;
use crate::modals::export::ExportBridge;
use crate::panes::browser;
use crate::panes::timeline::media::TimelineMediaService;
use iced::Subscription;
use iced::futures::Stream;
use kerframe_core::export::ExportStatus;
use kerframe_core::settings::AppSettings as Settings;
use kerframe_core::settings::GpuAdapterPolicy;
use kerframe_core::{ArcSwapOption, ProjectSnapshot};
use kerframe_design::fonts;
use kerframe_design::theme::ThemeRegistry;
use kerframe_session::autosave::{AutosaveEvent, AutosaveHandle};
use kerframe_session::playback::transport::Transport;
use kerframe_session::playback::transport::TransportPlaybackEvent;
use kerframe_session::playback::transport::transport_monotonic_ns;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

pub(crate) fn runtime_event_message(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    if let iced::Event::Window(iced::window::Event::FileDropped(path)) = &event {
        return Some(Message::FileDropped(path.clone()));
    }
    if status == iced::event::Status::Ignored {
        update::shortcut(event)
    } else {
        None
    }
}

#[derive(Clone)]
pub(crate) struct TransportSubscriptionKey(pub(crate) Arc<Transport>);

impl std::hash::Hash for TransportSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TransportStreamEvent {
    Playback(TransportPlaybackEvent),
    Status,
}

pub(crate) type TransportEventStream =
    std::pin::Pin<Box<dyn Stream<Item = TransportStreamEvent> + Send + 'static>>;

pub(crate) fn transport_event_stream(key: &TransportSubscriptionKey) -> TransportEventStream {
    let weak = Arc::downgrade(&key.0);
    let initial_generation = key.0.status_generation();
    Box::pin(iced::futures::stream::unfold(
        (weak, initial_generation),
        |(weak, seen_generation)| async move {
            loop {
                let transport = weak.upgrade()?;
                if let Some(envelope) = transport.try_tagged_playback_event() {
                    let item = TransportPlaybackEvent::from_envelope(envelope);
                    drop(transport);
                    return Some((
                        TransportStreamEvent::Playback(item),
                        (weak, seen_generation),
                    ));
                }
                if let Some(item) = transport.take_silent_end_event() {
                    drop(transport);
                    return Some((
                        TransportStreamEvent::Playback(item),
                        (weak, seen_generation),
                    ));
                }
                if let Some(item) = transport.take_worker_stopped_event() {
                    drop(transport);
                    return Some((
                        TransportStreamEvent::Playback(item),
                        (weak, seen_generation),
                    ));
                }
                let generation = transport.status_generation();
                if generation != seen_generation {
                    drop(transport);
                    return Some((TransportStreamEvent::Status, (weak, generation)));
                }
                let deadline = transport.silent_end_deadline_ns();
                let now = transport_monotonic_ns();
                if let Some(deadline) = deadline
                    && deadline <= now
                {
                    let _ = transport.finish_silent_end_if_due();
                    drop(transport);
                    continue;
                }
                let notify = transport.subscribe_notify();
                let notified = notify.notified();
                drop(transport);
                tokio::pin!(notified);
                if let Some(deadline) = deadline {
                    let wait = Duration::from_nanos(deadline.saturating_sub(now));
                    tokio::select! {
                        _ = &mut notified => {}
                        _ = tokio::time::sleep(wait) => {}
                    }
                } else {
                    notified.await;
                }
            }
        },
    ))
}

pub(crate) fn transport_event_subscription(transport: Arc<Transport>) -> Subscription<Message> {
    Subscription::run_with(TransportSubscriptionKey(transport), transport_event_stream).map(
        |event| match event {
            TransportStreamEvent::Playback(event) => Message::TransportEvent(event),
            TransportStreamEvent::Status => Message::TransportStatus,
        },
    )
}

#[derive(Clone)]
pub(crate) struct TimelineMediaSubscriptionKey(pub(crate) Arc<TimelineMediaService>);

impl std::hash::Hash for TimelineMediaSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

pub(crate) type TimelineMediaEventStream =
    std::pin::Pin<Box<dyn Stream<Item = ()> + Send + 'static>>;

pub(crate) fn timeline_media_event_stream(
    key: &TimelineMediaSubscriptionKey,
) -> TimelineMediaEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(weak, |weak| async move {
        loop {
            let service = weak.upgrade()?;
            let notify = service.subscribe_notify();
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if service.take_wake() {
                drop(service);
                return Some(((), weak));
            }
            drop(service);
            notified.await;
        }
    }))
}

pub(crate) fn timeline_media_event_subscription(
    service: Arc<TimelineMediaService>,
) -> Subscription<Message> {
    Subscription::run_with(
        TimelineMediaSubscriptionKey(service),
        timeline_media_event_stream,
    )
    .map(|()| Message::TimelineMediaReady)
}

#[derive(Clone)]
pub(crate) struct BrowserCardsSubscriptionKey(pub(crate) Arc<browser::BrowserCardsService>);

impl std::hash::Hash for BrowserCardsSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

pub(crate) fn browser_cards_event_stream(
    key: &BrowserCardsSubscriptionKey,
) -> TimelineMediaEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(weak, |weak| async move {
        loop {
            let service = weak.upgrade()?;
            let notify = service.subscribe_notify();
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if service.take_wake() {
                drop(service);
                return Some(((), weak));
            }
            drop(service);
            notified.await;
        }
    }))
}

pub(crate) fn browser_cards_event_subscription(
    service: Arc<browser::BrowserCardsService>,
) -> Subscription<Message> {
    Subscription::run_with(
        BrowserCardsSubscriptionKey(service),
        browser_cards_event_stream,
    )
    .map(|()| Message::Browser(browser::Event::CardsReady))
}

#[derive(Clone)]
pub(crate) struct SystemFontsSubscriptionKey(pub(crate) Arc<fonts::SystemFontLoader>);

impl std::hash::Hash for SystemFontsSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

pub(crate) type SystemFontsEventStream = std::pin::Pin<Box<dyn Stream<Item = ()> + Send + 'static>>;

pub(crate) fn system_fonts_event_stream(
    key: &SystemFontsSubscriptionKey,
) -> SystemFontsEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(weak, |weak| async move {
        loop {
            let loader = weak.upgrade()?;
            let notify = loader.subscribe_notify();
            let notified = notify.notified();
            if loader.take_done() {
                drop(loader);
                return Some(((), weak));
            }
            drop(loader);
            notified.await;
        }
    }))
}

pub(crate) fn system_fonts_event_subscription(
    loader: Arc<fonts::SystemFontLoader>,
) -> Subscription<Message> {
    Subscription::run_with(
        SystemFontsSubscriptionKey(loader),
        system_fonts_event_stream,
    )
    .map(|()| Message::SystemFontsLoaded)
}

#[derive(Clone)]
pub(crate) struct DeviceLostSubscriptionKey(pub(crate) Arc<DeviceLostMonitor>);

impl std::hash::Hash for DeviceLostSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

pub(crate) type DeviceLostEventStream =
    std::pin::Pin<Box<dyn Stream<Item = DeviceLostInfo> + Send + 'static>>;

pub(crate) fn device_lost_event_stream(key: &DeviceLostSubscriptionKey) -> DeviceLostEventStream {
    let weak = Arc::downgrade(&key.0);
    Box::pin(iced::futures::stream::unfold(
        (weak, None::<u64>),
        |(weak, last_seen)| async move {
            let monitor = weak.upgrade()?;
            let (id, info) = monitor.wait_event_after(last_seen).await;
            drop(monitor);
            Some((info, (weak, Some(id))))
        },
    ))
}

pub(crate) fn device_lost_subscription(monitor: Arc<DeviceLostMonitor>) -> Subscription<Message> {
    Subscription::run_with(DeviceLostSubscriptionKey(monitor), device_lost_event_stream)
        .map(Message::DeviceLost)
}

#[derive(Clone)]
pub(crate) struct AutosaveSubscriptionKey(pub(crate) AutosaveHandle);

impl std::hash::Hash for AutosaveSubscriptionKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.identity().hash(state);
    }
}

pub(crate) type AutosaveEventStream =
    std::pin::Pin<Box<dyn Stream<Item = AutosaveEvent> + Send + 'static>>;

pub(crate) fn autosave_event_stream(key: &AutosaveSubscriptionKey) -> AutosaveEventStream {
    let handle = key.0.clone();
    Box::pin(iced::futures::stream::unfold(handle, |handle| async move {
        let event = handle.next_event().await?;
        Some((event, handle))
    }))
}

pub(crate) fn autosave_event_subscription(handle: AutosaveHandle) -> Subscription<Message> {
    Subscription::run_with(AutosaveSubscriptionKey(handle), autosave_event_stream)
        .map(Message::AutosaveEvent)
}

pub(crate) fn finish_application_run(
    gpu_slot: &GpuContextSlot,
    monitor: &DeviceLostMonitor,
    handler: Option<&DeviceLostHandler>,
) {
    if let Some(info) = monitor.take_pending()
        && let Some(handler) = handler
    {
        // The event loop exited before the subscription message was handled (for example a
        // window/render error); the stored report is still processed once on the main thread.
        handler(&info);
    }
    if let Some(context) = gpu_slot.current() {
        context.begin_shutdown();
    }
}

pub(crate) fn run_application(
    boot: impl Fn(Arc<GpuContextSlot>, Arc<DeviceLostMonitor>, Option<DeviceLostHandler>) -> App
    + 'static,
    diagnostics: Option<Arc<crate::app::EditorDiagnostics>>,
    adapter_policy: &GpuAdapterPolicy,
    device_lost_handler: Option<&DeviceLostHandler>,
    restart_session: Option<std::path::PathBuf>,
    startup_candidates: Vec<kerframe_session::RecoveryCandidate>,
) -> iced::Result {
    let gpu_slot = Arc::new(GpuContextSlot::new());
    let device_lost_monitor = Arc::new(DeviceLostMonitor::new());
    let hooks_guard =
        install_gpu_hooks(adapter_policy, Arc::clone(&gpu_slot), &device_lost_monitor);
    let handler_for_boot = device_lost_handler.cloned();
    let boot_gpu_slot = Arc::clone(&gpu_slot);
    let boot_monitor = Arc::clone(&device_lost_monitor);
    let worker = Arc::new(Mutex::new(None));
    let boot_worker = Arc::clone(&worker);
    let mut application = iced::application(
        move || {
            let mut app = boot(
                Arc::clone(&boot_gpu_slot),
                Arc::clone(&boot_monitor),
                handler_for_boot.clone(),
            );
            *boot_worker.lock().unwrap_or_else(PoisonError::into_inner) =
                app.start_default_autosave();
            let session = app.start_session(
                diagnostics.clone(),
                restart_session.clone(),
                startup_candidates.clone(),
            );
            #[cfg(target_os = "macos")]
            {
                let app = &session.0;
                let layout = app.layout_writer.clone();
                let settings = app.settings_writer.clone();
                let slot = Arc::clone(&boot_gpu_slot);
                crate::boot::platform::install_shutdown(move || {
                    // A user-requested exit must never dispatch a pending recovery restart.
                    if let Some(context) = slot.current() {
                        context.begin_shutdown();
                    }
                    App::flush_writers(layout.as_ref(), settings.as_ref());
                });
            }
            session
        },
        |state: &mut App, message: Message| state.update(message),
        App::view,
    )
    .theme(|state: &App| state.theme())
    .subscription(|state: &App| state.subscription())
    // MSAAx4 allocates and resolves a full 4x attachment over the Retina viewport on every
    // presented frame, pushing UI passes past the frame budget; Kerframe's GPU primitives
    // antialias in their shaders and the editor renders UI triangles single-sample.
    .antialiasing(false)
    .exit_on_close_request(false)
    .default_font(fonts::GEIST)
    .title("Kerframe");
    for bytes in fonts::EMBEDDED_FONTS {
        application = application.font(bytes);
    }
    let result = application.run();
    // The restarted process scans immediately and skips any session still locked by its parent.
    if let Some(service) = worker.lock().unwrap_or_else(PoisonError::into_inner).take() {
        service.shutdown_thread();
    }
    #[cfg(target_os = "macos")]
    crate::boot::platform::clear_shutdown();
    finish_application_run(&gpu_slot, &device_lost_monitor, device_lost_handler);
    drop(hooks_guard);
    result
}

pub(crate) fn load_boot_assets() -> (Settings, ThemeRegistry) {
    let settings = kerframe_session::settings_io::load_or_default();
    let mut registry = ThemeRegistry::builtin();
    if let Some(dir) = kerframe_design::theme::user_themes_dir() {
        for (path, error) in registry.load_user_dir(&dir) {
            tracing::warn!(path = %path.display(), %error, "skipping user theme");
        }
    }
    (settings, registry)
}

/// Runs the native Kerframe editor window on the `iced_wgpu` backend.
pub fn run() -> iced::Result {
    let (settings, registry) = load_boot_assets();
    let policy = settings.hardware.gpu_adapter.clone();
    let init = Arc::new(Mutex::new(Some((settings, registry))));
    run_application(
        move |gpu_slot, monitor, handler| {
            let parts = init.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some((settings, registry)) = parts else {
                return App::from_settings_with_runtime(
                    Settings::default(),
                    ThemeRegistry::builtin(),
                    gpu_slot,
                    monitor,
                    handler,
                );
            };
            App::from_settings_with_runtime(settings, registry, gpu_slot, monitor, handler)
        },
        None,
        &policy,
        None,
        None,
        kerframe_session::scan_recovery_candidates(
            &kerframe_session::default_recovery_root(),
            None,
        ),
    )
}

/// Runs the editor with a loaded project and CLI-wired audio transport.
pub fn run_editor(options: EditorOptions) -> iced::Result {
    run_editor_with_init(options, None, None)
}

/// Runs the editor, deferring audio worker creation and wiring the panic-hook recovery slot to
/// the live `ProjectEngine`.
pub fn run_editor_with_init(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
) -> iced::Result {
    run_editor_with_init_and_handler(options, playback_factory, recovery_snapshot, None)
}

fn status_stream(bridge: &ExportBridge) -> impl Stream<Item = ExportStatus> + Send + use<> {
    iced::futures::stream::unfold(bridge.clone(), |bridge| async move {
        let status = bridge.next_status().await?;

        Some((status, bridge))
    })
}

pub(crate) fn export_status_subscription(bridge: &ExportBridge) -> Subscription<Message> {
    Subscription::run_with(bridge.clone(), status_stream).map(Message::ExportStatus)
}

#[cfg(test)]
pub(crate) fn boot_editor_or_fallback(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    settings: Settings,
    registry: ThemeRegistry,
    gpu_slot: Arc<GpuContextSlot>,
    monitor: Arc<DeviceLostMonitor>,
    handler: Option<DeviceLostHandler>,
) -> App {
    boot_editor_or_fallback_with_export(
        options,
        playback_factory,
        recovery_snapshot,
        settings,
        registry,
        gpu_slot,
        monitor,
        handler,
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "editor bootstrap threads runtime slots and the optional export bridge"
)]
pub(crate) fn boot_editor_or_fallback_with_export(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    settings: Settings,
    registry: ThemeRegistry,
    gpu_slot: Arc<GpuContextSlot>,
    monitor: Arc<DeviceLostMonitor>,
    handler: Option<DeviceLostHandler>,
    export_bridge: Option<ExportBridge>,
) -> App {
    let try_gpu_slot = Arc::clone(&gpu_slot);
    let try_monitor = Arc::clone(&monitor);
    let try_handler = handler.clone();
    let try_recovery = recovery_snapshot.clone();
    match App::try_from_editor_options_with_runtime_and_export(
        options,
        settings,
        registry,
        playback_factory,
        try_recovery,
        try_gpu_slot,
        try_monitor,
        try_handler,
        export_bridge,
    ) {
        Ok(app) => app,
        Err(error) => {
            tracing::error!(%error, "failed to initialize editor project; starting blank");
            App::from_settings_with_runtime_and_recovery(
                Settings::default(),
                ThemeRegistry::builtin(),
                gpu_slot,
                monitor,
                handler,
                recovery_snapshot,
            )
        }
    }
}

/// Runs the editor with an optional composition-root handler invoked on UI `DeviceLost`.
#[expect(
    clippy::needless_pass_by_value,
    reason = "public runner entry point accepts an owned optional device-lost handler for CLI callers"
)]
pub fn run_editor_with_init_and_handler(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    device_lost_handler: Option<DeviceLostHandler>,
) -> iced::Result {
    run_editor_with_diagnostics(
        options,
        playback_factory,
        recovery_snapshot,
        device_lost_handler.as_ref(),
        None,
    )
}

pub fn run_editor_with_diagnostics(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    device_lost_handler: Option<&DeviceLostHandler>,
    diagnostics: Option<Arc<crate::app::EditorDiagnostics>>,
) -> iced::Result {
    run_editor_with_diagnostics_and_export(
        options,
        playback_factory,
        recovery_snapshot,
        device_lost_handler,
        diagnostics,
        None,
        None,
        None,
    )
}

pub fn run_editor_with_diagnostics_and_export(
    options: EditorOptions,
    playback_factory: Option<PlaybackFactory>,
    recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    device_lost_handler: Option<&DeviceLostHandler>,
    diagnostics: Option<Arc<crate::app::EditorDiagnostics>>,
    export_bridge: Option<ExportBridge>,
    restart_session: Option<std::path::PathBuf>,
    mcp: Option<kerframe_session::control::Bridge>,
) -> iced::Result {
    let (settings, registry) = load_boot_assets();
    let policy = settings.hardware.gpu_adapter.clone();
    let startup_candidates = if restart_session.is_none() {
        kerframe_session::scan_recovery_candidates(
            &kerframe_session::default_recovery_root(),
            options.project_path.as_deref(),
        )
    } else {
        Vec::new()
    };
    let slot = Arc::new(Mutex::new(Some((
        options,
        playback_factory,
        recovery_snapshot,
        settings,
        registry,
        export_bridge,
    ))));
    run_application(
        move |gpu_slot, monitor, handler| {
            let init = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some((
                options,
                playback_factory,
                recovery_snapshot,
                settings,
                registry,
                export_bridge,
            )) = init
            else {
                return App::from_settings_with_runtime(
                    Settings::default(),
                    ThemeRegistry::builtin(),
                    gpu_slot,
                    monitor,
                    handler,
                );
            };
            let mut app = boot_editor_or_fallback_with_export(
                options,
                playback_factory,
                recovery_snapshot,
                settings,
                registry,
                gpu_slot,
                monitor,
                handler,
                export_bridge,
            );
            app.attach_mcp(mcp.clone());
            app
        },
        diagnostics,
        &policy,
        device_lost_handler,
        restart_session,
        startup_candidates,
    )
}

impl App {
    pub(crate) fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = self.shell_subscriptions();
        subscriptions.push(self.input_subscription());
        if !self.agent_clips.is_empty() {
            let input = iced::event::listen_with(|event, _, _| match event {
                iced::Event::Mouse(
                    iced::mouse::Event::ButtonPressed(_) | iced::mouse::Event::WheelScrolled { .. },
                )
                | iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { .. })
                | iced::Event::Touch(iced::touch::Event::FingerPressed { .. })
                | iced::Event::Window(iced::window::Event::FileDropped(_)) => Some(()),
                _ => None,
            });
            subscriptions.push(
                input
                    .with(self.snapshot.revision())
                    .map(|(revision, ())| Message::DismissAgentHighlight(revision)),
            );
        }
        subscriptions.extend(self.window_subscriptions());
        subscriptions.extend(self.event_stream_subscriptions());
        Subscription::batch(subscriptions)
    }

    fn shell_subscriptions(&self) -> Vec<Subscription<Message>> {
        let mut subscriptions = vec![
            self.mcp_bridge
                .as_ref()
                .map_or_else(Subscription::none, |bridge| {
                    crate::app::mcp_control::subscription::subscription(bridge).map(Message::Mcp)
                }),
            self.hud_subscription(),
        ];
        #[cfg(target_os = "macos")]
        subscriptions.push(
            Subscription::run(crate::boot::platform::quit_events).map(|()| Message::CloseRequested),
        );
        subscriptions.push(if self.layout.active_left_tab == LeftTab::Explorer {
            self.browser.watcher()
        } else {
            Subscription::none()
        });
        subscriptions.push(
            if self
                .settings_modal
                .as_ref()
                .is_some_and(|a| a.probes_running || a.cache_loading)
            {
                iced::time::every(Duration::from_millis(100)).map(|_| {
                    Message::Settings(crate::modals::settings::SettingsMessage::LoadingFrame)
                })
            } else {
                Subscription::none()
            },
        );
        subscriptions
    }

    fn input_subscription(&self) -> Subscription<Message> {
        if self.palette.open {
            iced::event::listen_with(|event, _, _| {
                if matches!(
                    event,
                    iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { .. })
                ) {
                    Some(event)
                } else {
                    None
                }
            })
            .with(
                crate::modals::settings::tabs::keymaps::effective_chord(
                    &self.settings,
                    "command_palette",
                )
                .unwrap_or_default(),
            )
            .filter_map(|(toggle, event)| {
                crate::modals::command_palette::key(event, &toggle).map(Message::Palette)
            })
        } else if let Some(modal) = &self.settings_modal {
            if modal.keymap_editing.is_some() || modal.keymap_search_recording {
                iced::event::listen_with(|event, _, _| {
                    crate::modals::settings::key_event(event, false).map(Message::Settings)
                })
            } else {
                iced::event::listen_with(|event, _, _| {
                    match crate::modals::settings::key_event(event, true)? {
                        crate::modals::settings::SettingsMessage::Record(_) => None,
                        msg => Some(Message::Settings(msg)),
                    }
                })
            }
        } else {
            iced::event::listen_with(|event, status, window| {
                (matches!(
                    event,
                    iced::Event::Window(iced::window::Event::FileDropped(_))
                ) || (status == iced::event::Status::Ignored
                    && matches!(
                        event,
                        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { .. })
                    )))
                .then_some((event, status, window))
            })
            .with((
                self.settings.keymap_layout == kerframe_core::settings::KeymapLayout::Vegas,
                self.settings.keymap_overrides.clone(),
            ))
            .filter_map(|((vegas, bindings), (event, status, window))| {
                if let Some(crate::modals::settings::SettingsMessage::Record(chord)) =
                    crate::modals::settings::key_event(event.clone(), false)
                    && let Some(mapped) = update::custom_shortcut(&chord, vegas, &bindings)
                {
                    return mapped;
                }
                runtime_event_message(event, status, window)
            })
        }
    }

    fn window_subscriptions(&self) -> Vec<Subscription<Message>> {
        let window_open = iced::window::open_events().map(Message::WindowOpened);
        let window_close = iced::window::close_requests().map(|_| Message::CloseRequested);
        let window_move = iced::event::listen_with(|event, _, _| {
            matches!(event, iced::Event::Window(iced::window::Event::Moved(_)))
                .then_some(Message::WindowMoved)
        });
        let window_resize =
            iced::window::resize_events().map(|(_, size)| Message::WindowResized(size));
        let color_space = if cfg!(target_os = "macos")
            && !self.srgb_configured
            && self.color_space_attempts < MAX_COLOR_SPACE_ATTEMPTS
        {
            iced::window::frames().map(|_| Message::Frame)
        } else {
            Subscription::none()
        };
        vec![
            window_open,
            window_close,
            window_move,
            window_resize,
            color_space,
        ]
    }

    fn event_stream_subscriptions(&self) -> Vec<Subscription<Message>> {
        let transport_events = transport_event_subscription(Arc::clone(&self.transport));
        let media_events = timeline_media_event_subscription(Arc::clone(&self.timeline_media));
        let cards_events = if matches!(
            self.layout.active_left_tab,
            LeftTab::Explorer | LeftTab::Media
        ) || self.browser.is_active()
        {
            browser_cards_event_subscription(self.browser.cards_handle())
        } else {
            Subscription::none()
        };
        let system_fonts_scan = if self.system_fonts_scan_started {
            Subscription::none()
        } else {
            // Start the system-font scan only after the first presented frame.
            iced::window::frames().map(|_| Message::SystemFontsScan)
        };
        let system_fonts_events = if self.system_fonts_scan_started && !self.system_fonts_reloaded {
            system_fonts_event_subscription(Arc::clone(&self.system_fonts))
        } else {
            Subscription::none()
        };
        let device_lost = device_lost_subscription(Arc::clone(&self.device_lost_monitor));
        let autosave_events = self
            .autosave
            .as_ref()
            .map_or_else(Subscription::none, |handle| {
                autosave_event_subscription(handle.clone())
            });
        let export_status = self
            .export_bridge
            .as_ref()
            .map_or_else(Subscription::none, export_status_subscription);
        let top_menu_cursor = if self.active_menu.is_some() {
            iced::event::listen_with(|event, _, _| {
                if let iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) = event {
                    Some(Message::TopMenuCursor(position))
                } else {
                    None
                }
            })
        } else {
            Subscription::none()
        };
        vec![
            transport_events,
            media_events,
            cards_events,
            system_fonts_scan,
            system_fonts_events,
            device_lost,
            autosave_events,
            export_status,
            top_menu_cursor,
        ]
    }
}
