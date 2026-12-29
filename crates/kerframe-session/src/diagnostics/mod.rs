//! Session logging, log rotation, startup banner, lock-free crash recovery and Diagnostic Bundle export.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{SessionResult, SessionResultExt};
use directories::{BaseDirs, ProjectDirs};
use kerframe_core::persistence::recovery::unix_now_s;
use kerframe_core::{
    APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER, ActiveRecoveryTarget, ArcSwapOption,
    ExportConfig, Project, ProjectSnapshot, SessionState, save_project_atomic, to_json_string,
    write_active_emergency_dump,
};
use kerframe_media::{FfmpegRuntimeInfo, detect_encoders, ffmpeg_runtime_info};
use kerframe_render::{RenderDevice, device::GpuDiagnosticDetails};
use serde::Serialize;
mod session;
pub use session::{LogSession, init_session_logging};

use zip::CompressionMethod;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// Maximum number of session log files retained in [`DiagnosticPaths::logs_dir`].
pub const MAX_RETAINED_LOGS: usize = 10;
/// Maximum number of most recent log files included inside a Diagnostic Bundle `.zip`.
pub const BUNDLE_RECENT_LOGS: usize = 2;

/// Filesystem directories for session logs and crash recovery artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticPaths {
    pub logs_dir: PathBuf,
    pub crash_dir: PathBuf,
    settings: Option<PathBuf>,
    layout: Option<PathBuf>,
    codec_cache: Option<PathBuf>,
}

impl DiagnosticPaths {
    /// Resolves OS-standard application directories via `ProjectDirs` (or `KERFRAME_DIAGNOSTICS_DIR`),
    /// falling back to `temp_dir`.
    pub fn system() -> Self {
        Self {
            settings: config_dir().map(|dir| dir.join("settings.json")),
            layout: config_dir().map(|dir| dir.join("ui_layout.json")),
            codec_cache: Some(codec_cache_path()),
            ..Self::system_directories()
        }
    }

    fn system_directories() -> Self {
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
    pub fn from_base_dir(base_dir: &Path) -> Self {
        Self {
            settings: None,
            layout: None,
            codec_cache: None,
            logs_dir: base_dir.join("logs"),
            crash_dir: base_dir.join("crash"),
        }
    }
}

fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("kerframe"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|base| base.join("kerframe"))
    }
}

pub fn codec_cache_path() -> PathBuf {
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

/// Hardware/OS/FFmpeg environment summary recorded at startup and inside Diagnostic Bundles.
#[derive(Debug, Clone, Serialize)]
pub struct StartupBanner {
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
pub enum GpuDiagnosticStatus {
    Available(Box<GpuDiagnosticDetails>),
    Unavailable { reason: String },
}

pub enum BundleSource<'a> {
    Editor(Option<&'a kerframe_render::GpuContext>),
    Doctor { run_encoder_probe: bool },
}

/// Optional artifacts included when exporting a Diagnostic Bundle `.zip`.
pub struct DoctorBundleOptions<'a> {
    pub current_log: Option<&'a Path>,
    pub source: BundleSource<'a>,
    pub project: Option<&'a Project>,
    pub export_config: Option<&'a ExportConfig>,
}

/// Summary of the generated Diagnostic Bundle archive.
#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticBundleReport {
    pub output_zip: PathBuf,
    pub banner: StartupBanner,
    pub logs_included: Vec<String>,
    pub crash_dump_included: Option<String>,
    pub included_project: bool,
    pub included_export_config: bool,
}

