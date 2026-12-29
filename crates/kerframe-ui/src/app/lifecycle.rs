//! Application lifecycle helpers: theme resolution, preview construction and autosave.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::app::App;
use crate::panes::timeline::timeline_end_us;
use kerframe_core::settings::AppSettings as Settings;
use kerframe_core::{CanvasSettings, Project, ProjectEngine, ProjectSnapshot, TimeUs};
use kerframe_design::style;
use kerframe_design::theme::{DEFAULT_THEME_ID, ThemeRegistry, ThemeTokens, fallback_shadcn_zinc};
use kerframe_render::GpuContext;
use kerframe_session::JournalOp;
use kerframe_session::autosave::{AutosaveConfig, AutosaveService};
use kerframe_session::playback::transport::Transport;
use kerframe_session::{
    DEFAULT_VSYNC_INTERVAL, MasterClock, PreviewBackend, PreviewRenderer, PreviewRendererConfig,
    PreviewScale,
};

pub(crate) fn resolve_theme_for(
    registry: &ThemeRegistry,
    id: &str,
    overrides: &kerframe_core::settings::ThemeOverrides,
    ui_scale: f32,
) -> Option<ThemeTokens> {
    let base = registry.get(id)?;
    let mut tokens = base.clone();
    tokens.ui_scale = ui_scale;
    let design_overrides =
        kerframe_design::theme::ThemeOverrides::from_values(overrides.values.clone());
    if let Err(error) =
        kerframe_design::theme::apply_theme_overrides(&design_overrides, &mut tokens)
    {
        tracing::warn!(theme=id,%error,"invalid theme override; loading selected theme without overrides");
        let mut tokens = base.clone();
        tokens.ui_scale = ui_scale;
        return Some(tokens);
    }
    Some(tokens)
}

pub(crate) fn resolve_theme(registry: &ThemeRegistry, settings: &Settings) -> ThemeTokens {
    let ui_scale = settings.appearance.ui_scale;
    resolve_theme_for(
        registry,
        &settings.theme,
        &settings.theme_overrides,
        ui_scale,
    )
    .or_else(|| {
        tracing::warn!(theme = %settings.theme, "unknown theme id; loading default theme");
        resolve_theme_for(
            registry,
            DEFAULT_THEME_ID,
            &settings.theme_overrides,
            ui_scale,
        )
    })
    .unwrap_or_else(|| {
        let mut tokens = fallback_shadcn_zinc();
        tokens.ui_scale = ui_scale;
        tokens
    })
}

pub(crate) fn transport_end_us(project: &Project) -> TimeUs {
    timeline_end_us(project).max(project.timeline.work_area.map_or(0, |(_, end)| end))
}

pub(crate) fn current_unix_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub(crate) fn blank_engine() -> ProjectEngine {
    match ProjectEngine::new(Project::new(CanvasSettings::default())) {
        Ok(engine) => engine,
        Err(error) => {
            tracing::error!(%error, "default canvas project was rejected");
            unreachable!("default canvas settings are valid")
        }
    }
}

