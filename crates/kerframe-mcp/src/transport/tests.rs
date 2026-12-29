use super::*;
use crate::{HostProjectSnapshot, McpError};
use kerframe_core::{ApplyOutcome, Transaction};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
struct Host;

#[async_trait::async_trait]
impl McpHost for Host {
    async fn project_snapshot(&self) -> Result<HostProjectSnapshot, McpError> {
        Err(McpError::Unsupported("test".into()))
    }
    async fn apply_transaction(
        &self,
        _: Transaction,
        _: Option<u64>,
    ) -> Result<ApplyOutcome, McpError> {
        Err(McpError::Unsupported("test".into()))
    }
    async fn undo(&self) -> Result<ApplyOutcome, McpError> {
        Err(McpError::Unsupported("test".into()))
    }
}

fn server() -> Server {
    Server {
        host: Arc::new(Host),
        log: mpsc::channel(1).0,
    }
}

async fn post(endpoint: &str, headers: &str) -> io::Result<String> {
    let mut client = TcpStream::connect(endpoint).await?;
    let request = format!(
        "POST /mcp HTTP/1.1\r\n{headers}Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{INIT}",
        INIT.len()
    );
    client.write_all(request.as_bytes()).await?;
    let mut response = String::new();
    client.read_to_string(&mut response).await?;
    Ok(response)
}