/// Deletes the oldest `kerframe-*.log` files in `logs_dir` until at most `max_keep` remain.
pub fn rotate_logs(logs_dir: &Path, max_keep: usize) -> SessionResult<usize> {
    let entries = list_matching_files(logs_dir, "kerframe-", ".log")?;
    let mut bytes = 0u64;
    let mut removed = 0;
    for (index, path) in entries.into_iter().rev().enumerate() {
        bytes = bytes.saturating_add(path.metadata().map_or(0, |m| m.len()));
        if (index >= max_keep || bytes > 100 * 1024 * 1024) && fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Collects hardware, OS, GPU and FFmpeg diagnostics for the startup banner and `kerframe doctor`.
///
/// Reuses `existing_device` when provided so cold startup avoids initializing a duplicate GPU device.
pub fn collect_startup_banner(
    run_encoder_probe: bool,
    existing_device: Option<&RenderDevice>,
) -> StartupBanner {
    let gpu = match existing_device {
        Some(device) => GpuDiagnosticStatus::Available(Box::new(device.diagnostics())),
        None => match RenderDevice::new_headless() {
            Ok(device) => GpuDiagnosticStatus::Available(Box::new(device.diagnostics())),
            Err(error) => GpuDiagnosticStatus::Unavailable {
                reason: error.to_string(),
            },
        },
    };
    banner_with_gpu(gpu, run_encoder_probe)
}

fn banner_with_gpu(gpu: GpuDiagnosticStatus, run_encoder_probe: bool) -> StartupBanner {
    let cpu_cores = std::thread::available_parallelism().map_or(1, usize::from);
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

/// Logs the collected startup banner through `tracing::info!`.
pub fn log_startup_banner(banner: &StartupBanner) {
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
pub fn install_panic_hook(
    paths: DiagnosticPaths,
    recovery_snapshot: Arc<ArcSwapOption<ProjectSnapshot>>,
    recovery_target: Arc<ArcSwapOption<ActiveRecoveryTarget>>,
) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = panic_payload_message(info);
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let _ = write_crash_report_with_target(
            &paths,
            &recovery_snapshot,
            Some(&recovery_target),
            SessionState::Panic,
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
#[cfg(test)]
pub(crate) fn write_crash_report(
    paths: &DiagnosticPaths,
    recovery_snapshot: &ArcSwapOption<ProjectSnapshot>,
    message: &str,
    location: Option<&str>,
    backtrace: &str,
) -> SessionResult<(PathBuf, Option<PathBuf>)> {
    write_crash_report_with_target(
        paths,
        recovery_snapshot,
        None,
        SessionState::Panic,
        message,
        location,
        backtrace,
    )
}

/// Writes the crash report and, when an autosave session is active, its unified emergency dump.
pub fn write_crash_report_with_target(
    paths: &DiagnosticPaths,
    recovery_snapshot: &ArcSwapOption<ProjectSnapshot>,
    recovery_target: Option<&ArcSwapOption<ActiveRecoveryTarget>>,
    recovery_state: SessionState,
    message: &str,
    location: Option<&str>,
    backtrace: &str,
) -> SessionResult<(PathBuf, Option<PathBuf>)> {
    fs::create_dir_all(&paths.crash_dir).session_with_context(|| {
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
    fs::write(&crash_path, body).session_with_context(|| {
        format!("failed to write crash report {}", crash_path.display())
    })?;

    let active_target = match recovery_target {
        Some(slot) => slot.load_full(),
        None => None,
    };
    let recovery_path = if let Some(snapshot) = recovery_snapshot.load_full() {
        if let Some(target) = active_target {
            let out = write_active_emergency_dump(&target, &snapshot, recovery_state, unix_now_s())
                .session_with_context(|| {
                    format!(
                        "failed to write emergency recovery dump in {}",
                        target.session_dir.display()
                    )
                })?;
            Some(out)
        } else {
            let out = paths
                .crash_dir
                .join(format!("recovery-{stamp}-{pid}.kerframe.json"));
            save_project_atomic(&snapshot, &out).session_with_context(|| {
                format!("failed to write recovery snapshot to {}", out.display())
            })?;
            Some(out)
        }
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
    sanitized.encoder_options.clear();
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

fn scrub_paths(line: &str, output: &mut String) {
    let mut copied = 0;
    for (i, ch) in line.char_indices() {
        if i < copied {
            continue;
        }
        let prefix = &line[..i];
        let tail = &line[i..];
        let prev = prefix.chars().next_back();
        if !prev.is_none_or(|c| c.is_whitespace() || "=:\"'([".contains(c)) {
            continue;
        }
        let quoted = prev.filter(|c| matches!(c, '\'' | '"'));
        let field = prefix
            .strip_suffix("\\\"")
            .unwrap_or_else(|| prefix.trim_end_matches(['"', '\'']))
            .ends_with("path=");
        let bytes = tail.as_bytes();
        let drive = ch.is_ascii_alphabetic()
            && bytes.get(1) == Some(&b':')
            && matches!(bytes.get(2), Some(b'/' | b'\\'));
        let absolute = drive
            || tail.starts_with("\\\\")
            || tail.starts_with("<HOME>/")
            || tail.starts_with("<HOME>\\")
            || (ch == '/' && bytes.get(1).is_some_and(|b| !b.is_ascii_whitespace()));
        if !absolute
            && !tail.starts_with("file:")
            && (!field || quoted.is_none() && matches!(ch, '\'' | '"' | '\\'))
        {
            continue;
        }
        let end = if let Some(quote) = quoted {
            if prefix.ends_with("\\\"") {
                tail.find("\\\"").unwrap_or(tail.len())
            } else {
                tail.match_indices(quote)
                    .find_map(|(end, _)| {
                        let escapes = tail.as_bytes()[..end]
                            .iter()
                            .rev()
                            .take_while(|&&b| b == b'\\')
                            .count();
                        escapes.is_multiple_of(2).then_some(end)
                    })
                    .unwrap_or(tail.len())
            }
        } else {
            // Unquoted paths may contain spaces. A new logfmt key ends the value.
            tail.char_indices()
                .find_map(|(idx, c)| {
                    if c == ':' && tail[idx + 1..].starts_with(' ') {
                        return Some(idx);
                    }
                    if c == '"' {
                        let escapes = tail.as_bytes()[..idx]
                            .iter()
                            .rev()
                            .take_while(|&&b| b == b'\\')
                            .count();
                        if escapes.is_multiple_of(2) {
                            return Some(idx);
                        }
                    }
                    if !field && matches!((prev, c), (Some('('), ')') | (Some('['), ']')) {
                        return Some(idx);
                    }
                    if !c.is_whitespace() {
                        return None;
                    }
                    let next = &bytes[idx + c.len_utf8()..];
                    let key = next
                        .iter()
                        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
                        .count();
                    (key > 0 && next.get(key) == Some(&b'=')).then_some(idx)
                })
                .unwrap_or(tail.len())
        };
        if end == 0 {
            continue;
        }
        output.push_str(&line[copied..i]);
        output.push_str("<PATH>");
        copied = i + end;
    }
    output.push_str(&line[copied..]);
}

fn scrub_log(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for line in input.lines() {
        let lower = line.to_ascii_lowercase();
        if [
            "bearer ",
            "bearer\t",
            "authorization:",
            "token=",
            "password=",
        ]
        .iter()
        .any(|key| lower.contains(key))
        {
            output.push_str("<REDACTED>\n");
            continue;
        }
        scrub_paths(line, &mut output);
        output.push('\n');
    }
    output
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
pub fn build_diagnostic_bundle(
    output_zip: &Path,
    paths: &DiagnosticPaths,
    options: &DoctorBundleOptions<'_>,
) -> SessionResult<DiagnosticBundleReport> {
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

fn write_bundle_settings(
    zip: &mut ZipWriter<File>,
    paths: &DiagnosticPaths,
    scrub: &impl Fn(&str) -> String,
) -> SessionResult<()> {
    if let Some(cache) = paths
        .codec_cache
        .as_deref()
        .and_then(kerframe_media::probe::codecs::diagnostic_cache_json)
    {
        write_zip_text(zip, "encoder_cache.json", &scrub(&cache))?;
    }

    if let Some(mut settings) = paths
        .settings
        .as_deref()
        .and_then(|path| kerframe_core::AppSettings::load_from(path).ok())
    {
        settings.recent_projects.clear();
        settings.hardware.l3_cache_dir = None;
        settings.hardware.proxy_dir = None;
        settings.export_defaults.output_dir = None;
        write_zip_text(
            zip,
            "settings.sanitized.json",
            &scrub(&serde_json::to_string_pretty(&settings)?),
        )?;
    }

    if let Some(layout_text) = paths
        .layout
        .as_deref()
        .and_then(|path| fs::read_to_string(path).ok())
        && let Ok(mut layout) = serde_json::from_str::<serde_json::Value>(&layout_text)
        && let Some(object) = layout.as_object_mut()
    {
        object.remove("explorer_favorites");
        write_zip_text(
            zip,
            "ui_layout.json",
            &scrub(&serde_json::to_string_pretty(&layout)?),
        )?;
    }

    Ok(())
}

fn write_bundle_logs(
    zip: &mut ZipWriter<File>,
    paths: &DiagnosticPaths,
    current_log: Option<&Path>,
    scrub: &impl Fn(&str) -> String,
) -> SessionResult<(Vec<String>, Option<String>)> {
    let mut logs = Vec::new();
    let mut crash_dump = None;

    let mut recent_logs = list_matching_files(&paths.logs_dir, "kerframe-", ".log")?;
    if let Some(current) = current_log {
        recent_logs.retain(|path| path.as_path() <= current);
    }
    recent_logs.drain(..recent_logs.len().saturating_sub(BUNDLE_RECENT_LOGS));

    for log_path in recent_logs {
        if let Some(name) = log_path.file_name().and_then(|s| s.to_str()) {
            let content = fs::read_to_string(&log_path).unwrap_or_default();
            write_zip_text(zip, &format!("logs/{name}"), &scrub_log(&scrub(&content)))?;
            logs.push(name.to_owned());
        }
    }

    if let Some(crash_path) = recent_files(&paths.crash_dir, "crash-", ".txt", 1)?
        .into_iter()
        .next()
        && let Some(name) = crash_path.file_name().and_then(|s| s.to_str())
    {
        let content = fs::read_to_string(&crash_path).unwrap_or_default();
        write_zip_text(zip, &format!("crash/{name}"), &scrub(&content))?;
        crash_dump = Some(name.to_owned());
    }

    Ok((logs, crash_dump))
}

fn build_diagnostic_bundle_with_env(
    output_zip: &Path,
    paths: &DiagnosticPaths,
    options: &DoctorBundleOptions<'_>,
    home_dir: Option<&Path>,
    username: Option<&str>,
) -> SessionResult<DiagnosticBundleReport> {
    let banner = match options.source {
        BundleSource::Editor(Some(gpu)) if !gpu.is_lost() => banner_with_gpu(
            GpuDiagnosticStatus::Available(Box::new(gpu.diagnostics())),
            false,
        ),
        BundleSource::Editor(_) => banner_with_gpu(
            GpuDiagnosticStatus::Unavailable {
                reason: "Editor GPU unavailable or lost".to_owned(),
            },
            false,
        ),
        BundleSource::Doctor { run_encoder_probe } => {
            collect_startup_banner(run_encoder_probe, None)
        }
    };
    let scrub = |raw: &str| sanitize_text(raw, home_dir, username);

    let parent = output_zip
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .session_with_context(|| format!("failed to create directory {}", parent.display()))?;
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
        let file = File::create(&temp_zip).session_with_context(|| {
            format!("failed to create temporary zip {}", temp_zip.display())
        })?;
        let mut zip = ZipWriter::new(file);

        let banner_json = serde_json::to_string_pretty(&banner)
            .session_context("failed to serialize diagnostic banner")?;
        write_zip_text(&mut zip, "banner.json", &scrub(&banner_json))?;

        let summary = format_doctor_summary(&banner);
        write_zip_text(&mut zip, "doctor_summary.txt", &scrub(&summary))?;

        write_bundle_settings(&mut zip, paths, &scrub)?;
        (report.logs_included, report.crash_dump_included) =
            write_bundle_logs(&mut zip, paths, options.current_log, &scrub)?;

        if let Some(config) = options.export_config {
            let safe_config = sanitize_export_config(config);
            let json = serde_json::to_string_pretty(&safe_config)
                .session_context("failed to serialize sanitized export config")?;
            write_zip_text(&mut zip, "export_config.json", &scrub(&json))?;
            report.included_export_config = true;
        }

        if let Some(project) = options.project {
            let safe_project = sanitize_project_for_bundle(project);
            let json = to_json_string(&safe_project)
                .session_context("failed to serialize sanitized project")?;
            write_zip_text(&mut zip, "project.sanitized.kerframe.json", &scrub(&json))?;
            report.included_project = true;
        }

        zip.finish()
            .session_context("failed to finalize diagnostic zip")?;
    }

    fs::rename(&temp_zip, output_zip).session_with_context(|| {
        format!(
            "failed to move diagnostic bundle into {}",
            output_zip.display()
        )
    })?;
    temp_guard.0 = None;

    Ok(report)
}

fn write_zip_text(zip: &mut ZipWriter<File>, entry_name: &str, content: &str) -> SessionResult<()> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(entry_name, options)
        .session_with_context(|| format!("failed to start zip entry {entry_name}"))?;
    zip.write_all(content.as_bytes())
        .session_with_context(|| format!("failed to write zip entry {entry_name}"))?;
    Ok(())
}

/// Formats a concise human-readable diagnostic summary for terminal output and bundle txt.
pub fn format_doctor_summary(banner: &StartupBanner) -> String {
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

fn recent_files(
    dir: &Path,
    prefix: &str,
    suffix: &str,
    count: usize,
) -> SessionResult<Vec<PathBuf>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let files = list_matching_files(dir, prefix, suffix)?;
    let start = files.len().saturating_sub(count);
    Ok(files[start..].to_vec())
}

fn list_matching_files(dir: &Path, prefix: &str, suffix: &str) -> SessionResult<Vec<PathBuf>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut sorted = BTreeSet::new();
    for entry in fs::read_dir(dir)
        .session_with_context(|| format!("failed to inspect directory {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() {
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
pub fn query_total_ram_bytes() -> Option<u64> {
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
mod tests;
