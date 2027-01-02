//! Pure parsing, formatting and background task builders for the Settings modal.

use crate::protocol::export_presets::delete_export_template;
use crate::protocol::export_presets::load_export_templates;
use std::path::PathBuf;

use iced::Task;
use kerframe_core::Rational;
use kerframe_core::frames::{CacheScope, L3Category};
use kerframe_core::settings::{AppSettings, MemoryLimit, SessionLimit, ThreadLimit};
use kerframe_session::media::CacheUsageSnapshot;

use crate::modals::settings::{ExportTemplateInfo, SettingsField, SettingsMessage};
use crate::protocol::Message;

pub(crate) fn apply_text_field(
    candidate: &mut AppSettings,
    field: SettingsField,
    value: &str,
) -> Result<(), String> {
    match field {
        SettingsField::AutosaveInterval
        | SettingsField::AutosaveDepth
        | SettingsField::DefaultWidth
        | SettingsField::DefaultHeight
        | SettingsField::DefaultFpsNum
        | SettingsField::DefaultFpsDen
        | SettingsField::DefaultSampleRate
        | SettingsField::UiLanguage => apply_general_text_field(candidate, field, value),
        SettingsField::UiFont
        | SettingsField::MonoFont
        | SettingsField::BaseFontSize
        | SettingsField::UiScale => apply_appearance_text_field(candidate, field, value),
        SettingsField::ScrubDebounce
        | SettingsField::HwDecodeSessions
        | SettingsField::CpuDecodeThreads
        | SettingsField::CpuExportThreads
        | SettingsField::L1VramLimit
        | SettingsField::L2RamLimit
        | SettingsField::L3TotalLimit
        | SettingsField::L3QuotaAudio
        | SettingsField::L3QuotaProxies
        | SettingsField::L3QuotaThumbnails
        | SettingsField::L3CacheDir
        | SettingsField::ProxyDir
        | SettingsField::AudioSampleRate
        | SettingsField::AudioBufferFrames
        | SettingsField::AudioMicroFade => apply_hardware_text_field(candidate, field, value),
        SettingsField::ExportOutputDir
        | SettingsField::ExportTargetLufs
        | SettingsField::McpLoopbackPort => apply_output_text_field(candidate, field, value),
        SettingsField::EffectFavoriteInput
        | SettingsField::KeymapSearch
        | SettingsField::KeymapAction
        | SettingsField::KeymapChord => Ok(()),
    }
}

