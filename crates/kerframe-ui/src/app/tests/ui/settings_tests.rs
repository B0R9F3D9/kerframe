//! Task 3.10a end-to-end Settings coverage.

use crate::app::tests::TextProbe;
use SettingsMessage as M;
use kerframe_design::icons::Icon;
use kerframe_session::control::{McpBridgeStatus, UiEvent};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::Size;
use iced::keyboard::key::{Code, Physical};
use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
use kerframe_core::Project;
use kerframe_core::export::ExportPreset;
use kerframe_core::settings::{
    HardwareSettings, McpTransport, MemoryLimit, PreviewScale as CorePreviewScale, ThreadLimit,
    WaveformStyle,
};
use kerframe_session::audio::{AudioOutputConfig, PlaybackCommand};
use kerframe_session::media::CacheUsageSnapshot;
use kerframe_session::{GpuPreviewImage, PreviewBackend, PreviewFrame};

use crate::app::keymap::shortcut;
use crate::app::tests::{
    App, EditorOptions, Message, Settings, ThemeRegistry, ensure_test_fonts, project_with_clips,
    test_preview_backend, test_renderer,
};
use crate::modals::settings::layout::modal_dimensions;
use crate::modals::settings::{
    LimitField, SettingsField, SettingsMessage, SettingsModalState, SettingsTab,
};
use crate::test_support;

fn settings_app(settings: Settings) -> Result<App, Box<dyn std::error::Error>> {
    App::try_from_editor_options(
        EditorOptions {
            project: Project::new(kerframe_core::CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        settings,
        ThemeRegistry::builtin(),
    )
    .map_err(Into::into)
}

struct RecordingPreview {
    updates: Arc<Mutex<Vec<HardwareSettings>>>,
}

impl PreviewBackend for RecordingPreview {
    fn request(&self, _request: kerframe_session::PreviewRequest) {}
    fn clear(&self) {}
    fn frame_for_current(&self, _playhead_us: i64) -> Option<Arc<PreviewFrame<GpuPreviewImage>>> {
        None
    }
    fn current_view_key(&self) -> Option<[u8; 32]> {
        None
    }
    fn is_current_complete(&self) -> bool {
        true
    }
    fn current_error(&self) -> Option<String> {
        None
    }
    fn update_hardware(&self, hardware: HardwareSettings) {
        self.updates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(hardware);
    }
}

#[test]
fn ctrl_comma_opens_settings_and_escape_closes_with_test_tone_stop()
-> Result<(), Box<dyn std::error::Error>> {
    let modifiers = Modifiers::COMMAND;
    let event = iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Character(",".into()),
        modified_key: Key::Character(",".into()),
        physical_key: Physical::Code(Code::Comma),
        location: Location::Standard,
        modifiers,
        text: None,
        repeat: false,
    });
    assert_eq!(
        shortcut(event),
        Some(Message::Settings(SettingsMessage::Open))
    );
    let mut app = settings_app(Settings::default())?;
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    assert!(app.settings_modal.is_some());
    assert_eq!(
        app.settings_modal_state().map(|state| state.tab),
        Some(SettingsTab::General)
    );
    let _ = app.update(Message::Settings(SettingsMessage::ToggleTestTone));
    assert!(
        app.settings_modal_state()
            .is_some_and(|state| state.test_tone_active)
    );
    let _ = app.transport.take_test_command_log();
    let escape = iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Named(iced::keyboard::key::Named::Escape),
        modified_key: Key::Named(iced::keyboard::key::Named::Escape),
        physical_key: Physical::Code(Code::Escape),
        location: Location::Standard,
        modifiers: Modifiers::empty(),
        text: None,
        repeat: false,
    });
    let escape_message = shortcut(escape).ok_or("Escape shortcut")?;
    let _ = app.update(escape_message);
    assert!(app.settings_modal.is_none(), "Escape closes the modal");
    let commands = app.transport.take_test_command_log();
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, PlaybackCommand::StopTestTone)),
        "closing modal stops the test tone: {commands:?}"
    );
    Ok(())
}

fn settings_app_with_persistence()
-> Result<(tempfile::TempDir, std::path::PathBuf, App), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    let mut app = settings_app(Settings::default())?;
    app.enable_persistence_paths(Some(path.clone()), None);
    let _ = app.view();
    Ok((dir, path, app))
}

