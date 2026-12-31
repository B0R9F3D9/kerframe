use kerframe_core::export::{EncoderInfo, ExportConfig, ExportStatus};
use kerframe_core::frames::AudioPeaks;
use kerframe_core::model::render::{FrameImages, FrameRenderRequest};
use kerframe_core::settings::McpSettings;
use kerframe_core::{ApplyOutcome, AssetId, CoreError, TimeUs, TrackId, Transaction};
use kerframe_mcp::{HostProjectSnapshot, McpCommandLogEntry, McpError, McpHost, McpServerHandle};
use kerframe_mcp::{PeaksRequest, SilenceRequest};
use kerframe_media::{AudioConformCache, resolve_cache_root};
use kerframe_session::control::audio::{AnalysisError, AudioAnalysis};
use kerframe_session::control::{
    Bridge, BridgeConfig, McpBridgeStatus as Status, UiControlError, UiEvent,
    UiMcpRequest as Request,
};
use kerframe_session::export::{ExportBridge, ExportRequestError};
use kerframe_session::importing::{ImportError, ImportType, prepare_file};
use std::path::PathBuf;
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncWriteExt, copy};
use tokio::{
    runtime::{Builder, Runtime},
    sync::{mpsc, oneshot, watch},
};
use tokio_util::sync::CancellationToken;

struct GuiMcpHost {
    control: mpsc::Sender<Request>,
    exports: ExportBridge,
}

fn export_error(error: ExportRequestError) -> McpError {
    match error {
        ExportRequestError::UnknownJob(_) | ExportRequestError::NoJob => {
            McpError::NotFound(error.to_string())
        }
        ExportRequestError::Rejected(message) => McpError::Export(message),
        ExportRequestError::Unavailable => McpError::Internal(error.to_string()),
    }
}

fn control_error(error: UiControlError) -> McpError {
    match error {
        UiControlError::RevisionMismatch { expected, actual } => {
            McpError::RevisionMismatch { expected, actual }
        }
        UiControlError::BusyInteractiveEdit { revision } => {
            McpError::BusyInteractiveEdit { revision }
        }

        UiControlError::Core(
            e @ (CoreError::NothingToUndo
            | CoreError::UnknownAsset(_)
            | CoreError::UnknownTrack(_)
            | CoreError::UnknownClip(_)
            | CoreError::UnknownEffect(_)
            | CoreError::UnknownMarker(_)),
        ) => McpError::NotFound(e.to_string()),

        UiControlError::Core(e) => McpError::Validation(e.to_string()),
    }
}

impl GuiMcpHost {
    async fn request<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<T>) -> Request,
    ) -> Result<T, McpError> {
        let closed = || McpError::Internal("editor closing".into());
        let (tx, rx) = oneshot::channel();
        self.control.send(make(tx)).await.map_err(|_| closed())?;
        rx.await.map_err(|_| closed())
    }

    async fn import(
        &self,
        path: PathBuf,
        kind: ImportType,
        track_id: Option<TrackId>,
    ) -> Result<ApplyOutcome, McpError> {
        let (base, dir) = self
            .request(|reply| Request::BeginImport { reply })
            .await?
            .map_err(control_error)?;
        let prepared =
            tokio::task::spawn_blocking(move || prepare_file(&path, dir.as_deref(), Some(kind)))
                .await
                .map_err(|error| McpError::Internal(error.to_string()))?
                .map_err(|error| match error {
                    ImportError::Validation(message) => McpError::Validation(message),
                    ImportError::Media(_) | ImportError::Io(_) => {
                        McpError::Media(error.to_string())
                    }
                })?;

        self.request(|reply| Request::Import {
            base,
            prepared: Box::new(prepared),
            track_id,
            reply,
        })
        .await?
        .map_err(control_error)
    }

    async fn analyze<T: Send + 'static>(
        &self,
        id: AssetId,
        analyze: impl FnOnce(AudioAnalysis<'_>) -> Result<T, AnalysisError> + Send + 'static,
    ) -> Result<T, McpError> {
        let project = self.project_snapshot().await?;
        let asset = project
            .snapshot
            .assets
            .get(&id)
            .map(Arc::clone)
            .ok_or_else(|| McpError::NotFound(format!("Unknown asset {id}")))?;

        let cache_dir = self
            .exports
            .current_snapshot()
            .map_err(export_error)?
            .hardware
            .l3_cache_dir
            .clone();
        tokio::task::spawn_blocking(move || {
            let cache = AudioConformCache::new(resolve_cache_root(cache_dir.as_deref()));
            analyze(AudioAnalysis {
                asset: &asset,
                project_dir: project.project_dir.as_deref(),
                cache,
            })
            .map_err(|error| match error {
                AnalysisError::Invalid(message) => McpError::Validation(message.into()),
                AnalysisError::Media(error) => McpError::Media(error.to_string()),
            })
        })
        .await
        .map_err(|error| McpError::Internal(error.to_string()))?
    }
}