pub(crate) fn scale_label(scale: PreviewScale) -> &'static str {
    match scale {
        PreviewScale::Full => "Full",
        PreviewScale::Half => "1/2",
        PreviewScale::Quarter => "1/4",
        PreviewScale::Eighth => "1/8",
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EditorLayoutMetrics {
    pub(crate) timeline_height: f32,
    pub(crate) meter_width: f32,
}

pub(crate) fn editor_layout_metrics(
    size: iced::Size,
    scale: f32,
    panel_gap: f32,
) -> EditorLayoutMetrics {
    let toolbar_height = (style::CONTROL_HEIGHT + 8.0) * scale;
    let transport_height = (style::CONTROL_HEIGHT + 6.0) * scale;
    let controls_height = (style::CONTROL_HEIGHT + 6.0) * scale;
    let content_height = (size.height - 2.0 * panel_gap).max(0.0);
    let fixed = toolbar_height + transport_height + controls_height + 4.0 * panel_gap;
    let remaining = (content_height - fixed).max(0.0);
    let min_timeline = (crate::panes::timeline::RULER_HEIGHT
        + crate::panes::timeline::DEFAULT_TRACK_HEIGHT
        + kerframe_design::widgets::controls::FOOTER_HEIGHT)
        * scale;
    let desired_timeline = remaining * 3.0 / 8.0;
    let timeline_height = desired_timeline.max(min_timeline).min(remaining);
    let meter_width =
        crate::panes::viewport::meters_width_for_timeline_height(timeline_height, scale);
    EditorLayoutMetrics {
        timeline_height,
        meter_width,
    }
}

pub(crate) fn project_is_empty(project: &Project) -> bool {
    project
        .timeline
        .tracks
        .iter()
        .all(|track| track.clips.is_empty())
}

pub(crate) fn build_preview_renderer(
    reason: &'static str,
    gpu: &Arc<GpuContext>,
    project_dir: Option<PathBuf>,
    transport: Arc<Transport>,
    hardware: kerframe_core::settings::HardwareSettings,
    shared_packet_rings: Arc<kerframe_session::media::SharedPacketRingCache>,
) -> Result<Arc<dyn PreviewBackend>, String> {
    let started = Instant::now();
    let clock: Arc<dyn MasterClock> = transport;
    let config = PreviewRendererConfig {
        clock: Some(clock),
        vsync_interval: DEFAULT_VSYNC_INTERVAL,
    };
    let renderer = PreviewRenderer::spawn_gpu_with_resources_and_shared_rings(
        gpu,
        project_dir,
        config,
        hardware,
        shared_packet_rings,
    )
    .map_err(|error| format!("Preview renderer failed: {error}"))?;
    tracing::info!(
        reason,
        elapsed_us = started.elapsed().as_micros(),
        since_start_ms = (reason == "boot").then(crate::boot::gpu_runtime::since_start_ms),
        "preview_ready"
    );
    Ok(Arc::new(renderer))
}

impl App {
    pub(crate) fn schedule_settings_save(&self) {
        kerframe_session::persist::schedule_latest(self.settings_writer.as_ref(), &self.settings);
    }

    pub(crate) fn schedule_layout_save(&self) {
        kerframe_session::persist::schedule_latest(self.layout_writer.as_ref(), &self.layout);
    }

    /// Starts the background autosave worker for explicit recovery/autosave directories.
    /// The window runner owns the service until the event loop returns.
    pub fn enable_autosave_paths(
        &mut self,
        recovery_root: PathBuf,
        autosaves_root: PathBuf,
    ) -> Option<AutosaveService> {
        let config = AutosaveConfig::new(
            recovery_root.clone(),
            autosaves_root,
            self.settings.general.autosave_interval_s,
            self.settings.general.autosave_depth,
        );
        match AutosaveService::start(config, Arc::clone(&self.autosave_target)) {
            Ok(service) => {
                self.autosave = Some(service.handle());
                self.recovery_root = Some(recovery_root);
                tracing::info!("autosave_service_started");
                Some(service)
            }
            Err(error) => {
                tracing::error!(%error, "failed to start autosave service");
                None
            }
        }
    }

    pub(crate) fn start_default_autosave(&mut self) -> Option<AutosaveService> {
        self.enable_autosave_paths(
            kerframe_session::default_recovery_root(),
            kerframe_session::default_autosaves_root(),
        )
    }

    pub(crate) fn attach_autosave_current(
        &mut self,
        original_path: Option<PathBuf>,
        mark_dirty: bool,
        replace_session: Option<PathBuf>,
    ) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        handle.attach_project(
            Arc::clone(&self.snapshot),
            original_path,
            self.snapshot.revision(),
            mark_dirty,
            replace_session,
        );
    }

    pub(crate) fn record_autosave_op(&mut self, op: JournalOp, snapshot: &Arc<ProjectSnapshot>) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        handle.record_change(Arc::clone(snapshot), snapshot.revision(), op);
    }

    pub(crate) fn notify_autosave_saved(
        &mut self,
        project: &Project,
        path: &std::path::Path,
        revision: u64,
    ) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        let snapshot = Arc::new(ProjectSnapshot::new(revision, project.clone()));
        handle.notify_saved(snapshot, path.to_path_buf(), revision);
    }

    pub(crate) fn update_autosave_config(&mut self) {
        let Some(handle) = self.autosave.as_ref() else {
            return;
        };
        handle.update_config(
            self.settings.general.autosave_interval_s,
            self.settings.general.autosave_depth,
        );
    }

    pub(crate) fn flush_autosave_and_close(&mut self) {
        let Some(handle) = self.autosave.take() else {
            return;
        };
        if !handle.mark_clean_and_close(std::time::Duration::from_secs(2)) {
            tracing::warn!("autosave worker did not acknowledge clean close");
        }
    }
}
