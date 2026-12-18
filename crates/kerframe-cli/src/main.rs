//! Command-line entrypoint for the `kerframe` NLE binary (`render`, `probe`, `encoders`,
//! `doctor`, `bench` and isolated `--internal-*` self-spawn probe workers).

mod bench;
mod diagnostics;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use kerframe_core::{
    ArcSwapOption, ExportConfig, ExportPixelFormat, ExportStage, ExportStatus, ProjectSnapshot,
    RateControl,
};
use kerframe_media::{
    CodecProbeIdentity, CodecProbeTask, INTERNAL_WORKER_JSON_PREFIX, MediaEngine,
    configure_internal_worker_process, decoder_candidate_ids, detect_decoder_candidate,
    detect_encoder_candidate, detect_encoder_candidate_with_device, detect_encoders,
    encoder_candidate_ids, probe_file, probe_file_isolated, spawn_codec_probe,
};
use kerframe_render::{Compositor, RenderDevice, export_video};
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
    /// Render a `.kerframe.json` project to a video file through the GPU compositor and ffmpeg
    Render(RenderArgs),
    /// Probe a media file, image sequence or directory with native FFmpeg libraries and print JSON metadata
    Probe(ProbeArgs),
    /// Detect which FFmpeg encoders work on this machine with a real one-frame test
    Encoders(EncodersArgs),
    /// Print system diagnostics and export a sanitized Diagnostic Bundle `.zip`
    Doctor(DoctorArgs),
    /// Run synthetic 1080p/4K pipeline benchmark reporting decode/composite/output percentiles and FPS
    Bench(bench::BenchArgs),
}

