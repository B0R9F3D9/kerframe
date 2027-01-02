//! Small internal helpers for isolated native codec/import probes: compact stderr
//! summaries for diagnostics and a bounded-timeout child-process runner with concurrent, capped
//! pipe draining and clean kill/reap on timeout.
use crate::INTERNAL_WORKER_JSON_PREFIX;
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) type WorkerJob = Box<dyn FnOnce() + Send + 'static>;

pub(crate) struct WorkerPool {
    sender: crossbeam_channel::Sender<WorkerJob>,
}

impl WorkerPool {
    pub(crate) fn spawn(name: &'static str, threads: usize, capacity: usize) -> Self {
        let (sender, receiver) = crossbeam_channel::bounded::<WorkerJob>(capacity);
        for index in 0..threads.max(1) {
            let jobs = receiver.clone();
            if let Err(error) = thread::Builder::new()
                .name(format!("kerframe-{name}-{index}"))
                .spawn(move || {
                    while let Ok(job) = jobs.recv() {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                            tracing::warn!(name, "worker job panicked");
                        }
                    }
                })
            {
                tracing::warn!(%error,name,"failed to spawn worker");
            }
        }
        Self { sender }
    }

    pub(crate) fn submit(
        &self,
        job: WorkerJob,
    ) -> Result<(), crossbeam_channel::TrySendError<WorkerJob>> {
        self.sender.try_send(job)
    }
}

/// Maximum stdout bytes retained from a child process (large enough for import metadata JSON).
const STDOUT_CAP: usize = 8 * 1024 * 1024;
/// Maximum stderr bytes retained, keeping the tail so diagnostics survive truncation.
const STDERR_CAP: usize = 256 * 1024;

/// Bounded output of a finished child process.
#[derive(Debug)]
pub(crate) struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Typed failure of [`run_command_with_timeout`].
#[derive(Debug)]
pub(crate) enum CommandError {
    Spawn(std::io::Error),
    Wait(std::io::Error),
    Timeout { timeout: Duration, stderr: Vec<u8> },
    Cancelled,
}

/// Collapses the last few non-empty stderr lines into a bounded one-line diagnostic summary,
/// normalizing hexadecimal pointer addresses so repeated probes produce identical reasons.
pub(crate) fn summarize_stderr(stderr: &str, fallback: &str) -> String {
    let lines: Vec<String> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(normalize_sanitized_line)
        .collect();
    if lines.is_empty() {
        return fallback.to_owned();
    }
    let start = lines.len().saturating_sub(3);
    let joined = lines[start..].join(" | ");
    truncate_chars(&joined, 300)
}

fn normalize_sanitized_line(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut output = String::with_capacity(line.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'0'
            && bytes.get(index + 1) == Some(&b'x')
            && bytes.get(index + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            index += 2;
            while index < bytes.len() && bytes[index].is_ascii_hexdigit() {
                index += 1;
            }
            output.push_str("0x?");
            continue;
        }
        let Some(character) = line[index..].chars().next() else {
            break;
        };
        output.push(character);
        index += character.len_utf8();
    }
    output
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    truncated.push_str("...");
    truncated
}

/// Applies platform child-process flags (no console window on Windows).
pub(crate) fn configure_child_command(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Runs a child process with piped stdout/stderr, draining both pipes concurrently in reader
/// threads with capped buffers while polling for exit until `timeout`.
///
/// On timeout the child is killed and reaped with `wait()` before returning
/// [`CommandError::Timeout`] with a partial diagnostic snapshot. Reader threads are detached
/// after a timeout so a lingering grandchild holding a pipe cannot delay the caller.
pub(crate) fn run_command_with_timeout<I, S>(
    program: &Path,
    args: I,
    timeout: Duration,
) -> Result<CommandOutput, CommandError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_command_with_timeout_cancellable(program, args, timeout, None)
}

