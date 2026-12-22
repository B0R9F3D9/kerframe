//! Session logging, log rotation, startup banner, lock-free crash recovery and Diagnostic Bundle export.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use directories::{BaseDirs, ProjectDirs};
use kerframe_core::{
    APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER, ArcSwapOption, ExportConfig, Project,
    ProjectSnapshot, save_project_atomic, to_json_string,
};
use kerframe_media::{FfmpegRuntimeInfo, detect_encoders, ffmpeg_runtime_info};
use kerframe_render::{RenderDevice, wgpu};
use serde::Serialize;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use zip::CompressionMethod;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// Maximum number of session log files retained in [`DiagnosticPaths::logs_dir`].
pub(crate) const MAX_RETAINED_LOGS: usize = 10;
/// Maximum number of most recent log files included inside a Diagnostic Bundle `.zip`.
pub(crate) const BUNDLE_RECENT_LOGS: usize = 2;

/// Filesystem directories for session logs and crash recovery artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiagnosticPaths {
    pub logs_dir: PathBuf,
    pub crash_dir: PathBuf,
}

impl DiagnosticPaths {
    /// Resolves OS-standard application directories via `ProjectDirs` (or `KERFRAME_DIAGNOSTICS_DIR`),
    /// falling back to `temp_dir`.
    pub(crate) fn system() -> Self {
        if let Some(custom) = std::env::var_os("KERFRAME_DIAGNOSTICS_DIR")
            && !custom.is_empty()
        {
            return Self::from_base_dir(Path::new(&custom));
        }
        if let Some(dirs) = ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_APPLICATION) {
            return Self::from_base_dir(dirs.data_local_dir());
        }
        Self::from_base_dir(&std::env::temp_dir().join("kerframe"))
    }

    /// Creates isolated log/crash directories beneath `base_dir` (used by tests and sandboxes).
    pub(crate) fn from_base_dir(base_dir: &Path) -> Self {
        Self {
            logs_dir: base_dir.join("logs"),
            crash_dir: base_dir.join("crash"),
        }
    }
}

pub(crate) fn codec_cache_path() -> PathBuf {
    if let Some(custom) = std::env::var_os("KERFRAME_DIAGNOSTICS_DIR")
        && !custom.is_empty()
    {
        return Path::new(&custom).join("cache").join("encoder_cache.json");
    }
    ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_APPLICATION)
        .map_or_else(
            || std::env::temp_dir().join("kerframe"),
            |dirs| dirs.cache_dir().to_path_buf(),
        )
        .join("encoder_cache.json")
}

/// Active tracing file logging session; keep alive until process exit so buffered logs flush.
pub(crate) struct LogSession {
    pub path: PathBuf,
    _guard: WorkerGuard,
}

/// Hardware/OS/FFmpeg environment summary recorded at startup and inside Diagnostic Bundles.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct StartupBanner {
    pub kerframe_version: &'static str,
    pub git_commit: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub cpu_cores: usize,
    pub total_ram_bytes: Option<u64>,
    pub gpu: GpuDiagnosticStatus,
    pub ffmpeg: FfmpegRuntimeInfo,
    pub encoders: Vec<kerframe_core::EncoderInfo>,
    pub audio_device: String,
}

/// GPU adapter status recorded for startup diagnostics.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum GpuDiagnosticStatus {
    Available(Box<GpuDiagnosticDetails>),
    Unavailable { reason: String },
}

/// Detailed `wgpu` adapter properties and required limits.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct GpuDiagnosticDetails {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub device_type: String,
    pub backend: String,
    pub driver: String,
    pub driver_info: String,
    pub max_texture_dimension_2d: u32,
    pub max_buffer_size: u64,
    pub max_storage_buffer_binding_size: u32,
    pub texture_format_16bit_norm: bool,
    pub nv12_storage_supported: bool,
    pub p010_storage_supported: bool,
}

/// Optional artifacts included when exporting a Diagnostic Bundle `.zip`.
pub(crate) struct DoctorBundleOptions<'a> {
    pub project: Option<&'a Project>,
    pub export_config: Option<&'a ExportConfig>,
    pub run_encoder_probe: bool,
}

/// Summary of the generated Diagnostic Bundle archive.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DiagnosticBundleReport {
    pub output_zip: PathBuf,
    pub banner: StartupBanner,
    pub logs_included: Vec<String>,
    pub crash_dump_included: Option<String>,
    pub included_project: bool,
    pub included_export_config: bool,
}