#[async_trait::async_trait]
impl McpHost for GuiMcpHost {
    async fn project_snapshot(&self) -> Result<HostProjectSnapshot, McpError> {
        let (snapshot, project_dir) = self.request(|reply| Request::GetSnapshot { reply }).await?;
        Ok(HostProjectSnapshot {
            snapshot,
            project_dir,
        })
    }

    async fn apply_transaction(
        &self,
        tx: Transaction,
        expected_revision: Option<u64>,
    ) -> Result<ApplyOutcome, McpError> {
        self.request(|reply| Request::ApplyTransaction {
            tx,
            expected_revision,
            reply,
        })
        .await?
        .map_err(control_error)
    }

    async fn undo(&self) -> Result<ApplyOutcome, McpError> {
        self.request(|reply| Request::Undo { reply })
            .await?
            .map_err(control_error)
    }

    async fn import_asset(&self, path: PathBuf) -> Result<ApplyOutcome, McpError> {
        self.import(path, ImportType::Asset, None).await
    }

    async fn import_subtitles(
        &self,
        path: PathBuf,
        track_id: Option<TrackId>,
    ) -> Result<ApplyOutcome, McpError> {
        self.import(path, ImportType::Subtitles, track_id).await
    }

    async fn render_frames(&self, request: FrameRenderRequest) -> Result<FrameImages, McpError> {
        let source = self
            .request(|reply| Request::GetRenderSource { reply })
            .await?
            .ok_or_else(|| McpError::Render("Editor GPU unavailable".into()))?;

        tokio::task::spawn_blocking(move || source.render(request))
            .await
            .map_err(|error| McpError::Internal(error.to_string()))?
            .map_err(|error| McpError::Render(error.to_string()))
    }

    async fn audio_peaks(&self, request: PeaksRequest) -> Result<AudioPeaks, McpError> {
        self.analyze(request.asset_id, move |audio| {
            audio.peaks(
                request.start_us,
                request.end_us,
                request.step_ms,
                request.max_points,
            )
        })
        .await
    }

    async fn detect_silences(
        &self,
        request: SilenceRequest,
    ) -> Result<Vec<(TimeUs, TimeUs)>, McpError> {
        self.analyze(request.asset_id, move |audio| {
            audio.detect_silences_with_mode(
                request.mode,
                request.stream_index,
                request.threshold_db,
                request.min_duration_ms,
                request.padding_ms,
            )
        })
        .await
    }

    async fn encoders(&self) -> Result<Vec<EncoderInfo>, McpError> {
        let encoders = tokio::time::timeout(Duration::from_secs(30), self.exports.encoders())
            .await
            .map_err(|_| McpError::Media("Editor codec probes are still pending".into()))?
            .map_err(export_error)?;

        Ok(encoders.to_vec())
    }

    async fn start_export(&self, config: ExportConfig) -> Result<String, McpError> {
        self.exports
            .start_export(config)
            .await
            .map_err(export_error)
    }

    async fn export_status(&self, job_id: Option<String>) -> Result<ExportStatus, McpError> {
        self.exports.status(job_id).await.map_err(export_error)
    }

    async fn cancel_export(&self, job_id: Option<String>) -> Result<ExportStatus, McpError> {
        self.exports
            .cancel_export(job_id)
            .await
            .map_err(export_error)
    }
}

