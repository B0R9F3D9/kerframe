use super::*;
use crate::{HostProjectSnapshot, McpError};
use crate::{PeaksRequest, SilenceRequest};
use http_body_util::Empty;
use hyper::{Response, service::service_fn};
use hyper_util::rt::TokioIo;
use kerframe_core::export::{EncoderInfo, ExportConfig, ExportStatus};
use kerframe_core::frames::AudioPeaks;
use kerframe_core::model::render::{FrameImages, FrameOutput, FrameRenderRequest, TileGrid};
use kerframe_core::{
    ApplyOutcome, Asset, AssetKind, AssetMetadata, Clip, EditCommand, EditSource, Project,
    ProjectEngine, TextClipData, TimeUs, Track, TrackId, TrackKind, Transaction,
};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::time::Duration;
#[cfg(windows)]
use tokio::net::windows::named_pipe::ClientOptions;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;

struct Host(tokio::sync::Mutex<ProjectEngine>);

#[async_trait::async_trait]
impl McpHost for Host {
    async fn project_snapshot(&self) -> Result<HostProjectSnapshot, McpError> {
        Ok(HostProjectSnapshot {
            snapshot: self.0.lock().await.snapshot(),
            project_dir: None,
        })
    }

    async fn apply_transaction(
        &self,
        tx: Transaction,
        expected_revision: Option<u64>,
    ) -> Result<ApplyOutcome, McpError> {
        let mut engine = self.0.lock().await;
        if let Some(expected) = expected_revision
            && engine.revision() != expected
        {
            return Err(McpError::RevisionMismatch {
                expected,
                actual: engine.revision(),
            });
        }

        engine
            .apply(tx)
            .map_err(|error| McpError::Validation(error.to_string()))
    }

    async fn undo(&self) -> Result<ApplyOutcome, McpError> {
        self.0
            .lock()
            .await
            .undo()
            .map_err(|error| McpError::NotFound(error.to_string()))
    }

    async fn import_asset(&self, path: PathBuf) -> Result<ApplyOutcome, McpError> {
        let asset = Asset::new(
            "source".into(),
            AssetKind::Video,
            path.to_string_lossy(),
            "",
            AssetMetadata {
                width: 128,
                height: 128,
                duration_us: 500_000,
                is_vfr: true,
                ..Default::default()
            },
        );

        self.apply_transaction(
            Transaction::new(
                "import_asset",
                EditSource::Agent,
                vec![EditCommand::AddAsset { asset }],
            ),
            None,
        )
        .await
    }

    async fn import_subtitles(
        &self,
        _: PathBuf,
        target: Option<TrackId>,
    ) -> Result<ApplyOutcome, McpError> {
        let track_id = target.unwrap_or_else(|| "titles".into());
        let track = Track::new(track_id.clone(), TrackKind::OverlayText, "Subtitles");
        let clip = Clip::new_text("title".into(), TextClipData::plain("Title"), 0, 1000);

        self.apply_transaction(
            Transaction::new(
                "import_subtitles",
                EditSource::Agent,
                vec![
                    EditCommand::AddTrack { track },
                    EditCommand::ImportSubtitles {
                        track_id,
                        clips: vec![clip],
                    },
                ],
            ),
            None,
        )
        .await
    }

    async fn render_frames(&self, request: FrameRenderRequest) -> Result<FrameImages, McpError> {
        assert!(request.validate().is_ok());
        let (count, grid) = match request.output {
            FrameOutput::Frames { .. } => (request.times_us.len(), None),
            FrameOutput::ContactSheet {
                columns,
                tile_width,
            } => (
                1,
                Some(TileGrid {
                    columns,
                    tile_width,
                    tile_height: 180,
                }),
            ),
        };

        Ok(FrameImages {
            width: 1280,
            height: 720,
            times_us: request.times_us,
            grid,
            jpeg: vec![vec![0xff, 0xd8, 0xff, 0xd9]; count],
        })
    }

    async fn audio_peaks(&self, request: PeaksRequest) -> Result<AudioPeaks, McpError> {
        Ok(AudioPeaks {
            asset_id: request.asset_id,
            step_ms: request.step_ms.unwrap_or(10),
            duration_us: 0,
            peaks: vec![],
        })
    }

    async fn detect_silences(&self, _: SilenceRequest) -> Result<Vec<(TimeUs, TimeUs)>, McpError> {
        Ok(vec![(1000, 4000)])
    }

    async fn encoders(&self) -> Result<Vec<EncoderInfo>, McpError> {
        Ok(vec![])
    }