fn apply_general_text_field(
    candidate: &mut AppSettings,
    field: SettingsField,
    value: &str,
) -> Result<(), String> {
    let trimmed = value.trim();
    match field {
        SettingsField::AutosaveInterval => {
            let interval = parse_whole(value)?;
            if !(5..=3600).contains(&interval) {
                return Err("Enter a whole number within 5–3600 seconds.".into());
            }
            candidate.general.autosave_interval_s = interval;
        }
        SettingsField::AutosaveDepth => {
            let depth = parse_whole(value)?;
            if !(1..=100).contains(&depth) {
                return Err("Enter a whole number within 1–100 files.".into());
            }
            candidate.general.autosave_depth = depth;
        }
        SettingsField::DefaultWidth => {
            candidate.general.default_canvas.width = parse_whole(value)?;
        }
        SettingsField::DefaultHeight => {
            candidate.general.default_canvas.height = parse_whole(value)?;
        }
        SettingsField::DefaultFpsNum => {
            let num = parse_i64(value)?;
            candidate.general.default_canvas.fps =
                Rational::new(num, candidate.general.default_canvas.fps.den);
        }
        SettingsField::DefaultFpsDen => {
            let den = parse_i64(value)?;
            candidate.general.default_canvas.fps =
                Rational::new(candidate.general.default_canvas.fps.num, den);
        }
        SettingsField::DefaultSampleRate => {
            candidate.general.default_canvas.sample_rate = parse_whole(value)?;
        }
        SettingsField::UiLanguage => {
            candidate.general.ui_language = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        _ => {}
    }
    Ok(())
}

fn apply_appearance_text_field(
    candidate: &mut AppSettings,
    field: SettingsField,
    value: &str,
) -> Result<(), String> {
    let trimmed = value.trim();
    match field {
        SettingsField::UiFont => {
            candidate.appearance.ui_font = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        SettingsField::MonoFont => {
            candidate.appearance.mono_font = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        SettingsField::BaseFontSize => {
            candidate.appearance.base_font_size = parse_decimal(value)?;
        }
        SettingsField::UiScale => {
            let percent = parse_decimal(value)?;
            if !(50.0..=400.0).contains(&percent) {
                return Err("Enter a percentage within 50–400%.".into());
            }
            candidate.appearance.ui_scale = percent / 100.;
        }
        _ => {}
    }
    Ok(())
}

fn apply_hardware_text_field(
    candidate: &mut AppSettings,
    field: SettingsField,
    value: &str,
) -> Result<(), String> {
    let trimmed = value.trim();
    match field {
        SettingsField::ScrubDebounce => {
            candidate.hardware.scrub_debounce_ms = parse_whole(value)?;
        }
        SettingsField::HwDecodeSessions => {
            candidate.hardware.hw_decode_sessions =
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    SessionLimit::Auto
                } else {
                    SessionLimit::Limit(parse_whole(value)?)
                };
        }
        SettingsField::CpuDecodeThreads => {
            candidate.hardware.cpu_decode_threads =
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    ThreadLimit::Auto
                } else {
                    ThreadLimit::Manual(value.trim().parse::<u16>().map_err(|_| {
                        "Enter a whole number between 1 and 65535, or auto.".to_owned()
                    })?)
                };
        }
        SettingsField::CpuExportThreads => {
            candidate.hardware.cpu_export_threads =
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    ThreadLimit::Auto
                } else {
                    ThreadLimit::Manual(value.trim().parse::<u16>().map_err(|_| {
                        "Enter a whole number between 1 and 65535, or auto.".to_owned()
                    })?)
                };
        }
        SettingsField::L1VramLimit
        | SettingsField::L2RamLimit
        | SettingsField::L3TotalLimit
        | SettingsField::L3QuotaAudio
        | SettingsField::L3QuotaProxies
        | SettingsField::L3QuotaThumbnails => {
            let mib = value
                .trim()
                .parse::<u64>()
                .map_err(|_| "Enter a whole number of MiB.".to_owned())?;
            let limit = MemoryLimit::MiB(mib);
            match field {
                SettingsField::L1VramLimit => candidate.hardware.l1_vram_limit = limit,
                SettingsField::L2RamLimit => candidate.hardware.l2_ram_limit = limit,
                SettingsField::L3TotalLimit => candidate.hardware.l3_total_limit = limit,
                SettingsField::L3QuotaAudio => {
                    candidate.hardware.l3_quotas.audio_conform = limit;
                }
                SettingsField::L3QuotaProxies => {
                    candidate.hardware.l3_quotas.proxies = limit;
                }
                SettingsField::L3QuotaThumbnails => {
                    candidate.hardware.l3_quotas.thumbnails = limit;
                }
                _ => {}
            }
        }
        SettingsField::L3CacheDir => {
            candidate.hardware.l3_cache_dir = path_from_text(value);
        }
        SettingsField::ProxyDir => {
            candidate.hardware.proxy_dir = path_from_text(value);
        }
        SettingsField::AudioSampleRate => {
            candidate.hardware.audio_sample_rate = optional_whole(value)?;
        }
        SettingsField::AudioBufferFrames => {
            candidate.hardware.audio_buffer_frames = optional_whole(value)?;
        }
        SettingsField::AudioMicroFade => {
            candidate.hardware.audio_default_micro_fade_us = {
                let ms = parse_decimal(value)?;
                if ms != 0. && !(5.0..=20.).contains(&ms) {
                    return Err("Use 0 or 5–20 ms.".into());
                }
                (ms * 1000.).round() as i64
            };
        }
        _ => {}
    }
    Ok(())
}

