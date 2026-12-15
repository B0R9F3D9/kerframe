//! `kerframe` command-line composition root: global allocator, tracing setup, CLI subcommands
//! (`render`, `probe`, `encoders`), export orchestration and (later) GUI/MCP wiring.
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use kerframe_core::{ExportConfig, ExportPixelFormat, ExportStage, ExportStatus, RateControl};
use kerframe_media::{MediaEngine, detect_encoders, probe_file};
use kerframe_render::{Compositor, RenderDevice, export_video};
use mimalloc::MiMalloc;
use tracing_subscriber::EnvFilter;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[derive(Debug, Parser)]
#[command(
    name = "kerframe",
    version,
    about = "Kerframe headless renderer, media probe and encoder diagnostics"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Render a `.kerframe.json` project to a video file through the GPU compositor and ffmpeg
    Render(RenderArgs),
    /// Probe a media file, image sequence or directory with ffprobe and print JSON metadata
    Probe(ProbeArgs),
    /// Detect which FFmpeg encoders work on this machine with a real one-frame test
    Encoders(EncodersArgs),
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
    /// Encoder preset (for example medium or fast)
    #[arg(long)]
    preset: Option<String>,
    /// Target output pixel format (yuv420p or yuv420p10le)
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
    Yuv420p,
    Yuv420p10le,
}

impl From<PixelFormatArg> for ExportPixelFormat {
    fn from(value: PixelFormatArg) -> Self {
        match value {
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

fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    match cli.command {
        Command::Render(args) => run_render(args),
        Command::Probe(args) => run_probe(&args),
        Command::Encoders(args) => run_encoders(&args),
    }
}

fn run_render(args: RenderArgs) -> Result<()> {
    let output_path = args
        .output
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("output path must be valid UTF-8"))?
        .to_owned();
    let project = kerframe_core::load_project_file(&args.project)
        .with_context(|| format!("failed to load project {}", args.project.display()))?;
    let project_dir = project_dir_for(&args.project);
    log_tool_version("ffmpeg");
    log_tool_version("ffprobe");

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
    }
    if let Some(preset) = args.preset {
        config.preset = Some(preset);
    }

    let gpu = RenderDevice::new_headless().context("failed to create headless wgpu device")?;
    tracing::info!(
        adapter = %gpu.info.name,
        backend = ?gpu.info.backend,
        "render device ready"
    );
    let compositor =
        Compositor::new(&gpu.device).context("failed to build GPU compositor pipelines")?;
    let mut provider = MediaEngine::new()
        .with_project_dir(&project_dir)
        .with_hardware_decode(!args.no_hardware_decode);

    let mut last_stage: Option<ExportStage> = None;
    let mut last_decile = 0_u32;
    let mut on_status = |status: ExportStatus| {
        if last_stage != Some(status.stage) {
            last_stage = Some(status.stage);
            last_decile = 0;
            tracing::info!(
                stage = ?status.stage,
                frames = status.frames_rendered,
                total_frames = status.total_frames,
                progress = status.progress,
                fps = status.current_fps,
                speed = status.speed,
                bottleneck = ?status.bottleneck,
                error = status.error.as_deref(),
                "export status"
            );
        } else if status.stage == ExportStage::Rendering {
            let decile = (status.progress * 10.0).floor().clamp(0.0, 10.0) as u32;
            if decile > last_decile {
                last_decile = decile;
                tracing::info!(
                    progress = status.progress,
                    frames = status.frames_rendered,
                    total_frames = status.total_frames,
                    fps = status.current_fps,
                    speed = status.speed,
                    eta_us = ?status.eta_us,
                    bottleneck = ?status.bottleneck,
                    "export progress"
                );
            }
        }
    };

    let export_result = export_video(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut provider,
        None,
        &mut on_status,
    );
    // Release idle output/staging/work GPU buffers once the export has drained both on success
    // and on failure (the CLI process may stay alive for diagnostics or future ExportService).
    compositor.clear_output_buffer_pool();
    let report =
        export_result.with_context(|| format!("failed to export {}", args.output.display()))?;

    tracing::info!(
        output = %report.output_path,
        encoder = %report.encoder,
        width = report.width,
        height = report.height,
        frames = report.frames_rendered,
        elapsed_ms = report.elapsed.as_secs_f64() * 1000.0,
        fps = report.average_fps(),
        decode_total_ms = report.timings.decode_total.as_secs_f64() * 1000.0,
        decode_avg_ms = report.timings.decode_average().as_secs_f64() * 1000.0,
        composite_total_ms = report.timings.composite_total.as_secs_f64() * 1000.0,
        composite_avg_ms = report.timings.composite_average().as_secs_f64() * 1000.0,
        encode_total_ms = report.timings.encode_total.as_secs_f64() * 1000.0,
        encode_avg_ms = report.timings.encode_average().as_secs_f64() * 1000.0,
        bottleneck = ?report.timings.bottleneck(),
        ffmpeg_args = %report.ffmpeg_args.join(" "),
        "export finished"
    );

    Ok(())
}

fn run_probe(args: &ProbeArgs) -> Result<()> {
    let probe = probe_file(&args.path)
        .with_context(|| format!("failed to probe {}", args.path.display()))?;
    let json = serde_json::to_string_pretty(&probe).context("failed to serialize probe result")?;
    println!("{json}");
    Ok(())
}

fn run_encoders(args: &EncodersArgs) -> Result<()> {
    let encoders = detect_encoders();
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

/// Logs the first line of `<tool> -version` into the diagnostic journal (ARCHITECTURE.md 5.2).
/// Missing tools are reported as a warning; the subsequent export/probe call surfaces the
/// actionable typed error.
fn log_tool_version(tool: &str) {
    match ProcessCommand::new(tool).arg("-version").output() {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let version = stdout.lines().next().unwrap_or("").trim();
            if version.is_empty() {
                tracing::warn!(tool, "tool reported an empty version string");
            } else {
                tracing::info!(tool, version, "tool version");
            }
        }
        Ok(output) => {
            tracing::warn!(
                tool,
                status = %output.status,
                "tool -version exited with a non-zero status"
            );
        }
        Err(error) => {
            tracing::warn!(tool, error = %error, "failed to query tool version");
        }
    }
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
        let Command::Render(args) = cli.command else {
            panic!("expected render subcommand");
        };
        assert_eq!(args.project, PathBuf::from("project.kerframe.json"));
        assert_eq!(args.output, PathBuf::from("out.mp4"));
        assert_eq!(args.codec, None);
        assert_eq!(args.encoder, None);
        assert_eq!(args.crf, None);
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
        let Command::Render(args) = cli.command else {
            panic!("expected render subcommand");
        };
        assert_eq!(args.codec.as_deref(), Some("hevc"));
        assert_eq!(args.encoder.as_deref(), Some("hevc_videotoolbox"));
        assert_eq!(args.crf, Some(21.5));
        assert_eq!(args.preset.as_deref(), Some("fast"));
        assert_eq!(args.pixel_format, PixelFormatArg::Yuv420p10le);
        assert!(args.no_hardware_decode);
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