fn file_log_filter_spec(rust_log: Option<&str>) -> String {
    let Some(raw) = rust_log.map(str::trim).filter(|s| !s.is_empty()) else {
        return "debug".to_owned();
    };
    if raw.to_ascii_lowercase().contains("trace") {
        if raw.eq_ignore_ascii_case("trace") {
            "trace".to_owned()
        } else {
            // Keep file logging at DEBUG minimum even when selective trace directives are passed.
            format!("debug,{raw}")
        }
    } else {
        "debug".to_owned()
    }
}

fn stderr_log_filter_spec(rust_log: Option<&str>) -> String {
    let Some(raw) = rust_log.map(str::trim).filter(|s| !s.is_empty()) else {
        return "info".to_owned();
    };
    let clamped: Vec<String> = raw
        .split(',')
        .filter_map(|part| {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Some((target, level)) = trimmed.split_once('=') {
                let lower = level.trim().to_ascii_lowercase();
                if lower == "trace" || lower == "debug" {
                    Some(format!("{}=info", target.trim()))
                } else {
                    Some(trimmed.to_owned())
                }
            } else {
                let lower = trimmed.to_ascii_lowercase();
                if lower == "trace" || lower == "debug" {
                    Some("info".to_owned())
                } else {
                    Some(trimmed.to_owned())
                }
            }
        })
        .collect();
    if clamped.is_empty() {
        "info".to_owned()
    } else {
        clamped.join(",")
    }
}

/// Initializes session logging (`DEBUG` minimum in rotating log files, `INFO/WARN` on stderr) and
/// keeps at most [`MAX_RETAINED_LOGS`] recent session log files.
pub(crate) fn init_session_logging(paths: &DiagnosticPaths) -> Result<LogSession> {
    fs::create_dir_all(&paths.logs_dir).with_context(|| {
        format!(
            "failed to create log directory {}",
            paths.logs_dir.display()
        )
    })?;
    rotate_logs(&paths.logs_dir, MAX_RETAINED_LOGS.saturating_sub(1))?;

    let stamp = unix_millis_stamp();
    let pid = std::process::id();
    let log_path = paths.logs_dir.join(format!("kerframe-{stamp}-{pid}.log"));
    let file = File::create(&log_path)
        .with_context(|| format!("failed to create session log {}", log_path.display()))?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file);

    let rust_log = std::env::var("RUST_LOG").ok();
    let file_spec = file_log_filter_spec(rust_log.as_deref());
    let stderr_spec = stderr_log_filter_spec(rust_log.as_deref());
    let file_filter = EnvFilter::try_new(&file_spec).unwrap_or_else(|_| EnvFilter::new("debug"));
    let stderr_filter = EnvFilter::try_new(&stderr_spec).unwrap_or_else(|_| EnvFilter::new("info"));

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking)
        .with_ansi(false);
    let stderr_layer = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);

    use tracing_subscriber::Layer;
    let _ = tracing_subscriber::registry()
        .with(file_layer.with_filter(file_filter))
        .with(stderr_layer.with_filter(stderr_filter))
        .try_init();

    Ok(LogSession {
        path: log_path,
        _guard: guard,
    })
}

