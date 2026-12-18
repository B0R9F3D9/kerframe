//! Shared fixture helpers for `kerframe-media` integration tests: RAII temporary directories,
//! FFmpeg process helpers and first-pixel inspection.
use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary directory removed on drop (including during panic unwinding).
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    pub fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let sequence = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kerframe-media-{label}-{}-{nanos}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn path_str(path: &Path) -> Result<&str, Box<dyn Error>> {
    path.to_str()
        .ok_or_else(|| std::io::Error::other("test path is not valid UTF-8").into())
}

pub fn ffmpeg_bin() -> PathBuf {
    if let Some(configured) = std::env::var_os("KERFRAME_FFMPEG") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return path;
        }
    }
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    if let Some(path_var) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path_var) {
            let candidate = directory.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    let pinned = PathBuf::from(format!(
        "/opt/homebrew/opt/ffmpeg@8/bin/ffmpeg{}",
        std::env::consts::EXE_SUFFIX
    ));
    if pinned.is_file() {
        pinned
    } else {
        PathBuf::from(name)
    }
}

pub fn run_ffmpeg<S: AsRef<OsStr>>(args: &[S]) -> Result<(), Box<dyn Error>> {
    let output = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

pub fn strs(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// Extracts the first RGBA pixel from a decoded frame (for PNG/sequence assertions).
pub fn first_rgba(frame: &kerframe_media::VideoFrame) -> Result<[u8; 4], Box<dyn Error>> {
    let data = frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing plane"))?
        .data
        .get(0..4)
        .ok_or_else(|| std::io::Error::other("short RGBA plane"))?;
    Ok([data[0], data[1], data[2], data[3]])
}

/// Copies active rows `[0..row_bytes)` from a strided [`kerframe_media::PlaneRef`].
pub fn pack_plane(plane: kerframe_media::PlaneRef<'_>, row_bytes: usize, rows: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(row_bytes * rows);
    for row in 0..rows {
        let start = row * plane.stride;
        out.extend_from_slice(&plane.data[start..start + row_bytes]);
    }
    out
}
