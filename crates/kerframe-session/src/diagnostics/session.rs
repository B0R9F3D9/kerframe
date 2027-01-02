use super::query_total_ram_bytes;
use super::{DiagnosticPaths, MAX_RETAINED_LOGS, rotate_logs};
use crate::error::{SessionError, SessionResult};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use tracing_appender::non_blocking::{ErrorCounter, NonBlockingBuilder, WorkerGuard};
use tracing_subscriber::{EnvFilter, Layer, prelude::*};

pub struct LogSession {
    pub path: PathBuf,
    dropped: ErrorCounter,
    _file: WorkerGuard,
    _console: WorkerGuard,
}

impl Drop for LogSession {
    fn drop(&mut self) {
        let dropped = self.dropped.dropped_lines();
        if dropped > 0 {
            tracing::warn!(dropped, "session_log_overflow");
        }
    }
}

struct SingleLine<W>(W);

impl<W: Write> Write for SingleLine<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        if body.contains(&b'\n') || body.contains(&b'\r') {
            let mut flat = bytes.to_vec();
            for byte in &mut flat[..body.len()] {
                if matches!(*byte, b'\n' | b'\r') {
                    *byte = b' ';
                }
            }
            self.0.write_all(&flat)?;
        } else {
            self.0.write_all(bytes)?;
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

const TARGETS: &[&str] = &[
    "kerframe",
    "kerframe_cli",
    "kerframe_core",
    "kerframe_media",
    "kerframe_render",
    "kerframe_audio",
    "kerframe_ui",
    "kerframe_mcp",
];

fn filter(default: &str, overrides: &str) -> EnvFilter {
    use tracing::level_filters::LevelFilter;
    let file = default == "debug";
    let parts = overrides
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let level = parts
        .clone()
        .rev()
        .find_map(|s| s.strip_prefix("kerframe=")?.parse::<LevelFilter>().ok())
        .or_else(|| {
            parts
                .clone()
                .rev()
                .find_map(|s| s.parse::<LevelFilter>().ok())
        });
    let level = match level {
        Some(level) if file => level.max(LevelFilter::DEBUG).to_string(),
        Some(level) => level.to_string(),
        None => default.to_owned(),
    };
    let mut filter = EnvFilter::new("warn,ffmpeg=warn,wgpu_hal=error,zbus=error");
    for target in TARGETS {
        if let Ok(parsed) = format!("{target}={level}").parse() {
            filter = filter.add_directive(parsed);
        }
    }
    for directive in parts {
        let Some((target, value)) = directive.split_once('=') else {
            continue;
        };
        if target.is_empty() || target == "kerframe" {
            continue;
        }
        let value = if file
            && TARGETS
                .iter()
                .any(|&name| target.split("::").next() == Some(name))
            && value
                .parse::<LevelFilter>()
                .is_ok_and(|l| l < LevelFilter::DEBUG)
        {
            "debug"
        } else {
            value
        };
        if let Ok(parsed) = format!("{target}={value}").parse() {
            filter = filter.add_directive(parsed);
        }
    }
    filter
}

fn log_overrides(primary: Option<String>, fallback: Option<String>) -> String {
    primary
        .filter(|s| !s.trim().is_empty())
        .or(fallback)
        .unwrap_or_default()
}

fn display_server() -> &'static str {
    if cfg!(target_os = "linux") {
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty()) {
            return "wayland";
        }
        if std::env::var_os("DISPLAY").is_some_and(|s| !s.is_empty()) {
            return "x11";
        }
        "headless"
    } else {
        "native"
    }
}

fn queue() -> NonBlockingBuilder {
    NonBlockingBuilder::default()
        .buffered_lines_limit(4096)
        .lossy(true)
}