fn apply_output_text_field(
    candidate: &mut AppSettings,
    field: SettingsField,
    value: &str,
) -> Result<(), String> {
    let trimmed = value.trim();
    match field {
        SettingsField::ExportOutputDir => {
            candidate.export_defaults.output_dir = path_from_text(value);
        }
        SettingsField::ExportTargetLufs => {
            candidate.export_defaults.target_lufs = if trimmed.is_empty() {
                None
            } else {
                Some(parse_decimal(value)?)
            };
        }
        SettingsField::McpLoopbackPort => {
            candidate.mcp.loopback_port = value
                .trim()
                .parse::<u16>()
                .map_err(|_| "Enter a whole number between 1 and 65535.".to_owned())?;
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn settings_error_text(error: &kerframe_core::settings::SettingsError) -> String {
    match error {
        kerframe_core::settings::SettingsError::Invalid(message) => message.clone(),
        other => other.to_string(),
    }
}

fn parse_whole(value: &str) -> Result<u32, String> {
    value
        .trim()
        .parse::<u32>()
        .map_err(|_| "Enter a whole number.".to_owned())
}

fn parse_i64(value: &str) -> Result<i64, String> {
    value
        .trim()
        .parse::<i64>()
        .map_err(|_| "Enter a whole number.".to_owned())
}

fn parse_decimal(value: &str) -> Result<f32, String> {
    value
        .trim()
        .parse::<f32>()
        .map_err(|_| "Enter a decimal number.".to_owned())
}

fn optional_whole(value: &str) -> Result<Option<u32>, String> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_whole(value).map(Some)
    }
}

fn path_from_text(value: &str) -> Option<PathBuf> {
    if value.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(value))
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value >= KIB * KIB * KIB {
        format!("{:.2} GiB", value / (KIB * KIB * KIB))
    } else if value >= KIB * KIB {
        format!("{:.1} MiB", value / (KIB * KIB))
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn cache_scope_label(scope: CacheScope) -> &'static str {
    match scope {
        CacheScope::L1 => "L1 cache",
        CacheScope::L2 => "L2 cache",
        CacheScope::L3(L3Category::AudioConform) => "L3 Audio Conform",
        CacheScope::L3(L3Category::Proxies) => "L3 Proxies",
        CacheScope::L3(L3Category::Thumbnails) => "L3 Thumbnails",
        CacheScope::L3(L3Category::RenderCache) => "L3 Render Cache",
        CacheScope::AllL3 => "all L3 caches",
    }
}

pub(crate) fn refresh_cache_usage_task(
    jobs: crate::protocol::jobs::BackgroundJobsState,
    settings: &AppSettings,
) -> Task<Message> {
    let id = jobs.start(
        crate::protocol::jobs::JobKind::CacheScan,
        "Disk cache".into(),
        None,
    );
    let cache_dir = settings.hardware.l3_cache_dir.clone();
    let proxy_dir = settings.hardware.proxy_dir.clone();
    Task::perform(
        async move {
            let scan = tokio::task::spawn_blocking(move || {
                let root = kerframe_session::media::resolve_cache_root(cache_dir.as_deref());
                kerframe_session::media::cache_usage_snapshot(&root, proxy_dir.as_deref())
            })
            .await;
            jobs.finish(id, scan.as_ref().err().map(ToString::to_string));
            scan.unwrap_or_default()
        },
        |snapshot: CacheUsageSnapshot| {
            Message::Settings(SettingsMessage::CacheUsageLoaded(snapshot))
        },
    )
}
pub(crate) fn refresh_audio_outputs_task() -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(kerframe_session::audio::enumerate_audio_outputs)
                .await
                .unwrap_or_default()
        },
        |hosts| Message::Settings(SettingsMessage::AudioOutputsLoaded(hosts)),
    )
}