/// Deletes the oldest `kerframe-*.log` files in `logs_dir` until at most `max_keep` remain.
pub(crate) fn rotate_logs(logs_dir: &Path, max_keep: usize) -> Result<usize> {
    let mut entries = list_matching_files(logs_dir, "kerframe-", ".log")?;
    if entries.len() <= max_keep {
        return Ok(0);
    }
    let remove_count = entries.len() - max_keep;
    let mut removed = 0_usize;
    for path in entries.drain(..remove_count) {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Collects hardware, OS, GPU and FFmpeg diagnostics for the startup banner and `kerframe doctor`.
///
/// Reuses `existing_device` when provided so cold startup avoids initializing a duplicate GPU device.
pub(crate) fn collect_startup_banner(
    run_encoder_probe: bool,
    existing_device: Option<&RenderDevice>,
) -> StartupBanner {
    let cpu_cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    let gpu = match existing_device {
        Some(device) => GpuDiagnosticStatus::Available(Box::new(collect_gpu_details(device))),
        None => match RenderDevice::new_headless() {
            Ok(device) => GpuDiagnosticStatus::Available(Box::new(collect_gpu_details(&device))),
            Err(error) => GpuDiagnosticStatus::Unavailable {
                reason: error.to_string(),
            },
        },
    };
    let encoders = if run_encoder_probe {
        detect_encoders()
    } else {
        Vec::new()
    };
    StartupBanner {
        kerframe_version: env!("CARGO_PKG_VERSION"),
        git_commit: option_env!("KERFRAME_GIT_COMMIT").unwrap_or("unknown"),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        cpu_cores,
        total_ram_bytes: query_total_ram_bytes(),
        gpu,
        ffmpeg: ffmpeg_runtime_info(),
        encoders,
        audio_device: "uninitialized".to_owned(),
    }
}

fn collect_gpu_details(render_device: &RenderDevice) -> GpuDiagnosticDetails {
    let limits = render_device.device.limits();
    let features = render_device.device.features();
    GpuDiagnosticDetails {
        name: render_device.info.name.clone(),
        vendor: render_device.info.vendor,
        device: render_device.info.device,
        device_type: format!("{:?}", render_device.info.device_type),
        backend: format!("{:?}", render_device.info.backend),
        driver: render_device.info.driver.clone(),
        driver_info: render_device.info.driver_info.clone(),
        max_texture_dimension_2d: limits.max_texture_dimension_2d,
        max_buffer_size: limits.max_buffer_size,
        max_storage_buffer_binding_size: limits.max_storage_buffer_binding_size,
        texture_format_16bit_norm: features.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
        nv12_storage_supported: render_device.nv12_storage_supported,
        p010_storage_supported: render_device.p010_storage_supported,
    }
}

/// Logs the collected startup banner through `tracing::info!`.
pub(crate) fn log_startup_banner(banner: &StartupBanner) {
    let gpu_summary = match &banner.gpu {
        GpuDiagnosticStatus::Available(details) => format!(
            "{} ({}, nv12_storage={}, p010_storage={}, 16bit_norm={})",
            details.name,
            details.backend,
            details.nv12_storage_supported,
            details.p010_storage_supported,
            details.texture_format_16bit_norm
        ),
        GpuDiagnosticStatus::Unavailable { reason } => format!("unavailable: {reason}"),
    };
    tracing::info!(
        version = banner.kerframe_version,
        commit = banner.git_commit,
        os = banner.os,
        arch = banner.arch,
        cpu_cores = banner.cpu_cores,
        ram_bytes = ?banner.total_ram_bytes,
        gpu = %gpu_summary,
        avcodec = %banner.ffmpeg.avcodec,
        avformat = %banner.ffmpeg.avformat,
        avutil = %banner.ffmpeg.avutil,
        swscale = %banner.ffmpeg.swscale,
        swresample = %banner.ffmpeg.swresample,
        ffmpeg_build = %banner.ffmpeg.build_type,
        audio = %banner.audio_device,
        "kerframe startup banner"
    );
}

/// Installs a global panic hook that writes a crash report and saves a lock-free recovery snapshot.
pub(crate) fn install_panic_hook(
    paths: DiagnosticPaths,
    recovery_snapshot: Arc<ArcSwapOption<ProjectSnapshot>>,
) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = panic_payload_message(info);
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let _ = write_crash_report(
            &paths,
            &recovery_snapshot,
            &message,
            location.as_deref(),
            &backtrace,
        );
        previous(info);
    }));
}

fn panic_payload_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Writes a crash text file and lock-free recovery project copy from `recovery_snapshot`.
pub(crate) fn write_crash_report(
    paths: &DiagnosticPaths,
    recovery_snapshot: &ArcSwapOption<ProjectSnapshot>,
    message: &str,
    location: Option<&str>,
    backtrace: &str,
) -> Result<(PathBuf, Option<PathBuf>)> {
    fs::create_dir_all(&paths.crash_dir).with_context(|| {
        format!(
            "failed to create crash directory {}",
            paths.crash_dir.display()
        )
    })?;
    let stamp = unix_millis_stamp();
    let pid = std::process::id();
    let crash_path = paths.crash_dir.join(format!("crash-{stamp}-{pid}.txt"));
    let body = format!(
        "kerframe {} ({}/{})\nlocation: {}\nmessage: {}\n\nbacktrace:\n{}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        location.unwrap_or("unknown"),
        message,
        backtrace
    );
    fs::write(&crash_path, body)
        .with_context(|| format!("failed to write crash report {}", crash_path.display()))?;

    let recovery_path = if let Some(snapshot) = recovery_snapshot.load_full() {
        let out = paths
            .crash_dir
            .join(format!("recovery-{stamp}-{pid}.kerframe.json"));
        save_project_atomic(&snapshot, &out)
            .with_context(|| format!("failed to write recovery snapshot to {}", out.display()))?;
        Some(out)
    } else {
        None
    };

    Ok((crash_path, recovery_path))
}