    async fn start_export(&self, config: ExportConfig) -> Result<String, McpError> {
        assert!(config.smart_cut);
        assert!(config.range.is_none());
        Ok("job".into())
    }

    async fn export_status(&self, _: Option<String>) -> Result<ExportStatus, McpError> {
        Err(McpError::NotFound("export".into()))
    }

    async fn cancel_export(&self, _: Option<String>) -> Result<ExportStatus, McpError> {
        Err(McpError::NotFound("export".into()))
    }
}

fn server() -> Server {
    let engine = ProjectEngine::new(Project::new(Default::default())).unwrap();

    Server {
        host: Arc::new(Host(tokio::sync::Mutex::new(engine))),
        log: mpsc::channel(1).0,
    }
}

async fn rpc(
    client: &mut BufReader<tokio::io::DuplexStream>,
    request: &Value,
) -> io::Result<Value> {
    client.write_all(format!("{request}\n").as_bytes()).await?;
    let mut line = String::new();
    client.read_line(&mut line).await?;

    Ok(serde_json::from_str(&line)?)
}

fn call(name: &str, arguments: Value) -> Value {
    let mut request = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":name}});
    request["params"]["arguments"] = arguments;
    request
}

#[tokio::test]
async fn ipc_tools_publish_typed_schemas_and_share_one_history() -> io::Result<()> {
    let (stream, peer) = tokio::io::duplex(8192);
    let task = tokio::spawn(ipc(peer, server(), CancellationToken::new()));
    let mut client = BufReader::new(stream);
    rpc(&mut client, &serde_json::from_str(INIT)?).await?;
    client
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await?;

    let list = rpc(
        &mut client,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    )
    .await?;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 15);
    let schema = |name| &tools.iter().find(|t| t["name"] == name).unwrap()["inputSchema"];
    assert_eq!(
        schema("render_frames_batch")["properties"]["times_us"]["maxItems"],
        32
    );
    assert_eq!(
        schema("render_contact_sheet")["properties"]["times_us"]["maxItems"],
        64
    );
    let defs = &schema("apply_edits")["$defs"];
    assert!(defs["EditCommand"]["oneOf"].is_array());
    assert!(defs["PropertyChange"].is_object());
    assert!(defs["AnimatedProperty"].is_object());
    assert!(schema("start_export")["$defs"]["ExportConfig"]["properties"]["smart_cut"].is_object());

    let track = json!({"command":"add_track","track":{"id":"a","kind":"audio"}});
    let edit = call(
        "apply_edits",
        json!({"label":"sound","commands":[track],"expected_revision":0}),
    );
    let applied = rpc(&mut client, &edit).await?;
    let stale = rpc(&mut client, &edit).await?;
    let state = rpc(&mut client, &call("get_project_state", json!({}))).await?;

    assert_eq!(applied["result"]["structuredContent"]["source"], "agent");
    assert_eq!(stale["error"]["data"]["code"], "revision_mismatch");
    assert_eq!(
        state["result"]["structuredContent"]["timeline"]["tracks"][0]["id"],
        "a"
    );

    let undo = call("undo", json!({}));
    let undone = rpc(&mut client, &undo).await?;
    let empty = rpc(&mut client, &undo).await?;

    assert_eq!(undone["result"]["structuredContent"]["label"], "sound");
    assert_eq!(empty["error"]["data"]["code"], "not_found");

    let silences = rpc(
        &mut client,
        &call("detect_silences", json!({"asset_id":"a"})),
    )
    .await?;
    assert_eq!(
        silences["result"]["structuredContent"]["intervals"][0]["end_us"],
        4000
    );
    let started = rpc(
        &mut client,
        &call("start_export", json!({"config":{"output_path":"test.mp4"}})),
    )
    .await?;
    assert_eq!(started["result"]["structuredContent"]["job_id"], "job");

    drop(client);
    task.await.map_err(io::Error::other)
}

