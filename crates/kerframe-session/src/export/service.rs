//! Background export orchestration: command channel, isolated GPU context and throttled status.

use super::native::attach_smart_cut;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kerframe_core::export::{ExportCommand, ExportConfig, ExportStage, ExportStatus};
use kerframe_core::settings::HardwareSettings;
use kerframe_core::{ArcSwapOption, ProjectSnapshot};
use kerframe_media::MediaEngine;
use kerframe_render::GpuContext;
use tokio::sync::{mpsc, watch};

use super::audio::start_export_audio;
use super::bridge::{ExportBridge, ExportProjectSnapshot, ExportRequest, ExportRequestError};
use super::native::{
    ExportOptions, export_audio_only, export_video_prefetched_device, resolve_export_config,
};

const STATUS_THROTTLE: Duration = Duration::from_millis(250);

/// Owns the export command worker and hands the UI a channel-only bridge.
pub struct ExportService {
    bridge: ExportBridge,
    wake_tx: mpsc::Sender<ExportRequest>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ExportService {
    pub fn new() -> Self {
        let (command_tx, command_rx) = mpsc::channel(16);
        let (status_tx, status_rx) = mpsc::unbounded_channel();
        let snapshot = Arc::new(ArcSwapOption::<ExportProjectSnapshot>::empty());
        let bridge = ExportBridge::new(command_tx.clone(), status_rx, Arc::clone(&snapshot));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let worker = std::thread::Builder::new()
            .name("kerframe-export-service".to_owned())
            .spawn(move || {
                service_loop(command_rx, status_tx, snapshot, worker_shutdown);
            })
            .ok();
        Self {
            bridge,
            wake_tx: command_tx,
            shutdown,
            worker,
        }
    }

    #[must_use]
    pub fn bridge(&self) -> ExportBridge {
        self.bridge.clone()
    }
}

impl Default for ExportService {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ExportService {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = self.wake_tx.try_send(ExportCommand::CancelExport.into());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.bridge.clear_snapshot();
    }
}

struct ActiveJob {
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

fn failed_status(
    job_id: impl Into<String>,
    output_path: Option<&str>,
    error: impl Into<String>,
) -> ExportStatus {
    ExportStatus {
        job_id: job_id.into(),
        stage: ExportStage::Failed,
        error: Some(error.into()),
        output_path: output_path.map(str::to_owned),
        ..ExportStatus::default()
    }
}

struct JobUpdates {
    ui: mpsc::UnboundedSender<ExportStatus>,
    latest: watch::Sender<ExportStatus>,
    smart_cut: bool,
}

impl JobUpdates {
    fn publish(&self, mut status: ExportStatus) {
        if self.smart_cut && status.smart_cut.is_none() {
            attach_smart_cut(&mut status, true, 0);
        }

        self.latest.send_replace(status.clone());
        let _ = self.ui.send(status);
    }
}

#[derive(Default)]
struct Jobs {
    active: Option<ActiveJob>,
    last: Option<String>,
    statuses: BTreeMap<String, watch::Receiver<ExportStatus>>,
    sequence: u64,
}

impl Jobs {
    fn status(&self, id: Option<&str>) -> Result<ExportStatus, ExportRequestError> {
        let id = id
            .or(self.last.as_deref())
            .ok_or(ExportRequestError::NoJob)?;
        let rx = self
            .statuses
            .get(id)
            .ok_or_else(|| ExportRequestError::UnknownJob(id.into()))?;

        Ok(rx.borrow().clone())
    }

    fn cancel(&mut self, id: Option<&str>) -> Result<ExportStatus, ExportRequestError> {
        let status = self.status(id)?;
        if Some(&status.job_id) != self.last.as_ref() {
            return Ok(status);
        }

        if let Some(job) = self.active.take() {
            job.cancel.store(true, Ordering::Release);
            let _ = job.handle.join();
        }

        self.status(id)
    }

