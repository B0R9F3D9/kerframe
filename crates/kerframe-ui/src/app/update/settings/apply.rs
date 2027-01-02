use crate::app::resolve_theme_for;
use crate::app::{App, Message};
use iced::Task;
use kerframe_core::frames::{CachePurgeReport, CacheScope, L3Category};
use kerframe_core::settings::{AppSettings, MemoryLimit};

use crate::modals::settings::support::{
    apply_text_field, cache_scope_label, codec_probes_task, format_bytes, refresh_cache_usage_task,
    settings_error_text,
};

use crate::modals::settings::{
    LimitField, SettingsField, SettingsMessage, action_label, conflict_for, effective_chord,
    render_scrub_scale,
};

impl App {
    pub(crate) fn diagnostics_summary(&self) -> String {
        let gpu = self.gpu_slot.current().map_or_else(
            || "unavailable".to_owned(),
            |context| {
                let details = context.diagnostics();
                format!(
                    "{} | {} | vendor {:#06x} | device {:#06x} | 16-bit-norm {} | NV12 {} | P010 {}",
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
        let ffmpeg = kerframe_session::media::ffmpeg_runtime_info();
        format!(
            "Kerframe: {}\nGPU: {gpu}\nFFmpeg: avcodec {} | avformat {} | {} ({})\nAudio: {} | {} | {}",
            env!("CARGO_PKG_VERSION"),
            ffmpeg.avcodec,
            ffmpeg.avformat,
            ffmpeg.build_type,
            ffmpeg.license,
            self.transport.status_text(),
            self.settings
                .hardware
                .audio_host
                .as_deref()
                .unwrap_or("Default host"),
            self.settings
                .hardware
                .audio_device
                .as_deref()
                .unwrap_or("System default"),
        )
    }

    pub(super) fn canvas_preset(
        &mut self,
        fields: [SettingsField; 2],
        change: impl FnOnce(&mut kerframe_core::CanvasSettings),
    ) -> Task<Message> {
        let task = self.mutate_settings(None, |s| change(&mut s.general.default_canvas));
        if let Some(a) = self.settings_modal.as_mut() {
            for f in fields {
                a.clear_error(f);
                a.sync_text_field(f);
            }
        }
        task
    }

    pub(super) fn mutate_settings(
        &mut self,
        field: Option<SettingsField>,
        change: impl FnOnce(&mut AppSettings),
    ) -> Task<Message> {
        let mut candidate = self
            .settings_modal
            .as_ref()
            .map_or_else(|| self.settings.clone(), |state| state.draft.clone());
        change(&mut candidate);
        self.commit_settings_candidate(candidate, field)
    }

    pub(super) fn commit_settings_candidate(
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
        if old.mcp != self.settings.mcp {
            self.configure_mcp();
        }
        self.hud.storage(&self.settings.hardware);
        self.publish_export_snapshot();
        self.schedule_settings_save();
        let new = self.settings.clone();
        self.apply_runtime_settings(&old, &new)
    }

    pub(super) fn apply_runtime_settings(
        &mut self,
        old: &AppSettings,
        new: &AppSettings,
    ) -> Task<Message> {
        let mut tasks = Vec::new();
        let theme_changed = old.theme != new.theme
            || old.theme_overrides != new.theme_overrides
            || (old.appearance.ui_scale - new.appearance.ui_scale).abs() > f32::EPSILON;
        if theme_changed
            && let Some(tokens) = resolve_theme_for(
                &self.theme_registry,
                &new.theme,
                &new.theme_overrides,
                new.appearance.ui_scale,
            )
            && tokens != self.tokens
        {
            self.tokens = tokens;
            if let Some(state) = self.settings_modal.as_mut() {
                state.fit_to_window(&self.tokens, self.viewport_size);
            }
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

        if old.general.autosave_interval_s != new.general.autosave_interval_s
            || old.general.autosave_depth != new.general.autosave_depth
        {
            self.update_autosave_config();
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
            let old_audio =
                kerframe_session::audio::AudioOutputConfig::from_hardware(&old.hardware);
            let new_audio =
                kerframe_session::audio::AudioOutputConfig::from_hardware(&new.hardware);
            if old_audio != new_audio {
                self.transport.reconfigure_audio(new_audio);
            }
            if old.hardware.l3_cache_dir != new.hardware.l3_cache_dir
                || old.hardware.proxy_dir != new.hardware.proxy_dir
            {
                if let Some(state) = self.settings_modal.as_mut() {
                    state.cache_loading = true;
                }
                tasks.push(refresh_cache_usage_task(self.hud.jobs.clone(), new));
            }
        }
        Task::batch(tasks)
    }

    pub(super) fn reset_settings_tab(&mut self) -> Task<Message> {
        let Some(state) = self.settings_modal.as_ref() else {
            return Task::none();
        };
        let tab = state.tab;
        let mut candidate = state.draft.clone();
        tab.restore_defaults(&mut candidate);
        let task = self.commit_settings_candidate(candidate.clone(), None);
        if self.settings == candidate
            && let Some(state) = self.settings_modal.as_mut()
        {
            state.custom_size = false;
            state.custom_fps = false;
            state.keymap_search_recording = false;
            state.clear_errors();
            state.keymap_editing = None;
            state.sync_text_all();
        }
        task
    }

    pub(super) fn settings_text_changed(
        &mut self,
        field: SettingsField,
        value: &str,
    ) -> Task<Message> {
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
        if field == SettingsField::McpLoopbackPort && candidate.mcp.loopback_port != 0 {
            let draft = value.to_owned();
            return Task::perform(
                async move {
                    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                    draft
                },
                |draft| Message::Settings(SettingsMessage::CommitMcpPort(draft)),
            );
        }
        self.commit_settings_candidate(candidate, Some(field))
    }

    pub(super) fn set_limit_mode(&mut self, field: LimitField, manual: bool) -> Task<Message> {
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

    pub(super) fn add_effect_favorite(&mut self) -> Task<Message> {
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

    pub(super) fn save_keymap_override(&mut self) -> Task<Message> {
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
            state.keymap_search_recording = false;
            state.keymap_editing = Some(action);
        }
        task
    }

    pub(super) fn remove_keymap_override(&mut self, action: &str) -> Task<Message> {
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

    pub(super) fn toggle_test_tone(&mut self) -> Task<Message> {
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

    pub(super) fn rerun_codec_probes(&mut self) -> Task<Message> {
        if self.hud.probing {
            return Task::none();
        }

        self.hud.probing = true;
        if let Some(state) = self.settings_modal.as_mut() {
            state.probes_running = true;
            state.probes_status = Some("Checking encoders…".to_owned());
        }
        codec_probes_task(self.hud.jobs.clone(), true, self.codec_probe_identity())
    }

    pub(crate) fn codec_probe_identity(
        &self,
    ) -> Option<kerframe_session::media::CodecProbeIdentity> {
        let details = self.gpu_slot.current()?.diagnostics();
        Some(kerframe_session::media::CodecProbeIdentity::new(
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

    pub(super) fn purge_cache(&mut self, scope: CacheScope) -> Task<Message> {
        let Some(state) = self.settings_modal.as_ref() else {
            return Task::none();
        };
        let hardware = state.draft.hardware.clone();
        let root = kerframe_session::media::resolve_cache_root(hardware.l3_cache_dir.as_deref());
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
                let report = kerframe_session::media::purge_caches(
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
                            kerframe_session::media::purge_caches_with_proxy_dir(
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

    pub(super) fn finish_cache_purge(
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
        refresh_cache_usage_task(self.hud.jobs.clone(), &settings)
    }
}
