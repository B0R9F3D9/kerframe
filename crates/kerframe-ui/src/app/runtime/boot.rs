//! Application boot, constructor and deferred preview/playback initialization.

use crate::UiLayout;
use crate::app::App;
use crate::app::EditorOptions;
use crate::app::Message;
use crate::app::PlaybackFactory;
use crate::app::TimelineClipboard;
use crate::app::blank_engine;
use crate::app::current_unix_s;
use crate::app::resolve_theme;
use crate::app::transport_end_us;
use crate::export_modal::ExportBridge;
use crate::fonts;
use crate::gpu_runtime::DeviceLostHandler;
use crate::gpu_runtime::DeviceLostMonitor;
use crate::gpu_runtime::GpuContextSlot;
use crate::preview_control::PreviewController;
use crate::settings::Settings;
use crate::theme::ThemeRegistry;
use crate::timeline::TimelineTool;
use crate::timeline::timeline_bound_us;
use crate::timeline_geometry::TimelineView;
use crate::timeline_media::TimelineMediaService;
use crate::transport::Transport;
use iced::Task;
use iced::widget::canvas;
use kerframe_core::{
    ArcSwapOption, CanvasSettings, CoreError, Project, ProjectEngine, ProjectSnapshot,
};
use kerframe_render::PreviewScale;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Instant;

impl App {
    /// Boots state from `settings.json`, user themes and a blank project canvas.
    #[must_use]
    pub fn boot() -> Self {
        let settings = crate::settings::load_or_default();
        let mut registry = ThemeRegistry::builtin();
        if let Some(dir) = crate::theme::user_themes_dir() {
            registry.load_user_dir(&dir);
        }
        Self::from_settings(settings, registry)
    }

    /// Deterministic constructor from explicit settings and a prepared theme registry.
    #[must_use]
    pub fn from_settings(settings: Settings, registry: ThemeRegistry) -> Self {
        Self::from_settings_with_runtime(
            settings,
            registry,
            Arc::new(GpuContextSlot::new()),
            Arc::new(DeviceLostMonitor::new()),
            None,
        )
    }

    pub(crate) fn from_settings_with_runtime(
        settings: Settings,
        registry: ThemeRegistry,
        gpu_slot: Arc<GpuContextSlot>,
        device_lost_monitor: Arc<DeviceLostMonitor>,
        device_lost_handler: Option<DeviceLostHandler>,
    ) -> Self {
        Self::from_settings_with_runtime_and_recovery(
            settings,
            registry,
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            None,
        )
    }