#[test]
fn settings_valid_changes_apply_runtime_and_persist() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, path, mut app) = settings_app_with_persistence()?;
    assert!(app.timeline_key.borrow().is_some());
    let generation_before = app.theme_generation;
    let _ = app.update(Message::Settings(SettingsMessage::Open));

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::UiScale,
        "125".to_owned(),
    )));
    assert_eq!(app.settings().appearance.ui_scale, 1.25);
    assert!((app.tokens().ui_scale - 1.25).abs() < f32::EPSILON);
    assert!(app.theme_generation > generation_before);
    assert!(
        app.timeline_key.borrow().is_none(),
        "ui_scale change clears Canvas/timeline caches"
    );

    let _ = app.view();
    let generation = app.theme_generation;
    let _ = app.update(Message::Settings(SettingsMessage::SetTheme(
        "tokyo-night".to_owned(),
    )));
    assert_eq!(app.settings().theme, "tokyo-night");
    assert_eq!(app.tokens().id, "tokyo-night");
    assert!(app.theme_generation > generation);
    assert!(app.timeline_key.borrow().is_none());

    let _ = app.update(Message::Settings(SettingsMessage::SetLockViewportNeutral(
        false,
    )));
    assert!(!app.settings().lock_viewport_neutral);
    assert!(app.timeline_key.borrow().is_none());

    let _ = app.view();
    let _ = app.update(Message::Settings(SettingsMessage::SetToastPosition(
        kerframe_core::settings::ToastPosition::TopCenter,
    )));
    assert_eq!(
        app.settings().appearance.toast_position,
        kerframe_core::settings::ToastPosition::TopCenter
    );
    let _ = app.update(Message::Settings(SettingsMessage::SetWaveformStyle(
        WaveformStyle::Rectified,
    )));
    assert_eq!(
        app.settings().appearance.waveform_style,
        WaveformStyle::Rectified
    );
    assert!(app.timeline_key.borrow().is_none());

    let writer = app.settings_writer.clone().ok_or("persistence writer")?;
    assert!(writer.wait_idle(Duration::from_secs(2)));
    let raw = std::fs::read_to_string(&path)?;
    assert!(raw.contains("\"waveform_style\": \"rectified\""), "{raw}");
    let saved = kerframe_session::settings_io::load_from(&path)?;
    assert_eq!(
        saved.appearance.toast_position,
        kerframe_core::settings::ToastPosition::TopCenter
    );
    assert_eq!(saved.theme, "tokyo-night");
    assert_eq!(saved.appearance.ui_scale, 1.25);
    assert!(!saved.lock_viewport_neutral);
    assert_eq!(saved.appearance.waveform_style, WaveformStyle::Rectified);
    assert!(raw.contains("\"ui_scale\": 1.25"));
    Ok(())
}

#[test]
fn settings_reset_tab_restores_active_tab_defaults_and_persists()
-> Result<(), Box<dyn std::error::Error>> {
    let (_dir, path, mut app) = settings_app_with_persistence()?;
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    let _ = app.update(Message::Settings(SettingsMessage::SetTheme(
        "tokyo-night".to_owned(),
    )));
    let _ = app.update(Message::Settings(SettingsMessage::SetToastPosition(
        kerframe_core::settings::ToastPosition::TopCenter,
    )));
    let _ = app.update(Message::Settings(SettingsMessage::SetWaveformStyle(
        WaveformStyle::Rectified,
    )));
    let writer = app.settings_writer.clone().ok_or("persistence writer")?;
    assert!(writer.wait_idle(Duration::from_secs(2)));

    let _ = app.update(Message::Settings(SettingsMessage::SelectTab(
        SettingsTab::Appearance,
    )));
    let _ = app.update(Message::Settings(SettingsMessage::ResetTab));
    let defaults = Settings::default();
    assert_eq!(app.settings().appearance, defaults.appearance);
    assert_eq!(app.settings().theme, defaults.theme);
    assert!(writer.wait_idle(Duration::from_secs(2)));
    let saved = kerframe_session::settings_io::load_from(&path)?;
    assert_eq!(saved.appearance.waveform_style, WaveformStyle::Bipolar);
    assert_eq!(saved.theme, defaults.theme);
    Ok(())
}