pub(crate) fn codec_probes_task(
    jobs: crate::protocol::jobs::BackgroundJobsState,
    reset_cache: bool,
    identity: Option<kerframe_session::media::CodecProbeIdentity>,
) -> Task<Message> {
    let id = jobs.start(
        crate::protocol::jobs::JobKind::CodecProbes,
        "Codec probes".into(),
        None,
    );
    let executable = std::env::current_exe().ok();
    let cache_path = kerframe_session::media::codec_probe_cache_path();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                if reset_cache {
                    let _ = kerframe_session::media::reset_codec_probe_cache();
                }
                let is_kerframe_cli = executable.as_ref().is_some_and(|path| {
                    path.file_stem()
                        .and_then(|stem| stem.to_str())
                        .is_some_and(|stem| stem == "kerframe")
                });
                if is_kerframe_cli
                    && let (Some(executable), Some(identity)) = (executable, identity)
                    && let Ok(task) = kerframe_session::media::spawn_codec_probe_with_refresh(
                        executable,
                        identity,
                        cache_path,
                        reset_cache,
                    )
                    && let Ok(report) = task.recv()
                {
                    return Ok(report.encoders);
                }
                Ok(kerframe_session::media::detect_encoders())
            })
            .await
            .map_err(|error| error.to_string())?
        },
        move |result| {
            jobs.finish(id, result.as_ref().err().cloned());
            Message::Settings(SettingsMessage::CodecProbesFinished(result))
        },
    )
}

pub(crate) fn refresh_export_templates_task() -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(|| {
                load_export_templates()
                    .into_iter()
                    .map(|template| ExportTemplateInfo {
                        name: template.name,
                        path: template.path,
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default()
        },
        |templates| Message::Settings(SettingsMessage::ExportTemplatesLoaded(templates)),
    )
}

pub(crate) fn delete_export_template_task(path: PathBuf) -> Task<Message> {
    let message_path = path.clone();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || delete_export_template(&path))
                .await
                .map_err(|error| error.to_string())?
        },
        move |result| {
            Message::Settings(SettingsMessage::ExportTemplateDeleted {
                path: message_path,
                result,
            })
        },
    )
}

pub(crate) fn pick_directory_task(field: SettingsField, title: &'static str) -> Task<Message> {
    Task::perform(
        async move {
            rfd::AsyncFileDialog::new()
                .set_title(title)
                .pick_folder()
                .await
                .map(|handle| handle.path().to_path_buf())
        },
        move |path| Message::Settings(SettingsMessage::PathPicked { field, path }),
    )
}

pub(crate) fn font_names_task() -> Task<Message> {
    Task::perform(
        async {
            tokio::task::spawn_blocking(|| {
                let mut families = std::collections::BTreeMap::new();
                if let Ok(mut system) = iced_wgpu::graphics::text::font_system().write() {
                    for face in system.raw().db().faces() {
                        if let Some((name, _)) = face.families.first() {
                            families.insert(name.clone(), face.monospaced);
                        }
                    }
                }
                families.into_iter().collect()
            })
            .await
            .unwrap_or_default()
        },
        |v| Message::Settings(SettingsMessage::FontNames(v)),
    )
}
#[expect(
    clippy::disallowed_methods,
    reason = "Open the settings file with the platform file handler"
)]
pub(crate) fn open_settings_file(settings: AppSettings) -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                let path = kerframe_session::settings_io::settings_path()
                    .ok_or("Settings folder unavailable")?;
                if !path.try_exists().map_err(|e| e.to_string())? {
                    kerframe_session::settings_io::save_to(&settings, &path)
                        .map_err(|e| e.to_string())?;
                }
                #[cfg(target_os = "windows")]
                let mut cmd = std::process::Command::new("notepad.exe");
                #[cfg(target_os = "macos")]
                let mut cmd = std::process::Command::new("open");
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                let mut cmd = std::process::Command::new("xdg-open");
                cmd.arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())?
        },
        |r| Message::Settings(SettingsMessage::FileOpened(r)),
    )
}