#[expect(
    clippy::disallowed_methods,
    reason = "audited self-spawn helper for isolated codec and import probes"
)]
pub(crate) fn run_command_with_timeout_cancellable<I, S>(
    program: &Path,
    args: I,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<CommandOutput, CommandError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(CommandError::Cancelled);
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child_command(&mut command);
    let started = Instant::now();
    let mut retries = 0;
    let mut child = loop {
        match command.spawn() {
            Ok(child) => break child,
            // A concurrent fork may briefly retain a writable descriptor until exec.
            Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy && retries < 4 => {
                retries += 1;
                if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                    return Err(CommandError::Cancelled);
                }
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    return Err(CommandError::Timeout {
                        timeout,
                        stderr: Vec::new(),
                    });
                }
                thread::sleep(Duration::from_millis(5).min(timeout - elapsed));
            }
            Err(err) => return Err(CommandError::Spawn(err)),
        }
    };
    let stdout_reader = child
        .stdout
        .take()
        .map(|stdout| spawn_capture(stdout, STDOUT_CAP, false));
    let stderr_reader = child
        .stderr
        .take()
        .map(|stderr| spawn_capture(stderr, STDERR_CAP, true));
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = finish_capture(stdout_reader);
            let _ = finish_capture(stderr_reader);
            return Err(CommandError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = finish_capture(stdout_reader);
                let stderr = finish_capture(stderr_reader);
                return Ok(CommandOutput {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let stderr = snapshot_capture(stderr_reader.as_ref());
                    // Dropping the handles detaches reader threads: a grandchild may still hold
                    // the pipe open, but the child process itself has been killed and reaped.
                    return Err(CommandError::Timeout { timeout, stderr });
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CommandError::Wait(err));
            }
        }
    }
}

struct Capture {
    buffer: Arc<Mutex<Vec<u8>>>,
    handle: JoinHandle<()>,
}

fn spawn_capture<R: Read + Send + 'static>(mut reader: R, cap: usize, keep_tail: bool) -> Capture {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let thread_buffer = Arc::clone(&buffer);
    let handle = thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    if let Ok(mut output) = thread_buffer.lock() {
                        append_capped(&mut output, &chunk[..read], cap, keep_tail);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    Capture { buffer, handle }
}

fn append_capped(output: &mut Vec<u8>, chunk: &[u8], cap: usize, keep_tail: bool) {
    if cap == 0 {
        return;
    }
    if !keep_tail {
        let remaining = cap.saturating_sub(output.len());
        if remaining > 0 {
            output.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        }
        return;
    }
    if chunk.len() >= cap {
        output.clear();
        output.extend_from_slice(&chunk[chunk.len() - cap..]);
        return;
    }
    let overflow = output.len().saturating_add(chunk.len()).saturating_sub(cap);
    if overflow > 0 {
        output.drain(..overflow.min(output.len()));
    }
    output.extend_from_slice(chunk);
}

fn finish_capture(capture: Option<Capture>) -> Vec<u8> {
    let Some(capture) = capture else {
        return Vec::new();
    };
    let _ = capture.handle.join();
    capture
        .buffer
        .lock()
        .map(|mut buffer| std::mem::take(&mut *buffer))
        .unwrap_or_default()
}