#[test]
fn invalid_input_is_rejected_inline_without_corrupting_saved_settings()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    let mut app = settings_app(Settings::default())?;
    app.enable_persistence_paths(Some(path.clone()), None);
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::UiScale,
        "125".to_owned(),
    )));
    let writer = app.settings_writer.clone().ok_or("persistence writer")?;
    assert!(writer.wait_idle(Duration::from_secs(2)));
    let expected_before = kerframe_session::settings_io::load_from(&path)?;
    let sequence = writer.last_submitted_seq();

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::UiScale,
        "9.0".to_owned(),
    )));
    let state = app.settings_modal_state().ok_or("modal state")?;
    assert_eq!(state.text(SettingsField::UiScale), "9.0");
    let error = state
        .error(SettingsField::UiScale)
        .ok_or("inline validation error")?;
    assert!(error.contains("0.5") || error.contains("within"), "{error}");
    assert_eq!(app.settings().appearance.ui_scale, 1.25);
    assert_eq!(writer.last_submitted_seq(), sequence);
    assert_eq!(
        kerframe_session::settings_io::load_from(&path)?,
        expected_before
    );

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::UiScale,
        "abc".to_owned(),
    )));
    let state = app.settings_modal_state().ok_or("modal state")?;
    assert!(
        state
            .error(SettingsField::UiScale)
            .is_some_and(|error| error.contains("decimal")),
        "parse error must be shown inline"
    );
    assert_eq!(writer.last_submitted_seq(), sequence);
    assert_eq!(
        kerframe_session::settings_io::load_from(&path)?,
        expected_before
    );

    // L1=0 is rejected by shared validation; L3=0 is accepted.
    let _ = app.update(Message::Settings(SettingsMessage::SetLimitMode {
        field: LimitField::L1Vram,
        manual: true,
    }));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::L1VramLimit,
        "0".to_owned(),
    )));
    let state = app.settings_modal_state().ok_or("modal state")?;
    assert!(state.error(SettingsField::L1VramLimit).is_some());
    assert_eq!(app.settings().hardware.l1_vram_limit, MemoryLimit::MiB(512));
    let _ = app.update(Message::Settings(SettingsMessage::SetLimitMode {
        field: LimitField::L3Total,
        manual: true,
    }));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::L3TotalLimit,
        "0".to_owned(),
    )));
    assert_eq!(app.settings().hardware.l3_total_limit, MemoryLimit::MiB(0));

    // Closing discards invalid text and reopens from the last valid saved settings.
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::UiScale,
        "not-a-number".to_owned(),
    )));
    let _ = app.update(Message::Settings(SettingsMessage::Close));
    assert!(app.settings_modal.is_none());
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    let state = app.settings_modal_state().ok_or("reopened modal")?;
    assert_eq!(state.text(SettingsField::UiScale), "125");
    assert_eq!(state.error(SettingsField::UiScale), None);
    assert_eq!(state.draft.appearance.ui_scale, 1.25);
    Ok(())
}

#[test]
fn scrub_settings_reach_preview_controller_and_backend_hardware_update()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = settings_app(Settings::default())?;
    let updates = Arc::new(Mutex::new(Vec::new()));
    app.preview = Some(Arc::new(RecordingPreview {
        updates: Arc::clone(&updates),
    }));
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::ScrubDebounce,
        "125".to_owned(),
    )));
    assert_eq!(
        app.preview_controller.scrub_debounce(),
        Duration::from_millis(125)
    );
    assert!(app.preview_controller.scrub_downscale_enabled());
    let _ = app.update(Message::Settings(SettingsMessage::SetScrubDownscale(false)));
    assert!(!app.preview_controller.scrub_downscale_enabled());
    let _ = app.update(Message::Settings(SettingsMessage::SetScrubMinScale(
        CorePreviewScale::Half,
    )));
    assert_eq!(
        app.preview_controller.scrub_min_scale(),
        kerframe_session::PreviewScale::Half
    );
    assert_eq!(app.settings().hardware.scrub_debounce_ms, 125);

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::CpuDecodeThreads,
        "2".to_owned(),
    )));
    assert_eq!(
        app.settings().hardware.cpu_decode_threads,
        ThreadLimit::Manual(2)
    );
    let recorded = updates
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let last = recorded.last().ok_or("preview backend hardware update")?;
    assert_eq!(last.cpu_decode_threads, ThreadLimit::Manual(2));
    assert!(!last.scrub_downscale_enabled);
    Ok(())
}