#[tokio::test]
async fn ipc_imports_expose_asset_status_cues_peaks_and_encoders() -> io::Result<()> {
    let (stream, peer) = tokio::io::duplex(8192);
    let task = tokio::spawn(ipc(peer, server(), CancellationToken::new()));
    let mut client = BufReader::new(stream);
    rpc(&mut client, &serde_json::from_str(INIT)?).await?;
    client
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await?;

    let imported = rpc(
        &mut client,
        &call("import_asset", json!({"path":"source.mp4"})),
    )
    .await?;
    let state = rpc(&mut client, &call("get_project_state", json!({}))).await?;
    let captions = rpc(
        &mut client,
        &call("import_subtitles", json!({"path":"test.srt"})),
    )
    .await?;
    let slice = rpc(
        &mut client,
        &call("get_timeline_slice", json!({"start_us":0,"end_us":1000})),
    )
    .await?;
    let peaks = rpc(
        &mut client,
        &call("get_audio_peaks", json!({"asset_id":"source","step_ms":40})),
    )
    .await?;
    let encoders = rpc(&mut client, &call("get_encoders", json!({}))).await?;

    assert!(
        imported["result"]["structuredContent"]["warning"]
            .as_str()
            .is_some_and(|s| s.contains("VFR"))
    );
    assert_eq!(
        state["result"]["structuredContent"]["assets"][0]["status"],
        "online"
    );
    assert_eq!(captions["result"]["structuredContent"]["revision"], 2);
    assert_eq!(
        slice["result"]["structuredContent"]["tracks"][0]["clips"][0]["content"]["text"],
        "Title"
    );
    assert_eq!(peaks["result"]["structuredContent"]["step_ms"], 40);
    assert_eq!(
        encoders["result"]["structuredContent"]["encoders"],
        json!([])
    );

    drop(client);
    task.await.map_err(io::Error::other)
}

#[tokio::test]
async fn ipc_render_limits_and_image_blocks() -> io::Result<()> {
    let (stream, peer) = tokio::io::duplex(8192);
    let task = tokio::spawn(ipc(peer, server(), CancellationToken::new()));
    let mut client = BufReader::new(stream);
    rpc(&mut client, &serde_json::from_str(INIT)?).await?;
    client
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await?;

    for (name, args) in [
        ("render_frame", json!({"time_us": -1})),
        ("render_frames_batch", json!({"times_us": []})),
        ("render_frames_batch", json!({"times_us": vec![0;33]})),
        ("render_contact_sheet", json!({"times_us": vec![0;65]})),
        ("render_contact_sheet", json!({"times_us":[0],"columns":5})),
    ] {
        let response = rpc(&mut client, &call(name, args)).await?;

        assert_eq!(response["error"]["data"]["code"], "validation");
    }

    for (name, args, count) in [
        ("render_frame", json!({"time_us":21}), 1),
        (
            "render_frames_batch",
            json!({"times_us":vec![21;32],"quality":"HighQuality"}),
            32,
        ),
        ("render_contact_sheet", json!({"times_us":vec![21;64]}), 1),
    ] {
        let response = rpc(&mut client, &call(name, args)).await?;
        let result = &response["result"];
        let content = result["content"].as_array().unwrap();

        assert_eq!(result["structuredContent"]["times_us"][0], 21);
        assert!(result["structuredContent"].get("jpeg").is_none());
        assert_eq!(content.len(), count + 1);
        for block in &content[1..] {
            assert_eq!(block["type"], "image");
            assert_eq!(block["mimeType"], "image/jpeg");
            assert_eq!(block["data"], "/9j/2Q==");
        }
        if name == "render_contact_sheet" {
            assert_eq!(result["structuredContent"]["columns"], 4);
            assert_eq!(result["structuredContent"]["tile_width"], 320);
        }
    }

    drop(client);
    task.await.map_err(io::Error::other)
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
    let response: Value = serde_json::from_str(&line)?;

    assert_eq!(response["result"]["serverInfo"]["name"], "kerframe");
    assert!(response["result"]["capabilities"]["tools"].is_object());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn private_socket_reclaims_stale_path_and_cleans_up() -> io::Result<()> {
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

    for kind in [ConnectionAborted, ConnectionReset, Interrupted, WouldBlock] {
        accepts
            .recv()
            .await
            .ok_or_else(closed)?
            .send(Err(kind.into()))
            .map_err(|_| closed())?;
    }

    #[cfg(unix)]
    for errno in [Errno::MFILE, Errno::NFILE] {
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
async fn http_releases_idle_connections_after_header_timeout() -> io::Result<()> {
    let (mut idle, peer) = tokio::io::duplex(1024);
    let handler = service_fn(|_| async {
        Ok::<_, io::Error>(Response::new(Empty::<hyper::body::Bytes>::new()))
    });
    let connection = http::connection_builder().serve_connection(TokioIo::new(peer), handler);

    let result = tokio::time::timeout(Duration::from_secs(6), connection).await?;

    assert!(result.is_err_and(|error| error.is_timeout()));
    assert_eq!(idle.read(&mut [0]).await?, 0);
    Ok(())
}

#[tokio::test]
async fn http_rejects_large_bodies() -> io::Result<()> {
    let (bridge, status) = http::bind(0, server()).await?;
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