pub fn init_session_logging(paths: &DiagnosticPaths, editor: bool) -> SessionResult<LogSession> {
    std::fs::create_dir_all(&paths.logs_dir)?;
    rotate_logs(&paths.logs_dir, MAX_RETAINED_LOGS - 1)?;
    let stamp = time::OffsetDateTime::now_utc().format(time::macros::format_description!(
        "[year]-[month]-[day]T[hour]-[minute]-[second].[subsecond digits:9]Z"
    ))?;
    let pid = std::process::id();
    let path = paths.logs_dir.join(format!("kerframe-{stamp}-p{pid}.log"));
    let mut file = std::fs::File::create_new(&path)?;
    let profile = if cfg!(debug_assertions) {
        "dev"
    } else {
        "release"
    };
    let ffmpeg = kerframe_media::ffmpeg_runtime_info();
    writeln!(
        file,
        "=== Kerframe Session Log ===\nversion={} commit={} profile={profile} pid={pid}\nos={} arch={} display={} cpu_threads={} ram_mb={}\nffmpeg_avcodec={} avformat={} avutil={} build={}",
        env!("CARGO_PKG_VERSION"),
        option_env!("KERFRAME_GIT_COMMIT").unwrap_or("unknown"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        display_server(),
        std::thread::available_parallelism().map_or(1, usize::from),
        query_total_ram_bytes().map_or_else(
            || "unknown".to_owned(),
            |bytes| (bytes / (1024 * 1024)).to_string()
        ),
        ffmpeg.avcodec,
        ffmpeg.avformat,
        ffmpeg.avutil,
        ffmpeg.build_type
    )?;
    let (writer, file_guard) = queue().finish(SingleLine(file));
    let dropped = writer.error_counter();
    let (console, console_guard) = queue().finish(SingleLine(io::stderr()));
    let overrides = log_overrides(
        std::env::var("KERFRAME_LOG").ok(),
        std::env::var("RUST_LOG").ok(),
    );
    let level = if editor && !cfg!(debug_assertions) {
        "warn"
    } else {
        "info"
    };
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_ansi(false)
                .with_filter(filter("debug", &overrides)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .compact()
                .with_writer(console)
                .with_ansi(io::stderr().is_terminal())
                .with_filter(filter(level, &overrides)),
        )
        .try_init()
        .map_err(|error| SessionError::Logging(error.to_string()))?;
    Ok(LogSession {
        path,
        dropped,
        _file: file_guard,
        _console: console_guard,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiline_events_keep_one_terminator() -> io::Result<()> {
        let mut writer = SingleLine(Vec::new());
        writer.write_all(b"driver\nmessage\r\n")?;
        assert_eq!(writer.0, b"driver message \n");
        Ok(())
    }

    #[test]
    fn bare_levels_only_affect_kerframe_and_preserve_file_debug() {
        let spec = filter("debug", "warn,kerframe_ui=info").to_string();
        assert!(spec.contains("kerframe_ui=debug"));
        assert!(spec.contains("kerframe_media=debug"));
        let spec = filter("info", "trace").to_string();
        assert!(spec.split(',').any(|s| s == "warn"));
        assert!(!spec.split(',').any(|s| s == "trace"));
        assert!(spec.contains("kerframe_render=trace"));
        assert_eq!(
            log_overrides(Some("  ".into()), Some("info".into())),
            "info"
        );
    }

    #[test]
    fn explicit_kerframe_level_beats_bare_level_in_either_order() {
        for overrides in ["kerframe=trace,warn", "warn,kerframe=trace"] {
            let spec = filter("info", overrides).to_string();
            assert!(spec.contains("kerframe=trace"));
            assert!(spec.contains("kerframe_ui=trace"));
        }
        let spec = filter("info", "kerframe_ui=info,kerframe=trace,warn").to_string();
        assert!(spec.contains("kerframe_ui=info"));
    }

    #[test]
    fn overrides_are_target_specific() {
        assert!(
            filter("info", "trace")
                .to_string()
                .contains("kerframe=trace")
        );
        let spec = filter("info", "wgpu_hal=debug,iced_wgpu=trace").to_string();
        assert!(spec.contains("wgpu_hal=debug"));
        assert!(!spec.contains("wgpu_hal=error"));
        assert!(spec.contains("iced_wgpu=trace"));
        assert!(spec.contains("zbus=error"));
        assert!(spec.contains("kerframe=info"));
    }

    #[test]
    fn file_filter_clamps_explicit_low_target_to_debug() {
        let spec = filter("debug", "kerframe=trace,kerframe_ui=info").to_string();
        assert!(spec.contains("kerframe=trace"));
        assert!(spec.contains("kerframe_ui=debug"));
        assert!(!spec.contains("kerframe_ui=info"));
        assert!(!spec.contains("kerframe_ui=trace"));
    }
}