fn snapshot_capture(capture: Option<&Capture>) -> Vec<u8> {
    capture
        .and_then(|capture| capture.buffer.lock().ok().map(|buffer| buffer.clone()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{CommandError, append_capped, run_command_with_timeout, summarize_stderr};
    use std::path::Path;
    use std::time::Duration;

    #[test]
    fn summarizes_last_lines_and_truncates() {
        assert_eq!(summarize_stderr("", "fallback"), "fallback");
        assert_eq!(
            summarize_stderr("first\n second \n\nthird\n", "fallback"),
            "first | second | third"
        );
        let long = "x".repeat(400);
        let summary = summarize_stderr(&long, "fallback");
        assert_eq!(summary.chars().count(), 300);
        assert!(summary.ends_with("..."));
    }

    #[test]
    fn caps_streams_head_and_tail() {
        let mut head = Vec::new();
        append_capped(&mut head, b"abc", 4, false);
        append_capped(&mut head, b"def", 4, false);
        assert_eq!(head, b"abcd");

        let mut tail = Vec::new();
        append_capped(&mut tail, b"abc", 4, true);
        append_capped(&mut tail, b"def", 4, true);
        assert_eq!(tail, b"cdef");
        append_capped(&mut tail, b"01234567", 4, true);
        assert_eq!(tail, b"4567");
    }

    #[cfg(unix)]
    #[test]
    fn captures_successful_and_failing_commands() -> Result<(), Box<dyn std::error::Error>> {
        let output = run_command_with_timeout(
            Path::new("/bin/sh"),
            ["-c", "printf out; printf err >&2; exit 3"],
            Duration::from_secs(2),
        )
        .map_err(|_| std::io::Error::other("command should complete"))?;
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn kills_and_reaps_hung_commands_within_timeout() {
        let timeout = Duration::from_millis(200);
        let result =
            run_command_with_timeout(Path::new("/bin/sh"), ["-c", "exec sleep 5"], timeout);
        let Err(CommandError::Timeout {
            timeout: reported, ..
        }) = result
        else {
            panic!("expected timeout error, got {result:?}");
        };
        assert_eq!(reported, timeout);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn busy_executable_respects_exhausted_timeout() -> Result<(), std::io::Error> {
        use std::os::unix::fs::PermissionsExt as _;
        let worker = tempfile::NamedTempFile::new()?;
        std::fs::write(worker.path(), b"#!/bin/sh\nexit 0\n")?;
        worker
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))?;
        let result =
            run_command_with_timeout(worker.path(), std::iter::empty::<&str>(), Duration::ZERO);
        assert!(matches!(result, Err(CommandError::Timeout { .. })));
        Ok(())
    }

    #[test]
    fn reports_spawn_errors_for_missing_executables() {
        let result = run_command_with_timeout(
            Path::new("/nonexistent/kerframe-command"),
            std::iter::empty::<&str>(),
            Duration::from_millis(100),
        );
        assert!(matches!(result, Err(CommandError::Spawn(_))));
    }
}

/// Runs one already-trusted application executable and validates its JSON
/// transport. No shell is involved; each argument is passed literally.
pub(crate) fn isolated_reply_cancellable<T, I, S>(
    executable: &Path,
    args: I,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<T, String>
where
    T: serde::de::DeserializeOwned,
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    match run_command_with_timeout_cancellable(executable, args, timeout, cancel) {
        Ok(reply) if reply.status.success() => parse_isolated_json(&reply.stdout),
        Ok(reply) => {
            let failure = child_failure(reply.status);
            tracing::error!(status=%reply.status,"codec_worker_failed");
            let stderr = summarize_stderr(&String::from_utf8_lossy(&reply.stderr), "");
            if stderr.is_empty() {
                Err(failure)
            } else {
                Err(format!("{failure}: {stderr}"))
            }
        }
        Err(CommandError::Spawn(error)) => Err(format!("failed to start codec worker: {error}")),
        Err(CommandError::Wait(error)) => Err(format!("failed waiting for codec worker: {error}")),
        Err(CommandError::Timeout { timeout, stderr }) => {
            let note = summarize_stderr(&String::from_utf8_lossy(&stderr), "");
            let base = format!("codec worker timed out after {} ms", timeout.as_millis());
            if note.is_empty() {
                Err(base)
            } else {
                Err(format!("{base}: {note}"))
            }
        }
        Err(CommandError::Cancelled) => Err("codec worker cancelled".to_owned()),
    }
}

/// Accepts clean JSON, prefixed worker lines, and worker stdout polluted by
/// driver diagnostics on separate lines.
pub(crate) fn parse_isolated_json<T: serde::de::DeserializeOwned>(
    stdout: &[u8],
) -> Result<T, String> {
    let trimmed = stdout.trim_ascii();
    if let Ok(value) = serde_json::from_slice::<T>(trimmed) {
        return Ok(value);
    }
    let prefix = INTERNAL_WORKER_JSON_PREFIX.as_bytes();
    let mut marker_error = None;
    for line in trimmed.split(|&byte| byte == b'\n').rev() {
        let line = line.trim_ascii();
        let Some(payload) = line.strip_prefix(prefix) else {
            continue;
        };
        match serde_json::from_slice::<T>(payload) {
            Ok(value) => return Ok(value),
            Err(error) => marker_error = Some(error),
        }
    }
    if let Some(error) = marker_error {
        return Err(format!("invalid native codec probe response: {error}"));
    }
    for line in trimmed.split(|&byte| byte == b'\n').rev() {
        let line = line.trim_ascii();
        if line.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_slice::<T>(line) {
            return Ok(value);
        }
    }
    match serde_json::from_slice::<T>(trimmed) {
        Ok(value) => Ok(value),
        Err(error) => Err(format!("invalid native codec probe response: {error}")),
    }
}

pub(crate) fn child_failure(status: ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return format!("codec/driver worker terminated by signal {signal}");
        }
    }
    #[cfg(windows)]
    if let Some(code) = status.code() {
        let raw = code as u32;
        if raw >= 0x4000_0000 {
            return format!("codec/driver worker crashed (0x{raw:08X})");
        }
    }
    format!("codec worker exited with {status}")
}

