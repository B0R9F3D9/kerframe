//! Settings modal orchestration: validation, atomic persistence, live runtime effects and
//! background maintenance tasks. `App::view()` never performs filesystem I/O.

mod apply;

use std::sync::Arc;

use iced::Task;

use crate::app::{App, Message};
use crate::modals::settings::support::{
    apply_text_field, codec_probes_task, delete_export_template_task, font_names_task,
    open_settings_file, pick_directory_task, refresh_audio_outputs_task, refresh_cache_usage_task,
    refresh_export_templates_task,
};
use crate::modals::settings::{
    SettingsField, SettingsMessage, SettingsModalState, effective_chord,
};

impl App {
    #[must_use]
    pub fn settings_modal_state(&self) -> Option<&SettingsModalState> {
        self.settings_modal.as_ref()
    }

    /// Closes the modal without persisting any invalid inline draft text.
    pub fn close_settings(&mut self) {
        self.close_settings_modal();
    }

    pub(crate) fn handle_settings_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            m @ (SettingsMessage::Open
            | SettingsMessage::Close
            | SettingsMessage::Search(_)
            | SettingsMessage::FocusSearch
            | SettingsMessage::Selected(_)
            | SettingsMessage::Dropdown(_)
            | SettingsMessage::Escape) => self.handle_settings_navigation_message(m),
            m @ (SettingsMessage::SelectTab(_)
            | SettingsMessage::ResetTab
            | SettingsMessage::RevealLogs
            | SettingsMessage::ExportDiagnosticBundle) => self.handle_settings_tab_message(&m),
            m @ (SettingsMessage::ToggleShortcutSearch
            | SettingsMessage::Record(_)
            | SettingsMessage::SetKeymapLayout(_)
            | SettingsMessage::EditKeymapAction(_)
            | SettingsMessage::SaveKeymapOverride
            | SettingsMessage::RemoveKeymapOverride(_)
            | SettingsMessage::CancelKeymapEdit) => self.handle_settings_keymap_message(m),
            m @ (SettingsMessage::RevertGpu
            | SettingsMessage::Dimensions(_)
            | SettingsMessage::Fps(_)
            | SettingsMessage::SetMatchFirstClip(_)
            | SettingsMessage::SetStartup(_)
            | SettingsMessage::SetColorSpace(_)
            | SettingsMessage::SetTheme(_)) => self.handle_settings_general_message(m),
            m @ (SettingsMessage::ClearFavorites
            | SettingsMessage::SetLockViewportNeutral(_)
            | SettingsMessage::SetShowTimelineThumbnails(_)
            | SettingsMessage::SetShowClipBadges(_)
            | SettingsMessage::SetToastPosition(_)
            | SettingsMessage::SetWaveformStyle(_)
            | SettingsMessage::AddEffectFavorite
            | SettingsMessage::RemoveEffectFavorite(_)) => {
                self.handle_settings_appearance_message(m)
            }
            m @ (SettingsMessage::CopySummary
            | SettingsMessage::CopyMcpToken
            | SettingsMessage::CopyMcpSnippet
            | SettingsMessage::ClearCopyNotice(_)
            | SettingsMessage::SystemSummary(_)) => self.handle_settings_clipboard_message(m),
            m @ (SettingsMessage::HoverEncoder(_)
            | SettingsMessage::RefreshCache
            | SettingsMessage::LoadingFrame
            | SettingsMessage::OpenFile
            | SettingsMessage::FileOpened(_)
            | SettingsMessage::FontNames(_)
            | SettingsMessage::DiagnosticsRefresh) => self.handle_settings_diagnostics_message(m),
            m @ (SettingsMessage::SetGpuAdapter(_)
            | SettingsMessage::SetZeroCopyPolicy(_)
            | SettingsMessage::SetScrubDownscale(_)
            | SettingsMessage::SetScrubMinScale(_)
            | SettingsMessage::SetHwDecode(_)
            | SettingsMessage::SetHwDecodeByCodec { .. }
            | SettingsMessage::SetHwDecodeSessions(_)
            | SettingsMessage::SetCpuDecodeThreads(_)
            | SettingsMessage::SetCpuExportThreads(_)
            | SettingsMessage::SetAutoProxyPolicy(_)
            | SettingsMessage::SetProxyCodec(_)
            | SettingsMessage::SetProxyScale(_)) => self.handle_settings_hardware_message(m),
            m @ (SettingsMessage::ResetPipelineCache
            | SettingsMessage::PipelineCacheReset(_)
            | SettingsMessage::RerunCodecProbes
            | SettingsMessage::CodecProbesFinished(_)) => self.handle_settings_pipeline_message(m),
            m @ (SettingsMessage::SetLimitMode { .. }
            | SettingsMessage::BrowseL3CacheDir
            | SettingsMessage::BrowseProxyDir
            | SettingsMessage::BrowseExportOutputDir
            | SettingsMessage::PathPicked { .. }
            | SettingsMessage::PurgeCache(_)
            | SettingsMessage::CachePurgeFinished { .. }
            | SettingsMessage::CacheUsageLoaded(_)) => self.handle_settings_storage_message(m),
            m @ (SettingsMessage::SetAudioHost(_)
            | SettingsMessage::SetAudioDevice(_)
            | SettingsMessage::ToggleTestTone
            | SettingsMessage::SetAudioReconnect(_)
            | SettingsMessage::ApplyAudio
            | SettingsMessage::AudioOutputsLoaded(_)) => self.handle_settings_audio_message(m),
            m @ (SettingsMessage::SetDefaultPreset(_)
            | SettingsMessage::SetExportEncoderSpeed(_)
            | SettingsMessage::SetProgressiveDownload(_)
            | SettingsMessage::ReloadExportTemplates
            | SettingsMessage::ExportTemplatesLoaded(_)
            | SettingsMessage::DeleteExportTemplate(_)
            | SettingsMessage::ExportTemplateDeleted { .. }) => {
                self.handle_settings_export_message(m)
            }
            m @ (SettingsMessage::ToggleMcpEnabled(_)
            | SettingsMessage::SetMcpTransport(_)
            | SettingsMessage::CommitMcpPort(_)) => self.handle_settings_mcp_message(m),
            m @ SettingsMessage::TextChanged(..) => self.handle_settings_text_message(m),
        }
    }

    fn handle_settings_navigation_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::Search(query) => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.keymap_search_recording = false;
                    a.query = query;
                    a.keymap_editing = None;
                }
                iced::widget::operation::snap_to(
                    crate::modals::settings::layout::BODY,
                    iced::widget::scrollable::RelativeOffset::START,
                )
            }
            SettingsMessage::FocusSearch => {
                iced::widget::operation::focus(crate::modals::settings::layout::SEARCH)
            }
            SettingsMessage::Selected(msg) => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.dropdown = false;
                }
                self.handle_settings_message(*msg)
            }
            SettingsMessage::Dropdown(open) => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.dropdown = open;
                }
                Task::none()
            }
            SettingsMessage::Escape => {
                let Some(a) = self.settings_modal.as_mut() else {
                    return Task::none();
                };
                if a.dropdown {
                    a.dropdown = false;
                    a.menu_epoch = a.menu_epoch.wrapping_add(1);
                    return Task::none();
                }
                if a.keymap_search_recording {
                    a.keymap_search_recording = false;
                    return Task::none();
                }
                let next = if a.keymap_editing.is_some() {
                    SettingsMessage::CancelKeymapEdit
                } else if !a.query.is_empty() {
                    SettingsMessage::Search(String::new())
                } else {
                    SettingsMessage::Close
                };
                self.handle_settings_message(next)
            }
            SettingsMessage::Open => self.open_settings_modal(false),
            SettingsMessage::Close => {
                self.close_settings_modal();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_tab_message(&mut self, message: &SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::SelectTab(tab) => {
                let tab = *tab;
                let mut tasks = Vec::new();
                if let Some(state) = self.settings_modal.as_mut() {
                    state.tab = tab;
                    state.keymap_search_recording = false;
                    state.query.clear();
                    state.keymap_editing = None;
                    state.dropdown = false;
                    tasks.push(iced::widget::operation::snap_to(
                        crate::modals::settings::layout::BODY,
                        iced::widget::scrollable::RelativeOffset::START,
                    ));
                    state.status = None;
                }
                if tab == crate::modals::settings::SettingsTab::Audio
                    && self
                        .settings_modal
                        .as_ref()
                        .is_some_and(|state| state.audio_hosts.is_empty() && !state.audio_loading)
                {
                    if let Some(state) = self.settings_modal.as_mut() {
                        state.audio_loading = true;
                    }
                    tasks.push(refresh_audio_outputs_task());
                }
                if tab == crate::modals::settings::SettingsTab::Export {
                    tasks.push(refresh_export_templates_task());
                }
                Task::batch(tasks)
            }
            SettingsMessage::ResetTab => self.reset_settings_tab(),
            SettingsMessage::RevealLogs => self.begin_diagnostics(true),
            SettingsMessage::ExportDiagnosticBundle => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.status = Some("Exporting diagnostic bundle…".to_owned());
                }
                self.begin_diagnostics(false)
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_keymap_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::ToggleShortcutSearch => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.keymap_editing = None;
                    a.keymap_search_recording = !a.keymap_search_recording;
                }
                Task::none()
            }
            SettingsMessage::Record(chord) => {
                if let Some(a) = self.settings_modal.as_mut()
                    && a.keymap_search_recording
                {
                    a.keymap_search_recording = false;
                    a.set_text(SettingsField::KeymapSearch, chord);
                    a.keymap_search_exact = true;
                    return Task::none();
                }
                let Some(a) = self
                    .settings_modal
                    .as_mut()
                    .filter(|a| a.keymap_editing.is_some())
                else {
                    return Task::none();
                };
                a.set_text(SettingsField::KeymapChord, chord);
                let task = self.save_keymap_override();
                if let Some(a) = self.settings_modal.as_mut()
                    && a.error(SettingsField::KeymapChord).is_none()
                {
                    a.keymap_editing = None;
                }
                task
            }
            SettingsMessage::SetKeymapLayout(layout) => {
                self.mutate_settings(None, |s| s.keymap_layout = layout)
            }
            SettingsMessage::EditKeymapAction(action) => {
                let Some(state) = self.settings_modal.as_mut() else {
                    return Task::none();
                };
                let chord = effective_chord(&state.draft, &action).unwrap_or_default();
                state.set_text(SettingsField::KeymapAction, action.clone());
                state.set_text(SettingsField::KeymapChord, chord);
                state.keymap_search_recording = false;
                state.keymap_editing = Some(action);
                state.clear_error(SettingsField::KeymapAction);
                state.clear_error(SettingsField::KeymapChord);
                Task::none()
            }
            SettingsMessage::SaveKeymapOverride => self.save_keymap_override(),
            SettingsMessage::RemoveKeymapOverride(action) => self.remove_keymap_override(&action),
            SettingsMessage::CancelKeymapEdit => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.keymap_editing = None;
                    state.set_text(SettingsField::KeymapAction, String::new());
                    state.set_text(SettingsField::KeymapChord, String::new());
                    state.clear_error(SettingsField::KeymapAction);
                    state.clear_error(SettingsField::KeymapChord);
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_general_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::RevertGpu => {
                let hardware = self.boot_hardware.clone();
                self.mutate_settings(None, |s| {
                    s.hardware.gpu_adapter = hardware.gpu_adapter;
                    s.hardware.zero_copy_policy = hardware.zero_copy_policy;
                })
            }
            SettingsMessage::Dimensions(size) => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.custom_size = size.is_none();
                }
                let Some((w, h)) = size else {
                    return Task::none();
                };
                self.canvas_preset(
                    [SettingsField::DefaultWidth, SettingsField::DefaultHeight],
                    |c| {
                        c.width = w;
                        c.height = h;
                    },
                )
            }
            SettingsMessage::Fps(rate) => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.custom_fps = rate.is_none();
                }
                let Some((n, d)) = rate else {
                    return Task::none();
                };
                self.canvas_preset(
                    [SettingsField::DefaultFpsNum, SettingsField::DefaultFpsDen],
                    |c| c.fps = kerframe_core::Rational::new(n, d),
                )
            }
            SettingsMessage::SetMatchFirstClip(policy) => {
                self.mutate_settings(None, |s| s.general.match_first_clip = policy)
            }
            SettingsMessage::SetStartup(startup) => {
                self.mutate_settings(None, |s| s.general.startup = startup)
            }
            SettingsMessage::SetColorSpace(color_space) => {
                self.mutate_settings(None, |s| s.general.default_canvas.color_space = color_space)
            }
            SettingsMessage::SetTheme(theme_id) => {
                if !self.theme_registry.ids().any(|known| known == theme_id) {
                    if let Some(state) = self.settings_modal.as_mut() {
                        state.status = Some(format!("Unknown theme id: {theme_id}"));
                    }
                    return Task::none();
                }
                self.mutate_settings(None, |s| s.theme = theme_id)
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_appearance_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::ClearFavorites => {
                self.mutate_settings(None, |s| s.appearance.effect_favorites.clear())
            }
            SettingsMessage::SetLockViewportNeutral(value) => {
                self.mutate_settings(None, |s| s.lock_viewport_neutral = value)
            }
            SettingsMessage::SetShowTimelineThumbnails(value) => {
                self.mutate_settings(None, |s| s.appearance.show_timeline_thumbnails = value)
            }
            SettingsMessage::SetShowClipBadges(value) => {
                self.mutate_settings(None, |s| s.appearance.show_clip_badges = value)
            }
            SettingsMessage::SetToastPosition(value) => {
                self.mutate_settings(None, |s| s.appearance.toast_position = value)
            }
            SettingsMessage::SetWaveformStyle(style) => {
                self.mutate_settings(None, |s| s.appearance.waveform_style = style)
            }
            SettingsMessage::AddEffectFavorite => self.add_effect_favorite(),
            SettingsMessage::RemoveEffectFavorite(id) => self
                .mutate_settings(Some(SettingsField::EffectFavoriteInput), |s| {
                    s.appearance.effect_favorites.retain(|item| item != &id)
                }),
            _ => Task::none(),
        }
    }

    fn handle_settings_clipboard_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            message @ (SettingsMessage::CopySummary
            | SettingsMessage::CopyMcpToken
            | SettingsMessage::CopyMcpSnippet) => {
                let Some(a) = self.settings_modal.as_mut() else {
                    return Task::none();
                };
                let content = match message {
                    SettingsMessage::CopyMcpToken => a.mcp.status.token().map(str::to_owned),
                    SettingsMessage::CopyMcpSnippet => a.mcp.status.snippet(),
                    _ => a.diagnostics_banner.clone(),
                };
                let Some(content) = content else {
                    return Task::none();
                };
                let now = std::time::Instant::now();
                a.copied_at = Some(now);
                Task::batch([
                    iced::clipboard::write(content),
                    Task::perform(
                        async move {
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                            now
                        },
                        |stamp| Message::Settings(SettingsMessage::ClearCopyNotice(stamp)),
                    ),
                ])
            }
            SettingsMessage::ClearCopyNotice(stamp) => {
                if let Some(a) = self.settings_modal.as_mut()
                    && a.copied_at == Some(stamp)
                {
                    a.copied_at = None;
                }
                Task::none()
            }
            SettingsMessage::SystemSummary(system) => {
                let summary = self.diagnostics_summary();
                if let Some(a) = self.settings_modal.as_mut() {
                    a.diagnostics_banner = Some(format!("{summary}\n{system}"));
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_diagnostics_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::RefreshCache => {
                if let Some(a) = self.settings_modal.as_mut()
                    && !a.cache_loading
                {
                    a.cache_loading = true;
                    a.cache_status = None;
                    a.cache_error = None;
                    return refresh_cache_usage_task(self.hud.jobs.clone(), &a.draft);
                }
                Task::none()
            }
            SettingsMessage::LoadingFrame => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.loading_frame = (a.loading_frame + 1) % 4;
                }
                Task::none()
            }
            SettingsMessage::HoverEncoder(id) => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.hovered_encoder = id;
                }
                Task::none()
            }
            SettingsMessage::OpenFile => open_settings_file(self.settings.clone()),
            SettingsMessage::FileOpened(result) => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.status = result.err();
                }
                Task::none()
            }
            SettingsMessage::FontNames(names) => {
                if let Some(a) = self.settings_modal.as_mut() {
                    a.font_names = names;
                }
                Task::none()
            }
            SettingsMessage::DiagnosticsRefresh => {
                let gpu = self.gpu_slot.current().map(|context| context.diagnostics());
                let summary = self.diagnostics_summary();
                if let Some(state) = self.settings_modal.as_mut() {
                    state.gpu_diagnostics = gpu;
                    state.diagnostics_banner = Some(summary);
                    state.status = Some("Diagnostics refreshed.".to_owned());
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_hardware_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::SetGpuAdapter(policy) => {
                self.mutate_settings(None, |s| s.hardware.gpu_adapter = policy)
            }
            SettingsMessage::SetZeroCopyPolicy(policy) => {
                self.mutate_settings(None, |s| s.hardware.zero_copy_policy = policy)
            }
            SettingsMessage::SetScrubDownscale(enabled) => {
                self.mutate_settings(None, |s| s.hardware.scrub_downscale_enabled = enabled)
            }
            SettingsMessage::SetScrubMinScale(scale) => {
                self.mutate_settings(None, |s| s.hardware.scrub_min_scale = scale)
            }
            SettingsMessage::SetHwDecode(policy) => {
                self.mutate_settings(None, |s| s.hardware.hw_decode = policy)
            }
            SettingsMessage::SetHwDecodeByCodec { codec, policy } => {
                self.mutate_settings(None, |s| match policy {
                    Some(policy) => {
                        s.hardware.hw_decode_by_codec.insert(codec, policy);
                    }
                    None => {
                        s.hardware.hw_decode_by_codec.remove(&codec);
                    }
                })
            }
            SettingsMessage::SetHwDecodeSessions(limit) => {
                self.mutate_settings(None, |s| s.hardware.hw_decode_sessions = limit)
            }
            SettingsMessage::SetCpuDecodeThreads(limit) => {
                self.mutate_settings(None, |s| s.hardware.cpu_decode_threads = limit)
            }
            SettingsMessage::SetCpuExportThreads(limit) => {
                self.mutate_settings(None, |s| s.hardware.cpu_export_threads = limit)
            }
            SettingsMessage::SetAutoProxyPolicy(policy) => {
                self.mutate_settings(None, |s| s.hardware.auto_proxy_policy = policy)
            }
            SettingsMessage::SetProxyCodec(codec) => {
                self.mutate_settings(None, |s| s.hardware.proxy_codec = codec)
            }
            SettingsMessage::SetProxyScale(scale) => {
                self.mutate_settings(None, |s| s.hardware.proxy_scale = scale)
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_pipeline_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::ResetPipelineCache => {
                let result = self.gpu_slot.current().map_or_else(
                    || Err("GPU context is not initialized".to_owned()),
                    |gpu| {
                        gpu.reset_pipeline_cache()
                            .map_err(|error| error.to_string())
                    },
                );
                self.handle_settings_message(SettingsMessage::PipelineCacheReset(result))
            }
            SettingsMessage::PipelineCacheReset(result) => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.pipeline_status = Some(match result {
                        Ok(()) => "Pipeline cache rebuilt successfully.".to_owned(),
                        Err(error) => format!("Pipeline reset failed: {error}"),
                    });
                }
                Task::none()
            }
            SettingsMessage::RerunCodecProbes => self.rerun_codec_probes(),
            SettingsMessage::CodecProbesFinished(result) => {
                self.hud.probing = false;
                if let Some(state) = self.settings_modal.as_mut() {
                    state.probes_running = false;
                    match &result {
                        Ok(probes) => {
                            let count = probes.len();
                            state.codec_probes = probes.clone();
                            state.probes_status = Some(format!("{count} encoders checked."));
                        }
                        Err(error) => {
                            state.probes_status = Some(format!("Probe failed: {error}"));
                        }
                    }
                }

                if let Ok(encoders) = result {
                    self.encoders = Arc::from(encoders);
                    self.publish_export_snapshot();
                    if let Some(modal) = self.export_modal.as_mut() {
                        modal.refresh_validation(self.snapshot.project(), &self.encoders);
                    }
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_storage_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::SetLimitMode { field, manual } => self.set_limit_mode(field, manual),
            SettingsMessage::BrowseL3CacheDir => {
                pick_directory_task(SettingsField::L3CacheDir, "L3 Cache Directory")
            }
            SettingsMessage::BrowseProxyDir => {
                pick_directory_task(SettingsField::ProxyDir, "Proxy Directory")
            }
            SettingsMessage::BrowseExportOutputDir => {
                pick_directory_task(SettingsField::ExportOutputDir, "Export Output Directory")
            }
            SettingsMessage::PathPicked { field, path } => {
                if let Some(path) = path {
                    let value = path.to_string_lossy();
                    return self.settings_text_changed(field, &value);
                }
                Task::none()
            }
            SettingsMessage::PurgeCache(scope) => self.purge_cache(scope),
            SettingsMessage::CachePurgeFinished { scope, report } => {
                self.finish_cache_purge(scope, &report)
            }
            SettingsMessage::CacheUsageLoaded(snapshot) => {
                self.hud.usage = snapshot;
                self.hud.storage(&self.settings.hardware);
                if let Some(state) = self.settings_modal.as_mut() {
                    state.cache_usage = Some(snapshot);
                    state.cache_loading = false;
                    state.cache_error = None;
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_audio_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::SetAudioHost(host) => {
                self.mutate_settings(None, |s| s.hardware.audio_host = host)
            }
            SettingsMessage::SetAudioDevice(device) => {
                self.mutate_settings(None, |s| s.hardware.audio_device = device)
            }
            SettingsMessage::ToggleTestTone => self.toggle_test_tone(),
            SettingsMessage::SetAudioReconnect(enabled) => {
                self.mutate_settings(None, |s| s.hardware.audio_reconnect = enabled)
            }
            SettingsMessage::ApplyAudio => {
                let Some(state) = self.settings_modal.as_ref() else {
                    return Task::none();
                };
                let config = state.audio_config();
                self.transport.reconfigure_audio(config);
                if let Some(state) = self.settings_modal.as_mut() {
                    state.status =
                        Some("Audio settings reapplied via ReconfigureAudio.".to_owned());
                }
                Task::none()
            }
            SettingsMessage::AudioOutputsLoaded(hosts) => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.audio_hosts = hosts;
                    state.audio_loading = false;
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_export_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::SetDefaultPreset(preset) => {
                self.mutate_settings(None, |s| s.export_defaults.default_preset = preset)
            }
            SettingsMessage::SetExportEncoderSpeed(speed) => {
                self.mutate_settings(None, |s| s.export_defaults.encoder_speed = speed)
            }
            SettingsMessage::SetProgressiveDownload(enabled) => {
                self.mutate_settings(None, |s| s.export_defaults.progressive_download = enabled)
            }
            SettingsMessage::ReloadExportTemplates => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.status = Some("Reloading custom templates…".to_owned());
                }
                refresh_export_templates_task()
            }
            SettingsMessage::ExportTemplatesLoaded(templates) => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.export_templates = templates;
                    if state.status.as_deref() == Some("Reloading custom templates…") {
                        state.status = None;
                    }
                }
                Task::none()
            }
            SettingsMessage::DeleteExportTemplate(path) => delete_export_template_task(path),
            SettingsMessage::ExportTemplateDeleted { path, result } => {
                if let Some(state) = self.settings_modal.as_mut() {
                    match result {
                        Ok(()) => {
                            state
                                .export_templates
                                .retain(|template| template.path != path);
                            state.status = Some("Template deleted.".to_owned());
                        }
                        Err(error) => {
                            state.status = Some(format!("Delete failed: {error}"));
                        }
                    }
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_mcp_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::ToggleMcpEnabled(enabled) => {
                self.mutate_settings(None, |s| s.mcp.enabled = enabled)
            }
            SettingsMessage::SetMcpTransport(transport) => {
                self.mutate_settings(None, |s| s.mcp.transport = transport)
            }
            SettingsMessage::CommitMcpPort(value) => {
                if self
                    .settings_modal
                    .as_ref()
                    .is_some_and(|state| state.text(SettingsField::McpLoopbackPort) == value)
                {
                    self.commit_mcp_port();
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn handle_settings_text_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::TextChanged(field, value) => self.settings_text_changed(field, &value),
            _ => Task::none(),
        }
    }

    pub(crate) fn open_settings_modal(&mut self, probe: bool) -> Task<Message> {
        self.hud.panel = None;
        if self.settings_modal.is_some() {
            return Task::none();
        }
        let theme_ids = self.theme_registry.ids().map(str::to_owned).collect();
        let gpu = self.gpu_slot.current().map(|context| context.diagnostics());
        let banner = self.diagnostics_summary();
        let mut state = SettingsModalState::new(&self.settings, theme_ids, self.mcp.clone(), gpu);
        state.boot_hardware = self.boot_hardware.clone();
        state.diagnostics_banner = Some(banner);
        state.audio_loading = true;
        state.cache_loading = true;
        let start_probe = !self.hud.probing && (probe || self.encoders.is_empty());
        self.hud.probing |= start_probe;
        state.codec_probes = self.encoders.to_vec();
        state.probes_running = self.hud.probing;

        let cache_task = refresh_cache_usage_task(self.hud.jobs.clone(), &self.settings);
        let identity = self.codec_probe_identity();
        state.fit_to_window(&self.tokens, self.viewport_size);
        self.settings_modal = Some(state);
        Task::batch(vec![
            self.diagnostics.as_ref().map_or_else(Task::none, |d| {
                let summary = d.system_summary;
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(summary)
                            .await
                            .unwrap_or_default()
                    },
                    |v| Message::Settings(SettingsMessage::SystemSummary(v)),
                )
            }),
            font_names_task(),
            refresh_audio_outputs_task(),
            cache_task,
            refresh_export_templates_task(),
            if start_probe {
                codec_probes_task(self.hud.jobs.clone(), probe, identity)
            } else {
                Task::none()
            },
        ])
    }

    fn commit_mcp_port(&mut self) {
        let field = SettingsField::McpLoopbackPort;
        let Some(state) = self.settings_modal.as_ref() else {
            return;
        };
        let mut candidate = state.draft.clone();
        if apply_text_field(&mut candidate, field, state.text(field)).is_ok()
            && candidate.mcp != self.settings.mcp
        {
            let _ = self.commit_settings_candidate(candidate, Some(field));
        }
    }

    fn close_settings_modal(&mut self) {
        self.commit_mcp_port();
        if let Some(state) = self.settings_modal.take()
            && state.test_tone_active
        {
            self.transport.stop_test_tone();
        }
    }
}