    pub(crate) fn from_settings_with_runtime_and_recovery(
        settings: Settings,
        registry: ThemeRegistry,
        gpu_slot: Arc<GpuContextSlot>,
        device_lost_monitor: Arc<DeviceLostMonitor>,
        device_lost_handler: Option<DeviceLostHandler>,
        recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    ) -> Self {
        let tokens = resolve_theme(&registry, &settings);
        let theme_registry = registry;
        let engine = match recovery_snapshot {
            Some(slot) => {
                match ProjectEngine::new_with_recovery_snapshot(
                    Project::new(CanvasSettings::default()),
                    slot,
                ) {
                    Ok(engine) => engine,
                    Err(error) => {
                        tracing::error!(%error, "default recovery project was rejected");
                        blank_engine()
                    }
                }
            }
            None => blank_engine(),
        };
        let snapshot = engine.snapshot();
        let timeline_view = TimelineView::fit(timeline_bound_us(snapshot.project()));
        let transport = Arc::new(Transport::new(None, None, 0));
        let timeline_media = Arc::new(TimelineMediaService::with_session(1));
        timeline_media.set_show_thumbnails(settings.appearance.show_timeline_thumbnails);
        let preview_controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::clone(&transport),
        );
        preview_controller.configure_scrub(
            settings.hardware.scrub_downscale_enabled,
            settings.hardware.scrub_debounce_ms,
            map_scrub_scale(settings.hardware.scrub_min_scale),
        );
        let startup_project_path =
            if settings.general.startup == kerframe_core::StartupBehavior::LastProject {
                settings
                    .recent_projects
                    .iter()
                    .find(|recent| recent.is_available())
                    .map(|recent| recent.path.clone())
            } else {
                None
            };
        let saved_project = Some(snapshot.project().clone());
        let show_welcome = startup_project_path.is_none()
            || settings.general.startup == kerframe_core::StartupBehavior::Welcome;
        let shared_packet_rings = Arc::new(kerframe_media::SharedPacketRingCache::for_hardware(
            &settings.hardware,
        ));
        let app = Self {
            hud: crate::app::telemetry_ui::Hud::new(
                &settings.hardware,
                timeline_media.jobs.clone(),
            ),
            engine,
            snapshot,
            tokens,
            boot_hardware: settings.hardware.clone(),
            settings,
            palette: Default::default(),
            inspector: Default::default(),
            color_picker: Default::default(),
            settings_modal: None,
            mcp_session_token: crate::settings_modal::fresh_mcp_token(),
            theme_registry,
            theme_generation: 0,
            timeline_cache: canvas::Cache::new(),
            timeline_label_cache: canvas::Cache::new(),
            ruler_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            timeline_view,
            timeline_tool: TimelineTool::Move,
            selected_clips: BTreeSet::new(),
            selection_anchor: None,
            attributes_clipboard: None,
            proxy_assets: BTreeSet::new(),
            clipboard: TimelineClipboard::default(),
            menu: None,
            gap_menu: None,
            marker_menu: None,
            marker_rename: None,
            track_heights: std::collections::BTreeMap::new(),
            export_modal: None,
            export_bridge: None,
            last_export_status: None,
            encoders: Arc::from(Vec::<kerframe_core::EncoderInfo>::new()),
            rename: None,
            rename_focus: None,
            timeline_media,
            timeline_bounds: (0.0, 0.0),
            system_fonts: Arc::new(fonts::SystemFontLoader::new()),
            system_fonts_scan_started: false,
            system_fonts_reloaded: false,
            action_error: None,
            window: None,
            srgb_configured: !cfg!(target_os = "macos"),
            color_space_attempts: 0,
            transport,
            preview: None,
            preview_controller,
            preview_scale: PreviewScale::Full,
            preview_error: None,
            project_generation: 1,
            meter_generation: Arc::new(AtomicU64::new(1)),
            project_dir: None,
            playback_factory: None,
            shared_packet_rings,
            preview_slot: Arc::new(Mutex::new(None)),
            playback_slot: Arc::new(Mutex::new(None)),
            preview_init_started: false,

            diagnostics: None,
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            device_lost_handled: false,
            project_path: None,
            saved_project,
            recovered: false,
            recovery_prompt: None,
            autosave: None,
            autosave_target: crate::autosave::active_recovery_target_slot(),
            recovery_root: None,
            show_welcome,
            unsaved_prompt: None,
            pending_destructive: None,
            project_settings: None,
            save_generation: 0,
            save_latest: Arc::new(AtomicU64::new(0)),
            save_lock: Arc::new(tokio::sync::Mutex::new(())),
            save_as_generation: 0,
            pending_save_as_intent: None,
            open_generation: 0,
            startup_project_path,
            layout: UiLayout::default(),
            layout_writer: None,
            settings_writer: None,
            viewport_size: iced::Size::new(1280.0, 800.0),
            panel_menu: None,
            active_menu: None,
            submenu_open: None,
            cursor_pos: iced::Point::ORIGIN,
            safe_triangle: None,
            submenu_timer_gen: 0,
            pending_parent_hover: None,
            submenu_timer_pending: false,
            snap_enabled: true,
            link_selection: true,
            viewport_display: crate::player::overlay::ViewportDisplayOptions::default(),
            native_zoom: false,
            window_scale_factor: 1.0,
            overlay_primitive_id: crate::player::overlay::allocate_overlay_id(),
            match_banner: None,
            browser: Default::default(),
            cursor_tracker: Arc::new(Mutex::new(iced::Point::ORIGIN)),
            player_viewport: Arc::new(Mutex::new((0, 0))),
            asset_selection: None,
            bin_rename: None,
            media_menu: None,
            relink_generation: 0,
            still_generation: 0,
            pending_still_time_us: 0,

            notice: None,
            notice_id: 0,
            toast_hover_owner: None,
        };
        app.configure_browser_busy_probe();
        app
    }

    pub(crate) fn configure_browser_busy_probe(&self) {
        let transport = Arc::clone(&self.transport);
        let preview = Arc::clone(&self.preview_controller);
        let scrubbing = self.browser.source_scrubbing_handle();
        self.browser.set_cards_busy_probe(move || {
            transport.is_playing()
                || preview.is_interactive_scrub()
                || scrubbing.load(Ordering::Acquire)
        });
    }

    /// Builds the editor from CLI inputs without blocking on GPU or audio startup.
    pub fn try_from_editor_options(
        options: EditorOptions,
        settings: Settings,
        registry: ThemeRegistry,
    ) -> Result<Self, CoreError> {
        Self::try_from_editor_options_with_init(options, settings, registry, None, None)
    }

    pub(crate) fn try_from_editor_options_with_init(
        options: EditorOptions,
        settings: Settings,
        registry: ThemeRegistry,
        playback_factory: Option<PlaybackFactory>,
        recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
    ) -> Result<Self, CoreError> {
        Self::try_from_editor_options_with_runtime(
            options,
            settings,
            registry,
            playback_factory,
            recovery_snapshot,
            Arc::new(GpuContextSlot::new()),
            Arc::new(DeviceLostMonitor::new()),
            None,
        )
    }

    pub(crate) fn try_from_editor_options_with_runtime(
        options: EditorOptions,
        settings: Settings,
        registry: ThemeRegistry,
        playback_factory: Option<PlaybackFactory>,
        recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
        gpu_slot: Arc<GpuContextSlot>,
        device_lost_monitor: Arc<DeviceLostMonitor>,
        device_lost_handler: Option<DeviceLostHandler>,
    ) -> Result<Self, CoreError> {
        Self::try_from_editor_options_with_runtime_and_export(
            options,
            settings,
            registry,
            playback_factory,
            recovery_snapshot,
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "editor bootstrap threads runtime slots and the optional export bridge"
    )]
    pub(crate) fn try_from_editor_options_with_runtime_and_export(
        options: EditorOptions,
        settings: Settings,
        registry: ThemeRegistry,
        playback_factory: Option<PlaybackFactory>,
        recovery_snapshot: Option<Arc<ArcSwapOption<ProjectSnapshot>>>,
        gpu_slot: Arc<GpuContextSlot>,
        device_lost_monitor: Arc<DeviceLostMonitor>,
        device_lost_handler: Option<DeviceLostHandler>,
        export_bridge: Option<ExportBridge>,
    ) -> Result<Self, CoreError> {
        let EditorOptions {
            project,
            project_dir,
            project_path,
            playback,
            playback_error,
        } = options;
        let mut settings = settings;
        if let Some(path) = &project_path {
            settings.record_recent_project(path.clone(), current_unix_s());
        }
        let tokens = resolve_theme(&registry, &settings);
        let theme_registry = registry;
        let engine = match recovery_snapshot {
            Some(slot) => ProjectEngine::new_with_recovery_snapshot(project, slot)?,
            None => ProjectEngine::new(project)?,
        };
        let snapshot = engine.snapshot();
        let timeline_view = TimelineView::fit(timeline_bound_us(snapshot.project()));
        let end_us = transport_end_us(snapshot.project());
        let has_deferred_playback = playback_factory.is_some();
        let timeline_media = Arc::new(TimelineMediaService::with_session(1));
        let hud =
            crate::app::telemetry_ui::Hud::new(&settings.hardware, timeline_media.jobs.clone());
        if let Some(p) = &playback {
            p.attach_telemetry(Arc::clone(&hud.store))
        }
        let transport = Arc::new(Transport::new(playback, playback_error, end_us));
        if has_deferred_playback {
            transport.set_default_status("Audio: starting");
            transport.set_status("Audio: starting");
        }
        transport.update_project(Arc::clone(&snapshot));

        timeline_media.set_show_thumbnails(settings.appearance.show_timeline_thumbnails);
        let preview_controller = PreviewController::new(
            Arc::clone(&snapshot),
            PreviewScale::Full,
            Arc::clone(&transport),
        );
        preview_controller.configure_scrub(
            settings.hardware.scrub_downscale_enabled,
            settings.hardware.scrub_debounce_ms,
            map_scrub_scale(settings.hardware.scrub_min_scale),
        );
        let explicit_project = project_path.is_some();
        let startup_project_path = if !explicit_project
            && settings.general.startup == kerframe_core::StartupBehavior::LastProject
        {
            settings
                .recent_projects
                .iter()
                .find(|recent| recent.is_available())
                .map(|recent| recent.path.clone())
        } else {
            None
        };
        let saved_project = Some(snapshot.project().clone());
        let show_welcome = !explicit_project
            && (settings.general.startup == kerframe_core::StartupBehavior::Welcome
                || startup_project_path.is_none());
        let shared_packet_rings = Arc::new(kerframe_media::SharedPacketRingCache::for_hardware(
            &settings.hardware,
        ));
        let mut app = Self {
            hud,
            engine,
            snapshot,
            tokens,
            boot_hardware: settings.hardware.clone(),
            settings,
            palette: Default::default(),
            inspector: Default::default(),
            color_picker: Default::default(),
            settings_modal: None,
            mcp_session_token: crate::settings_modal::fresh_mcp_token(),
            theme_registry,
            theme_generation: 0,
            timeline_cache: canvas::Cache::new(),
            timeline_label_cache: canvas::Cache::new(),
            ruler_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            timeline_view,
            timeline_tool: TimelineTool::Move,
            selected_clips: BTreeSet::new(),
            selection_anchor: None,
            attributes_clipboard: None,
            proxy_assets: BTreeSet::new(),
            clipboard: TimelineClipboard::default(),
            menu: None,
            gap_menu: None,
            marker_menu: None,
            marker_rename: None,
            track_heights: std::collections::BTreeMap::new(),
            export_modal: None,
            export_bridge,
            last_export_status: None,
            encoders: Arc::from(Vec::<kerframe_core::EncoderInfo>::new()),
            rename: None,
            rename_focus: None,
            timeline_media,
            timeline_bounds: (0.0, 0.0),
            system_fonts: Arc::new(fonts::SystemFontLoader::new()),
            system_fonts_scan_started: false,
            system_fonts_reloaded: false,
            action_error: None,
            window: None,
            srgb_configured: !cfg!(target_os = "macos"),
            color_space_attempts: 0,
            transport,
            preview: None,
            preview_controller,
            preview_scale: PreviewScale::Full,
            preview_error: None,
            project_generation: 1,
            meter_generation: Arc::new(AtomicU64::new(1)),
            project_dir,
            playback_factory,
            shared_packet_rings,
            preview_slot: Arc::new(Mutex::new(None)),
            playback_slot: Arc::new(Mutex::new(None)),
            preview_init_started: false,

            diagnostics: None,
            gpu_slot,
            device_lost_monitor,
            device_lost_handler,
            device_lost_handled: false,
            project_path,
            saved_project,
            recovered: false,
            recovery_prompt: None,
            autosave: None,
            autosave_target: crate::autosave::active_recovery_target_slot(),
            recovery_root: None,
            show_welcome,
            unsaved_prompt: None,
            pending_destructive: None,
            project_settings: None,
            save_generation: 0,
            save_latest: Arc::new(AtomicU64::new(0)),
            save_lock: Arc::new(tokio::sync::Mutex::new(())),
            save_as_generation: 0,
            pending_save_as_intent: None,
            open_generation: 0,
            startup_project_path,
            layout: UiLayout::default(),
            layout_writer: None,
            settings_writer: None,
            viewport_size: iced::Size::new(1280.0, 800.0),
            panel_menu: None,
            active_menu: None,
            submenu_open: None,
            cursor_pos: iced::Point::ORIGIN,
            safe_triangle: None,
            submenu_timer_gen: 0,
            pending_parent_hover: None,
            submenu_timer_pending: false,
            snap_enabled: true,
            link_selection: true,
            viewport_display: crate::player::overlay::ViewportDisplayOptions::default(),
            native_zoom: false,
            window_scale_factor: 1.0,
            overlay_primitive_id: crate::player::overlay::allocate_overlay_id(),
            match_banner: None,
            browser: Default::default(),
            cursor_tracker: Arc::new(Mutex::new(iced::Point::ORIGIN)),
            player_viewport: Arc::new(Mutex::new((0, 0))),
            asset_selection: None,
            bin_rename: None,
            media_menu: None,
            relink_generation: 0,
            still_generation: 0,
            pending_still_time_us: 0,

            notice: None,
            notice_id: 0,
            toast_hover_owner: None,
        };
        app.configure_browser_busy_probe();
        app.configure_export_bridge();
        let audio_config = kerframe_audio::AudioOutputConfig::from_hardware(&app.settings.hardware);
        if audio_config != kerframe_audio::AudioOutputConfig::default() {
            app.transport.reconfigure_audio(audio_config);
        }
        if app.project_path.is_some() {
            app.notify_missing_media(None);
        }
        Ok(app)
    }

    pub(crate) fn start_session(
        mut self,
        diagnostics: Option<Arc<crate::app::EditorDiagnostics>>,
        restart_session: Option<std::path::PathBuf>,
        startup_candidates: Vec<kerframe_core::RecoveryCandidate>,
    ) -> (Self, Task<Message>) {
        self.diagnostics = diagnostics;
        self.enable_default_persistence();
        if let Some(session) = restart_session {
            self.startup_project_path = None;
            self.recovered = true;
            self.show_welcome = false;
            self.attach_autosave_current(self.project_path.clone(), true, Some(session));
            self.record_action_warning(
                "GPU device was reset. Project recovered. Save with Ctrl+S".to_owned(),
            );
        } else {
            self.initialize_recovery_state(startup_candidates);
        }
        #[cfg(target_os = "macos")]
        crate::macos::set_dirty(self.is_project_dirty());
        let task = self.background_init_task();
        (self, task)
    }

    pub(crate) fn background_init_task(&mut self) -> Task<Message> {
        let slot = Arc::clone(&self.gpu_slot);
        let store = Arc::clone(&self.hud.store);

        let gpu_ready = Task::perform(
            async move {
                if let Ok(gpu) = slot.wait().await {
                    let info = gpu.diagnostics();
                    store.update_meta(|m| {
                        m.adapter_name = info.name.as_str().into();
                        m.backend = info.backend.as_str().into();
                        m.fallback_reason = Some("Preview uploads decoded frames from RAM".into())
                    });
                }
            },
            |()| Message::TelemetryTick,
        );

        let mut tasks = vec![
            gpu_ready,
            self.browse_home(),
            crate::app::settings_support::refresh_cache_usage_task(
                self.hud.jobs.clone(),
                &self.settings,
            ),
        ];

        if self.recovery_prompt.is_some() {
            self.startup_project_path = None;
            if !self.preview_init_started {
                tasks.push(self.start_preview_init_task("boot"));
            }
        } else if self.startup_project_path.is_some() {
            if let Some(path) = self.startup_project_path.take() {
                tasks.push(self.begin_open_path(&path, true));
            }
        } else if !self.preview_init_started {
            tasks.push(self.start_preview_init_task("boot"));
        }

        if let Some(factory) = self.playback_factory.take() {
            let slot = Arc::clone(&self.playback_slot);
            let shared_packet_rings = Arc::clone(&self.shared_packet_rings);
            let queued = Instant::now();

            tasks.push(Task::perform(
                async move {
                    let result = tokio::task::spawn_blocking(move || {
                        let queue_ms = queued.elapsed().as_millis();
                        let started = Instant::now();
                        let result = factory(shared_packet_rings);
                        let elapsed_us = started.elapsed().as_micros();
                        let since_start_ms = crate::gpu_runtime::since_start_ms();

                        match &result {
                            Ok(_) => tracing::info!(
                                queue_ms,
                                elapsed_us,
                                since_start_ms,
                                background = true,
                                "audio_ready"
                            ),
                            Err(error) => tracing::warn!(
                                queue_ms, elapsed_us, since_start_ms,
                                background = true, %error, "audio_init_failed"
                            ),
                        }
                        result
                    })
                    .await
                    .unwrap_or_else(|error| {
                        tracing::error!(%error, "audio_init_task_failed");
                        Err(format!("Audio init task failed: {error}"))
                    });
                    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
                },
                |()| Message::PlaybackInitialized,
            ));
        }

        Task::batch(tasks)
    }
}

fn map_scrub_scale(scale: kerframe_core::PreviewScale) -> PreviewScale {
    match scale {
        kerframe_core::PreviewScale::Full => PreviewScale::Full,
        kerframe_core::PreviewScale::Half => PreviewScale::Half,
        kerframe_core::PreviewScale::Quarter => PreviewScale::Quarter,
        kerframe_core::PreviewScale::Eighth => PreviewScale::Eighth,
    }
}