#[derive(Debug, Parser)]
struct RenderArgs {
    /// Path to the `.kerframe.json` project file
    project: PathBuf,
    /// Destination video file passed to ffmpeg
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
    /// Target video VBR bitrate in kbps (compatible with both LGPL and hardware encoders)
    #[arg(long, conflicts_with = "crf")]
    bitrate: Option<u32>,
    /// Encoder preset (for example medium or fast)
    #[arg(long)]
    preset: Option<String>,
    /// Target output pixel format (yuv420p, yuv420p10le, nv12, or p010le)
    #[arg(long, value_enum, default_value_t = PixelFormatArg::Yuv420p)]
    pixel_format: PixelFormatArg,
    /// Extra argument appended to the ffmpeg command line (repeatable)
    #[arg(long = "ffmpeg-arg", allow_hyphen_values = true)]
    extra_ffmpeg_args: Vec<String>,
    /// Disable hardware-accelerated video decoding and force CPU decode
    #[arg(long)]
    no_hardware_decode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum PixelFormatArg {
    Nv12,
    P010le,
    Yuv420p,
    Yuv420p10le,
}

impl From<PixelFormatArg> for ExportPixelFormat {
    fn from(value: PixelFormatArg) -> Self {
        match value {
            PixelFormatArg::Nv12 => Self::Nv12,
            PixelFormatArg::P010le => Self::P010le,
            PixelFormatArg::Yuv420p => Self::Yuv420p,
            PixelFormatArg::Yuv420p10le => Self::Yuv420p10le,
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
    let cli = Cli::parse();

    // Isolated guard mode never creates log files, recovery artifacts, audio streams or UI state.
    if cli.is_internal_mode() {
        configure_worker_process();
        return run_internal_worker(&cli);
    }

    let Some(command) = cli.command else {
        anyhow::bail!("a subcommand is required; run `kerframe --help` for usage");
    };

    let diag_paths = diagnostics::DiagnosticPaths::system();
    let log_session = diagnostics::init_session_logging(&diag_paths)?;
    tracing::debug!(log_path = %log_session.path.display(), "session log initialized");
    let recovery_snapshot = Arc::new(ArcSwapOption::<ProjectSnapshot>::empty());
    diagnostics::install_panic_hook(diag_paths.clone(), Arc::clone(&recovery_snapshot));

    match command {
        Command::Render(args) => run_render(args, &recovery_snapshot),
        Command::Probe(args) => run_probe(&args),
        Command::Encoders(args) => run_encoders(&args),
        Command::Doctor(args) => run_doctor(&args, &diag_paths),
        Command::Bench(args) => bench::run_bench(&args),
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

fn run_doctor(args: &DoctorArgs, diag_paths: &diagnostics::DiagnosticPaths) -> Result<()> {
    let project = match &args.project {
        Some(path) => Some(
            kerframe_core::load_project_file(path)
                .with_context(|| format!("failed to load project {}", path.display()))?,
        ),
        None => None,
    };
    let report = diagnostics::build_diagnostic_bundle(
        &args.output,
        diag_paths,
        &diagnostics::DoctorBundleOptions {
            project: project.as_ref(),
            export_config: None,
            run_encoder_probe: !args.skip_encoder_probe,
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

fn run_render(args: RenderArgs, recovery_snapshot: &ArcSwapOption<ProjectSnapshot>) -> Result<()> {
    let output_path = args
        .output
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("output path must be valid UTF-8"))?
        .to_owned();
    let project = kerframe_core::load_project_file(&args.project)
        .with_context(|| format!("failed to load project {}", args.project.display()))?;
    recovery_snapshot.store(Some(Arc::new(ProjectSnapshot::new(0, project.clone()))));
    let project_dir = project_dir_for(&args.project);
    let gpu = RenderDevice::new_headless().context("failed to create headless wgpu device")?;
    diagnostics::log_startup_banner(&diagnostics::collect_startup_banner(false, Some(&gpu)));
    let codec_probe = begin_codec_probe(&gpu).ok();

    let codec = resolve_codec(args.codec, args.encoder.as_deref());
    let mut config = ExportConfig {
        output_path,
        codec,
        encoder: args.encoder,
        pixel_format: args.pixel_format.into(),
        extra_ffmpeg_args: args.extra_ffmpeg_args,
        ..ExportConfig::default()
    };
    if let Some(crf) = args.crf {
        config.rate_control = RateControl::Crf { value: crf };
    } else if let Some(bitrate_kbps) = args.bitrate {
        config.rate_control = RateControl::Vbr {
            bitrate_kbps,
            max_bitrate_kbps: None,
        };
    }
    if let Some(preset) = args.preset {
        config.preset = Some(preset);
    }

    tracing::info!(
        adapter = %gpu.info.name,
        backend = ?gpu.info.backend,
        device_type = ?gpu.info.device_type,
        driver = %gpu.info.driver,
        driver_info = %gpu.info.driver_info,
        "initialized headless GPU device"
    );
    let compositor = Compositor::new(&gpu.device).context("failed to initialize GPU compositor")?;
    let mut engine = MediaEngine::new()
        .with_project_dir(project_dir)
        .with_hardware_decode(!args.no_hardware_decode);

    let mut last_logged_stage = ExportStage::Idle;
    let mut next_log_percent = 10_u32;
    let mut on_status = |status: ExportStatus| {
        if status.stage != last_logged_stage {
            last_logged_stage = status.stage;
            tracing::info!(
                stage = ?status.stage,
                frames = status.frames_rendered,
                total_frames = status.total_frames,
                bottleneck = ?status.bottleneck,
                "export stage changed"
            );
        }
        if status.stage == ExportStage::Rendering {
            let percent = ((status.progress * 100.0).floor() as u32).min(100);
            if percent >= next_log_percent {
                tracing::info!(
                    progress_pct = percent,
                    frames = status.frames_rendered,
                    total_frames = status.total_frames,
                    fps = status.current_fps,
                    speed = status.speed,
                    eta_us = ?status.eta_us,
                    "export progress"
                );
                while next_log_percent <= percent {
                    next_log_percent = next_log_percent.saturating_add(10);
                }
            }
        }
    };

    let export_result = export_video(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut engine,
        None,
        &mut on_status,
    );
    compositor.clear_output_buffer_pool();
    let report = export_result.context("video render failed")?;
    // On success let the background probe finish so its cache survives short renders.
    if let Some(probe) = codec_probe
        && let Ok(codec_report) = probe.recv()
    {
        tracing::debug!(
            cache_hit = codec_report.from_cache,
            encoders = ?codec_report.encoders,
            decoders = ?codec_report.decoders,
            "native codec probe complete"
        );
    }
    let cache = engine.cache_stats();
    let decode = engine.decode_stats();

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
        .and_then(|receiver| receiver.recv().ok())
        .map_or_else(detect_encoders, |report| report.encoders);
    if args.json {
        let json =
            serde_json::to_string_pretty(&encoders).context("failed to serialize encoder list")?;
        println!("{json}");
        return Ok(());
    }
    for encoder in &encoders {
        let kind = match encoder.kind {
            kerframe_core::EncoderKind::Hardware => "hardware",
            kerframe_core::EncoderKind::Software => "software",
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

fn begin_codec_probe(gpu: &RenderDevice) -> std::io::Result<CodecProbeTask> {
    let identity = CodecProbeIdentity::new(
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
    );
    spawn_codec_probe(
        std::env::current_exe()?,
        identity,
        diagnostics::codec_cache_path(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