#[test]
fn audio_settings_reconfigure_existing_playback_and_stop_tone_on_close()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    let mut app = settings_app(Settings::default())?;
    app.enable_persistence_paths(Some(path.clone()), None);
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    let _ = app.transport.take_test_command_log();

    let _ = app.update(Message::Settings(SettingsMessage::ToggleTestTone));
    let commands = app.transport.take_test_command_log();
    assert!(
        commands.iter().any(|command| matches!(
            command,
            PlaybackCommand::PlayTestTone {
                frequency_hz,
                level_dbfs
            } if (*frequency_hz - 440.0).abs() < f32::EPSILON && (*level_dbfs + 18.0).abs() < f32::EPSILON
        )),
        "test tone command uses deterministic 440 Hz/-18 dBFS: {commands:?}"
    );
    assert!(
        app.settings_modal_state()
            .is_some_and(|state| state.test_tone_active)
    );

    let _ = app.update(Message::Settings(SettingsMessage::SetAudioDevice(Some(
        "Built-in Output".to_owned(),
    ))));
    let _ = app.update(Message::Settings(SettingsMessage::SetAudioReconnect(false)));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::AudioSampleRate,
        "48000".to_owned(),
    )));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::AudioBufferFrames,
        "256".to_owned(),
    )));
    let commands = app.transport.take_test_command_log();
    let reconfigure: Vec<&AudioOutputConfig> = commands
        .iter()
        .filter_map(|command| match command {
            PlaybackCommand::ReconfigureAudio(config) => Some(config),
            _ => None,
        })
        .collect();
    assert!(
        !reconfigure.is_empty(),
        "audio changes send ReconfigureAudio"
    );
    let last = reconfigure.last().ok_or("reconfigure command")?;
    assert_eq!(last.device.as_deref(), Some("Built-in Output"));
    assert_eq!(last.sample_rate, Some(48_000));
    assert_eq!(last.buffer_frames, Some(256));
    assert!(!last.reconnect);
    assert_eq!(app.settings().hardware.audio_sample_rate, Some(48_000));
    assert_eq!(app.settings().hardware.audio_buffer_frames, Some(256));
    assert!(!app.settings().hardware.audio_reconnect);

    let writer = app.settings_writer.clone().ok_or("persistence writer")?;
    assert!(writer.wait_idle(Duration::from_secs(2)));
    let saved = kerframe_session::settings_io::load_from(&path)?;
    assert_eq!(
        saved.hardware.audio_device.as_deref(),
        Some("Built-in Output")
    );
    assert_eq!(saved.hardware.audio_sample_rate, Some(48_000));
    assert!(!saved.hardware.audio_reconnect);

    let _ = app.update(Message::Settings(SettingsMessage::Close));
    assert!(app.settings_modal.is_none());
    let commands = app.transport.take_test_command_log();
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, PlaybackCommand::StopTestTone)),
        "closing the modal stops any active test tone: {commands:?}"
    );
    Ok(())
}

#[test]
fn mcp_session_token_is_memory_only_and_never_serialized() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    let mut app = settings_app(Settings::default())?;
    app.enable_persistence_paths(Some(path.clone()), None);
    let token = "ab".repeat(32);
    let _ = app.update(Message::OpenMcp);
    let state = app.settings_modal_state().ok_or("modal state")?;
    assert_eq!(state.tab, SettingsTab::Mcp);
    assert!(state.mcp.status.snippet().is_none());
    app.mcp_event(UiEvent::Status {
        generation: 0,
        status: McpBridgeStatus::Loopback {
            endpoint: "127.0.0.1:49123".into(),
            token: Arc::new(zeroize::Zeroizing::new(token.clone())),
        },
    });
    assert!(!format!("{:?}", app.mcp).contains(&token));
    let _ = app.update(Message::Settings(SettingsMessage::SetMcpTransport(
        McpTransport::LoopbackTcp,
    )));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::McpLoopbackPort,
        "9433".to_owned(),
    )));
    let _ = app.update(Message::Settings(SettingsMessage::CommitMcpPort(
        "9433".into(),
    )));
    let writer = app.settings_writer.clone().ok_or("persistence writer")?;
    assert!(writer.wait_idle(Duration::from_secs(2)));
    let raw = std::fs::read_to_string(&path)?;
    assert!(
        !raw.contains(&token),
        "bearer token leaked to settings.json"
    );
    assert!(!raw.contains("mcp_token"));
    assert!(!serde_json::to_string(app.settings())?.contains(&token));
    let saved = kerframe_session::settings_io::load_from(&path)?;
    assert_eq!(saved.mcp.transport, McpTransport::LoopbackTcp);
    assert_eq!(saved.mcp.loopback_port, 9433);
    let state = app.settings_modal_state().ok_or("modal state")?;
    let config: serde_json::Value =
        serde_json::from_str(&state.mcp.status.snippet().ok_or("snippet")?)?;
    assert_eq!(
        config["mcpServers"]["kerframe"]["url"],
        "http://127.0.0.1:49123/mcp"
    );
    assert!(config.to_string().contains(&token));

    let _ = app.update(Message::Settings(SettingsMessage::Close));
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    assert_eq!(
        app.settings_modal_state()
            .and_then(|state| state.mcp.status.token()),
        Some(token.as_str()),
        "per-session token stays stable across modal reopen"
    );
    Ok(())
}

