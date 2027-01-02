//! Command-line entrypoint for the `kerframe` NLE binary (`render`, `probe`, `encoders`,
//! `doctor`, `bench` and isolated `--internal-*` self-spawn probe workers).

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI binary intentionally writes machine-readable and human reports to stdout/stderr"
)]

mod bench;
mod mcp;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use kerframe_core::export::{
    AudioCodec, EncoderSelection, EncoderSpeed, ExportConfig, ExportContainer, ExportPixelFormat,
    ExportStatus, RateControl,
};
use kerframe_core::{ArcSwapOption, ProjectSnapshot};
use kerframe_media::{
    CodecProbeIdentity, CodecProbeTask, INTERNAL_WORKER_JSON_PREFIX, MediaEngine,
    configure_internal_worker_process, decoder_candidate_ids, detect_decoder_candidate,
    detect_encoder_candidate, detect_encoder_candidate_with_device, detect_encoders,
    encoder_candidate_ids, preload_codec_cache, probe_file, probe_file_isolated, spawn_codec_probe,
};
use kerframe_render::{Compositor, RenderDevice};
use kerframe_session::ActiveRecoveryTarget;
use kerframe_session::diagnostics;
use kerframe_session::export::{ExportOptions, export_video_prefetched};
use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[derive(Debug, Parser)]
#[command(
    name = "kerframe",
    version,
    about = "Native GPU-accelerated non-linear video editor"
)]
struct Cli {
    #[arg(long, hide = true)]
    mcp_connect: Option<String>,
    /// Internal self-spawn mode: probe hardware/software encoders without logs/UI/audio init
    #[arg(long = "internal-probe-encoders", hide = true)]
    internal_probe_encoders: bool,
    /// Internal self-spawn mode: probe hardware decoders without logs/UI/audio init
    #[arg(long = "internal-probe-decoders", hide = true)]
    internal_probe_decoders: bool,
    /// Internal self-spawn mode: probe a single media file without logs/UI/audio init
    #[arg(long = "internal-probe-asset", hide = true, value_name = "PATH")]
    internal_probe_asset: Option<PathBuf>,
    /// Candidate encoder/decoder identifier passed with `--internal-probe-*`
    #[arg(long = "candidate", hide = true, value_name = "ID")]
    candidate: Option<String>,
    /// VAAPI render node pinned for one disposable `--internal-probe-encoders` worker
    #[arg(long = "vaapi-device", hide = true, value_name = "PATH")]
    vaapi_device: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Render a `.kerframe.json` project to a video file through the GPU compositor and native FFmpeg libraries
    Render(RenderArgs),
    /// Probe a media file, image sequence or directory with native FFmpeg libraries and print JSON metadata
    Probe(ProbeArgs),
    /// Detect which FFmpeg encoders work on this machine with a real one-frame test
    Encoders(EncodersArgs),
    /// Print system diagnostics and export a sanitized Diagnostic Bundle `.zip`
    Doctor(DoctorArgs),
    /// Run synthetic 1080p/4K pipeline benchmark reporting decode/composite/output percentiles and FPS
    Bench(bench::BenchArgs),
    /// Open the native GUI editor, optionally loading an existing `.kerframe.json` project
    #[command(alias = "open", alias = "ui")]
    Editor(EditorArgs),
}

#[derive(Debug, Parser)]
struct EditorArgs {
    /// Path to an existing `.kerframe.json`; omit to open an empty project
    project: Option<PathBuf>,
    /// Internal: original project directory for relative asset paths of a recovered project
    #[arg(long = "recovery-project-dir", hide = true, value_name = "DIR")]
    recovery_project_dir: Option<PathBuf>,
}

#[derive(Debug, Parser)]
struct RenderArgs {
    /// Path to the `.kerframe.json` project file
    project: PathBuf,
    /// Destination video file
    output: PathBuf,
    /// Target codec family: h264, hevc or av1 (default h264; inferred from --encoder when omitted)
    #[arg(long)]
    codec: Option<String>,
    /// Explicit FFmpeg encoder id (for example libx264 or h264_videotoolbox)
    #[arg(long)]
    encoder: Option<String>,
    /// Constant-rate-factor value (overrides the default CRF 18)
    #[arg(long)]
    crf: Option<f32>,
    /// Target video VBR bitrate in kbps
    #[arg(long, conflicts_with = "crf")]
    bitrate: Option<u32>,
    /// Encoder preset (for example medium or fast)
    #[arg(long)]
    preset: Option<String>,
    /// Target output pixel format (yuv420p, yuv420p10le, yuv422p10le, nv12, or p010le)
    #[arg(long, value_enum, default_value_t = PixelFormatArg::Yuv420p)]
    pixel_format: PixelFormatArg,
    /// Legacy codec option/value pair; prefer --encoder-option
    #[arg(long = "ffmpeg-arg", allow_hyphen_values = true)]
    extra_ffmpeg_args: Vec<String>,
    /// Native FFmpeg codec option written as KEY=VALUE (repeatable)
    #[arg(long = "encoder-option", value_name = "KEY=VALUE")]
    encoder_options: Vec<String>,
    /// Include timeline audio
    #[arg(long)]
    include_audio: bool,
    /// Override the default audio codec for the selected container
    #[arg(long, value_enum, requires = "include_audio")]
    audio_codec: Option<AudioCodecArg>,
    /// Target audio bitrate in kbps
    #[arg(long, requires = "include_audio")]
    audio_bitrate: Option<u32>,
    /// Enable two-pass normalization at the given LUFS target (default -14)
    #[arg(
        long,
        requires = "include_audio",
        conflicts_with = "no_normalization",
        allow_hyphen_values = true
    )]
    target_lufs: Option<f32>,
    /// Export without two-pass loudness normalization
    #[arg(long, requires = "include_audio")]
    no_normalization: bool,
    /// Start of the selected half-open timeline range, in microseconds
    #[arg(long, requires = "out_us")]
    in_us: Option<i64>,
    /// End of the selected half-open timeline range, in microseconds
    #[arg(long, requires = "in_us")]
    out_us: Option<i64>,
    /// Encoder speed profile (fast or quality)
    #[arg(long, value_enum)]
    encoder_speed: Option<EncoderSpeedArg>,
    /// Disable hardware-accelerated video decoding and force CPU decode
    #[arg(long)]
    no_hardware_decode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum EncoderSpeedArg {
    Fast,
    Quality,
}

