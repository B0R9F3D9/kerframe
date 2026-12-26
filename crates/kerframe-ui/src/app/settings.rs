//! Settings modal orchestration: validation, atomic persistence, live runtime effects and
//! background maintenance tasks. `App::view()` never performs filesystem I/O.

use iced::Task;
use kerframe_core::{
    AppSettings, AutoProxyPolicy, CachePurgeReport, CacheScope, GpuAdapterPolicy, L3Category,
    MemoryLimit, PreviewScale, SessionLimit, ThreadLimit, ZeroCopyPolicy,
};

use super::settings_support::{
    apply_text_field, cache_scope_label, codec_probes_task, delete_export_template_task,
    format_bytes, pick_directory_task, refresh_audio_outputs_task, refresh_cache_usage_task,
    refresh_export_templates_task, settings_error_text,
};
use super::{App, Message};
use crate::settings_modal::{
    LimitField, SettingsField, SettingsMessage, SettingsModalState, action_label, conflict_for,
    effective_chord, render_scrub_scale,
};

impl App {
    /// Opens the modal Settings window and starts background discovery tasks.
    pub fn open_settings(&mut self) -> Task<Message> {
        self.handle_settings_message(SettingsMessage::Open)
    }

    #[must_use]
    pub fn settings_modal_state(&self) -> Option<&SettingsModalState> {
        self.settings_modal.as_ref()
    }

    /// Closes the modal without persisting any invalid inline draft text.
    pub fn close_settings(&mut self) {
        self.close_settings_modal();
    }

    #[must_use]
    pub fn mcp_session_token(&self) -> &str {
        &self.mcp_session_token
    }

