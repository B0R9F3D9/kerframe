use super::{McpServerHandle, McpServerStatus, Server, ipc, listen};
use rustix::process::{Pid, test_kill_process};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::net::{UnixListener, UnixStream};

pub(super) fn socket_path() -> io::Result<PathBuf> {
    let dirs = directories::BaseDirs::new()
        .ok_or_else(|| io::Error::other("No user runtime directory"))?;
    let root = dirs.runtime_dir().unwrap_or_else(|| dirs.data_local_dir());

    Ok(path_for(root, &std::env::temp_dir()))
}

pub(super) fn path_for(root: &Path, temp: &Path) -> PathBuf {
    let name = format!("mcp-{}.sock", std::process::id());
    let path = root.join("kerframe/run").join(&name);

    if path.as_os_str().len() < 104 {
        return path;
    }

    let private = format!("kerframe-{}", rustix::process::geteuid().as_raw());
    let fallback = temp.join(&private).join(&name);

    if fallback.as_os_str().len() < 104 {
        fallback
    } else {
        Path::new("/tmp").join(private).join(name)
    }
}

async fn remove_stale(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };

    if !meta.file_type().is_socket() || meta.uid() != rustix::process::geteuid().as_raw() {
        return;
    }

    if UnixStream::connect(path)
        .await
        .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
    {
        drop(SocketFile(path.to_owned(), meta.ino()));
    }
}

async fn clean_directory(dir: &Path, target: &Path) -> io::Result<()> {
    remove_stale(target).await;

    for entry in fs::read_dir(dir)?.flatten() {
        let path = entry.path();

        if path == target {
            continue;
        }

        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| {
                name.strip_prefix("mcp-")?
                    .strip_suffix(".sock")?
                    .parse::<i32>()
                    .ok()
            })
            .filter(|pid| *pid > 0)
            .and_then(Pid::from_raw)
        else {
            continue;
        };

        // Probing a live listener would consume a client slot in a different editor.
        if test_kill_process(pid) == Err(rustix::io::Errno::SRCH) {
            remove_stale(&path).await;
        }
    }

    Ok(())
}

struct SocketFile(PathBuf, u64);

impl Drop for SocketFile {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.0)
            .is_ok_and(|m| m.ino() == self.1 && m.file_type().is_socket())
        {
            let _ = fs::remove_file(&self.0);
        }
    }
}

pub(super) async fn bind(
    path: PathBuf,
    server: Server,
) -> io::Result<(McpServerHandle, McpServerStatus)> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing socket directory"))?;

    if path.as_os_str().len() >= 104 {
        return Err(io::Error::other("MCP socket path exceeds 103 bytes"));
    }

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let meta = fs::symlink_metadata(dir)?;

    if !meta.is_dir() || meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Invalid socket directory owner or type",
        ));
    }

    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;

    clean_directory(dir, &path).await?;
    let listener = Arc::new(UnixListener::bind(&path)?);
    let file = SocketFile(path.clone(), fs::symlink_metadata(&path)?.ino());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;

    let status = McpServerStatus {
        endpoint: path.display().to_string(),
        bearer_token: None,
    };

    Ok(listen(
        status,
        Default::default(),
        move || {
            let _guard = &file;
            let listener = Arc::clone(&listener);
            async move { listener.accept().await.map(|pair| pair.0) }
        },
        move |stream, stop| ipc(stream, server.clone(), stop),
    ))
}