/// Strips user names, local paths, and project titles/authors before bundling for issue reports.
pub(crate) fn sanitize_project_for_bundle(project: &Project) -> Project {
    let mut sanitized = project.clone();
    sanitized.metadata.name = "<redacted>".to_owned();
    sanitized.metadata.author = None;
    sanitized.metadata.description = None;
    for asset_arc in sanitized.assets.values_mut() {
        let asset = Arc::make_mut(asset_arc);
        let ext = Path::new(&asset.relative_path)
            .extension()
            .and_then(|value| value.to_str())
            .filter(|ext| !ext.is_empty() && ext.len() <= 16)
            .map(|ext| format!(".{}", ext.to_ascii_lowercase()))
            .unwrap_or_default();
        asset.relative_path = format!("redacted://{}{ext}", asset.id);
        asset.fallback_absolute_path.clear();
    }
    sanitized
}

/// Strips filesystem paths from an [`ExportConfig`] before bundling into diagnostics.
pub(crate) fn sanitize_export_config(config: &ExportConfig) -> ExportConfig {
    let mut sanitized = config.clone();
    let ext = Path::new(&config.output_path)
        .extension()
        .and_then(|value| value.to_str())
        .filter(|ext| !ext.is_empty() && ext.len() <= 16)
        .map(|ext| format!(".{}", ext.to_ascii_lowercase()))
        .unwrap_or_default();
    sanitized.output_path = format!("redacted://export{ext}");
    sanitized
}

/// Redacts OS user names and home directory paths case-insensitively from bundle text without
/// matching short bare tokens such as JSON keys (`"id": ...`).
pub(crate) fn sanitize_text(
    input: &str,
    home_dir: Option<&Path>,
    username: Option<&str>,
) -> String {
    let mut text = input.to_owned();
    if let Some(home) = home_dir {
        let home_str = home.to_string_lossy();
        if home_str.len() > 1 {
            text =
                replace_case_insensitive_with(&text, home_str.as_ref(), "<HOME>", |_, _, _| true);
            let json_escaped = home_str.replace('\\', "\\\\");
            if json_escaped != home_str.as_ref() {
                text =
                    replace_case_insensitive_with(&text, &json_escaped, "<HOME>", |_, _, _| true);
            }
            let forward = home_str.replace('\\', "/");
            if forward != home_str.as_ref() && forward.len() > 1 {
                text = replace_case_insensitive_with(&text, &forward, "<HOME>", |_, _, _| true);
            }
        }
    }
    if let Some(user) = username {
        let trimmed = user.trim();
        if trimmed.chars().count() >= 2 {
            let char_len = trimmed.chars().count();
            text = replace_case_insensitive_with(&text, trimmed, "<USER>", |full, start, end| {
                should_redact_username_occurrence(full, start, end, char_len)
            });
        }
    }
    text
}

fn match_case_insensitive_end(slice: &str, needle: &str) -> Option<usize> {
    let mut hay = slice.char_indices();
    let mut matched_end = 0_usize;
    for needle_ch in needle.chars() {
        let (idx, hay_ch) = hay.next()?;
        if !hay_ch.to_lowercase().eq(needle_ch.to_lowercase()) {
            return None;
        }
        matched_end = idx + hay_ch.len_utf8();
    }
    Some(matched_end)
}

