//! Shared fixture helpers for `kerframe-media` integration tests: RAII temporary directories,
//! FFmpeg process helpers and first-pixel inspection.
#![expect(
    clippy::disallowed_methods,
    reason = "test helpers invoke ffmpeg subprocesses"
)]

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary directory removed on drop (including during panic unwinding).
pub(crate) struct TestDir {
    path: PathBuf,
}

impl TestDir {
    pub(crate) fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let sequence = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kerframe-media-{label}-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn path_str(path: &Path) -> Result<&str, Box<dyn Error>> {
    path.to_str()
        .ok_or_else(|| std::io::Error::other("test path is not valid UTF-8").into())
}

fn configured_tool(env_var: &str) -> Option<PathBuf> {
    let configured = std::env::var_os(env_var)?;
    let path = PathBuf::from(configured);
    path.is_file().then_some(path)
}

fn resolve_tool(tool: &str) -> PathBuf {
    let name = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
    let mut prefixes = Vec::new();
    if let Some(prefix) = std::env::var_os("FFMPEG8_PREFIX")
        && !prefix.is_empty()
    {
        prefixes.push(PathBuf::from(prefix));
    }
    #[cfg(windows)]
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        prefixes.push(
            PathBuf::from(local_app_data)
                .join("kerframe")
                .join("ffmpeg8"),
        );
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        prefixes.push(home.join(".local/share/kerframe/ffmpeg8"));
        prefixes.push(home.join("ffmpeg8"));
    }
    prefixes.push(PathBuf::from("/opt/ffmpeg8"));
    prefixes.push(PathBuf::from("/opt/homebrew/opt/ffmpeg@8"));
    prefixes.push(PathBuf::from("/usr/local/opt/ffmpeg@8"));
    for prefix in prefixes {
        let candidate = prefix.join("bin").join(&name);
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path_var) {
            let candidate = directory.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(name)
}

pub(crate) fn ffmpeg_bin() -> PathBuf {
    configured_tool("KERFRAME_FFMPEG").unwrap_or_else(|| resolve_tool("ffmpeg"))
}

pub(crate) fn ffprobe_bin() -> PathBuf {
    if let Some(path) = configured_tool("KERFRAME_FFPROBE") {
        return path;
    }
    let ffmpeg = ffmpeg_bin();
    if let Some(parent) = ffmpeg.parent() {
        let sibling = parent.join(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
        if sibling.is_file() {
            return sibling;
        }
    }
    resolve_tool("ffprobe")
}

#[cfg(target_os = "linux")]
fn apply_linux_library_path(command: &mut Command, program: &Path) {
    let Some(bin_dir) = program.parent() else {
        return;
    };
    if bin_dir.file_name() != Some(OsStr::new("bin")) {
        return;
    }
    let Some(prefix) = bin_dir.parent() else {
        return;
    };
    if prefix.as_os_str().is_empty() {
        return;
    }
    let lib_dir = prefix.join("lib");
    if !lib_dir.is_dir()
        || lib_dir.as_path() == Path::new("/usr/lib")
        || lib_dir.as_path() == Path::new("/usr/lib64")
        || lib_dir.as_path() == Path::new("/usr/local/lib")
    {
        return;
    }
    let mut entries = vec![lib_dir];
    if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH")
        && !existing.is_empty()
    {
        entries.extend(std::env::split_paths(&existing));
    }
    if let Ok(joined) = std::env::join_paths(entries) {
        command.env("LD_LIBRARY_PATH", joined);
    }
}

fn tool_command(program: &Path) -> Command {
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new(program);
        apply_linux_library_path(&mut command, program);
        command
    }
    #[cfg(not(target_os = "linux"))]
    {
        Command::new(program)
    }
}

pub(crate) fn ffmpeg_command() -> Command {
    tool_command(&ffmpeg_bin())
}

pub(crate) fn ffprobe_command() -> Command {
    tool_command(&ffprobe_bin())
}

pub(crate) fn run_ffmpeg<S: AsRef<OsStr>>(args: &[S]) -> Result<(), Box<dyn Error>> {
    let output = ffmpeg_command()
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

pub(crate) fn strs(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// Extracts the first RGBA pixel from a decoded frame (for PNG/sequence assertions).
pub(crate) fn first_rgba(frame: &kerframe_media::VideoFrame) -> Result<[u8; 4], Box<dyn Error>> {
    let data = frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing plane"))?
        .data
        .get(0..4)
        .ok_or_else(|| std::io::Error::other("short RGBA plane"))?;
    Ok([data[0], data[1], data[2], data[3]])
}

/// Copies active rows `[0..row_bytes)` from a strided [`kerframe_media::PlaneRef`].
pub(crate) fn pack_plane(
    plane: kerframe_media::PlaneRef<'_>,
    row_bytes: usize,
    rows: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(row_bytes * rows);
    for row in 0..rows {
        let start = row * plane.stride;
        out.extend_from_slice(&plane.data[start..start + row_bytes]);
    }
    out
}
