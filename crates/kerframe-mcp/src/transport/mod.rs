mod http;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use crate::{McpCommandLogEntry, McpHost, server::Server};
use kerframe_core::{McpSettings, McpTransport};
use std::{io, sync::Arc};
use tokio::{
    sync::{Semaphore, mpsc},
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub struct McpServerStatus {
    pub endpoint: String,
    pub bearer_token: Option<Arc<Zeroizing<String>>>,
}

impl std::fmt::Debug for McpServerStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerStatus")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

pub struct McpServerHandle {
    cancel: CancellationToken,
    task: JoinHandle<io::Result<()>>,
}

pub async fn start_server(
    settings: &McpSettings,
    host: Arc<dyn McpHost>,
    log: mpsc::Sender<McpCommandLogEntry>,
) -> io::Result<(McpServerHandle, McpServerStatus)> {
    let server = Server { host, log };
    match settings.transport {
        McpTransport::LoopbackTcp => http::bind(settings.loopback_port, server).await,
        #[cfg(unix)]
        McpTransport::Socket => unix::bind(unix::socket_path()?, server).await,
        #[cfg(windows)]
        McpTransport::Socket => windows::bind(server),
    }
}

impl McpServerHandle {
    pub async fn wait(&mut self) -> io::Result<()> {
        (&mut self.task).await.map_err(io::Error::other)?
    }

    pub async fn shutdown(mut self) -> io::Result<()> {
        self.cancel.cancel();
        self.wait().await
    }
}

impl Drop for McpServerHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn listen<T, F, Fut, H, Conn>(
    status: McpServerStatus,
    cancel: CancellationToken,
    mut accept: F,
    handle: H,
) -> (McpServerHandle, McpServerStatus)
where
    T: Send + 'static,
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = io::Result<T>> + Send,
    H: Fn(T, CancellationToken) -> Conn + Sync + Send + 'static,
    Conn: Future<Output = ()> + Send + 'static,
{
    let stop = cancel.clone();
    let task = tokio::spawn(async move {
        let mut clients = JoinSet::new();
        let slots = Arc::new(Semaphore::new(64));
        let result = stop
            .run_until_cancelled(async {
                loop {
                    let permit = Arc::clone(&slots)
                        .acquire_owned()
                        .await
                        .map_err(io::Error::other)?;
                    while clients.try_join_next().is_some() {}
                    match accept().await {
                        Ok(stream) => {
                            let connection = handle(stream, stop.child_token());
                            clients.spawn(async move {
                                let _permit = permit;
                                connection.await;
                            });
                        }
                        Err(error) if transient(&error) => {
                            tracing::warn!(%error, "Retrying MCP accept");
                            if !matches!(
                                error.kind(),
                                io::ErrorKind::Interrupted
                                    | io::ErrorKind::ConnectionAborted
                                    | io::ErrorKind::ConnectionReset
                            ) {
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            }
                        }
                        Err(error) => return Err(error),
                    }
                }
            })
            .await
            .unwrap_or(Ok(()));
        stop.cancel();
        clients.shutdown().await;
        result
    });
    (McpServerHandle { cancel, task }, status)
}

fn transient(error: &io::Error) -> bool {
    use io::ErrorKind::{ConnectionAborted, ConnectionReset, Interrupted, WouldBlock};
    if matches!(
        error.kind(),
        ConnectionAborted | ConnectionReset | Interrupted | WouldBlock
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        use rustix::io::Errno;
        matches!(
            Errno::from_io_error(error),
            Some(Errno::MFILE | Errno::NFILE)
        )
    }
    #[cfg(windows)]
    {
        // ERROR_TOO_MANY_OPEN_FILES, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED, WSAEMFILE
        matches!(error.raw_os_error(), Some(4 | 232 | 233 | 10024))
    }
}

async fn ipc(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    server: Server,
    cancel: CancellationToken,
) {
    use rmcp::ServiceExt;
    if let Ok(service) = server.serve_with_ct(stream, cancel).await {
        let _ = service.waiting().await;
    }
}

#[cfg(test)]
mod tests;