    fn start(
        &mut self,
        config: &ExportConfig,
        snapshot: Option<&ExportProjectSnapshot>,
        ui: &mpsc::UnboundedSender<ExportStatus>,
    ) -> Result<ExportStatus, String> {
        if let Some(job) = &self.active
            && !job.handle.is_finished()
            && !self.status(None).is_ok_and(|s| {
                matches!(
                    s.stage,
                    ExportStage::Completed | ExportStage::Failed | ExportStage::Cancelled
                )
            })
        {
            return Err("An export job is already running".into());
        }
        if let Some(job) = self.active.take() {
            let _ = job.handle.join();
        }

        let snapshot = snapshot.ok_or("No project snapshot available for export")?;
        let resolved =
            resolve_export_config(snapshot.project.project(), config, &snapshot.encoders)
                .map_err(|error| error.to_string())?;
        let job_id = format!("export-{}", self.sequence);
        let smart_cut = resolved.include_video && resolved.smart_cut;
        let mut initial = ExportStatus {
            job_id: job_id.clone(),
            stage: ExportStage::Preparing,
            output_path: Some(resolved.output_path.clone()),
            ..Default::default()
        };
        attach_smart_cut(&mut initial, smart_cut, 0);
        let (latest, rx) = watch::channel(initial.clone());
        let updates = JobUpdates {
            ui: ui.clone(),
            latest,
            smart_cut,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let thread_job_id = job_id.clone();
        let project = Arc::clone(&snapshot.project);
        let project_dir = snapshot.project_dir.clone();
        let hardware = snapshot.hardware.clone();

        let handle = std::thread::Builder::new()
            .name("kerframe-export".to_owned())
            .spawn(move || {
                run_export_job(
                    &thread_job_id,
                    project,
                    project_dir,
                    hardware,
                    resolved,
                    thread_cancel,
                    updates,
                );
            })
            .map_err(|error| format!("failed to spawn export worker: {error}"))?;

        self.active = Some(ActiveJob { cancel, handle });
        self.statuses.insert(job_id.clone(), rx);
        self.last = Some(job_id);
        Ok(initial)
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "service thread owns its receiver, status sender and snapshot handle"
)]
fn service_loop(
    mut commands: mpsc::Receiver<ExportRequest>,
    status_tx: mpsc::UnboundedSender<ExportStatus>,
    snapshot: Arc<ArcSwapOption<ExportProjectSnapshot>>,
    shutdown: Arc<AtomicBool>,
) {
    let mut jobs = Jobs::default();
    while !shutdown.load(Ordering::Acquire) {
        let Some(request) = commands.blocking_recv() else {
            break;
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        let (command, job_id, reply) = match request {
            ExportRequest::Status { job_id, reply } => {
                let _ = reply.send(jobs.status(job_id.as_deref()));
                continue;
            }
            ExportRequest::Command {
                command,
                job_id,
                reply,
            } => (command, job_id, reply),
        };
        if reply
            .as_ref()
            .is_some_and(tokio::sync::oneshot::Sender::is_closed)
        {
            continue;
        }

        let result = match *command {
            ExportCommand::CancelExport => jobs.cancel(job_id.as_deref()),
            ExportCommand::StartExport(config) => {
                jobs.sequence = jobs.sequence.wrapping_add(1).max(1);
                jobs.start(&config, snapshot.load_full().as_deref(), &status_tx)
                    .map_err(|message| {
                        if reply.is_none() {
                            let _ = status_tx.send(failed_status(
                                format!("export-{}", jobs.sequence),
                                Some(&config.output_path),
                                &message,
                            ));
                        }

                        ExportRequestError::Rejected(message)
                    })
            }
        };

        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
    }

    let _ = jobs.cancel(None);
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "export thread owns its snapshot/config and drops them before exit"
)]
fn run_export_job(
    job_id: &str,
    project: Arc<ProjectSnapshot>,
    project_dir: Option<PathBuf>,
    hardware: HardwareSettings,
    config: ExportConfig,
    cancel: Arc<AtomicBool>,
    status_tx: JobUpdates,
) {
    let output_path = PathBuf::from(&config.output_path);
    let existed_before = output_path.exists();
    let send_failed = |error: String| {
        status_tx.publish(failed_status(job_id, Some(&config.output_path), error));
    };
    let audio = match start_export_audio(
        project.project(),
        project_dir.clone(),
        &config,
        Some(Arc::clone(&cancel)),
    ) {
        Ok(audio) => audio,
        Err(error) => {
            send_failed(error.to_string());
            return;
        }
    };
    let options = ExportOptions {
        job_id: job_id.to_owned(),
        cancel: Some(Arc::clone(&cancel)),
        ..ExportOptions::default()
    };
    let result = if config.include_video {
        let context = match GpuContext::new_for_export(&hardware) {
            Ok(context) => context,
            Err(error) => {
                send_failed(error.to_string());
                return;
            }
        };
        let decode_hardware = hardware;
        let decode_dir = project_dir;
        let provider = move || {
            let mut engine = MediaEngine::new().with_hardware_settings(&decode_hardware);
            if let Some(dir) = decode_dir {
                engine = engine.with_project_dir(dir);
            }
            engine
        };
        let mut emit = throttled_emitter(job_id, &status_tx);
        let outcome = context.with_export_compositor(|device, queue, compositor| {
            export_video_prefetched_device(
                device,
                queue,
                compositor,
                project.project(),
                &config,
                provider,
                audio,
                &options,
                &mut emit,
            )
        });
        drop(context);
        outcome
    } else {
        let mut emit = throttled_emitter(job_id, &status_tx);
        export_audio_only(project.project(), &config, audio, &options, &mut emit)
    };
    if let Err(error) = result {
        if matches!(error, kerframe_render::RenderError::ExportCancelled) {
            tracing::info!(job_id, "export job cancelled");
        } else {
            tracing::warn!(job_id, %error, "export job failed");
        }

        if !existed_before && output_path.exists() {
            let _ = std::fs::remove_file(Path::new(&config.output_path));
        }
    }
}

fn throttled_emitter<'a>(
    job_id: &'a str,
    status_tx: &'a JobUpdates,
) -> impl FnMut(ExportStatus) + 'a {
    let mut last_emit = Instant::now()
        .checked_sub(STATUS_THROTTLE)
        .unwrap_or_else(Instant::now);
    let mut last_stage: Option<ExportStage> = None;
    move |mut status: ExportStatus| {
        status.job_id = job_id.to_owned();
        let terminal = matches!(
            status.stage,
            ExportStage::Completed | ExportStage::Failed | ExportStage::Cancelled
        );
        let stage_changed = last_stage != Some(status.stage);
        if terminal || stage_changed || last_emit.elapsed() >= STATUS_THROTTLE {
            last_stage = Some(status.stage);
            last_emit = Instant::now();
            status_tx.publish(status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_export_config;
    use std::time::Duration;

    use kerframe_core::export::{
        EncoderCapabilities, EncoderInfo, EncoderKind, EncoderSelection, ExportCommand,
        ExportConfig, ExportPixelFormat, ExportStage, ExportStatus, RateControl,
    };
    use kerframe_core::{CanvasSettings, Project, ProjectSnapshot, Rational};
    use kerframe_media::detect_software_encoders;

    use super::{ExportBridge, ExportProjectSnapshot, ExportRequestError, ExportService};

    fn available_h264_encoder() -> Option<EncoderInfo> {
        detect_software_encoders()
            .into_iter()
            .find(|info| info.available && info.codec == "h264")
    }

    fn test_bridge(service: &ExportService, dir: &std::path::Path) -> (ExportBridge, String) {
        let encoder = available_h264_encoder().expect("h264 software encoder");
        let project = Project::new(CanvasSettings {
            width: 64,
            height: 64,
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        publish_project(service, dir, project, encoder)
    }

    fn publish_project(
        service: &ExportService,
        dir: &std::path::Path,
        project: Project,
        encoder: EncoderInfo,
    ) -> (ExportBridge, String) {
        let snapshot = ExportProjectSnapshot {
            project: std::sync::Arc::new(ProjectSnapshot::new(1, project)),
            project_dir: Some(dir.to_path_buf()),
            hardware: kerframe_core::settings::HardwareSettings::default(),
            encoders: std::sync::Arc::from([encoder]),
        };
        let bridge = service.bridge();
        bridge.publish(snapshot);
        let output = dir.join("out.mp4").to_string_lossy().into_owned();
        (bridge, output)
    }

    #[tokio::test]
    async fn normalized_short_audio_completes_video_export()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{AssetId, Clip, ClipId, Track, TrackId, TrackKind};
        use kerframe_media::{asset_from_probe, probe_file};
        use std::sync::Arc;

        let Some(encoder) = available_h264_encoder() else {
            return Ok(());
        };

        let dir = tempfile::tempdir()?;
        let video = dir.path().join("video.mkv");
        let spec = kerframe_media::VideoEncodeSpec {
            encoder: encoder.id.clone(),
            width: 160,
            height: 90,
            fps: Rational::new(30, 1),
            pixel_format: ExportPixelFormat::Yuv420p,
            export_alpha: false,
            expected_frames: 60,
            user_options: std::collections::BTreeMap::new(),
            internal_options: std::collections::BTreeMap::new(),
        };
        let mut writer = kerframe_media::MediaEncoder::create(&video, &spec, None)?;
        let mut input = kerframe_media::EncodeInputFrame::new(&spec)?;
        let pixels = vec![128; 160 * 90 * 3 / 2];
        for _ in 0..spec.expected_frames {
            input.copy_from(&pixels)?;
            writer.write_prepared_video(&mut input)?;
        }
        writer.finish()?;

        let audio = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../kerframe-cli/tests/fixtures/offline-tones.mp4");

        let mut project = Project::new(CanvasSettings {
            width: 160,
            height: 90,
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        for (name, kind, path, duration) in [
            ("V2", TrackKind::Video, video, 2_000_000),
            ("A1", TrackKind::Audio, audio, 500_000),
        ] {
            let id = AssetId::from(name);
            let asset = asset_from_probe(id.clone(), &path, dir.path(), &probe_file(&path)?);
            project.assets.insert(id.clone(), Arc::new(asset));
            let mut track = Track::new(TrackId::from(name), kind, name);
            track.clips.push(Arc::new(Clip::new_media(
                ClipId::from(name),
                id,
                0,
                0,
                duration,
            )));
            project.timeline.tracks.push(Arc::new(track));
        }

        let service = ExportService::new();
        let (bridge, output) = publish_project(&service, dir.path(), project, encoder);
        let mut rx = bridge
            .status_rx
            .lock()
            .await
            .take()
            .ok_or("missing receiver")?;
        let config = ExportConfig {
            include_video: true,
            include_audio: true,
            target_lufs: Some(-14.0),
            ..sample_config(&output)
        };
        bridge
            .command_tx
            .send(ExportCommand::StartExport(config).into())
            .await?;

        let status = wait_terminal(&mut rx).await;
        assert_eq!(status.stage, ExportStage::Completed, "{status:?}");
        assert_eq!(status.frames_rendered, 60);
        let probe = probe_file(std::path::Path::new(&output))?;
        assert_eq!(probe.kind, kerframe_core::AssetKind::Video);
        assert_eq!(probe.metadata.audio_streams.len(), 1);
        Ok(())
    }

    async fn wait_terminal(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<ExportStatus>,
    ) -> ExportStatus {
        loop {
            let status = tokio::time::timeout(Duration::from_secs(60), rx.recv())
                .await
                .expect("export status timeout")
                .expect("export status channel closed");
            if matches!(
                status.stage,
                ExportStage::Completed | ExportStage::Failed | ExportStage::Cancelled
            ) {
                return status;
            }
        }
    }

    #[tokio::test]
    async fn export_service_completes_and_rejects_concurrent_start()
    -> Result<(), Box<dyn std::error::Error>> {
        if available_h264_encoder().is_none() {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let service = ExportService::new();
        let (bridge, output) = test_bridge(&service, dir.path());
        let mut rx = bridge
            .status_rx
            .lock()
            .await
            .take()
            .ok_or("status receiver already taken")?;
        let config = sample_config(&output);
        bridge
            .command_tx
            .send(ExportCommand::StartExport(config.clone()).into())
            .await?;
        bridge
            .command_tx
            .send(ExportCommand::StartExport(config).into())
            .await?;
        let mut saw_busy = false;
        let mut completed = None;
        while completed.is_none() {
            let status = tokio::time::timeout(Duration::from_secs(60), rx.recv())
                .await?
                .ok_or("status channel closed")?;
            if status.stage == ExportStage::Failed {
                if status.error.as_deref() == Some("An export job is already running") {
                    saw_busy = true;
                } else {
                    return Err(format!("export failed: {:?}", status.error).into());
                }
            }
            if status.stage == ExportStage::Completed {
                completed = Some(status);
            }
        }
        assert!(saw_busy, "second StartExport must report busy error");
        assert!(std::path::Path::new(&output).exists());
        assert!(completed.is_some_and(|s| s.progress >= 1.0));
        Ok(())
    }

    #[tokio::test]
    async fn cancel_stops_active_export_and_allows_next_start()
    -> Result<(), Box<dyn std::error::Error>> {
        if available_h264_encoder().is_none() {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let service = ExportService::new();
        let (bridge, output) = test_bridge(&service, dir.path());
        let mut rx = bridge
            .status_rx
            .lock()
            .await
            .take()
            .ok_or("status receiver already taken")?;
        let id = bridge.start_export(sample_config(&output)).await?;
        assert_eq!(bridge.status(None).await?.job_id, id);
        let cancelled = bridge.cancel_export(Some(id.clone())).await?;
        let status = wait_terminal(&mut rx).await;

        assert_eq!(status, cancelled);
        assert!(
            status
                .smart_cut
                .as_ref()
                .is_some_and(|stats| stats.fallback_reason.is_some())
        );
        assert!(matches!(
            status.stage,
            ExportStage::Cancelled | ExportStage::Completed
        ));
        if status.stage == ExportStage::Cancelled {
            assert!(!std::path::Path::new(&output).exists());
        }
        let second = dir.path().join("second.mp4").to_string_lossy().into_owned();
        let mut config = sample_config(&second);
        config.smart_cut = false;
        let next = bridge.start_export(config).await?;
        assert_eq!(bridge.cancel_export(Some(id)).await?, cancelled);
        let status = wait_terminal(&mut rx).await;

        assert_eq!(next, status.job_id);
        assert_eq!(bridge.status(None).await?, status);
        assert!(status.smart_cut.is_none());
        assert_eq!(status.stage, ExportStage::Completed);
        Ok(())
    }

    #[tokio::test]
    async fn unknown_export_and_invalid_start_return_errors_without_a_job() {
        let service = ExportService::new();
        let bridge = service.bridge();

        for result in [
            bridge.status(Some("unknown".into())).await,
            bridge.cancel_export(Some("unknown".into())).await,
        ] {
            assert!(matches!(result, Err(ExportRequestError::UnknownJob(id)) if id == "unknown"));
        }

        assert!(matches!(
            bridge.start_export(ExportConfig::default()).await,
            Err(ExportRequestError::Rejected(_))
        ));
        assert!(matches!(
            bridge.status(None).await,
            Err(ExportRequestError::NoJob)
        ));
    }

    fn sample_config(output: &str) -> ExportConfig {
        ExportConfig {
            output_path: output.to_owned(),
            codec: "h264".to_owned(),
            encoder_id: EncoderSelection::AutoHw,
            rate_control: RateControl::Vbr {
                target_kbps: 1_500,
                max_kbps: None,
            },
            ..ExportConfig::default()
        }
    }

    #[test]
    fn unsupported_pixel_format_is_rejected_before_spawn() -> Result<(), Box<dyn std::error::Error>>
    {
        let caps = EncoderCapabilities {
            supported_pixel_formats: vec![ExportPixelFormat::Yuv420p10le],
            ..EncoderCapabilities::default()
        };
        let info = EncoderInfo {
            id: "libopenh264".to_owned(),
            codec: "h264".to_owned(),
            kind: EncoderKind::Software,
            available: true,
            reason: None,
            measured_ms: None,
            capabilities: caps,
        };
        let project = Project::new(CanvasSettings {
            width: 64,
            height: 64,
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        let config = ExportConfig {
            output_path: "bad.mp4".to_owned(),
            codec: "h264".to_owned(),
            encoder_id: EncoderSelection::Specific("libopenh264".to_owned()),
            pixel_format: ExportPixelFormat::Yuv420p,
            ..ExportConfig::default()
        };
        assert!(resolve_export_config(&project, &config, &[info]).is_err());
        Ok(())
    }
}