    pub(crate) fn handle_settings_message(&mut self, message: SettingsMessage) -> Task<Message> {
        match message {
            SettingsMessage::Open => self.open_settings_modal(),
            SettingsMessage::Close => {
                self.close_settings_modal();
                Task::none()
            }
            SettingsMessage::SelectTab(tab) => {
                let mut tasks = Vec::new();
                if let Some(state) = self.settings_modal.as_mut() {
                    state.tab = tab;
                    state.status = None;
                }
                if tab == crate::settings_modal::SettingsTab::Audio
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
                if tab == crate::settings_modal::SettingsTab::Export {
                    tasks.push(refresh_export_templates_task());
                }
                Task::batch(tasks)
            }
            SettingsMessage::ResetTab => self.reset_settings_tab(),
            SettingsMessage::TextChanged(field, value) => self.settings_text_changed(field, &value),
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
            SettingsMessage::SetLockViewportNeutral(value) => {
                self.mutate_settings(None, |s| s.lock_viewport_neutral = value)
            }
            SettingsMessage::SetShowTimelineThumbnails(value) => {
                self.mutate_settings(None, |s| s.appearance.show_timeline_thumbnails = value)
            }
            SettingsMessage::SetShowClipBadges(value) => {
                self.mutate_settings(None, |s| s.appearance.show_clip_badges = value)
            }
            SettingsMessage::SetWaveformStyle(style) => {
                self.mutate_settings(None, |s| s.appearance.waveform_style = style)
            }
            SettingsMessage::AddEffectFavorite => self.add_effect_favorite(),
            SettingsMessage::RemoveEffectFavorite(id) => self
                .mutate_settings(Some(SettingsField::EffectFavoriteInput), |s| {
                    s.appearance.effect_favorites.retain(|item| item != &id)
                }),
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
            SettingsMessage::RerunCodecProbes => self.rerun_codec_probes(),
            SettingsMessage::CodecProbesFinished(result) => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.probes_running = false;
                    match result {
                        Ok(probes) => {
                            let count = probes.len();
                            state.codec_probes = probes;
                            state.probes_status = Some(format!("{count} encoder probes loaded."));
                        }
                        Err(error) => {
                            state.probes_status = Some(format!("Probe failed: {error}"));
                        }
                    }
                }
                Task::none()
            }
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
                if let Some(state) = self.settings_modal.as_mut() {
                    state.cache_usage = Some(snapshot);
                    state.cache_loading = false;
                    state.cache_error = None;
                }
                Task::none()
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
            SettingsMessage::ToggleMcpEnabled(enabled) => {
                self.mutate_settings(None, |s| s.mcp.enabled = enabled)
            }
            SettingsMessage::SetMcpTransport(transport) => {
                self.mutate_settings(None, |s| s.mcp.transport = transport)
            }
            SettingsMessage::CopyMcpToken => {
                let Some(token) = self.settings_modal.as_mut().map(|state| {
                    state.status = Some("Bearer token copied to clipboard.".to_owned());
                    state.mcp_token.clone()
                }) else {
                    return Task::none();
                };
                iced::clipboard::write::<Message>(token)
            }
            SettingsMessage::CopyMcpSnippet => {
                let Some(snippet) = self.settings_modal.as_mut().map(|state| {
                    state.status = Some("MCP JSON snippet copied to clipboard.".to_owned());
                    state.mcp_snippet()
                }) else {
                    return Task::none();
                };
                iced::clipboard::write::<Message>(snippet)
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
            SettingsMessage::RevealLogs => self.begin_diagnostics(true),
            SettingsMessage::ExportDiagnosticBundle => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.status = Some("Exporting diagnostic bundle…".to_owned());
                }
                self.begin_diagnostics(false)
            }
        }
    }

    fn open_settings_modal(&mut self) -> Task<Message> {
        if self.settings_modal.is_some() {
            return Task::none();
        }
        let theme_ids = self.theme_registry.ids().map(str::to_owned).collect();
        let gpu = self.gpu_slot.current().map(|context| context.diagnostics());
        let banner = self.diagnostics_summary();
        let mut state = SettingsModalState::new(
            &self.settings,
            theme_ids,
            self.mcp_session_token.clone(),
            gpu,
        );
        state.diagnostics_banner = Some(banner);
        state.audio_loading = true;
        state.cache_loading = true;
        state.probes_running = true;
        let cache_task = refresh_cache_usage_task(&self.settings);
        let identity = self.codec_probe_identity();
        self.settings_modal = Some(state);
        Task::batch(vec![
            refresh_audio_outputs_task(),
            cache_task,
            refresh_export_templates_task(),
            codec_probes_task(false, identity),
        ])
    }

    fn close_settings_modal(&mut self) {
        if self.settings_modal.take().is_some() {
            self.transport.stop_test_tone();
        }
    }

    fn diagnostics_summary(&self) -> String {
        let gpu = self.gpu_slot.current().map_or_else(
            || "unavailable".to_owned(),
            |context| {
                let details = context.diagnostics();
                format!(
                    "{} · {} · vendor {:#06x} · device {:#06x} · 16-bit-norm {} · NV12 {} · P010 {}",
                    details.name,
                    details.backend,
                    details.vendor,
                    details.device,
                    details.texture_format_16bit_norm,
                    details.nv12_storage_supported,
                    details.p010_storage_supported,
                )
            },
        );
        let ffmpeg = kerframe_media::ffmpeg_runtime_info();
        format!(
            "Kerframe {}\nGPU: {gpu}\nFFmpeg: avcodec {} · avformat {} · {} ({})\nAudio: {}\nProject: {}",
            env!("CARGO_PKG_VERSION"),
            ffmpeg.avcodec,
            ffmpeg.avformat,
            ffmpeg.build_type,
            ffmpeg.license,
            self.transport.status_text(),
            self.snapshot.project().metadata.name,
        )
    }

    fn mutate_settings(
        &mut self,
        field: Option<SettingsField>,
        change: impl FnOnce(&mut AppSettings),
    ) -> Task<Message> {
        let Some(state) = self.settings_modal.as_ref() else {
            return Task::none();
        };
        let mut candidate = state.draft.clone();
        change(&mut candidate);
        self.commit_settings_candidate(candidate, field)
    }

    fn commit_settings_candidate(
        &mut self,
        candidate: AppSettings,
        field: Option<SettingsField>,
    ) -> Task<Message> {
        if let Err(error) = candidate.validate() {
            let message = settings_error_text(&error);
            if let Some(state) = self.settings_modal.as_mut() {
                if let Some(field) = field {
                    state.set_error(field, message);
                } else {
                    state.status = Some(message);
                }
            }
            return Task::none();
        }
        let old = self.settings.clone();
        if let Some(state) = self.settings_modal.as_mut() {
            state.draft = candidate.clone();
            if let Some(field) = field {
                state.clear_error(field);
            }
            state.status = None;
        }
        self.settings = candidate;
        self.schedule_settings_save();
        let new = self.settings.clone();
        self.apply_runtime_settings(&old, &new)
    }

    fn apply_runtime_settings(&mut self, old: &AppSettings, new: &AppSettings) -> Task<Message> {
        let mut tasks = Vec::new();
        let theme_changed = old.theme != new.theme
            || old.theme_overrides != new.theme_overrides
            || (old.appearance.ui_scale - new.appearance.ui_scale).abs() > f32::EPSILON;
        if theme_changed
            && let Some(tokens) = super::resolve_theme_for(
                &self.theme_registry,
                &new.theme,
                &new.theme_overrides,
                new.appearance.ui_scale,
            )
            && tokens != self.tokens
        {
            self.tokens = tokens;
            self.theme_generation = self.theme_generation.wrapping_add(1);
            self.clear_timeline_caches();
            *self.timeline_key.borrow_mut() = None;
            self.sync_timeline_media();
        }

        let thumbnails_changed =
            old.appearance.show_timeline_thumbnails != new.appearance.show_timeline_thumbnails;
        let waveform_changed = old.appearance.waveform_style != new.appearance.waveform_style;
        if thumbnails_changed {
            self.timeline_media
                .set_show_thumbnails(new.appearance.show_timeline_thumbnails);
        }
        if waveform_changed {
            self.timeline_media
                .set_waveform_style(new.appearance.waveform_style);
        }
        if thumbnails_changed || waveform_changed {
            self.clear_timeline_caches();
            *self.timeline_key.borrow_mut() = None;
            self.sync_timeline_media();
        }
        let typography_changed = old.appearance.ui_font != new.appearance.ui_font
            || old.appearance.mono_font != new.appearance.mono_font
            || (old.appearance.base_font_size - new.appearance.base_font_size).abs() > f32::EPSILON;
        if old.appearance.show_clip_badges != new.appearance.show_clip_badges
            || old.lock_viewport_neutral != new.lock_viewport_neutral
            || typography_changed
        {
            self.clear_timeline_caches();
            *self.timeline_key.borrow_mut() = None;
        }

        if old.hardware.scrub_downscale_enabled != new.hardware.scrub_downscale_enabled
            || old.hardware.scrub_debounce_ms != new.hardware.scrub_debounce_ms
            || old.hardware.scrub_min_scale != new.hardware.scrub_min_scale
        {
            self.preview_controller.configure_scrub(
                new.hardware.scrub_downscale_enabled,
                new.hardware.scrub_debounce_ms,
                render_scrub_scale(new.hardware.scrub_min_scale),
            );
        }
        if old.hardware != new.hardware {
            if let Some(preview) = &self.preview {
                preview.update_hardware(new.hardware.clone());
            }
            let old_audio = kerframe_audio::AudioOutputConfig::from_hardware(&old.hardware);
            let new_audio = kerframe_audio::AudioOutputConfig::from_hardware(&new.hardware);
            if old_audio != new_audio {
                self.transport.reconfigure_audio(new_audio);
            }
            if old.hardware.l3_cache_dir != new.hardware.l3_cache_dir
                || old.hardware.proxy_dir != new.hardware.proxy_dir
            {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.cache_loading = true;
                }
                tasks.push(refresh_cache_usage_task(new));
            }
        }
        Task::batch(tasks)
    }

    fn reset_settings_tab(&mut self) -> Task<Message> {
        let Some(state) = self.settings_modal.as_ref() else {
            return Task::none();
        };
        let tab = state.tab;
        let mut candidate = state.draft.clone();
        match tab {
            crate::settings_modal::SettingsTab::General => {
                candidate.general = kerframe_core::GeneralSettings::default();
            }
            crate::settings_modal::SettingsTab::Appearance => {
                candidate.theme = AppSettings::default().theme;
                candidate.theme_overrides = kerframe_core::ThemeOverrides::default();
                candidate.appearance = kerframe_core::AppearanceSettings::default();
            }
            crate::settings_modal::SettingsTab::Keymaps => {
                candidate.keymap_layout = kerframe_core::KeymapLayout::default();
                candidate.keymap_overrides.clear();
            }
            crate::settings_modal::SettingsTab::GpuRender => {
                candidate.hardware.gpu_adapter = GpuAdapterPolicy::default();
                candidate.hardware.zero_copy_policy = ZeroCopyPolicy::default();
                candidate.hardware.scrub_downscale_enabled = true;
                candidate.hardware.scrub_debounce_ms = 60;
                candidate.hardware.scrub_min_scale = PreviewScale::Eighth;
            }
            crate::settings_modal::SettingsTab::Hardware => {
                candidate.hardware.hw_decode = kerframe_core::HwDecodePolicy::default();
                candidate.hardware.hw_decode_by_codec.clear();
                candidate.hardware.hw_decode_sessions = SessionLimit::default();
                candidate.hardware.cpu_decode_threads = ThreadLimit::default();
                candidate.hardware.cpu_export_threads = ThreadLimit::default();
            }
            crate::settings_modal::SettingsTab::CacheStorage => {
                candidate.hardware.l1_vram_limit = MemoryLimit::Auto;
                candidate.hardware.l2_ram_limit = MemoryLimit::Auto;
                candidate.hardware.l3_total_limit = MemoryLimit::Auto;
                candidate.hardware.l3_quotas = kerframe_core::L3Quotas::default();
                candidate.hardware.l3_cache_dir = None;
            }
            crate::settings_modal::SettingsTab::Proxies => {
                candidate.hardware.auto_proxy_policy = AutoProxyPolicy::default();
                candidate.hardware.proxy_codec = kerframe_core::ProxyCodec::default();
                candidate.hardware.proxy_scale = kerframe_core::ProxyScale::default();
                candidate.hardware.proxy_dir = None;
            }
            crate::settings_modal::SettingsTab::Audio => {
                candidate.hardware.audio_host = None;
                candidate.hardware.audio_device = None;
                candidate.hardware.audio_sample_rate = None;
                candidate.hardware.audio_buffer_frames = None;
                candidate.hardware.audio_default_micro_fade_us = 5_000;
                candidate.hardware.audio_reconnect = true;
            }
            crate::settings_modal::SettingsTab::Export => {
                candidate.export_defaults = kerframe_core::ExportDefaults::default();
            }
            crate::settings_modal::SettingsTab::Mcp => {
                candidate.mcp = kerframe_core::McpSettings::default();
            }
            crate::settings_modal::SettingsTab::Diagnostics => {}
        }
        let task = self.commit_settings_candidate(candidate.clone(), None);
        if self.settings == candidate
            && let Some(state) = self.settings_modal.as_mut()
        {
            state.clear_errors();
            state.keymap_editing = None;
            state.sync_text_all();
        }
        task
    }

    fn settings_text_changed(&mut self, field: SettingsField, value: &str) -> Task<Message> {
        let Some(state) = self.settings_modal.as_mut() else {
            return Task::none();
        };
        state.set_text(field, value);
        state.clear_error(field);
        let transient = matches!(
            field,
            SettingsField::EffectFavoriteInput
                | SettingsField::KeymapSearch
                | SettingsField::KeymapAction
                | SettingsField::KeymapChord
        );
        if transient {
            return Task::none();
        }
        let mut candidate = state.draft.clone();
        if let Err(message) = apply_text_field(&mut candidate, field, value) {
            if let Some(state) = self.settings_modal.as_mut() {
                state.set_error(field, message);
            }
            return Task::none();
        }
        self.commit_settings_candidate(candidate, Some(field))
    }

    fn set_limit_mode(&mut self, field: LimitField, manual: bool) -> Task<Message> {
        let Some(state) = self.settings_modal.as_ref() else {
            return Task::none();
        };
        let mut candidate = state.draft.clone();
        if manual {
            if !matches!(field.get(&candidate), MemoryLimit::MiB(_)) {
                field.set(&mut candidate, MemoryLimit::MiB(field.default_mib()));
            }
        } else {
            field.set(&mut candidate, MemoryLimit::Auto);
        }
        let applied_equals = candidate;
        let task =
            self.commit_settings_candidate(applied_equals.clone(), Some(field.settings_field()));
        if self.settings == applied_equals
            && let Some(state) = self.settings_modal.as_mut()
        {
            state.sync_text_field(field.settings_field());
        }
        task
    }

    fn add_effect_favorite(&mut self) -> Task<Message> {
        let Some(state) = self.settings_modal.as_mut() else {
            return Task::none();
        };
        let value = state
            .text(SettingsField::EffectFavoriteInput)
            .trim()
            .to_owned();
        if value.is_empty() {
            state.set_error(
                SettingsField::EffectFavoriteInput,
                "Enter an effect ID first.",
            );
            return Task::none();
        }
        if state.draft.appearance.effect_favorites.contains(&value) {
            state.set_error(
                SettingsField::EffectFavoriteInput,
                "That effect is already a favorite.",
            );
            return Task::none();
        }
        let mut candidate = state.draft.clone();
        candidate.appearance.effect_favorites.push(value);
        let task = self
            .commit_settings_candidate(candidate.clone(), Some(SettingsField::EffectFavoriteInput));
        if self.settings == candidate
            && let Some(state) = self.settings_modal.as_mut()
        {
            state.set_text(SettingsField::EffectFavoriteInput, String::new());
        }
        task
    }

    fn save_keymap_override(&mut self) -> Task<Message> {
        let Some(state) = self.settings_modal.as_mut() else {
            return Task::none();
        };
        let action = state.text(SettingsField::KeymapAction).trim().to_owned();
        let chord = state.text(SettingsField::KeymapChord).trim().to_owned();
        state.clear_error(SettingsField::KeymapAction);
        state.clear_error(SettingsField::KeymapChord);
        let mut invalid = false;
        if action.is_empty() {
            state.set_error(
                SettingsField::KeymapAction,
                "Action name must not be empty.",
            );
            invalid = true;
        }
        if chord.is_empty() {
            state.set_error(SettingsField::KeymapChord, "Chord must not be empty.");
            invalid = true;
        }
        if invalid {
            return Task::none();
        }
        let mut candidate = state.draft.clone();
        if let Some(other) = conflict_for(&candidate, &action, &chord) {
            state.set_error(
                SettingsField::KeymapChord,
                format!("Conflicts with {other} ({})", action_label(&other)),
            );
            return Task::none();
        }
        candidate.keymap_overrides.insert(action.clone(), chord);
        let task =
            self.commit_settings_candidate(candidate.clone(), Some(SettingsField::KeymapChord));
        if self.settings == candidate
            && let Some(state) = self.settings_modal.as_mut()
        {
            state.clear_error(SettingsField::KeymapAction);
            state.clear_error(SettingsField::KeymapChord);
            state.keymap_editing = Some(action);
        }
        task
    }

    fn remove_keymap_override(&mut self, action: &str) -> Task<Message> {
        let Some(state) = self.settings_modal.as_ref() else {
            return Task::none();
        };
        let mut candidate = state.draft.clone();
        candidate.keymap_overrides.remove(action);
        let task =
            self.commit_settings_candidate(candidate.clone(), Some(SettingsField::KeymapChord));
        if self.settings == candidate
            && let Some(state) = self.settings_modal.as_mut()
        {
            if state.keymap_editing.as_deref() == Some(action) {
                let chord = effective_chord(&self.settings, action).unwrap_or_default();
                state.set_text(SettingsField::KeymapChord, chord);
            }
            state.clear_error(SettingsField::KeymapAction);
            state.clear_error(SettingsField::KeymapChord);
        }
        task
    }

    fn toggle_test_tone(&mut self) -> Task<Message> {
        let Some(state) = self.settings_modal.as_mut() else {
            return Task::none();
        };
        if state.test_tone_active {
            state.test_tone_active = false;
            state.status = Some("Test tone stopped.".to_owned());
            self.transport.stop_test_tone();
        } else {
            state.test_tone_active = true;
            state.status = Some("Playing 440 Hz test tone at −18 dBFS.".to_owned());
            self.transport.play_test_tone(440.0, -18.0);
        }
        Task::none()
    }

    fn rerun_codec_probes(&mut self) -> Task<Message> {
        if let Some(state) = self.settings_modal.as_mut() {
            state.probes_running = true;
            state.probes_status = Some("Running isolated codec probes…".to_owned());
        }
        codec_probes_task(true, self.codec_probe_identity())
    }

    fn codec_probe_identity(&self) -> Option<kerframe_media::CodecProbeIdentity> {
        let details = self.gpu_slot.current()?.diagnostics();
        Some(kerframe_media::CodecProbeIdentity::new(
            format!(
                "{}+{}",
                env!("CARGO_PKG_VERSION"),
                option_env!("KERFRAME_GIT_COMMIT").unwrap_or("unknown"),
            ),
            format!(
                "{}:{:04x}:{:04x}:{}",
                details.name, details.vendor, details.device, details.backend,
            ),
            format!("{}:{}", details.driver, details.driver_info),
        ))
    }

    fn purge_cache(&mut self, scope: CacheScope) -> Task<Message> {
        let Some(state) = self.settings_modal.as_ref() else {
            return Task::none();
        };
        let hardware = state.draft.hardware.clone();
        let root = kerframe_media::resolve_cache_root(hardware.l3_cache_dir.as_deref());
        match scope {
            CacheScope::L1 => {
                let bytes = self
                    .gpu_slot
                    .current()
                    .map_or(0, |gpu| gpu.purge_l1_cache());
                let report = CachePurgeReport {
                    freed_bytes: bytes,
                    evicted_entries: u64::from(bytes > 0),
                    deferred_entries: 0,
                };
                self.finish_cache_purge(scope, &Ok(report))
            }
            CacheScope::L2 => {
                let report = kerframe_media::purge_caches(
                    CacheScope::L2,
                    &root,
                    None,
                    Some(self.shared_packet_rings.as_ref()),
                );
                self.finish_cache_purge(scope, &Ok(report))
            }
            CacheScope::L3(_) | CacheScope::AllL3 => {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.cache_status = Some(format!("Purging {}…", cache_scope_label(scope)));
                    state.cache_error = None;
                }
                let proxy_dir = hardware.proxy_dir;
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            kerframe_media::purge_caches_with_proxy_dir(
                                scope,
                                &root,
                                proxy_dir.as_deref(),
                                None,
                                None,
                            )
                        })
                        .await
                        .map_err(|error| error.to_string())
                    },
                    move |report| {
                        Message::Settings(SettingsMessage::CachePurgeFinished { scope, report })
                    },
                )
            }
        }
    }

    fn finish_cache_purge(
        &mut self,
        scope: CacheScope,
        report: &Result<CachePurgeReport, String>,
    ) -> Task<Message> {
        let Some(state) = self.settings_modal.as_mut() else {
            return Task::none();
        };
        match &report {
            Ok(report) => {
                state.cache_error = None;
                state.cache_status = Some(format!(
                    "{}: freed {} in {} entries ({} deferred).",
                    cache_scope_label(scope),
                    format_bytes(report.freed_bytes),
                    report.evicted_entries,
                    report.deferred_entries,
                ));
            }
            Err(error) => {
                state.cache_error = Some(error.clone());
                state.cache_status = None;
            }
        }
        if report.is_ok()
            && matches!(
                scope,
                CacheScope::L3(
                    L3Category::AudioConform | L3Category::Thumbnails | L3Category::Proxies
                ) | CacheScope::AllL3
            )
        {
            self.timeline_media.reset_project(self.project_generation);
            self.clear_timeline_caches();
            *self.timeline_key.borrow_mut() = None;
            self.sync_timeline_media();
        }
        let settings = self.settings.clone();
        if let Some(state) = self.settings_modal.as_mut() {
            state.cache_loading = true;
        }
        refresh_cache_usage_task(&settings)
    }
}