pub(super) struct Supervisor {
    runtime: Runtime,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Supervisor {
    pub(super) fn shutdown(self) {
        self.stop.cancel();
        self.runtime.block_on(async {
            match tokio::time::timeout(Duration::from_millis(500), self.task).await {
                Ok(Ok(())) => {}
                result => tracing::warn!(?result, "MCP supervisor shutdown failed"),
            }
        });

        self.runtime.shutdown_background();
    }
}

pub(super) fn spawn_mcp_supervisor(exports: ExportBridge) -> (Option<Supervisor>, Bridge) {
    let (settings, rx) = watch::channel(None);
    let (events, receiver) = mpsc::channel(64);
    let (control, requests) = mpsc::channel(32);
    let bridge = Bridge::new(settings, requests, receiver);
    let runtime = match Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("kerframe-mcp")
        .build()
    {
        Ok(runtime) => runtime,

        Err(error) => {
            let _ = events.try_send(UiEvent::Status {
                generation: 0,
                status: failure(&error),
            });
            return (None, bridge);
        }
    };

    let stop = CancellationToken::new();
    let task = runtime.spawn(supervise(
        rx,
        GuiMcpHost { control, exports },
        events,
        stop.clone(),
    ));
    (
        Some(Supervisor {
            runtime,
            stop,
            task,
        }),
        bridge,
    )
}

fn failure(error: &std::io::Error) -> Status {
    tracing::warn!(%error, "MCP bridge unavailable");
    Status::Error(error.to_string())
}

async fn stop_server(active: Option<McpServerHandle>) {
    if let Some(server) = active
        && let Err(error) = server.shutdown().await
    {
        tracing::warn!(%error, "MCP shutdown failed");
    }
}

async fn reconfigure(
    active: &mut Option<McpServerHandle>,
    config: &McpSettings,
    host: &Arc<dyn McpHost>,
    log: &mpsc::Sender<McpCommandLogEntry>,
) -> Status {
    stop_server(active.take()).await;

    if !config.enabled {
        return Status::Disabled;
    }

    match kerframe_mcp::start_server(config, Arc::clone(host), log.clone()).await {
        Ok((server, bound)) => {
            let endpoint = bound.endpoint;
            let status = match bound.bearer_token {
                Some(token) => Status::Loopback { endpoint, token },
                None => Status::Socket(endpoint),
            };
            *active = Some(server);
            status
        }

        Err(error) => failure(&error),
    }
}

async fn supervise(
    mut settings: watch::Receiver<Option<BridgeConfig>>,
    host: GuiMcpHost,
    events: mpsc::Sender<UiEvent>,
    stop: CancellationToken,
) {
    let host: Arc<dyn McpHost> = Arc::new(host);
    let (log, mut logs) = mpsc::channel(50);
    let mut active: Option<McpServerHandle> = None;
    let mut generation = 0;

    loop {
        let listener = async {
            match &mut active {
                Some(server) => server.wait().await,
                None => std::future::pending().await,
            }
        };

        let status = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            changed = settings.changed() => {
                if changed.is_err() {
                    break;
                }

                let Some(config) = settings.borrow_and_update().clone() else {
                    continue;
                };

                generation = config.generation;
                reconfigure(&mut active, &config.settings, &host, &log).await
            }
            result = listener => {
                active = None;
                failure(&result.err().unwrap_or_else(|| std::io::Error::other("MCP listener stopped")))
            }
            Some(entry) = logs.recv() => {
                let line = command_line(&entry);
                let _ = events.try_send(UiEvent::Log(line));
                continue;
            }
        };

        tokio::select! {
            () = stop.cancelled() => break,
            result = events.send(UiEvent::Status { generation, status }) => {
                if result.is_err() {
                    break;
                }
            }
        }
    }

    stop_server(active).await;
}

fn command_line(entry: &McpCommandLogEntry) -> String {
    let clock = i64::try_from(entry.timestamp_unix_s)
        .ok()
        .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
        .and_then(|date| {
            date.format(time::macros::format_description!(
                "[hour]:[minute]:[second]"
            ))
            .ok()
        })
        .unwrap_or_else(|| "--:--:--".to_owned());

    format!(
        "{clock} | {} | {} | {} ms",
        entry.tool, entry.status, entry.duration_ms
    )
}