#[cfg(all(test, unix))]
mod isolated_tests {
    use super::{isolated_reply_cancellable, parse_isolated_json};
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    #[test]
    fn native_worker_signal_is_reported_without_crashing_parent() -> Result<(), std::io::Error> {
        let temp = tempfile::tempdir()?;
        let worker = temp.path().join("fixture-worker");
        std::fs::write(&worker, "#!/bin/sh\nkill -TERM $$\n")?;
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700))?;
        let result = isolated_reply_cancellable::<serde_json::Value, _, _>(
            &worker,
            std::iter::empty::<&OsStr>(),
            Duration::from_secs(2),
            None,
        );
        let reason = result.expect_err("the disposable fixture worker must terminate");
        assert!(reason.contains("signal 15"), "{reason}");
        Ok(())
    }

    #[test]
    fn polluted_stdout_still_finds_the_json_line() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let worker = temp.path().join("noisy-worker");
        std::fs::write(
            &worker,
            "#!/bin/sh\nprintf 'driver: noisy diagnostic\\n{\"ok\":true}\\n'\n",
        )?;
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700))?;
        let reply: serde_json::Value = isolated_reply_cancellable(
            &worker,
            std::iter::empty::<&str>(),
            Duration::from_secs(2),
            None,
        )?;
        assert_eq!(reply, serde_json::json!({"ok": true}));
        assert_eq!(
            parse_isolated_json::<serde_json::Value>(b"noise\n[1,2]\n").unwrap(),
            serde_json::json!([1, 2])
        );
        assert_eq!(
            parse_isolated_json::<serde_json::Value>(b"driver warning[]\nKERFRAME_JSON:[1,2]\n")
                .unwrap(),
            serde_json::json!([1, 2])
        );
        assert!(
            parse_isolated_json::<serde_json::Value>(b"driver warning[1,2]")
                .unwrap_err()
                .starts_with("invalid native codec probe response")
        );
        Ok(())
    }
}

use kerframe_core::TimeUs;
use rsmpeg::avutil::AVRational;
use rsmpeg::ffi;

/// Converts a stream timebase timestamp to microseconds with saturating semantics, rounding
/// to the nearest microsecond (away from zero on ties) to match FFmpeg's `av_rescale_q`.
pub(crate) fn stream_ts_to_us(timestamp: i64, time_base: AVRational) -> TimeUs {
    if time_base.num <= 0 || time_base.den <= 0 {
        return 0;
    }
    let numerator = i128::from(timestamp) * 1_000_000 * i128::from(time_base.num);
    let denominator = i128::from(time_base.den);
    let rounded = if numerator >= 0 {
        (numerator + denominator / 2) / denominator
    } else {
        -((-numerator + denominator / 2) / denominator)
    };
    clamp_i128_to_i64(rounded)
}