#[test]
fn keymap_override_editor_highlights_and_rejects_conflicts()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = settings_app(Settings::default())?;
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    let _ = app.update(Message::Settings(SettingsMessage::SelectTab(
        SettingsTab::Keymaps,
    )));
    let _ = app.update(Message::Settings(SettingsMessage::EditKeymapAction(
        "razor".to_owned(),
    )));
    assert_eq!(
        app.settings_modal_state()
            .map(|state| state.text(SettingsField::KeymapChord)),
        Some("C")
    );
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::KeymapChord,
        "M".to_owned(),
    )));
    let _ = app.update(Message::Settings(SettingsMessage::SaveKeymapOverride));
    let state = app.settings_modal_state().ok_or("modal state")?;
    assert!(
        state
            .error(SettingsField::KeymapChord)
            .is_some_and(|error| error.contains("add_marker") || error.contains("Conflict")),
        "conflict must be reported inline: {:?}",
        state.error(SettingsField::KeymapChord)
    );
    assert!(app.settings().keymap_overrides.is_empty());

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::KeymapChord,
        "Ctrl+Alt+R".to_owned(),
    )));
    let _ = app.update(Message::Settings(SettingsMessage::SaveKeymapOverride));
    assert_eq!(
        app.settings()
            .keymap_overrides
            .get("razor")
            .map(String::as_str),
        Some("Ctrl+Alt+R")
    );
    assert_eq!(
        app.settings_modal_state()
            .and_then(|state| state.error(SettingsField::KeymapChord)),
        None
    );
    let _ = app.update(Message::Settings(SettingsMessage::RemoveKeymapOverride(
        "razor".to_owned(),
    )));
    assert!(app.settings().keymap_overrides.is_empty());
    Ok(())
}

