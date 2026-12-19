//! Command-line entrypoint for the `kerframe` NLE binary (`render`, `probe`, `encoders`,
//! `doctor`, `bench` and isolated `--internal-*` self-spawn probe workers).

mod bench;
mod diagnostics;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use kerframe_core::{
    ArcSwapOption, AudioCodec, EncoderSelection, EncoderSpeed, ExportConfig, ExportContainer,
    ExportPixelFormat, ExportStage, ExportStatus, ProjectSnapshot, RateControl,
};
use kerframe_media::{
    CodecProbeIdentity, CodecProbeTask, INTERNAL_WORKER_JSON_PREFIX, MediaEngine,
    configure_internal_worker_process, decoder_candidate_ids, detect_decoder_candidate,
    detect_encoder_candidate, detect_encoder_candidate_with_device, detect_encoders,
    encoder_candidate_ids, preload_codec_cache, probe_file, probe_file_isolated, spawn_codec_probe,
};
use kerframe_render::{Compositor, ExportOptions, RenderDevice, export_video_prefetched};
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
    /// Target video VBR bitrate in kbps (compatible with both LGPL and hardware encoders)
    #[arg(long, conflicts_with = "crf")]
    bitrate: Option<u32>,
    /// Encoder preset (for example medium or fast)
    #[arg(long)]
    preset: Option<String>,
    /// Target output pixel format (yuv420p, yuv420p10le, nv12, or p010le)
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
    /// Hardware encoder speed profile (fast or quality)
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
        Command::Editor(args) => run_editor(args, &recovery_snapshot),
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

fn run_editor(
    args: EditorArgs,
    recovery_snapshot: &Arc<ArcSwapOption<ProjectSnapshot>>,
) -> Result<()> {
    let (project, project_dir) = match &args.project {
        Some(path) => {
            let project = kerframe_core::load_project_file(path)
                .with_context(|| format!("failed to load project {}", path.display()))?;
            (project, Some(project_dir_for(path)))
        }
        None => (
            kerframe_core::Project::new(kerframe_core::CanvasSettings::default()),
            None,
        ),
    };
    let audio_project = project.clone();
    let audio_dir = project_dir.clone();
    let playback_factory: kerframe_ui::app::PlaybackFactory = Box::new(move || {
        #[cfg(feature = "playback")]
        {
            kerframe_cli::project_playback(Arc::new(audio_project), audio_dir)
                .map_err(|error| error.to_string())
        }
        #[cfg(not(feature = "playback"))]
        {
            let _ = (audio_project, audio_dir);
            Err("audio playback feature is disabled".to_owned())
        }
    });
    tracing::info!(
        project = ?args.project,
        "opening native editor window"
    );
    let options = kerframe_ui::app::EditorOptions {
        project,
        project_dir,
        playback: None,
        playback_error: None,
    };
    kerframe_ui::app::run_editor_with_init(
        options,
        Some(playback_factory),
        Some(Arc::clone(recovery_snapshot)),
    )
    .map_err(|error| anyhow::anyhow!("editor failed: {error}"))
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

fn parse_encoder_options(
    legacy: &[String],
    options: &[String],
) -> Result<BTreeMap<String, String>> {
    fn option_key(key: &str) -> Result<String> {
        let key = key.trim().trim_start_matches('-').trim_end_matches(":v");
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
        kerframe_core::load_project_file(&args.project)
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
    let export_options = ExportOptions::default();
    let audio = kerframe_cli::start_export_audio(
        project,
        project_dir.clone(),
        &config,
        export_options.cancel.clone(),
    )?;
    if config.encoder_id.is_auto_hw()
        && !cache_warm
        && let Some(probe) = codec_probe.take()
    {
        // Auto-selection requires the isolated probe snapshot on a cold cache;
        // never fall back to in-process encoder probing from the render path.
        let _ = probe.recv();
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
    let allow_hw = !args.no_hardware_decode;
    let provider = move || {
        MediaEngine::new()
            .with_project_dir(project_dir)
            .with_hardware_decode(allow_hw)
    };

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

fn begin_codec_probe(gpu: &RenderDevice) -> std::io::Result<(CodecProbeTask, bool)> {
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
    let cache_path = diagnostics::codec_cache_path();
    let warm = preload_codec_cache(&identity, &cache_path);
    let task = spawn_codec_probe(std::env::current_exe()?, identity, cache_path)?;
    Ok((task, warm))
}

#[cfg(test)]
mod tests {
    use super::*;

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