/// Converts a non-negative microsecond time to stream timebase ticks.
pub(crate) fn us_to_stream_ts(time_us: TimeUs, time_base: AVRational) -> i64 {
    if time_base.num <= 0 || time_base.den <= 0 || time_us <= 0 {
        return 0;
    }
    let numerator = i128::from(time_us) * i128::from(time_base.den);
    let denominator = 1_000_000i128 * i128::from(time_base.num);
    clamp_i128_to_i64(numerator.div_euclid(denominator))
}

/// Converts a stream's raw `start_time` to microseconds, or `None` when `AV_NOPTS_VALUE`.
pub(crate) fn stream_start_us(stream_start_time: i64, time_base: AVRational) -> Option<TimeUs> {
    (stream_start_time != ffi::AV_NOPTS_VALUE)
        .then(|| stream_ts_to_us(stream_start_time, time_base))
}

/// Computes the shared container base in microseconds.
///
/// - a known format `start_time` (already in `AV_TIME_BASE` microseconds) wins, clamped to `0`
///   when negative so negative priming timestamps remain negative and no video lead is trimmed;
/// - unavailable (`AV_NOPTS_VALUE`) falls back to the minimum non-negative stream start time,
///   else `0`.
pub(crate) fn container_base_us(
    format_start_time: i64,
    stream_starts_us: impl IntoIterator<Item = Option<TimeUs>>,
) -> TimeUs {
    if format_start_time != ffi::AV_NOPTS_VALUE {
        return format_start_time.max(0);
    }
    stream_starts_us
        .into_iter()
        .flatten()
        .filter(|start| *start >= 0)
        .min()
        .unwrap_or(0)
}

/// Converts the shared base to stream timebase ticks for seeking.
pub(crate) fn base_stream_ts(base_us: TimeUs, time_base: AVRational) -> i64 {
    us_to_stream_ts(base_us.max(0), time_base)
}

/// Seek target in stream ticks for a normalized media target: `base_stream_ts + target_ts`.
pub(crate) fn seek_target_ts(
    base_us: TimeUs,
    time_base: AVRational,
    media_target_us: TimeUs,
) -> i64 {
    base_stream_ts(base_us, time_base)
        .saturating_add(us_to_stream_ts(media_target_us.max(0), time_base))
}

/// Normalized frame timestamp: raw microsecond PTS minus the shared container base.
pub(crate) fn normalized_pts_us(raw_pts_us: TimeUs, base_us: TimeUs) -> TimeUs {
    raw_pts_us.saturating_sub(base_us)
}

/// Minimum representable microsecond step for a clock at `ticks_per_second`.
pub(crate) fn tick_us(tick_num: i64, tick_den: i64) -> TimeUs {
    if tick_num <= 0 || tick_den <= 0 {
        return 1;
    }
    let numerator = 1_000_000i128 * i128::from(tick_num);
    let denominator = i128::from(tick_den);
    let ceil = (numerator + denominator - 1) / denominator;
    TimeUs::try_from(ceil)
        .ok()
        .filter(|&value| value > 0)
        .unwrap_or(1)
}

/// True when PTS intervals vary beyond the clock's microsecond quantization step.
pub(crate) fn is_vfr_pts(pts: &[TimeUs], tick_us: TimeUs) -> bool {
    if pts.len() < 2 {
        return false;
    }
    let mut min = TimeUs::MAX;
    let mut max = TimeUs::MIN;
    for pair in pts.windows(2) {
        let delta = pair[1].saturating_sub(pair[0]);
        min = min.min(delta);
        max = max.max(delta);
    }
    let tolerance = tick_us.min(min / 4).saturating_add(2);
    max.saturating_sub(min) > tolerance
}