fn replace_case_insensitive_with(
    input: &str,
    needle: &str,
    replacement: &str,
    should_replace: impl Fn(&str, usize, usize) -> bool,
) -> String {
    if needle.is_empty() {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while cursor < input.len() {
        if let Some(rel_end) = match_case_insensitive_end(&input[cursor..], needle)
            && rel_end > 0
            && should_replace(input, cursor, cursor + rel_end)
        {
            out.push_str(replacement);
            cursor += rel_end;
            continue;
        }
        let Some(ch) = input[cursor..].chars().next() else {
            break;
        };
        out.push(ch);
        cursor += ch.len_utf8();
    }
    out
}

fn should_redact_username_occurrence(
    full: &str,
    start: usize,
    end: usize,
    user_char_len: usize,
) -> bool {
    let before = &full[..start];
    let after = &full[end..];
    let prev_char = before.chars().next_back();
    let next_char = after.chars().next();
    let before_lower = before.to_ascii_lowercase();
    let after_os_user_root = [
        "/users/",
        "\\users\\",
        "\\\\users\\\\",
        "/home/",
        "\\home\\",
        "users/",
        "users\\",
        "users\\\\",
        "home/",
        "home\\",
    ]
    .iter()
    .any(|prefix| before_lower.ends_with(prefix));
    if after_os_user_root && !next_char.is_some_and(char::is_alphanumeric) {
        return true;
    }
    // Redact standalone longer usernames at path separators without touching JSON keys or short words.
    user_char_len >= 4
        && ((matches!(prev_char, Some('/' | '\\'))
            && !next_char.is_some_and(char::is_alphanumeric))
            || (matches!(next_char, Some('/' | '\\'))
                && !prev_char.is_some_and(char::is_alphanumeric)))
}

struct TempZipGuard(Option<PathBuf>);

impl Drop for TempZipGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Builds a compressed Diagnostic Bundle `.zip` (banner, latest 2 logs, latest crash dump,
/// active export config and sanitized project without media files or personal paths).
pub(crate) fn build_diagnostic_bundle(
    output_zip: &Path,
    paths: &DiagnosticPaths,
    options: &DoctorBundleOptions<'_>,
) -> Result<DiagnosticBundleReport> {
    let base_dirs = BaseDirs::new();
    let env_home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let home_dir = base_dirs
        .as_ref()
        .map(BaseDirs::home_dir)
        .or(env_home.as_deref());
    let username = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok();
    build_diagnostic_bundle_with_env(output_zip, paths, options, home_dir, username.as_deref())
}

fn build_diagnostic_bundle_with_env(
    output_zip: &Path,
    paths: &DiagnosticPaths,
    options: &DoctorBundleOptions<'_>,
    home_dir: Option<&Path>,
    username: Option<&str>,
) -> Result<DiagnosticBundleReport> {
    let banner = collect_startup_banner(options.run_encoder_probe, None);
    let scrub = |raw: &str| sanitize_text(raw, home_dir, username);

    let parent = output_zip
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;
    let temp_zip = parent.join(format!(
        ".{}.tmp-{}",
        output_zip
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("doctor-bundle.zip"),
        std::process::id()
    ));
    let mut temp_guard = TempZipGuard(Some(temp_zip.clone()));

    let mut report = DiagnosticBundleReport {
        output_zip: output_zip.to_path_buf(),
        banner: banner.clone(),
        logs_included: Vec::new(),
        crash_dump_included: None,
        included_project: false,
        included_export_config: false,
    };

    {
        let file = File::create(&temp_zip)
            .with_context(|| format!("failed to create temporary zip {}", temp_zip.display()))?;
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let banner_json = serde_json::to_string_pretty(&banner)
            .context("failed to serialize diagnostic banner")?;
        write_zip_text(&mut zip, "banner.json", &scrub(&banner_json), opts)?;

        let summary = format_doctor_summary(&banner);
        write_zip_text(&mut zip, "doctor_summary.txt", &scrub(&summary), opts)?;

        let recent_logs = recent_files(&paths.logs_dir, "kerframe-", ".log", BUNDLE_RECENT_LOGS)?;
        for log_path in recent_logs {
            if let Some(name) = log_path.file_name().and_then(|s| s.to_str()) {
                let content = fs::read_to_string(&log_path).unwrap_or_default();
                write_zip_text(&mut zip, &format!("logs/{name}"), &scrub(&content), opts)?;
                report.logs_included.push(name.to_owned());
            }
        }

        if let Some(crash_path) = recent_files(&paths.crash_dir, "crash-", ".txt", 1)?
            .into_iter()
            .next()
            && let Some(name) = crash_path.file_name().and_then(|s| s.to_str())
        {
            let content = fs::read_to_string(&crash_path).unwrap_or_default();
            write_zip_text(&mut zip, &format!("crash/{name}"), &scrub(&content), opts)?;
            report.crash_dump_included = Some(name.to_owned());
        }

        if let Some(config) = options.export_config {
            let safe_config = sanitize_export_config(config);
            let json = serde_json::to_string_pretty(&safe_config)
                .context("failed to serialize sanitized export config")?;
            write_zip_text(&mut zip, "export_config.json", &scrub(&json), opts)?;
            report.included_export_config = true;
        }

        if let Some(project) = options.project {
            let safe_project = sanitize_project_for_bundle(project);
            let json =
                to_json_string(&safe_project).context("failed to serialize sanitized project")?;
            write_zip_text(
                &mut zip,
                "project.sanitized.kerframe.json",
                &scrub(&json),
                opts,
            )?;
            report.included_project = true;
        }

        zip.finish().context("failed to finalize diagnostic zip")?;
    }

    fs::rename(&temp_zip, output_zip).with_context(|| {
        format!(
            "failed to move diagnostic bundle into {}",
            output_zip.display()
        )
    })?;
    temp_guard.0 = None;

    Ok(report)
}

fn write_zip_text(
    zip: &mut ZipWriter<File>,
    entry_name: &str,
    content: &str,
    options: SimpleFileOptions,
) -> Result<()> {
    zip.start_file(entry_name, options)
        .with_context(|| format!("failed to start zip entry {entry_name}"))?;
    zip.write_all(content.as_bytes())
        .with_context(|| format!("failed to write zip entry {entry_name}"))?;
    Ok(())
}

/// Formats a concise human-readable diagnostic summary for terminal output and bundle txt.
pub(crate) fn format_doctor_summary(banner: &StartupBanner) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Kerframe {} ({})\nOS/Arch: {}/{} | CPU cores: {} | RAM: {}",
        banner.kerframe_version,
        banner.git_commit,
        banner.os,
        banner.arch,
        banner.cpu_cores,
        banner.total_ram_bytes.map_or_else(
            || "unknown".to_owned(),
            |b| format!("{:.2} GiB", b as f64 / (1024.0 * 1024.0 * 1024.0))
        )
    );
    match &banner.gpu {
        GpuDiagnosticStatus::Available(gpu) => {
            let _ = writeln!(
                out,
                "GPU: {} ({}, {:?}) | max_tex={} | 16bit_norm={} | tier1_nv12={} | tier1_p010={}",
                gpu.name,
                gpu.backend,
                gpu.device_type,
                gpu.max_texture_dimension_2d,
                gpu.texture_format_16bit_norm,
                gpu.nv12_storage_supported,
                gpu.p010_storage_supported
            );
        }
        GpuDiagnosticStatus::Unavailable { reason } => {
            let _ = writeln!(out, "GPU: unavailable ({reason})");
        }
    }
    let _ = writeln!(
        out,
        "FFmpeg ({}): avcodec={}, avformat={}, avutil={}, swscale={}, swresample={}",
        banner.ffmpeg.build_type,
        banner.ffmpeg.avcodec,
        banner.ffmpeg.avformat,
        banner.ffmpeg.avutil,
        banner.ffmpeg.swscale,
        banner.ffmpeg.swresample
    );
    let _ = writeln!(out, "Audio: {}", banner.audio_device);
    if !banner.encoders.is_empty() {
        let available: Vec<&str> = banner
            .encoders
            .iter()
            .filter(|info| info.available)
            .map(|info| info.id.as_str())
            .collect();
        let _ = writeln!(
            out,
            "Encoders ({}/{} available): {}",
            available.len(),
            banner.encoders.len(),
            available.join(", ")
        );
    }
    out
}