impl From<EncoderSpeedArg> for EncoderSpeed {
    fn from(value: EncoderSpeedArg) -> Self {
        match value {
            EncoderSpeedArg::Fast => Self::Fast,
            EncoderSpeedArg::Quality => Self::Quality,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum PixelFormatArg {
    Nv12,
    P010le,
    Yuv420p,
    Yuv420p10le,
    Yuv422p10le,
}

impl From<PixelFormatArg> for ExportPixelFormat {
    fn from(value: PixelFormatArg) -> Self {
        match value {
            PixelFormatArg::Nv12 => Self::Nv12,
            PixelFormatArg::P010le => Self::P010le,
            PixelFormatArg::Yuv420p => Self::Yuv420p,
            PixelFormatArg::Yuv420p10le => Self::Yuv420p10le,
            PixelFormatArg::Yuv422p10le => Self::Yuv422p10le,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum AudioCodecArg {
    Aac,
    Opus,
}

impl From<AudioCodecArg> for AudioCodec {
    fn from(value: AudioCodecArg) -> Self {
        match value {
            AudioCodecArg::Aac => Self::Aac,
            AudioCodecArg::Opus => Self::Opus,
        }
    }
}

#[derive(Debug, Parser)]
struct ProbeArgs {
    /// Media file, printf-style image sequence or sequence directory
    path: PathBuf,
}

#[derive(Debug, Parser)]
struct EncodersArgs {
    /// Print the full encoder list as JSON instead of a table
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Parser)]
struct DoctorArgs {
    /// Optional `.kerframe.json` project to include sanitized (without media or personal paths)
    #[arg(long)]
    project: Option<PathBuf>,
    /// Destination path for the Diagnostic Bundle `.zip`
    #[arg(long, default_value = "kerframe-doctor-bundle.zip")]
    output: PathBuf,
    /// Skip running functional one-frame encoder probes
    #[arg(long)]
    skip_encoder_probe: bool,
    /// Print the full diagnostic banner as JSON instead of generating a bundle only
    #[arg(long)]
    json: bool,
}

impl Cli {
    fn is_internal_mode(&self) -> bool {
        self.internal_probe_encoders
            || self.internal_probe_decoders
            || self.internal_probe_asset.is_some()
    }
}

fn main() -> Result<()> {
    kerframe_ui::boot::gpu_runtime::start_boot_timer();
    let cli = Cli::parse();

    // Isolated guard mode never creates log files, recovery artifacts, audio streams or UI state.
    if cli.is_internal_mode() {
        configure_worker_process();
        return run_internal_worker(&cli);
    }

    if let Some(endpoint) = cli.mcp_connect {
        return mcp::connect(&endpoint);
    }
    let Some(command) = cli.command else {
        anyhow::bail!("a subcommand is required; run `kerframe --help` for usage");
    };

    let diag_paths = diagnostics::DiagnosticPaths::system();
    let log_session =
        diagnostics::init_session_logging(&diag_paths, matches!(command, Command::Editor(_)))?;
    kerframe_media::install_ffmpeg_logging();
    let mode = match &command {
        Command::Editor(_) => "editor",
        Command::Probe(_) => "probe",
        Command::Encoders(_) => "encoders",
        Command::Doctor(_) => "doctor",
        Command::Bench(_) => "bench",
        Command::Render(_) => "render",
    };
    let has_project = match &command {
        Command::Editor(args) => Some(args.project.is_some()),
        _ => None,
    };
    tracing::info!(target:"kerframe::boot",mode,has_project,"starting");
    let recovery_snapshot = Arc::new(ArcSwapOption::<ProjectSnapshot>::empty());
    let recovery_target = kerframe_session::autosave::active_recovery_target_slot();
    diagnostics::install_panic_hook(
        diag_paths.clone(),
        Arc::clone(&recovery_snapshot),
        Arc::clone(&recovery_target),
    );

    match command {
        Command::Render(args) => run_render(args, &recovery_snapshot),
        Command::Probe(args) => run_probe(&args),
        Command::Encoders(args) => run_encoders(&args),
        Command::Doctor(args) => run_doctor(&args, &diag_paths),
        Command::Bench(args) => bench::run_bench(&args),
        Command::Editor(args) => run_editor(
            &args,
            &recovery_snapshot,
            &recovery_target,
            &diag_paths,
            &log_session.path,
        ),
    }
}

#[expect(
    unsafe_code,
    reason = "single-threaded internal worker FFI initialization"
)]
fn configure_worker_process() {
    // SAFETY: single-threaded worker startup before FFmpeg or worker threads exist.
    unsafe {
        configure_internal_worker_process();
    }
}

fn run_internal_worker(cli: &Cli) -> Result<()> {
    if let Some(asset_path) = &cli.internal_probe_asset {
        let probe = probe_file(asset_path)
            .with_context(|| format!("internal asset probe failed for {}", asset_path.display()))?;
        let payload = serde_json::to_string(&probe).context("failed to serialize probe result")?;
        println!("\n{INTERNAL_WORKER_JSON_PREFIX}{payload}");
        return Ok(());
    }
    if cli.internal_probe_encoders {
        let filtered: Vec<_> = match &cli.candidate {
            Some(candidate) => {
                detect_encoder_candidate_with_device(candidate, cli.vaapi_device.as_deref())
                    .into_iter()
                    .collect()
            }
            None => encoder_candidate_ids()
                .filter_map(detect_encoder_candidate)
                .collect(),
        };
        let payload =
            serde_json::to_string(&filtered).context("failed to serialize encoder probes")?;
        println!("\n{INTERNAL_WORKER_JSON_PREFIX}{payload}");
        return Ok(());
    }
    if cli.internal_probe_decoders {
        let filtered: Vec<_> = match &cli.candidate {
            Some(candidate) => detect_decoder_candidate(candidate).into_iter().collect(),
            None => decoder_candidate_ids()
                .filter_map(detect_decoder_candidate)
                .collect(),
        };
        let payload =
            serde_json::to_string(&filtered).context("failed to serialize decoder probes")?;
        println!("\n{INTERNAL_WORKER_JSON_PREFIX}{payload}");
        return Ok(());
    }
    Ok(())
}

fn load_restart_session(
    root: &Path,
    session_id: &std::ffi::OsStr,
) -> Result<(kerframe_session::RecoveredProject, PathBuf)> {
    let candidate = kerframe_session::scan_recovery_candidates(root, None)
        .into_iter()
        .find(|item| std::ffi::OsStr::new(&item.meta.session_id) == session_id)
        .context("GPU restart has no valid recovery session")?;
    let recovered = kerframe_session::load_recovered_project(&candidate)
        .context("failed to restore project after GPU reset")?;
    Ok((recovered, candidate.session_dir))
}

fn load_editor_project(path: &Path) -> Result<kerframe_core::Project> {
    let error = match kerframe_session::load_project_file(path) {
        Ok(project) => return Ok(project),
        Err(error) => error,
    };

    let root = kerframe_session::default_recovery_root();
    let candidates = kerframe_session::scan_recovery_candidates(&root, Some(path));
    if candidates.is_empty() {
        return Err(error).with_context(|| format!("failed to load project {}", path.display()));
    }

    tracing::warn!(
        %error,
        recovery_candidates = candidates.len(),
        "project could not be loaded; showing recovery choices"
    );

    Ok(kerframe_core::Project::new(
        kerframe_core::CanvasSettings::default(),
    ))
}

fn editor_options(args: &EditorArgs) -> Result<(kerframe_ui::app::EditorOptions, Option<PathBuf>)> {
    let started = std::time::Instant::now();

    let restart = std::env::var_os("KERFRAME_RECOVERY_SESSION").filter(|value| !value.is_empty());
    let (project, project_dir, option_project_path, restart_session) = if let Some(id) = restart {
        let (recovered, session) =
            load_restart_session(&kerframe_session::default_recovery_root(), &id)?;
        let original = recovered.original_project_path;
        let dir = original.as_deref().map(project_dir_for);
        (recovered.project, dir, original, Some(session))
    } else {
        let (project, dir) = match &args.project {
            Some(path) => {
                let loaded = load_editor_project(path)?;
                (
                    loaded,
                    Some(
                        args.recovery_project_dir
                            .clone()
                            .unwrap_or_else(|| project_dir_for(path)),
                    ),
                )
            }
            None => (
                kerframe_core::Project::new(kerframe_core::CanvasSettings::default()),
                None,
            ),
        };
        (project, dir, args.project.clone(), None)
    };

    if option_project_path.is_some() {
        tracing::info!(
            background = false,
            since_start_ms = kerframe_ui::boot::gpu_runtime::since_start_ms(),
            assets = project.assets.len(),
            tracks = project.timeline.tracks.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "project_loaded"
        );
    }

    let options = kerframe_ui::app::EditorOptions {
        project,
        project_dir,
        project_path: option_project_path,
        playback: None,
        playback_error: None,
    };

    Ok((options, restart_session))
}

fn editor_diagnostics(
    diag_paths: &diagnostics::DiagnosticPaths,
    current_log: &Path,
) -> kerframe_ui::app::EditorDiagnostics {
    let bundle_paths = diag_paths.clone();
    let session_path = current_log.to_owned();

    kerframe_ui::app::EditorDiagnostics {
        system_summary: || {
            let ram = diagnostics::query_total_ram_bytes().map_or_else(
                || "Unavailable".into(),
                |bytes| format!("{:.1} GiB", bytes as f64 / 1_073_741_824.),
            );
            let threads = std::thread::available_parallelism().map_or(1, usize::from);
            format!(
                "Build: {}\nOS: {} | {}\nCPU: {threads} logical processors\nRAM: {ram}",
                env!("KERFRAME_GIT_COMMIT"),
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        },
        current_log: current_log.to_path_buf(),
        export: Box::new(move |path, project, gpu| {
            diagnostics::build_diagnostic_bundle(
                path,
                &bundle_paths,
                &diagnostics::DoctorBundleOptions {
                    current_log: Some(&session_path),
                    source: diagnostics::BundleSource::Editor(gpu),
                    project: Some(project),
                    export_config: None,
                },
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        }),
    }
}

fn run_editor(
    args: &EditorArgs,
    recovery_snapshot: &Arc<ArcSwapOption<ProjectSnapshot>>,
    recovery_target: &Arc<ArcSwapOption<ActiveRecoveryTarget>>,
    diag_paths: &diagnostics::DiagnosticPaths,
    current_log: &Path,
) -> Result<()> {
    let (options, restart_session) = editor_options(args)?;
    let recovery_project_dir = options.project_dir.clone();

    let audio_project = options.project.clone();
    let audio_dir = options.project_dir.clone();

    let playback_factory: kerframe_ui::app::PlaybackFactory =
        Box::new(move |shared_packet_rings| {
            #[cfg(feature = "playback")]
            {
                kerframe_session::project_playback_with_shared_packet_rings(
                    Arc::new(audio_project),
                    audio_dir,
                    shared_packet_rings,
                )
                .map_err(|error| error.to_string())
            }
            #[cfg(not(feature = "playback"))]
            {
                let _ = (audio_project, audio_dir, shared_packet_rings);
                Err("audio playback feature is disabled".to_owned())
            }
        });

    let device_lost_outcome: Arc<Mutex<Option<EditorDeviceLostOutcome>>> =
        Arc::new(Mutex::new(None));
    let can_restart = std::env::var_os("KERFRAME_UI_RESTARTED").is_none();
    let handler_paths = diag_paths.clone();
    let handler_snapshot = Arc::clone(recovery_snapshot);
    let handler_target = Arc::clone(recovery_target);
    let handler_outcome = Arc::clone(&device_lost_outcome);
    let handler_once = Arc::new(AtomicBool::new(false));

    let device_lost_handler: kerframe_ui::boot::gpu_runtime::DeviceLostHandler =
        Arc::new(move |info| {
            if handler_once.swap(true, Ordering::AcqRel) {
                return;
            }

            let recorded = record_ui_device_lost(
                &handler_paths,
                &handler_snapshot,
                &handler_target,
                info,
                can_restart,
            );
            let outcome = editor_device_lost_outcome(recorded, info, recovery_project_dir.clone());
            *handler_outcome
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        });

    let service = editor_diagnostics(diag_paths, current_log);
    let export_service = kerframe_session::ExportService::new();
    let export_bridge = export_service.bridge();
    tracing::info!("export_service_ready");

    let (supervisor, bridge) = mcp::spawn_mcp_supervisor(export_bridge.clone());
    let result = kerframe_ui::app::run_editor_with_diagnostics_and_export(
        options,
        Some(playback_factory),
        Some(Arc::clone(recovery_snapshot)),
        Some(&device_lost_handler),
        Some(Arc::new(service)),
        Some(export_bridge),
        restart_session,
        Some(bridge),
    );

    if let Some(supervisor) = supervisor {
        supervisor.shutdown();
    }
    drop(export_service);

    let outcome = device_lost_outcome
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    resolve_editor_outcome(
        result,
        outcome,
        |project_path, project_root, recovery_session| {
            // Do not keep the parent alive with the project snapshot while the child runs.
            recovery_snapshot.store(None);
            tracing::warn!(
                recovery_project = %project_path.display(),
                recovery_session = ?recovery_session,
                "spawning restarted editor process after UI GPU device loss"
            );
            restart_editor_process(project_path, project_root, recovery_session)
        },
    )
}

#[derive(Debug)]
struct RecordedRecoveryDump {
    project_path: PathBuf,
    recovery_session: Option<String>,
}

#[derive(Debug)]
enum EditorDeviceLostOutcome {
    Restart {
        project_path: PathBuf,
        project_root: Option<PathBuf>,
        recovery_session: Option<String>,
    },
    Failed(String),
}

fn editor_device_lost_outcome(
    recorded: Result<Option<RecordedRecoveryDump>>,
    info: &kerframe_ui::boot::gpu_runtime::DeviceLostInfo,
    project_root: Option<PathBuf>,
) -> EditorDeviceLostOutcome {
    match recorded {
        Ok(Some(dump)) => EditorDeviceLostOutcome::Restart {
            project_path: dump.project_path,
            project_root,
            recovery_session: dump.recovery_session,
        },
        Ok(None) => EditorDeviceLostOutcome::Failed(format!(
            "UI GPU device lost ({}) without a scheduled restart: {}",
            info.reason, info.message
        )),
        Err(error) => {
            tracing::error!(%error, "failed to record UI device-lost recovery dump");
            EditorDeviceLostOutcome::Failed(format!(
                "failed to record UI device-lost recovery dump: {error:#}"
            ))
        }
    }
}

fn resolve_editor_outcome<E: std::fmt::Display>(
    run_result: Result<(), E>,
    device_lost: Option<EditorDeviceLostOutcome>,
    restart: impl FnOnce(&Path, Option<&Path>, Option<&str>) -> Result<()>,
) -> Result<()> {
    match device_lost {
        Some(EditorDeviceLostOutcome::Restart {
            project_path,
            project_root,
            recovery_session,
        }) => {
            let spawn_result = restart(
                &project_path,
                project_root.as_deref(),
                recovery_session.as_deref(),
            );
            match (spawn_result, run_result) {
                (Ok(()), _) => Ok(()),
                (Err(error), Ok(())) => {
                    Err(error).context("failed to restart editor after UI GPU device loss")
                }
                (Err(error), Err(run_error)) => Err(error).context(format!(
                    "failed to restart editor after UI GPU device loss; editor failed: {run_error}"
                )),
            }
        }
        Some(EditorDeviceLostOutcome::Failed(message)) => match run_result {
            Ok(()) => Err(anyhow::anyhow!("{message}")),
            Err(error) => Err(anyhow::anyhow!("editor failed: {error}; {message}")),
        },
        None => run_result.map_err(|error| anyhow::anyhow!("editor failed: {error}")),
    }
}

fn record_ui_device_lost(
    paths: &diagnostics::DiagnosticPaths,
    recovery_snapshot: &ArcSwapOption<ProjectSnapshot>,
    recovery_target: &ArcSwapOption<ActiveRecoveryTarget>,
    info: &kerframe_ui::boot::gpu_runtime::DeviceLostInfo,
    can_restart: bool,
) -> Result<Option<RecordedRecoveryDump>> {
    let message = format!("UI GPU device lost ({}): {}", info.reason, info.message);
    let (crash_path, recovery_path) = diagnostics::write_crash_report_with_target(
        paths,
        recovery_snapshot,
        Some(recovery_target),
        kerframe_session::SessionState::DeviceLost,
        &message,
        Some("UI GpuContext DeviceLost"),
        "GPU device loss has no Rust backtrace",
    )?;
    tracing::error!(
        crash = %crash_path.display(),
        recovery = ?recovery_path.as_ref().map(|path| path.display().to_string()),
        "UI GPU device lost; crash and recovery dump written"
    );
    if !can_restart {
        tracing::warn!(
            "editor already restarted once after UI device loss; exiting without another restart to avoid a restart loop"
        );
        return Ok(None);
    }
    match recovery_path {
        Some(project_path) => {
            let recovery_session = recovery_target
                .load_full()
                .map(|target| target.meta_template.session_id.clone());
            Ok(Some(RecordedRecoveryDump {
                project_path,
                recovery_session,
            }))
        }
        None => {
            tracing::warn!("no project recovery snapshot available; not restarting editor");
            Ok(None)
        }
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "spawns the kerframe executable to restart the editor after UI device loss"
)]
fn restart_editor_command(
    executable: &Path,
    project_path: &Path,
    project_root: Option<&Path>,
    recovery_session: Option<&str>,
) -> std::process::Command {
    let mut command = std::process::Command::new(executable);
    command
        .arg("editor")
        .arg(project_path)
        .env("KERFRAME_UI_RESTARTED", "1");
    if let Some(session) = recovery_session {
        command.env("KERFRAME_RECOVERY_SESSION", session);
    }
    if let Some(project_root) = project_root {
        command.arg("--recovery-project-dir").arg(project_root);
    }
    command
}

fn restart_editor_process(
    project_path: &Path,
    project_root: Option<&Path>,
    recovery_session: Option<&str>,
) -> Result<()> {
    let executable = std::env::current_exe().context("failed to resolve editor executable")?;
    let mut command =
        restart_editor_command(&executable, project_path, project_root, recovery_session);
    let child = command
        .spawn()
        .context("failed to spawn restarted editor process")?;
    tracing::info!(
        child_pid = child.id(),
        recovery_project = %project_path.display(),
        recovery_session = ?recovery_session,
        "spawned restarted editor process; parent exits to release project state and logs"
    );
    Ok(())
}

fn run_doctor(args: &DoctorArgs, diag_paths: &diagnostics::DiagnosticPaths) -> Result<()> {
    let project = match &args.project {
        Some(path) => Some(
            kerframe_session::load_project_file(path)
                .with_context(|| format!("failed to load project {}", path.display()))?,
        ),
        None => None,
    };
    let report = diagnostics::build_diagnostic_bundle(
        &args.output,
        diag_paths,
        &diagnostics::DoctorBundleOptions {
            current_log: None,
            source: diagnostics::BundleSource::Doctor {
                run_encoder_probe: !args.skip_encoder_probe,
            },
            project: project.as_ref(),
            export_config: None,
        },
    )?;
    if args.json {
        let json =
            serde_json::to_string_pretty(&report).context("failed to serialize doctor report")?;
        println!("{json}");
    } else {
        print!("{}", diagnostics::format_doctor_summary(&report.banner));
        println!(
            "Diagnostic bundle written to {}",
            report.output_zip.display()
        );
    }
    Ok(())
}

fn parse_encoder_options(
    legacy: &[String],
    options: &[String],
) -> Result<BTreeMap<String, String>> {
    fn option_key(key: &str) -> Result<String> {
        let key = kerframe_session::export::normalize_codec_option_key(key);
        anyhow::ensure!(!key.is_empty(), "encoder option name must not be empty");
        Ok(key.to_owned())
    }
    let mut parsed = BTreeMap::new();
    let (pairs, tail) = legacy.as_chunks::<2>();
    anyhow::ensure!(tail.is_empty(), "--ffmpeg-arg expects option/value pairs");
    for [key, value] in pairs {
        anyhow::ensure!(
            key.starts_with('-'),
            "--ffmpeg-arg option {key:?} must start with '-'"
        );
        parsed.insert(option_key(key)?, value.clone());
    }
    for option in options {
        let (key, value) = option
            .split_once('=')
            .context("--encoder-option expects KEY=VALUE")?;
        parsed.insert(option_key(key)?, value.to_owned());
    }
    Ok(parsed)
}

fn render_config(
    args: RenderArgs,
    output_path: String,
    encoder_options: BTreeMap<String, String>,
) -> Result<ExportConfig> {
    let codec = resolve_codec(args.codec, args.encoder.as_deref());
    let container = ExportContainer::from_output_path(&output_path);
    let encoder_id = match args.encoder {
        Some(id) => EncoderSelection::Specific(id),
        None => EncoderSelection::AutoHw,
    };
    let mut config = ExportConfig {
        output_path,
        container,
        codec,
        encoder_id,
        pixel_format: args.pixel_format.into(),
        include_audio: args.include_audio,
        audio_codec: args.audio_codec.map(Into::into),
        audio_bitrate_kbps: args.audio_bitrate,
        range: args.in_us.zip(args.out_us),
        encoder_speed: args.encoder_speed.map(Into::into).unwrap_or_default(),
        encoder_options,
        ..ExportConfig::default()
    };

    if args.no_normalization {
        config.target_lufs = None;
    } else if let Some(target) = args.target_lufs {
        config.target_lufs = Some(target);
    }

    if let Some(crf) = args.crf {
        config.rate_control = RateControl::Crf { crf };
    } else if let Some(target_kbps) = args.bitrate {
        config.rate_control = RateControl::Vbr {
            target_kbps,
            max_kbps: None,
        };
    }
    if let Some(preset) = args.preset {
        config.preset = Some(preset);
    }

    config.validate().context("invalid export options")?;
    Ok(config)
}

fn run_render(
    args: RenderArgs,
    recovery_snapshot: &Arc<ArcSwapOption<ProjectSnapshot>>,
) -> Result<()> {
    let encoder_options = parse_encoder_options(&args.extra_ffmpeg_args, &args.encoder_options)?;
    let output_path = args
        .output
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("output path must be valid UTF-8"))?
        .to_owned();

    let engine = kerframe_core::ProjectEngine::new_with_recovery_snapshot(
        kerframe_session::load_project_file(&args.project)
            .with_context(|| format!("failed to load project {}", args.project.display()))?,
        Arc::clone(recovery_snapshot),
    )
    .with_context(|| format!("failed to open project {}", args.project.display()))?;
    let project = engine.project();
    let project_dir = project_dir_for(&args.project);

    let gpu = RenderDevice::new_headless().context("failed to create headless wgpu device")?;
    diagnostics::log_startup_banner(&diagnostics::collect_startup_banner(false, Some(&gpu)));
    let (mut codec_probe, cache_warm) = match begin_codec_probe(&gpu) {
        Ok((task, warm)) => (Some(task), warm),
        Err(_) => (None, false),
    };

    let allow_hw = !args.no_hardware_decode;
    let config = render_config(args, output_path, encoder_options)?;
    let export_options = ExportOptions::default();
    let audio = kerframe_session::start_export_audio(
        project,
        Some(project_dir.clone()),
        &config,
        export_options.cancel.clone(),
    )?;

    if matches!(config.encoder_id, EncoderSelection::AutoHw)
        && !cache_warm
        && let Some(probe) = codec_probe.take()
    {
        // Auto-selection requires the isolated probe snapshot on a cold cache;
        // never fall back to in-process encoder probing from the render path.
        let _ = probe.recv();
    }

    tracing::info!(
        adapter = ?gpu.info.name,
        backend = ?gpu.info.backend,
        device_type = ?gpu.info.device_type,
        driver = %gpu.info.driver,
        driver_info = ?gpu.info.driver_info,
        "initialized headless GPU device"
    );
    let compositor = Compositor::new(&gpu.device).context("failed to initialize GPU compositor")?;
    let provider = move || {
        MediaEngine::new()
            .with_project_dir(project_dir)
            .with_hardware_decode(allow_hw)
    };

    let mut on_status = |_: ExportStatus| {};
    let export_result = export_video_prefetched(
        &gpu,
        &compositor,
        project,
        &config,
        provider,
        audio,
        &export_options,
        &mut on_status,
    );
    compositor.clear_output_buffer_pool();
    let report = export_result.context("video render failed")?;
    // On success let the background probe finish so its cache survives short renders.
    if let Some(probe) = codec_probe {
        let _ = probe.recv();
    }
    let (cache, decode) = report.source_stats.unwrap_or_default();

    println!(
        "Rendered {} frames ({}x{} @ {}) -> {} using {} in {:.2}s ({:.2} fps; bottleneck {:?}; cache hits {}/{}, decoded {} frames, {} seeks)",
        report.frames_rendered,
        report.width,
        report.height,
        report.fps.as_f64(),
        report.output_path,
        report.encoder,
        report.elapsed.as_secs_f64(),
        report.average_fps(),
        report.timings.bottleneck(),
        cache.hits,
        cache.hits + cache.misses,
        decode.frames_decoded,
        decode.seeks,
    );
    Ok(())
}

fn run_probe(args: &ProbeArgs) -> Result<()> {
    let probe = probe_file_isolated(
        &std::env::current_exe()?,
        &args.path,
        std::time::Duration::from_secs(8),
    )
    .with_context(|| format!("failed to probe {}", args.path.display()))?;
    let json = serde_json::to_string_pretty(&probe).context("failed to serialize probe result")?;
    println!("{json}");
    Ok(())
}

fn run_encoders(args: &EncodersArgs) -> Result<()> {
    let encoders = RenderDevice::new_headless()
        .ok()
        .and_then(|gpu| begin_codec_probe(&gpu).ok())
        .and_then(|(task, _)| task.recv().ok())
        .map_or_else(detect_encoders, |report| report.encoders);
    if args.json {
        let json =
            serde_json::to_string_pretty(&encoders).context("failed to serialize encoder list")?;
        println!("{json}");
        return Ok(());
    }
    for encoder in &encoders {
        let kind = match encoder.kind {
            kerframe_core::export::EncoderKind::Hardware => "hardware",
            kerframe_core::export::EncoderKind::Software => "software",
        };
        if encoder.available {
            let measured = encoder.measured_ms.unwrap_or(0.0);
            println!(
                "{:<20} {:<5} {:<8} available ({measured:.1} ms)",
                encoder.id, encoder.codec, kind
            );
        } else {
            let reason = encoder.reason.as_deref().unwrap_or("unavailable");
            println!(
                "{:<20} {:<5} {:<8} unavailable: {reason}",
                encoder.id, encoder.codec, kind
            );
        }
    }
    Ok(())
}

fn project_dir_for(project_path: &Path) -> PathBuf {
    project_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Resolves the target codec family: explicit `--codec` wins, otherwise the family is inferred
/// from an explicit `--encoder` id, falling back to `h264` (the `ExportConfig` default).
fn resolve_codec(codec: Option<String>, encoder: Option<&str>) -> String {
    if let Some(codec) = codec {
        return codec;
    }
    let Some(encoder) = encoder else {
        return "h264".to_owned();
    };
    let lower = encoder.trim().to_ascii_lowercase();
    if lower.starts_with("hevc")
        || lower.starts_with("h265")
        || lower == "libx265"
        || lower.contains("hevc")
    {
        return "hevc".to_owned();
    }
    if lower.starts_with("av1") || lower.contains("av1") || lower.contains("svt") {
        return "av1".to_owned();
    }
    "h264".to_owned()
}

fn codec_identity(gpu: &RenderDevice) -> CodecProbeIdentity {
    CodecProbeIdentity::new(
        format!(
            "{}+{}",
            env!("CARGO_PKG_VERSION"),
            option_env!("KERFRAME_GIT_COMMIT").unwrap_or("unknown")
        ),
        format!(
            "{}:{:04x}:{:04x}:{:?}",
            gpu.info.name, gpu.info.vendor, gpu.info.device, gpu.info.backend
        ),
        format!("{}:{}", gpu.info.driver, gpu.info.driver_info),
    )
}
fn begin_codec_probe(gpu: &RenderDevice) -> std::io::Result<(CodecProbeTask, bool)> {
    let identity = codec_identity(gpu);
    let cache_path = diagnostics::codec_cache_path();
    let warm = preload_codec_cache(&identity, &cache_path);
    let task = spawn_codec_probe(std::env::current_exe()?, identity, cache_path)?;
    Ok((task, warm))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_device_lost_writes_recovery_dump_and_restarts_at_most_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let paths = diagnostics::DiagnosticPaths::from_base_dir(dir.path());
        let snapshot = ArcSwapOption::<ProjectSnapshot>::empty();
        let target = ArcSwapOption::<ActiveRecoveryTarget>::empty();
        let project = ProjectSnapshot::new(
            7,
            kerframe_core::Project::new(kerframe_core::CanvasSettings::default()),
        );
        snapshot.store(Some(Arc::new(project)));
        let info = kerframe_ui::boot::gpu_runtime::DeviceLostInfo {
            reason: "Lost".to_owned(),
            message: "simulated UI device loss".to_owned(),
        };
        let restart = record_ui_device_lost(&paths, &snapshot, &target, &info, true)?;
        let recovery = restart
            .ok_or("recovery project path for restart")?
            .project_path;
        assert!(
            recovery.exists(),
            "recovery project must be written before restart"
        );
        let loaded = kerframe_session::load_project_file(&recovery)?;
        assert_eq!(
            loaded.metadata.name,
            kerframe_core::Project::new(kerframe_core::CanvasSettings::default())
                .metadata
                .name
        );
        assert!(
            std::fs::read_dir(&paths.crash_dir)?
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().starts_with("crash-")),
            "crash dump must be written next to the recovery project"
        );
        // A restarted process that loses the device again must dump but not restart again.
        let crash_count = std::fs::read_dir(&paths.crash_dir)?.count();
        let second = record_ui_device_lost(&paths, &snapshot, &target, &info, false)?;
        assert!(
            second.is_none(),
            "second device loss must not schedule a restart loop"
        );
        // The second loss writes another crash dump and recovery project copy, but no restart.
        assert_eq!(
            std::fs::read_dir(&paths.crash_dir)?.count(),
            crash_count + 2
        );
        Ok(())
    }

    #[test]
    fn editor_outcome_requires_nonzero_exit_without_successful_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        let info = kerframe_ui::boot::gpu_runtime::DeviceLostInfo {
            reason: "Lost".to_owned(),
            message: "device removed".to_owned(),
        };
        let restart_calls = std::cell::Cell::new(0_u32);

        // A second loss in the restarted process (KERFRAME_UI_RESTARTED=1) records no
        // restart; iced::exit() returning Ok must still surface an error.
        let outcome = editor_device_lost_outcome(Ok(None), &info, None);
        let error = resolve_editor_outcome(Ok::<(), String>(()), Some(outcome), |_, _, _| {
            restart_calls.set(restart_calls.get() + 1);
            Ok(())
        })
        .err()
        .ok_or("handled device loss without restart must fail")?;
        assert!(
            error.to_string().contains("device removed"),
            "error={error:#}"
        );
        assert!(error.to_string().contains("Lost"), "error={error:#}");
        assert_eq!(restart_calls.get(), 0);

        // A recovery dump failure is preserved and still yields a non-zero exit.
        let outcome = editor_device_lost_outcome(
            Err(anyhow::anyhow!("disk full while dumping crash report")),
            &info,
            None,
        );
        let error = resolve_editor_outcome(Ok::<(), String>(()), Some(outcome), |_, _, _| {
            restart_calls.set(restart_calls.get() + 1);
            Ok(())
        })
        .err()
        .ok_or("dump failure must fail the editor run")?;
        assert!(
            error
                .to_string()
                .contains("disk full while dumping crash report"),
            "original dump error lost: {error:#}"
        );
        assert_eq!(restart_calls.get(), 0);

        // A scheduled restart whose child spawn fails returns the spawn error.
        let outcome = editor_device_lost_outcome(
            Ok(Some(RecordedRecoveryDump {
                project_path: PathBuf::from("/tmp/recovery.kerframe.json"),
                recovery_session: Some("session-1".to_owned()),
            })),
            &info,
            Some(PathBuf::from("/tmp/originals")),
        );
        let error = resolve_editor_outcome(
            Ok::<(), String>(()),
            Some(outcome),
            |project, root, session| {
                restart_calls.set(restart_calls.get() + 1);
                assert_eq!(project, Path::new("/tmp/recovery.kerframe.json"));
                assert_eq!(root, Some(Path::new("/tmp/originals")));
                assert_eq!(session, Some("session-1"));
                Err(anyhow::anyhow!("spawn denied"))
            },
        )
        .err()
        .ok_or("failed restart spawn must fail the editor run")?;
        assert!(
            format!("{error:#}").contains("spawn denied"),
            "original spawn error lost: {error:#}"
        );
        assert_eq!(restart_calls.get(), 1);
        Ok(())
    }

    #[test]
    fn editor_outcome_preserves_normal_exit_errors_and_successful_spawn()
    -> Result<(), Box<dyn std::error::Error>> {
        assert!(
            resolve_editor_outcome(Ok::<(), String>(()), None, |_, _, _| Err(anyhow::anyhow!(
                "must not spawn"
            )))
            .is_ok()
        );
        let error = resolve_editor_outcome(
            Err::<(), String>("window lost".to_owned()),
            None,
            |_, _, _| Err(anyhow::anyhow!("must not spawn")),
        )
        .err()
        .ok_or("normal run error must be preserved")?;
        assert!(
            error.to_string().contains("window lost"),
            "normal run error lost: {error:#}"
        );

        let info = kerframe_ui::boot::gpu_runtime::DeviceLostInfo {
            reason: "Lost".to_owned(),
            message: "device removed".to_owned(),
        };
        let outcome = editor_device_lost_outcome(
            Ok(Some(RecordedRecoveryDump {
                project_path: PathBuf::from("/tmp/recovery.kerframe.json"),
                recovery_session: None,
            })),
            &info,
            None,
        );
        let spawned_path = std::cell::RefCell::new(None);
        let result =
            resolve_editor_outcome(Ok::<(), String>(()), Some(outcome), |project, root, _| {
                *spawned_path.borrow_mut() =
                    Some((project.to_path_buf(), root.map(Path::to_path_buf)));
                Ok(())
            });
        assert!(result.is_ok(), "successful spawn exits cleanly: {result:?}");
        let spawned = spawned_path.borrow().clone();
        assert_eq!(
            spawned,
            Some((PathBuf::from("/tmp/recovery.kerframe.json"), None))
        );
        Ok(())
    }

    #[test]
    fn restart_editor_command_uses_recovery_path_roots_and_restart_guard()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("recovery-1.kerframe.json");
        let original_dir = dir.path().join("originals");
        let executable = Path::new("/opt/kerframe/bin/kerframe");
        let command =
            restart_editor_command(executable, &project, Some(&original_dir), Some("session-1"));
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            vec![
                std::ffi::OsStr::new("editor"),
                project.as_os_str(),
                std::ffi::OsStr::new("--recovery-project-dir"),
                original_dir.as_os_str(),
            ]
        );
        assert!(
            command.get_envs().any(|pair| pair
                == (
                    std::ffi::OsStr::new("KERFRAME_UI_RESTARTED"),
                    Some(std::ffi::OsStr::new("1")),
                )),
            "restarted child must carry the single-restart guard"
        );
        assert!(
            command.get_envs().any(|pair| pair
                == (
                    std::ffi::OsStr::new("KERFRAME_RECOVERY_SESSION"),
                    Some(std::ffi::OsStr::new("session-1")),
                )),
            "restarted child must carry the active recovery session id"
        );
        let no_root = restart_editor_command(executable, &project, None, None);
        let no_root_args: Vec<_> = no_root.get_args().collect();
        assert_eq!(
            no_root_args,
            vec![std::ffi::OsStr::new("editor"), project.as_os_str()]
        );
        Ok(())
    }