#[test]
fn export_defaults_and_cache_controls_update_saved_settings()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    let mut app = settings_app(Settings::default())?;
    app.enable_persistence_paths(Some(path.clone()), None);
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    let _ = app.update(Message::Settings(SettingsMessage::SelectTab(
        SettingsTab::Export,
    )));
    let _ = app.update(Message::Settings(SettingsMessage::SetDefaultPreset(
        ExportPreset::Master10Bit,
    )));
    let _ = app.update(Message::Settings(SettingsMessage::SetProgressiveDownload(
        false,
    )));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::ExportTargetLufs,
        "-16.0".to_owned(),
    )));
    assert_eq!(
        app.settings().export_defaults.default_preset,
        ExportPreset::Master10Bit
    );
    assert!(!app.settings().export_defaults.progressive_download);
    assert_eq!(app.settings().export_defaults.target_lufs, Some(-16.0));

    let _ = app.update(Message::Settings(SettingsMessage::SelectTab(
        SettingsTab::CacheStorage,
    )));
    let _ = app.update(Message::Settings(SettingsMessage::SetLimitMode {
        field: LimitField::Thumbnails,
        manual: true,
    }));
    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::L3QuotaThumbnails,
        "3072".to_owned(),
    )));
    assert_eq!(
        app.settings().hardware.l3_quotas.thumbnails,
        MemoryLimit::MiB(3072)
    );
    let _ = app.update(Message::Settings(SettingsMessage::CacheUsageLoaded(
        CacheUsageSnapshot {
            audio_conform_bytes: 10,
            proxies_bytes: 20,
            thumbnails_bytes: 30,
            render_cache_bytes: 40,
            free_bytes: Some(1024),
        },
    )));
    assert_eq!(
        app.settings_modal_state()
            .and_then(|state| state.cache_usage)
            .map(CacheUsageSnapshot::total_bytes),
        Some(100)
    );
    let writer = app.settings_writer.clone().ok_or("persistence writer")?;
    assert!(writer.wait_idle(Duration::from_secs(2)));
    let saved = kerframe_session::settings_io::load_from(&path)?;
    assert_eq!(
        saved.export_defaults.default_preset,
        ExportPreset::Master10Bit
    );
    assert_eq!(saved.export_defaults.target_lufs, Some(-16.0));
    assert_eq!(saved.hardware.l3_quotas.thumbnails, MemoryLimit::MiB(3072));

    // Diagnostic bundle action and audit fields remain callable without a GPU.
    let _ = app.update(Message::Settings(SettingsMessage::DiagnosticsRefresh));
    assert!(
        app.settings_modal_state()
            .and_then(|state| state.diagnostics_banner.as_ref())
            .is_some_and(|banner| banner.contains("FFmpeg:"))
    );
    assert!(HardwareSettings::default().audio_reconnect);
    assert_eq!(
        AudioOutputConfig::default(),
        AudioOutputConfig::from_hardware(&HardwareSettings::default())
    );
    Ok(())
}

#[test]
fn settings_modal_layout_contract_and_eleven_tabs() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(SettingsTab::ALL.len(), 11);
    let labels: Vec<&str> = SettingsTab::ALL.iter().map(|tab| tab.label()).collect();
    for required in [
        "General",
        "Appearance",
        "Keymaps",
        "GPU & Render",
        "Decode & Encode",
        "Cache & Storage",
        "Proxies",
        "Audio Hardware",
        "Export Defaults",
        "MCP & Agent",
        "Diagnostics",
    ] {
        assert!(
            labels.contains(&required),
            "missing settings tab {required}"
        );
    }
    let small = modal_dimensions(Size::new(640.0, 420.0));
    assert_eq!((small.width, small.height), (640.0, 420.0));
    let wide = modal_dimensions(Size::new(1600.0, 900.0));
    assert_eq!((wide.width, wide.height), (1312.0, 756.0));
    let adaptive = modal_dimensions(Size::new(1000.0, 700.0));
    assert_eq!((adaptive.width, adaptive.height), (920.0, 620.0));

    // The view renders all tabs and controls without filesystem I/O or panics.
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = settings_app(Settings::default())?;
    app.show_welcome = false;
    let _ = app.update(Message::Settings(SettingsMessage::Open));
    let mut element = app.view();
    let mut tree = iced::advanced::widget::Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &iced::advanced::layout::Limits::new(Size::ZERO, Size::new(1280.0, 800.0)),
    );
    let mut probe = TextProbe::default();
    element.as_widget_mut().operate(
        &mut tree,
        iced::advanced::layout::Layout::new(&node),
        &renderer,
        &mut probe,
    );
    let texts: Vec<&str> = probe.texts.iter().map(|(text, _)| text.as_str()).collect();
    for required in labels {
        assert!(
            texts.contains(&required),
            "rendered Settings view missing tab {required}: {texts:?}"
        );
    }
    assert!(texts.contains(&"Open settings.json"));
    assert!(texts.contains(&"Reset Section"));
    assert!(texts.contains(&Icon::X.glyph()));
    assert_eq!(
        app.settings_modal_state()
            .map(|state: &SettingsModalState| state.tab),
        Some(SettingsTab::General)
    );
    test_support::pause(Duration::from_millis(1));
    Ok(())
}