fn recent_files(dir: &Path, prefix: &str, suffix: &str, count: usize) -> Result<Vec<PathBuf>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let files = list_matching_files(dir, prefix, suffix)?;
    let start = files.len().saturating_sub(count);
    Ok(files[start..].to_vec())
}

fn list_matching_files(dir: &Path, prefix: &str, suffix: &str) -> Result<Vec<PathBuf>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut sorted = BTreeSet::new();
    for entry in fs::read_dir(dir)
        .with_context(|| format!("failed to inspect directory {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|s| s.to_str())
            && name.starts_with(prefix)
            && name.ends_with(suffix)
        {
            sorted.insert(path);
        }
    }
    Ok(sorted.into_iter().collect())
}

fn unix_millis_stamp() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{millis:016x}{sequence:04x}")
}

#[cfg_attr(
    target_os = "macos",
    expect(
        clippy::disallowed_methods,
        reason = "queries the platform sysctl utility for total RAM in diagnostics"
    )
)]
fn query_total_ram_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<u64>()
            .ok()
    }
    #[cfg(target_os = "linux")]
    {
        let content = fs::read_to_string("/proc/meminfo").ok()?;
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
                return kb.checked_mul(1024);
            }
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        query_windows_total_ram_bytes()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "GlobalMemoryStatusEx queries physical memory without spawning a subprocess"
)]
fn query_windows_total_ram_bytes() -> Option<u64> {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: `status` sets exact `dw_length` required by Win32 `GlobalMemoryStatusEx`.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    (ok != 0 && status.ull_total_phys > 0).then_some(status.ull_total_phys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, online_asset};
    use std::io::Read;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zip::ZipArchive;

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("kerframe_cli_{prefix}_{}_{id}", std::process::id()));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rotate_logs_retains_most_recent_files() {
        let dir = TempDir::new("rotate");
        let logs = dir.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        for index in 0..14_u32 {
            fs::write(logs.join(format!("kerframe-{index:04}-1.log")), "entry").unwrap();
        }
        fs::write(logs.join("unrelated.txt"), "keep").unwrap();

        let removed = rotate_logs(&logs, MAX_RETAINED_LOGS).unwrap();
        assert_eq!(removed, 4);
        let remaining = list_matching_files(&logs, "kerframe-", ".log").unwrap();
        assert_eq!(remaining.len(), 10);
        assert!(remaining[0].ends_with("kerframe-0004-1.log"));
        assert!(logs.join("unrelated.txt").exists());
    }

    #[test]
    fn crash_report_writes_lock_free_recovery_snapshot_and_trace() {
        let dir = TempDir::new("crash");
        let paths = DiagnosticPaths::from_base_dir(dir.path());
        let project = Project::new(CanvasSettings::default());
        let snapshot = Arc::new(ArcSwapOption::from(Some(Arc::new(ProjectSnapshot::new(
            7, project,
        )))));

        let (crash_path, recovery_path) = write_crash_report(
            &paths,
            &snapshot,
            "simulated panic",
            Some("src/main.rs:10:5"),
            "frame 0: test_fn",
        )
        .unwrap();
        assert!(crash_path.exists());
        let crash_text = fs::read_to_string(&crash_path).unwrap();
        assert!(crash_text.contains("simulated panic"));
        assert!(crash_text.contains("frame 0: test_fn"));

        let recovery_path = recovery_path.expect("recovery snapshot must be written");
        let loaded = kerframe_core::load_project_file(&recovery_path).unwrap();
        assert_eq!(loaded.canvas, CanvasSettings::default());
    }

    #[test]
    fn diagnostic_bundle_sanitizes_user_paths_and_omits_media() {
        let dir = TempDir::new("bundle");
        let paths = DiagnosticPaths::from_base_dir(dir.path());
        fs::create_dir_all(&paths.logs_dir).unwrap();
        fs::create_dir_all(&paths.crash_dir).unwrap();
        for i in 0..3_u32 {
            fs::write(
                paths.logs_dir.join(format!("kerframe-{i:04}-1.log")),
                format!("log {i} from /Users/alice_secret/Movies/clip.mp4"),
            )
            .unwrap();
        }
        fs::write(
            paths.crash_dir.join("crash-0001-1.txt"),
            "panic at /Users/alice_secret/Desktop/file",
        )
        .unwrap();

        let mut project = Project::new(CanvasSettings::default());
        project.metadata.name = "Secret Client Shoot".to_owned();
        project.metadata.author = Some("alice_secret".to_owned());
        let mut asset = online_asset(Asset::new(
            AssetId::from("v1"),
            AssetKind::Video,
            "footage/alice_secret_raw.mp4",
            "/Users/alice_secret/Movies/alice_secret_raw.mp4",
            AssetMetadata {
                width: 1920,
                height: 1080,
                duration_us: 1_000_000,
                ..AssetMetadata::default()
            },
        ));
        asset.relative_path = "/Users/alice_secret/Movies/alice_secret_raw.mp4".to_owned();
        project.assets.insert(asset.id.clone(), Arc::new(asset));
        assert!(project.validate().is_ok());

        let sanitized = sanitize_project_for_bundle(&project);
        assert!(sanitized.validate().is_ok());
        assert_eq!(sanitized.metadata.name, "<redacted>");
        assert_eq!(sanitized.metadata.author, None);
        let safe_asset = sanitized.assets.get(&AssetId::from("v1")).unwrap();
        assert_eq!(safe_asset.relative_path, "redacted://v1.mp4");
        assert!(safe_asset.fallback_absolute_path.is_empty());

        let export_config = ExportConfig {
            output_path: "/Users/alice_secret/Desktop/final_export.mp4".to_owned(),
            ..ExportConfig::default()
        };
        let bundle_zip = dir.path().join("doctor-bundle.zip");
        let report = build_diagnostic_bundle_with_env(
            &bundle_zip,
            &paths,
            &DoctorBundleOptions {
                project: Some(&project),
                export_config: Some(&export_config),
                run_encoder_probe: false,
            },
            Some(Path::new("/Users/alice_secret")),
            Some("alice_secret"),
        )
        .unwrap();

        assert!(bundle_zip.exists());
        assert_eq!(report.logs_included.len(), 2);
        assert_eq!(
            report.logs_included,
            vec!["kerframe-0001-1.log", "kerframe-0002-1.log"]
        );
        assert_eq!(
            report.crash_dump_included.as_deref(),
            Some("crash-0001-1.txt")
        );

        let reader = File::open(&bundle_zip).unwrap();
        let mut archive = ZipArchive::new(reader).unwrap();

        let mut banner_json = String::new();
        archive
            .by_name("banner.json")
            .unwrap()
            .read_to_string(&mut banner_json)
            .unwrap();
        let banner_val: serde_json::Value = serde_json::from_str(&banner_json).unwrap();
        assert_eq!(
            banner_val["kerframe_version"].as_str(),
            Some(env!("CARGO_PKG_VERSION"))
        );

        let mut summary_txt = String::new();
        archive
            .by_name("doctor_summary.txt")
            .unwrap()
            .read_to_string(&mut summary_txt)
            .unwrap();
        assert!(summary_txt.contains("Kerframe "));
        assert!(summary_txt.contains("FFmpeg ("));

        for log_name in &report.logs_included {
            let mut log_content = String::new();
            archive
                .by_name(&format!("logs/{log_name}"))
                .unwrap()
                .read_to_string(&mut log_content)
                .unwrap();
            assert!(
                !log_content.to_ascii_lowercase().contains("alice_secret"),
                "username leaked in logs/{log_name}: {log_content}"
            );
            assert!(log_content.contains("<HOME>/Movies/clip.mp4"));
        }

        let mut crash_content = String::new();
        archive
            .by_name("crash/crash-0001-1.txt")
            .unwrap()
            .read_to_string(&mut crash_content)
            .unwrap();
        assert!(!crash_content.to_ascii_lowercase().contains("alice_secret"));
        assert!(crash_content.contains("<HOME>/Desktop/file"));

        let mut proj_json = String::new();
        archive
            .by_name("project.sanitized.kerframe.json")
            .unwrap()
            .read_to_string(&mut proj_json)
            .unwrap();
        assert!(!proj_json.contains("alice_secret"));
        assert!(proj_json.contains("redacted://v1.mp4"));
        assert!(!proj_json.contains(".mp4\"") || proj_json.contains("redacted://v1.mp4"));

        let mut cfg_json = String::new();
        archive
            .by_name("export_config.json")
            .unwrap()
            .read_to_string(&mut cfg_json)
            .unwrap();
        assert!(!cfg_json.contains("alice_secret"));
        assert!(cfg_json.contains("redacted://export.mp4"));

        assert_eq!(
            sanitize_text(
                "err in /HOME/DevUser/proj",
                Some(Path::new("/home/devuser")),
                Some("devuser")
            ),
            "err in <HOME>/proj"
        );
    }

    #[test]
    fn sanitize_text_preserves_json_keys_with_short_usernames_and_redacts_paths_case_insensitively()
    {
        let input = r#"{"id": "v1", "dev": "/dev/dri/renderD128", "path": "C:\\Users\\Id\\Desktop\\clip.mp4", "alt": "/Volumes/alice_work/clip.mp4", "other": "/Users/ALICE/Movies"}"#;
        let out_short = sanitize_text(input, Some(Path::new(r"C:\users\id")), Some("id"));
        let parsed: serde_json::Value = serde_json::from_str(&out_short).expect("valid JSON");
        assert_eq!(parsed["id"], "v1");
        assert_eq!(parsed["dev"], "/dev/dri/renderD128");
        assert_eq!(parsed["path"], r"<HOME>\Desktop\clip.mp4");

        let plain_win = sanitize_text(
            r"panic in C:\Users\Id\AppData",
            Some(Path::new(r"C:\users\id")),
            Some("id"),
        );
        assert_eq!(plain_win, r"panic in <HOME>\AppData");

        let out_alice = sanitize_text(input, Some(Path::new("/Users/alice")), Some("alice"));
        assert!(out_alice.contains("<HOME>/Movies"));
        let out_alice_root = sanitize_text(
            r#"{"id": "v1", "path": "/Volumes/Alice/file.mov"}"#,
            Some(Path::new("/Users/alice")),
            Some("alice"),
        );
        let parsed_alice: serde_json::Value = serde_json::from_str(&out_alice_root).unwrap();
        assert_eq!(parsed_alice["id"], "v1");
        assert_eq!(parsed_alice["path"], "/Volumes/<USER>/file.mov");

        assert_eq!(file_log_filter_spec(Some("info")), "debug");
        assert_eq!(file_log_filter_spec(Some("trace")), "trace");
        assert_eq!(
            file_log_filter_spec(Some("kerframe_render=trace")),
            "debug,kerframe_render=trace"
        );
        assert_eq!(stderr_log_filter_spec(None), "info");
        assert_eq!(stderr_log_filter_spec(Some("warn")), "warn");
        assert_eq!(stderr_log_filter_spec(Some("trace")), "info");
        assert_eq!(
            stderr_log_filter_spec(Some("warn,kerframe=debug")),
            "warn,kerframe=info"
        );
    }
}