fn clamp_i128_to_i64(value: i128) -> i64 {
    value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

#[cfg(test)]
mod timeline_tests {
    use super::{
        base_stream_ts, container_base_us, normalized_pts_us, seek_target_ts, stream_start_us,
        stream_ts_to_us, us_to_stream_ts,
    };
    use rsmpeg::avutil::AVRational;
    use rsmpeg::ffi;

    #[test]
    fn converts_between_microseconds_and_stream_timebase() {
        let thirty_fps = AVRational { num: 1, den: 30 };
        assert_eq!(us_to_stream_ts(1_000_000, thirty_fps), 30);
        assert_eq!(stream_ts_to_us(30, thirty_fps), 1_000_000);
        assert_eq!(stream_ts_to_us(1, thirty_fps), 33_333);
        assert_eq!(us_to_stream_ts(-500_000, thirty_fps), 0);
    }

    #[test]
    fn computes_shared_container_base() {
        assert_eq!(
            container_base_us(1_400_000, [Some(1_500_000), None]),
            1_400_000
        );
        assert_eq!(container_base_us(0, [Some(1_500_000)]), 0);
        assert_eq!(
            container_base_us(
                ffi::AV_NOPTS_VALUE,
                [Some(900_000), Some(100_000), Some(-5_000)]
            ),
            100_000
        );
        assert_eq!(
            container_base_us(ffi::AV_NOPTS_VALUE, [Some(-5_000), None]),
            0
        );
        assert_eq!(container_base_us(-21_333, [Some(500_000)]), 0);
    }

    #[test]
    fn stream_start_helpers_handle_missing_and_negative_values() {
        let tb = AVRational {
            num: 1,
            den: 90_000,
        };
        assert_eq!(stream_start_us(127_920, tb), Some(1_421_333));
        assert_eq!(stream_start_us(ffi::AV_NOPTS_VALUE, tb), None);
        assert_eq!(base_stream_ts(1_400_000, tb), 126_000);
        assert_eq!(seek_target_ts(1_400_000, tb, 500_000), 126_000 + 45_000);
        assert_eq!(normalized_pts_us(1_421_333, 1_400_000), 21_333);
        assert_eq!(normalized_pts_us(-21_334, 0), -21_334);
    }

    #[test]
    fn vfr_detection_tolerates_timebase_quantization() {
        use super::{is_vfr_pts, tick_us};

        let cfr_1000 = [0, 33_000, 66_000, 100_000, 133_000, 167_000, 200_000];
        assert!(!is_vfr_pts(&cfr_1000, tick_us(1, 1_000)));
        let cfr_90k = [0, 41_711, 83_411, 125_122, 166_822];
        assert!(!is_vfr_pts(&cfr_90k, tick_us(1, 90_000)));
        let mut vfr = [0, 33_333, 100_000, 133_333];
        vfr[2] += 1;
        assert!(is_vfr_pts(&vfr, tick_us(1, 90_000)));
        // A 30 -> 15 fps drop with media_scale == 30 has deltas of 1 and 2 ticks.
        assert!(is_vfr_pts(
            &[0, 33_333, 100_000, 133_333, 200_000],
            tick_us(1, 30)
        ));
    }
}

pub(crate) const MAX_FRAME_DIMENSION: i64 = 16_384;
pub(crate) const MAX_VIDEO_PIXELS: i64 = MAX_FRAME_DIMENSION * MAX_FRAME_DIMENSION;

pub(crate) fn within_frame_budget(width: i64, height: i64) -> bool {
    (1..=MAX_FRAME_DIMENSION).contains(&width) && (1..=MAX_FRAME_DIMENSION).contains(&height)
}

#[cfg(test)]
mod frame_limits_tests {
    use super::within_frame_budget;

    #[test]
    fn rejects_dimension_limits_before_computing_allocation_size() {
        assert!(within_frame_budget(16_384, 16_384));
        assert!(!within_frame_budget(16_385, 16_384));
        assert!(!within_frame_budget(1, i64::MAX));
        assert!(!within_frame_budget(-1, 16));
    }
}

pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}