#[test]
fn settings_escape_dismisses_one_layer_at_a_time() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = settings_app(Settings::default())?;
    for message in [
        M::Open,
        M::Search("audio".into()),
        M::Dropdown(true),
        M::Escape,
    ] {
        let _ = app.update(Message::Settings(message));
    }
    let a = app.settings_modal_state().ok_or("modal")?;
    assert!(!a.dropdown);
    assert_eq!(a.query, "audio");
    let _ = app.update(Message::Settings(M::Escape));
    assert!(
        app.settings_modal_state()
            .is_some_and(|a| a.query.is_empty())
    );
    let _ = app.update(Message::Settings(M::EditKeymapAction("copy".into())));
    let _ = app.update(Message::Settings(M::Record("Ctrl+V".into())));
    assert!(
        app.settings_modal_state()
            .is_some_and(|a| a.error(SettingsField::KeymapChord).is_some())
    );
    let _ = app.update(Message::Settings(M::Escape));
    assert!(
        app.settings_modal_state()
            .is_some_and(|a| a.keymap_editing.is_none())
    );
    let _ = app.update(Message::Settings(M::Escape));
    assert!(app.settings_modal_state().is_none());
    Ok(())
}

#[test]
fn settings_presets_and_gpu_revert_survive_reopening() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = settings_app(Settings::default())?;
    for msg in [
        M::Open,
        M::Dimensions(Some((1080, 1920))),
        M::Fps(Some((30000, 1001))),
        M::SetGpuAdapter(kerframe_core::settings::GpuAdapterPolicy::SoftwareFallback),
        M::Close,
        M::Open,
    ] {
        let _ = app.update(Message::Settings(msg));
    }
    let a = app.settings_modal_state().ok_or("modal")?;
    assert_eq!(a.text(SettingsField::DefaultWidth), "1080");
    assert_eq!(a.text(SettingsField::DefaultHeight), "1920");
    assert_eq!(a.text(SettingsField::DefaultFpsDen), "1001");
    assert!(!a.restart_reasons().is_empty());
    let _ = app.update(Message::Settings(M::RevertGpu));
    assert!(
        app.settings_modal_state()
            .is_some_and(|a| a.restart_reasons().is_empty())
    );
    Ok(())
}

#[test]
fn closing_settings_during_playback_keeps_transport_and_preview_running()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(
        kerframe_core::Rational::new(30, 1),
        &[("clip", 0, 5_000_000)],
    );
    let mut app = App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    let renderer = Arc::new(kerframe_session::PreviewRenderer::spawn(
        |request: &kerframe_session::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);
    let _ = app.update(Message::Seek(0));
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    assert!(
        test_support::wait_until(
            || app.transport().active_preroll_token() == 0,
            Duration::from_secs(1),
        ),
        "playback preroll must open before settings open"
    );

    let _ = app.update(Message::Settings(SettingsMessage::Open));
    assert!(app.settings_modal.is_some());
    test_support::pause(Duration::from_millis(15));
    let _ = app.transport().take_test_command_log();

    let _ = app.update(Message::Settings(SettingsMessage::Close));
    assert!(app.settings_modal.is_none());

    let commands = app.transport().take_test_command_log();
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, PlaybackCommand::StopTestTone)),
        "closing settings must not stop a tone that was never started: {commands:?}"
    );
    assert!(app.transport().is_playing());

    let before = app.transport().playhead_us();
    test_support::pause(Duration::from_millis(20));
    assert!(
        app.transport().playhead_us() > before,
        "playhead must keep advancing after closing Settings"
    );
    assert!(app.preview_failure().is_none());
    assert!(renderer.current_error().is_none());

    let _ = app.update(Message::TogglePlayback);
    assert!(!app.transport().is_playing());
    Ok(())
}

#[test]
fn shortcut_search_and_binding_capture_are_exclusive() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = settings_app(Settings::default())?;
    for msg in [
        M::Open,
        M::EditKeymapAction("copy".into()),
        M::ToggleShortcutSearch,
        M::Record("S".into()),
    ] {
        let _ = app.update(Message::Settings(msg));
    }
    let a = app.settings_modal_state().ok_or("modal")?;
    assert!(a.keymap_editing.is_none() && !a.keymap_search_recording && a.keymap_search_exact);
    assert_eq!(a.text(SettingsField::KeymapSearch), "S");
    for msg in [
        M::TextChanged(SettingsField::KeymapSearch, "save".into()),
        M::ToggleShortcutSearch,
        M::Escape,
    ] {
        let _ = app.update(Message::Settings(msg));
    }
    let a = app.settings_modal_state().ok_or("modal")?;
    assert!(!a.keymap_search_exact && !a.keymap_search_recording);
    assert_eq!(a.text(SettingsField::KeymapSearch), "save");
    Ok(())
}
