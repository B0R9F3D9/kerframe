//! Small internal helpers for isolated native codec/import probes: compact stderr
//! summaries for diagnostics and a bounded-timeout child-process runner with concurrent, capped
//! pipe draining and clean kill/reap on timeout.
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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
    let mut child = command.spawn().map_err(CommandError::Spawn)?;
    let stdout_reader = child
        .stdout
        .take()
        .map(|stdout| spawn_capture(stdout, STDOUT_CAP, false));
    let stderr_reader = child
        .stderr
        .take()
        .map(|stderr| spawn_capture(stderr, STDERR_CAP, true));
    let started = Instant::now();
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
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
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
    use std::time::{Duration, Instant};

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
        let started = Instant::now();
        let result = run_command_with_timeout(
            Path::new("/bin/sh"),
            ["-c", "exec sleep 5"],
            Duration::from_millis(200),
        );
        let elapsed = started.elapsed();
        assert!(
            matches!(result, Err(CommandError::Timeout { .. })),
            "expected timeout error, got {result:?}"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "timeout command took too long: {elapsed:?}"
        );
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
    let prefix = crate::INTERNAL_WORKER_JSON_PREFIX.as_bytes();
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