#[tokio::test]
async fn authenticated_http_requires_exact_authority_and_no_origin() -> io::Result<()> {
    let occupied = TcpListener::bind("127.0.0.1:0").await?;
    let port = occupied.local_addr()?.port();
    let (bridge, status) = http::bind(port, server()).await?;
    let endpoint = &status.endpoint;
    assert_ne!(endpoint, &occupied.local_addr()?.to_string());
    let token = status
        .bearer_token
        .as_ref()
        .ok_or_else(|| io::Error::other("missing token"))?
        .as_str();
    assert_eq!(token.len(), 64);
    assert!(!format!("{:?}", status).contains(token));
    let host = format!("Host: {endpoint}\r\n");
    for bad in ["", "Authorization: Bearer wrong\r\n"] {
        let response = post(endpoint, &format!("{host}{bad}")).await?;
        assert!(response.starts_with("HTTP/1.1 401"));
        assert!(response.to_ascii_lowercase().contains("connection: close"));
        assert!(response.to_lowercase().contains("www-authenticate: bearer"));
    }
    let auth = format!("Authorization: Bearer {token}\r\n");
    for bad in [
        "",
        "Host: evil.com\r\n",
        "Host: 127.0.0.1.evil.com\r\n",
        "Host: 192.168.1.5:9420\r\n",
        "Host: localhost:1\r\n",
        &format!("{host}Host: evil.com\r\n"),
        &format!("{host}Origin: http://localhost\r\n"),
        &format!("{host}Origin: https://evil.example\r\n"),
    ] {
        let response = post(endpoint, &format!("{bad}{auth}")).await?;
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        assert!(response.to_ascii_lowercase().contains("connection: close"));
    }
    let (_, actual_port) = endpoint
        .split_once(':')
        .ok_or_else(|| io::Error::other("no port"))?;
    for name in ["127.0.0.1", "localhost", "[::1]"] {
        let response = post(
            endpoint,
            &format!("Host: {name}:{actual_port}\r\n{auth}Connection: close\r\n"),
        )
        .await?;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains(r#""name":"kerframe""#), "{response}");
    }
    bridge.shutdown().await
}

async fn handshake(mut stream: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<()> {
    stream.write_all(format!("{INIT}\n").as_bytes()).await?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await?;
    let response: serde_json::Value = serde_json::from_str(&line)?;
    assert_eq!(response["result"]["serverInfo"]["name"], "kerframe");
    assert!(response["result"]["capabilities"]["tools"].is_object());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn private_socket_reclaims_stale_path_and_cleans_up() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::{UnixListener, UnixStream};
    let root = tempfile::tempdir()?;
    let dir = root.path().join("run");
    std::fs::create_dir(&dir)?;
    let path = dir.join("mcp.sock");
    drop(UnixListener::bind(&path)?);
    let (bridge, _) = unix::bind(path.clone(), server()).await?;
    assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
    assert!(unix::bind(path.clone(), server()).await.is_err());
    let _idle = UnixStream::connect(&path).await?;
    handshake(UnixStream::connect(&path).await?).await?;
    handshake(UnixStream::connect(&path).await?).await?;
    bridge.shutdown().await?;
    assert!(!path.exists());
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn private_pipe_initialize_and_shutdown() -> io::Result<()> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let (bridge, status) = windows::bind(server())?;
    let endpoint = status.endpoint.clone();
    handshake(ClientOptions::new().open(&endpoint)?).await?;
    bridge.shutdown().await?;
    assert!(ClientOptions::new().open(endpoint).is_err());
    Ok(())
}

#[test]
fn control_errors_preserve_revision_fields() {
    let error: rmcp::ErrorData = McpError::RevisionMismatch {
        expected: 12,
        actual: 15,
    }
    .into();
    let data = error.data.unwrap_or_default();
    assert_eq!(data["code"], "revision_mismatch");
    assert_eq!(data["expected"], 12);
    assert_eq!(data["actual"], 15);
}

#[test]
fn unknown_tool_is_invalid_params() {
    let error: rmcp::ErrorData = McpError::Unsupported("unknown tool".into()).into();
    assert_eq!(error.code.0, -32602);
}

#[tokio::test(start_paused = true)]
async fn accept_retries_without_cancelling_pending_connection() -> io::Result<()> {
    use tokio::sync::oneshot;
    let (pending, mut accepts) = mpsc::unbounded_channel();
    let (done, mut completed) = mpsc::unbounded_channel();
    let (bridge, _) = listen(
        McpServerStatus {
            endpoint: "test".into(),
            bearer_token: None,
        },
        Default::default(),
        move || {
            let (tx, rx) = oneshot::channel::<io::Result<u8>>();
            let _ = pending.send(tx);
            async move { rx.await.map_err(io::Error::other)? }
        },
        move |id, _| {
            let done = done.clone();
            async move {
                let _ = done.send(id);
            }
        },
    );
    let closed = || io::Error::other("accept loop stopped");
    for kind in [
        io::ErrorKind::ConnectionAborted,
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::Interrupted,
        io::ErrorKind::WouldBlock,
    ] {
        accepts
            .recv()
            .await
            .ok_or_else(closed)?
            .send(Err(kind.into()))
            .map_err(|_| closed())?;
    }
    #[cfg(unix)]
    for errno in [rustix::io::Errno::MFILE, rustix::io::Errno::NFILE] {
        accepts
            .recv()
            .await
            .ok_or_else(closed)?
            .send(Err(errno.into()))
            .map_err(|_| closed())?;
    }
    accepts
        .recv()
        .await
        .ok_or_else(closed)?
        .send(Ok(1))
        .map_err(|_| closed())?;
    let next = accepts.recv().await.ok_or_else(closed)?;
    assert_eq!(completed.recv().await, Some(1));
    tokio::task::yield_now().await;
    next.send(Ok(2)).map_err(|_| closed())?;
    assert_eq!(completed.recv().await, Some(2));
    bridge.shutdown().await
}

#[tokio::test(start_paused = true)]
async fn http_releases_idle_connections_and_rejects_large_bodies() -> io::Result<()> {
    let (bridge, status) = http::bind(0, server()).await?;
    let mut idle = TcpStream::connect(&status.endpoint).await?;
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(6)).await;
    let mut buf = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        idle.read_to_end(&mut buf),
    )
    .await??;
    let token = status
        .bearer_token
        .as_ref()
        .ok_or_else(|| io::Error::other("no token"))?;
    let mut client = TcpStream::connect(&status.endpoint).await?;
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: 8388609\r\n\r\n",
        status.endpoint,
        token.as_str()
    );
    client.write_all(request.as_bytes()).await?;
    let mut response = String::new();
    client.read_to_string(&mut response).await?;
    assert!(response.starts_with("HTTP/1.1 413"), "{response}");
    bridge.shutdown().await
}

#[cfg(unix)]
#[tokio::test]
async fn long_paths_use_private_fallback_and_cleanup_only_dead_sockets() -> io::Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tokio::net::{UnixListener, UnixStream};
    let root = tempfile::tempdir()?;
    let path = unix::path_for(&root.path().join("x".repeat(104)), root.path());
    assert!(path.as_os_str().len() < 104);
    let dir = root
        .path()
        .join(format!("kerframe-{}", rustix::process::geteuid().as_raw()));
    assert_eq!(path.parent(), Some(dir.as_path()));
    std::fs::create_dir(&dir)?;
    let dead = dir.join("mcp-999999.sock");
    drop(UnixListener::bind(&dead)?);
    let live = dir.join("mcp-999998.sock");
    let _listener = UnixListener::bind(&live)?;
    let regular = dir.join("mcp-999997.sock");
    std::fs::write(&regular, b"keep")?;
    let link = dir.join("mcp-999996.sock");
    symlink(&dead, &link)?;
    let (bridge, _) = unix::bind(path.clone(), server()).await?;
    assert!(!dead.exists());
    assert!(link.is_symlink());
    assert_eq!(std::fs::read(regular)?, b"keep");
    let _client = UnixStream::connect(&live).await?;
    assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
    bridge.shutdown().await
}