    #[test]
    fn empty_project_recovery_snapshot_roundtrips_for_device_loss()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let paths = diagnostics::DiagnosticPaths::from_base_dir(dir.path());
        let slot = Arc::new(ArcSwapOption::<ProjectSnapshot>::empty());
        let _engine = kerframe_core::ProjectEngine::new_with_recovery_snapshot(
            kerframe_core::Project::new(kerframe_core::CanvasSettings::default()),
            Arc::clone(&slot),
        )?;
        let initial = slot.load_full().ok_or("empty project snapshot stored")?;
        assert_eq!(initial.revision(), 0);
        assert!(initial.project().timeline.tracks.is_empty());
        let info = kerframe_ui::boot::gpu_runtime::DeviceLostInfo {
            reason: "Lost".to_owned(),
            message: "empty project device loss".to_owned(),
        };
        let target = ArcSwapOption::<ActiveRecoveryTarget>::empty();
        let recovery = record_ui_device_lost(&paths, &slot, &target, &info, true)?
            .ok_or("empty project recovery file")?
            .project_path;
        let loaded = kerframe_session::load_project_file(&recovery)?;
        assert_eq!(loaded.canvas, kerframe_core::CanvasSettings::default());
        assert!(loaded.timeline.tracks.is_empty());
        Ok(())
    }

    #[test]
    fn device_lost_and_panic_share_active_session_emergency_dump()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let paths = diagnostics::DiagnosticPaths::from_base_dir(dir.path());
        let session_dir = dir.path().join("recovery").join("session-1");
        let lock = kerframe_session::persistence::recovery::SessionLock::try_acquire(&session_dir)?
            .ok_or("session lock")?;
        let project = kerframe_core::Project::new(kerframe_core::CanvasSettings::default());
        kerframe_session::persistence::recovery::write_checkpoint(&session_dir, &project)?;
        let meta = kerframe_session::persistence::recovery::RecoveryMeta {
            schema_version: kerframe_session::persistence::recovery::RECOVERY_SCHEMA_VERSION,
            session_id: "session-1".to_owned(),
            project_key: "untitled".to_owned(),
            original_project_path: None,
            project_name: "Untitled".to_owned(),
            base_file_fingerprint: None,
            checkpoint_revision: 0,
            latest_revision: 0,
            has_unsaved_changes: true,
            created_at_unix_s: 1,
            updated_at_unix_s: 1,
            state: kerframe_session::SessionState::Active,
        };
        kerframe_session::persistence::recovery::write_session_meta(&session_dir, &meta)?;
        let snapshot = ArcSwapOption::<ProjectSnapshot>::empty();
        snapshot.store(Some(Arc::new(ProjectSnapshot::new(4, project))));
        let target = ArcSwapOption::<ActiveRecoveryTarget>::empty();
        target.store(Some(Arc::new(ActiveRecoveryTarget {
            session_dir: session_dir.clone(),
            meta_template: meta,
        })));
        let info = kerframe_ui::boot::gpu_runtime::DeviceLostInfo {
            reason: "Lost".to_owned(),
            message: "simulated device loss".to_owned(),
        };
        let recorded = record_ui_device_lost(&paths, &snapshot, &target, &info, true)?
            .ok_or("device lost dump")?;
        assert_eq!(recorded.recovery_session.as_deref(), Some("session-1"));
        assert_eq!(
            recorded.project_path,
            kerframe_session::persistence::recovery::emergency_path(&session_dir)
        );
        assert!(recorded.project_path.is_file());
        assert!(
            kerframe_session::persistence::recovery::checkpoint_path(&session_dir).is_file(),
            "DeviceLost keeps the checkpoint intact"
        );
        let lost_meta = kerframe_session::persistence::recovery::read_session_meta(&session_dir)?;
        assert_eq!(lost_meta.state, kerframe_session::SessionState::DeviceLost);
        assert_eq!(lost_meta.latest_revision, 4);
        let (_, recovery) = diagnostics::write_crash_report_with_target(
            &paths,
            &snapshot,
            Some(&target),
            kerframe_session::SessionState::Panic,
            "panic test",
            Some("test.rs:1:1"),
            "no backtrace",
        )?;
        assert_eq!(recovery, Some(recorded.project_path));
        let panic_meta = kerframe_session::persistence::recovery::read_session_meta(&session_dir)?;
        assert_eq!(panic_meta.state, kerframe_session::SessionState::Panic);
        drop(lock);
        let root = dir.path().join("recovery");
        std::fs::write(
            kerframe_session::persistence::recovery::emergency_path(&session_dir),
            "{broken",
        )?;
        let (fallback, restored_dir) =
            load_restart_session(&root, std::ffi::OsStr::new("session-1"))?;
        assert_eq!(restored_dir, session_dir);
        assert_eq!(
            fallback.source,
            kerframe_session::RecoverySource::CheckpointOnly
        );
        assert!(load_restart_session(&root, std::ffi::OsStr::new("missing")).is_err());
        let crash_files: Vec<_> = std::fs::read_dir(&paths.crash_dir)?
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            crash_files
                .iter()
                .all(|name| !name.starts_with("recovery-")),
            "active sessions must not create a second crash recovery format: {crash_files:?}"
        );
        Ok(())
    }

    #[test]
    fn native_options_override_legacy_pairs_after_normalization() {
        let parsed = parse_encoder_options(
            &["-bf:v".into(), "1".into(), "-threads".into(), "2".into()],
            &["bf=3".into(), "x264-params=ref=1".into()],
        )
        .unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed["bf"], "3");
        assert_eq!(parsed["threads"], "2");
        assert_eq!(parsed["x264-params"], "ref=1");
        for bad in ["bf", "-", "--", "-:v"] {
            assert!(parse_encoder_options(&[bad.into(), "2".into()], &[]).is_err());
        }
        assert!(parse_encoder_options(&["-bf".into()], &[]).is_err());
    }

    #[test]
    fn parse_render_accepts_hyphenated_ffmpeg_args_and_defaults() {
        let cli = Cli::try_parse_from([
            "kerframe",
            "render",
            "project.kerframe.json",
            "out.mp4",
            "--ffmpeg-arg",
            "-movflags",
            "--ffmpeg-arg",
            "+faststart",
            "--encoder-speed",
            "quality",
        ])
        .expect("valid render command line");
        assert!(!cli.is_internal_mode());
        let Some(Command::Render(args)) = cli.command else {
            panic!("expected render subcommand");
        };
        assert_eq!(args.project, PathBuf::from("project.kerframe.json"));
        assert_eq!(args.output, PathBuf::from("out.mp4"));
        assert_eq!(args.codec, None);
        assert_eq!(args.encoder, None);
        assert_eq!(args.crf, None);
        assert_eq!(args.bitrate, None);
        assert_eq!(args.preset, None);
        assert_eq!(args.pixel_format, PixelFormatArg::Yuv420p);
        assert_eq!(args.extra_ffmpeg_args, ["-movflags", "+faststart"]);
        assert_eq!(args.encoder_speed, Some(EncoderSpeedArg::Quality));
        assert!(!args.no_hardware_decode);
    }

    #[test]
    fn parse_render_parses_explicit_options() {
        let cli = Cli::try_parse_from([
            "kerframe",
            "render",
            "p.kerframe.json",
            "out.mp4",
            "--codec",
            "hevc",
            "--encoder",
            "hevc_videotoolbox",
            "--crf",
            "21.5",
            "--preset",
            "fast",
            "--pixel-format",
            "yuv420p10le",
            "--no-hardware-decode",
        ])
        .expect("valid render command line");
        let Some(Command::Render(args)) = cli.command else {
            panic!("expected render subcommand");
        };
        assert_eq!(args.codec.as_deref(), Some("hevc"));
        assert_eq!(args.encoder.as_deref(), Some("hevc_videotoolbox"));
        assert_eq!(args.crf, Some(21.5));
        assert_eq!(args.bitrate, None);
        assert_eq!(args.preset.as_deref(), Some("fast"));

        let bitrate_cli = Cli::try_parse_from([
            "kerframe",
            "render",
            "p.kerframe.json",
            "out.mp4",
            "--bitrate",
            "4000",
        ])
        .expect("valid bitrate render command line");
        let Some(Command::Render(bitrate_args)) = bitrate_cli.command else {
            panic!("expected render subcommand");
        };
        assert_eq!(bitrate_args.bitrate, Some(4000));
        assert_eq!(bitrate_args.crf, None);
        assert_eq!(args.pixel_format, PixelFormatArg::Yuv420p10le);
        assert!(args.no_hardware_decode);
    }

    #[test]
    fn parse_internal_vaapi_device_option() {
        let cli = Cli::try_parse_from([
            "kerframe",
            "--internal-probe-encoders",
            "--candidate",
            "h264_vaapi",
            "--vaapi-device",
            "/dev/dri/renderD128",
        ])
        .expect("internal VAAPI worker parses");
        assert_eq!(
            cli.vaapi_device.as_deref(),
            Some(Path::new("/dev/dri/renderD128"))
        );
    }

    #[test]
    fn parse_doctor_bench_and_internal_guard_modes() {
        let doctor = Cli::try_parse_from(["kerframe", "doctor", "--output", "bundle.zip"])
            .expect("doctor parses");
        assert!(!doctor.is_internal_mode());
        assert!(matches!(doctor.command, Some(Command::Doctor(_))));

        let bench = Cli::try_parse_from([
            "kerframe",
            "bench",
            "--resolution",
            "1080p",
            "--frames",
            "10",
            "--format",
            "p010le",
            "--json",
        ])
        .expect("bench parses");
        assert!(!bench.is_internal_mode());
        assert!(matches!(bench.command, Some(Command::Bench(_))));

        let internal_enc = Cli::try_parse_from([
            "kerframe",
            "--internal-probe-encoders",
            "--candidate",
            "h264_videotoolbox",
        ])
        .expect("internal encoder guard parses");
        assert!(internal_enc.is_internal_mode());
        assert_eq!(internal_enc.candidate.as_deref(), Some("h264_videotoolbox"));
        assert!(internal_enc.command.is_none());

        let internal_dec = Cli::try_parse_from(["kerframe", "--internal-probe-decoders"])
            .expect("internal decoder guard parses");
        assert!(internal_dec.is_internal_mode());

        let internal_asset =
            Cli::try_parse_from(["kerframe", "--internal-probe-asset", "/tmp/clip.mp4"])
                .expect("internal asset guard parses");
        assert!(internal_asset.is_internal_mode());
        assert_eq!(
            internal_asset.internal_probe_asset.as_deref(),
            Some(Path::new("/tmp/clip.mp4"))
        );
    }

    #[test]
    fn parse_editor_accepts_optional_project_and_aliases() {
        let empty = Cli::try_parse_from(["kerframe", "editor"]).expect("empty editor parses");
        let Some(Command::Editor(args)) = empty.command else {
            panic!("expected editor subcommand");
        };
        assert_eq!(args.project, None);

        let loaded = Cli::try_parse_from(["kerframe", "open", "dir/project.kerframe.json"])
            .expect("editor project parses");
        let Some(Command::Editor(args)) = loaded.command else {
            panic!("expected editor subcommand");
        };
        assert_eq!(
            args.project.as_deref(),
            Some(Path::new("dir/project.kerframe.json"))
        );
    }

    #[test]
    fn project_dir_handles_relative_dot_and_absolute_paths() {
        assert_eq!(
            project_dir_for(Path::new("project.kerframe.json")),
            PathBuf::from(".")
        );
        assert_eq!(
            project_dir_for(Path::new("./project.kerframe.json")),
            PathBuf::from(".")
        );
        assert_eq!(
            project_dir_for(Path::new("dir/project.kerframe.json")),
            PathBuf::from("dir")
        );
        assert_eq!(
            project_dir_for(Path::new("/tmp/project.kerframe.json")),
            PathBuf::from("/tmp")
        );
    }

    #[test]
    fn codec_is_inferred_from_explicit_encoder_when_flag_omitted() {
        assert_eq!(resolve_codec(None, None), "h264");
        assert_eq!(resolve_codec(None, Some("hevc_videotoolbox")), "hevc");
        assert_eq!(resolve_codec(None, Some("hevc_nvenc")), "hevc");
        assert_eq!(resolve_codec(None, Some("libx265")), "hevc");
        assert_eq!(resolve_codec(None, Some("libsvtav1")), "av1");
        assert_eq!(resolve_codec(None, Some("av1_nvenc")), "av1");
        assert_eq!(resolve_codec(None, Some("libx264")), "h264");
        assert_eq!(resolve_codec(None, Some("h264_amf")), "h264");
        assert_eq!(
            resolve_codec(Some("av1".to_owned()), Some("libx264")),
            "av1"
        );
    }
}