#[cfg(any(windows, test))]
async fn open_pipe<T>(mut open: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    const ERROR_PIPE_BUSY: i32 = 231;

    for _ in 0..20 {
        match open() {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                tokio::time::sleep(Duration::from_millis(25)).await
            }
            result => return result,
        }
    }

    open()
}

async fn relay(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    mut stdin: impl tokio::io::AsyncRead + Unpin,
    mut stdout: impl tokio::io::AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let finished = CancellationToken::new();
    let upload = async {
        if let Some(result) = finished
            .run_until_cancelled(copy(&mut stdin, &mut writer))
            .await
        {
            result?;
            writer.shutdown().await?;
        }

        Ok::<_, std::io::Error>(())
    };

    let download = async {
        copy(&mut reader, &mut stdout).await?;
        finished.cancel();
        stdout.flush().await
    };

    tokio::try_join!(upload, download)?;
    Ok(())
}

pub(super) fn connect(endpoint: &str) -> anyhow::Result<()> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let result = runtime.block_on(async {
        #[cfg(unix)]
        let stream = tokio::net::UnixStream::connect(endpoint).await?;
        #[cfg(windows)]
        let stream =
            open_pipe(|| tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint))
                .await?;
        relay(stream, tokio::io::stdin(), tokio::io::stdout()).await?;

        Ok(())
    });

    runtime.shutdown_background();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_core::export::EncoderKind;
    use kerframe_core::settings::McpTransport;
    use kerframe_core::{Project, ProjectEngine};
    use kerframe_session::ExportProjectSnapshot;

    #[tokio::test]
    async fn encoder_requests_wait_for_the_editor_probe_snapshot() -> anyhow::Result<()> {
        let service = kerframe_session::ExportService::new();
        let (control, _rx) = mpsc::channel(1);
        let host = GuiMcpHost {
            control,
            exports: service.bridge(),
        };
        let mut snapshot = ExportProjectSnapshot {
            project: ProjectEngine::new(Project::new(Default::default()))?.snapshot(),
            project_dir: None,
            hardware: Default::default(),
            encoders: Arc::from([]),
        };
        host.exports.publish(snapshot.clone());
        let mut pending = std::pin::pin!(host.encoders());

        tokio::select! {
            biased;
            result = &mut pending => anyhow::bail!("premature probe result {result:?}"),
            () = std::future::ready(()) => {}
        }
        snapshot.encoders = Arc::from([EncoderInfo {
            id: "editor".into(),
            codec: "test".into(),
            kind: EncoderKind::Software,
            available: true,
            reason: None,
            measured_ms: None,
            capabilities: Default::default(),
        }]);
        host.exports.publish(snapshot.clone());

        assert_eq!(pending.await?, &*snapshot.encoders);
        assert_eq!(host.encoders().await?, &*snapshot.encoders);
        Ok(())
    }

    async fn configure(
        settings: &watch::Sender<Option<BridgeConfig>>,
        ui: &mut mpsc::Receiver<UiEvent>,
        generation: u64,
        config: McpSettings,
    ) -> anyhow::Result<Status> {
        settings.send(Some(BridgeConfig {
            generation,
            settings: config,
        }))?;

        let Some(UiEvent::Status {
            generation: actual,
            status,
        }) = ui.recv().await
        else {
            anyhow::bail!("missing bridge status")
        };

        assert_eq!(actual, generation);
        Ok(status)
    }

    #[tokio::test]
    async fn reconfigure_releases_listeners_and_rotates_credentials() -> anyhow::Result<()> {
        let (settings, rx) = watch::channel(None);
        let (events, mut ui) = mpsc::channel(10);
        let (control, _rx) = mpsc::channel(1);
        let stop = CancellationToken::new();
        let service = kerframe_session::ExportService::new();
        let host = GuiMcpHost {
            control,
            exports: service.bridge(),
        };
        let task = tokio::spawn(supervise(rx, host, events, stop.clone()));

        let tcp = McpSettings {
            enabled: true,
            transport: McpTransport::LoopbackTcp,
            loopback_port: 0,
        };

        let Status::Loopback { endpoint, token } =
            configure(&settings, &mut ui, 1, tcp.clone()).await?
        else {
            anyhow::bail!("missing HTTP endpoint")
        };

        let disabled = McpSettings {
            enabled: false,
            ..tcp.clone()
        };

        let status = configure(&settings, &mut ui, 2, disabled).await?;

        assert!(matches!(status, Status::Disabled));
        let _released = tokio::net::TcpListener::bind(endpoint).await?;

        let Status::Socket(path) = configure(&settings, &mut ui, 3, McpSettings::default()).await?
        else {
            anyhow::bail!("missing IPC endpoint")
        };

        assert!(!path.is_empty());

        let Status::Loopback { token: next, .. } = configure(&settings, &mut ui, 4, tcp).await?
        else {
            anyhow::bail!("missing second HTTP endpoint")
        };

        assert!(token.as_str() != next.as_str());
        #[cfg(unix)]
        assert!(!std::path::Path::new(&path).exists());

        stop.cancel();
        task.await?;
        Ok(())
    }

    #[tokio::test]
    async fn closed_editor_replies_with_internal_error() {
        let (events, rx) = mpsc::channel(1);
        drop(rx);

        assert!(matches!(
            GuiMcpHost {
                control: events,
                exports: kerframe_session::ExportService::new().bridge()
            }
            .undo()
            .await,
            Err(McpError::Internal(_))
        ));
    }

    #[tokio::test]
    async fn busy_import_precedes_file_access_and_unknown_exports_are_not_found()
    -> anyhow::Result<()> {
        let (control, mut requests) = mpsc::channel(2);
        let service = kerframe_session::ExportService::new();
        let host = GuiMcpHost {
            control,
            exports: service.bridge(),
        };
        let editor = async {
            for _ in 0..2 {
                let Some(Request::BeginImport { reply }) = requests.recv().await else {
                    anyhow::bail!("missing import preflight");
                };
                let _ = reply.send(Err(UiControlError::BusyInteractiveEdit { revision: 12 }));
            }

            Ok::<_, anyhow::Error>(())
        };

        let (served, media, subtitles) = tokio::join!(
            editor,
            host.import_asset("missing.mp4".into()),
            host.import_subtitles("missing.srt".into(), None)
        );
        served?;

        for result in [media, subtitles] {
            assert!(matches!(
                result,
                Err(McpError::BusyInteractiveEdit { revision: 12 })
            ));
        }

        assert!(matches!(
            host.cancel_export(Some("unknown".into())).await,
            Err(McpError::NotFound(_))
        ));
        assert!(matches!(
            host.export_status(Some("unknown".into())).await,
            Err(McpError::NotFound(_))
        ));
        Ok(())
    }

    #[test]
    fn unknown_entities_are_not_found() {
        for error in [
            CoreError::UnknownAsset("asset".into()),
            CoreError::UnknownClip("clip".into()),
            CoreError::UnknownTrack("track".into()),
            CoreError::UnknownEffect("effect".into()),
            CoreError::UnknownMarker("marker".into()),
        ] {
            assert!(matches!(control_error(error.into()), McpError::NotFound(_)));
        }
    }

    #[test]
    fn recent_command_shows_clock_time() {
        let entry = McpCommandLogEntry {
            timestamp_unix_s: 86400 + 3661,
            tool: "test".into(),
            status: "ok",
            duration_ms: 52,
        };

        assert_eq!(command_line(&entry), "01:01:01 | test | ok | 52 ms");
    }

    #[tokio::test(start_paused = true)]
    async fn busy_pipe_retries_only_on_contention() -> std::io::Result<()> {
        let mut calls = 0;
        open_pipe(|| {
            calls += 1;

            if calls < 3 {
                Err(std::io::Error::from_raw_os_error(231))
            } else {
                Ok(())
            }
        })
        .await?;

        assert_eq!(calls, 3);
        let result = open_pipe::<()>(|| {
            calls += 1;
            Err(std::io::ErrorKind::PermissionDenied.into())
        })
        .await;

        assert!(result.is_err());
        assert_eq!(calls, 4);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn server_eof_does_not_wait_for_stdin() -> anyhow::Result<()> {
        let (client, server) = tokio::io::duplex(128);
        let (stdin, _open) = tokio::io::duplex(128);
        drop(server);
        tokio::time::timeout(
            Duration::from_secs(1),
            relay(client, stdin, tokio::io::sink()),
        )
        .await??;

        Ok(())
    }
}
