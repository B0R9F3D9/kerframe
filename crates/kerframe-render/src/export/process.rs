//! Blocking `ffmpeg` child-process wrapper for rawvideo pipe export.
//!
//! The renderer writes raw frames to the child's stdin while a dedicated thread drains stderr
//! (keeping only a bounded tail for diagnostics) so a chatty encoder can never deadlock on a
//! full stderr pipe. [`FfmpegProcess::finish`] closes stdin, waits for the process and reports
//! stderr when `ffmpeg` exits non-zero; [`FfmpegProcess::abort`] kills the child on render
//! failures so no zombie or hanging process is left behind.
//!
//! ```
//! // Command formatting shared with the export plan diagnostics.
//! let command = kerframe_render::export::format_command("ffmpeg", &["-y".to_owned()]);
//! assert_eq!(command, "ffmpeg -y");
//! ```

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};

use super::args::{FFMPEG_PROGRAM, format_command};
use crate::error::RenderError;

/// Maximum number of stderr bytes kept for error diagnostics.
const STDERR_TAIL_BYTES: usize = 16 * 1024;

/// Running `ffmpeg` process with piped stdin and a background stderr-tail reader.
pub(crate) struct FfmpegProcess {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stderr_thread: Option<std::thread::JoinHandle<Vec<u8>>>,
}

impl FfmpegProcess {
    /// Spawns `ffmpeg` with the planned arguments and piped stdin/stderr.
    ///
    /// Any failure after `spawn` terminates and reaps the child before returning the error.
    pub fn spawn(args: &[String]) -> Result<Self, RenderError> {
        tracing::info!(
            command = %format_command(FFMPEG_PROGRAM, args),
            "spawning ffmpeg export process"
        );
        let mut child = Command::new(FFMPEG_PROGRAM)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| RenderError::FfmpegSpawn(format!("{FFMPEG_PROGRAM}: {error}")))?;
        let Some(stdin) = child.stdin.take() else {
            terminate_child(&mut child);
            return Err(RenderError::FfmpegSpawn(
                "failed to capture ffmpeg stdin".to_owned(),
            ));
        };
        let Some(stderr) = child.stderr.take() else {
            drop(stdin);
            terminate_child(&mut child);
            return Err(RenderError::FfmpegSpawn(
                "failed to capture ffmpeg stderr".to_owned(),
            ));
        };
        let stderr_thread = match std::thread::Builder::new()
            .name("kerframe-ffmpeg-stderr".to_owned())
            .spawn(move || drain_tail(stderr))
        {
            Ok(handle) => handle,
            Err(error) => {
                drop(stdin);
                terminate_child(&mut child);
                return Err(RenderError::FfmpegSpawn(format!(
                    "stderr reader thread: {error}"
                )));
            }
        };
        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            stderr_thread: Some(stderr_thread),
        })
    }

    /// Writes one rawvideo frame (or any byte chunk) into the encoder's stdin.
    pub fn write_all(&mut self, bytes: &[u8]) -> Result<(), RenderError> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(RenderError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "ffmpeg stdin is already closed",
            )));
        };
        stdin.write_all(bytes)?;
        Ok(())
    }

    /// Closes stdin, waits for `ffmpeg` and converts a non-zero exit into `FfmpegFailed`.
    pub fn finish(mut self) -> Result<(), RenderError> {
        drop(self.stdin.take());
        let Some(mut child) = self.child.take() else {
            self.join_stderr();
            return Err(RenderError::Io(std::io::Error::other(
                "ffmpeg child already reaped",
            )));
        };
        let status = match child.wait() {
            Ok(status) => status,
            Err(error) => {
                terminate_child(&mut child);
                self.join_stderr();
                return Err(RenderError::Io(error));
            }
        };
        let stderr = self.join_stderr();
        if status.success() {
            Ok(())
        } else {
            Err(RenderError::FfmpegFailed {
                status: status.to_string(),
                stderr: tail_string(stderr),
            })
        }
    }

    /// Terminates the child process and reaps it (used when rendering fails or is cancelled).
    pub fn abort(mut self) {
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child);
        }
        let stderr = self.join_stderr();
        if !stderr.is_empty() {
            tracing::debug!(stderr = %tail_string(stderr), "ffmpeg aborted");
        }
    }

    fn join_stderr(&mut self) -> Vec<u8> {
        match self.stderr_thread.take() {
            Some(handle) => handle.join().unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

impl Drop for FfmpegProcess {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child);
        }
        let stderr = self.join_stderr();
        if !stderr.is_empty() {
            tracing::debug!(stderr = %tail_string(stderr), "ffmpeg terminated on drop");
        }
    }
}

fn terminate_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Drains a reader completely, retaining only the last [`STDERR_TAIL_BYTES`] bytes.
fn drain_tail(mut reader: impl Read) -> Vec<u8> {
    let mut tail: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                if let Some(bytes) = chunk.get(..count) {
                    tail.extend_from_slice(bytes);
                }
                if tail.len() > STDERR_TAIL_BYTES {
                    let excess = tail.len() - STDERR_TAIL_BYTES;
                    tail.drain(..excess);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    tail
}

fn tail_string(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_tail_keeps_only_the_last_bytes() {
        let input = vec![b'x'; STDERR_TAIL_BYTES + 500];
        let tail = drain_tail(std::io::Cursor::new(input));
        assert_eq!(tail.len(), STDERR_TAIL_BYTES);
        assert!(tail.iter().all(|byte| *byte == b'x'));

        let empty = drain_tail(std::io::Cursor::new(Vec::<u8>::new()));
        assert!(empty.is_empty());
        assert_eq!(tail_string(b"  boom\n".to_vec()), "boom");
    }
}
