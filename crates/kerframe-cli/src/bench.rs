//! Pipeline benchmark (`kerframe bench`): synthetic per-stage timings for `decode`, `upload`,
//! `composite`, `output` and `encode` at 1080p / 4K, plus a real-file pipelined export mode.

use kerframe_render::export::{native_video_spec, plan_export};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, BlendMode, CanvasSettings, Clip, ClipId,
    ColorMetadata, ColorSpace, EncoderInfo, EncoderSelection, EncoderSpeed, ExportConfig,
    ExportContainer, ExportPixelFormat, PixelFormat, Project, RateControl, RateControlKind,
    Rational, Track, TrackId, TrackKind, Transform, Vec2, online_asset,
};
use kerframe_media::{
    EncodeInputFrame, FrameProvider, FrameRequest, FrameSet, MediaEncoder, MediaEngine, MediaError,
    MoovPlacement, Plane, VideoFrame, asset_from_probe, probe_encoders_with_timeout,
    probe_file_isolated,
};
use kerframe_render::export::{ExportOptions, export_video_prefetched};
use kerframe_render::{BenchOutputFormat, Compositor, RenderDevice};
use serde::Serialize;

/// Resolution presets supported by `kerframe bench`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BenchResolution {
    #[value(name = "1080p")]
    P1080,
    #[value(name = "4k")]
    K4,
    Both,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq, Serialize)]
pub enum Scene {
    #[value(name = "1layer")]
    #[serde(rename = "1layer")]
    One,
    #[value(name = "2layer")]
    #[serde(rename = "2layer")]
    Two,
    #[serde(rename = "fx")]
    Fx,
}
impl BenchResolution {
    fn dimensions(self) -> &'static [(&'static str, u32, u32)] {
        match self {
            Self::P1080 => &[("1080p", 1920, 1080)],
            Self::K4 => &[("4k", 3840, 2160)],
            Self::Both => &[("1080p", 1920, 1080), ("4k", 3840, 2160)],
        }
    }
}

/// Output pixel formats supported by `kerframe bench`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BenchFormatArg {
    Nv12,
    Yuv420p,
    P010le,
    Yuv420p10le,
    Rgba8,
}

impl From<BenchFormatArg> for BenchOutputFormat {
    fn from(value: BenchFormatArg) -> Self {
        match value {
            BenchFormatArg::Nv12 => Self::Nv12,
            BenchFormatArg::Yuv420p => Self::Yuv420p,
            BenchFormatArg::P010le => Self::P010le,
            BenchFormatArg::Yuv420p10le => Self::Yuv420p10le,
            BenchFormatArg::Rgba8 => Self::Rgba8,
        }
    }
}

/// Hardware encoder speed profile used by the synthetic encode stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BenchEncoderSpeed {
    Fast,
    Quality,
}

impl From<BenchEncoderSpeed> for EncoderSpeed {
    fn from(value: BenchEncoderSpeed) -> Self {
        match value {
            BenchEncoderSpeed::Fast => Self::Fast,
            BenchEncoderSpeed::Quality => Self::Quality,
        }
    }
}

/// CLI arguments for `kerframe bench`.
#[derive(Debug, Args)]
pub struct BenchArgs {
    /// Preset resolution to benchmark (1080p, 4k, or both)
    #[arg(
        long,
        value_enum,
        conflicts_with_all = ["input", "project"],
        default_value_t = BenchResolution::Both
    )]
    pub resolution: BenchResolution,
    #[arg(
        long,
        value_enum,
        default_value_t = Scene::Two,
        conflicts_with_all = ["input", "project"]
    )]
    pub scene: Scene,
    /// Refresh the full cache, or probe only the named --encoder without writing the cache.
    #[arg(long)]
    pub fresh_probe: bool,
    /// Number of timed frames rendered per resolution / real input mode (ignored with --range)
    #[arg(long, default_value_t = 180)]
    pub frames: u32,
    /// Warmup frames rendered before measurement starts (all real and synthetic modes)
    #[arg(long, default_value_t = 16)]
    pub warmup: u32,
    /// Output format to read back in the output stage (and encoder input in input mode)
    #[arg(long, value_enum, default_value_t = BenchFormatArg::Nv12)]
    pub format: BenchFormatArg,
    /// Emit machine-readable JSON instead of the formatted summary table
    #[arg(long)]
    pub json: bool,
    /// Run the synthetic sequential benchmark (default when --input/--project is omitted)
    #[arg(long, conflicts_with_all = ["input", "project"])]
    pub synthetic: bool,
    /// Real media file for the pipelined decode → composite → encode benchmark
    #[arg(long, value_name = "FILE", conflicts_with = "project")]
    pub input: Option<PathBuf>,
    /// Real `.kerframe.json` project for the pipelined benchmark
    #[arg(long, value_name = "PROJECT", conflicts_with = "input")]
    pub project: Option<PathBuf>,
    /// Explicit encoder id (default: hardware-first auto selection, like export)
    #[arg(long, value_name = "ID")]
    pub encoder: Option<String>,
    /// Encoder speed profile for hardware split defaults
    #[arg(long, value_enum, default_value_t = BenchEncoderSpeed::Fast)]
    pub encoder_speed: BenchEncoderSpeed,
    /// Run the real input/project through the export pipeline (implied by --input/--project)
    #[arg(long)]
    pub pipelined: bool,
    /// Disable hardware video decoding in --input/--project mode
    #[arg(long)]
    pub no_hardware_decode: bool,
    /// Directory for temporary benchmark output files (default: system temp directory)
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
    /// Start of the benchmark range in microseconds (real input/project mode)
    #[arg(long, value_name = "US")]
    pub in_us: Option<i64>,
    /// End of the benchmark range in microseconds (real input/project mode)
    #[arg(long, value_name = "US")]
    pub out_us: Option<i64>,
    /// Benchmark range `START:END` in microseconds (real input/project mode)
    #[arg(long, value_name = "START:END", conflicts_with_all = ["in_us", "out_us"])]
    pub range: Option<String>,
}

/// Percentile latencies (milliseconds) for one pipeline stage.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct StagePercentiles {
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub mean_ms: f64,
}

/// Benchmark metrics for one resolution profile.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolutionBenchReport {
    pub label: String,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub warmup: u32,
    pub frame_bytes: usize,
    pub fps: f64,
    pub encoder: String,
    pub decode: StagePercentiles,
    pub upload: StagePercentiles,
    pub composite: StagePercentiles,
    pub output: StagePercentiles,
    pub gpu_wait: StagePercentiles,
    pub readback: StagePercentiles,
    pub encode_prepare: StagePercentiles,
    pub encode: StagePercentiles,
    pub encode_finalize_ms: f64,
    pub encode_total_ms: f64,
    pub encode_fps: f64,
    pub upload_copies_per_frame: f64,
    pub readback_copies_per_frame: f64,
    pub pcie_copies_per_frame: f64,
    pub upload_bytes_per_frame: f64,
    pub readback_bytes_per_frame: f64,
    pub pcie_bytes_per_frame: f64,
    pub render_total: StagePercentiles,
    pub render_fps: f64,
    pub pipelined_ceiling_fps: Option<f64>,
    pub encode_effective_ms: f64,
    pub pixel_format: String,
    pub paths: kerframe_render::FramePaths,
    pub invalid_gpu_samples: usize,
    pub timing_source: &'static str,
    pub scene: Scene,
    pub encode_warmup: u32,
    pub sequential_ms: f64,
}

/// Real-file pipelined benchmark result (overlapped decode, GPU composite and encode/mux).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PipelinedBenchReport {
    pub input: String,
    pub source_kind: &'static str,
    pub width: u32,
    pub height: u32,
    pub requested_frames: u32,
    pub warmup_frames: u32,
    pub frames: u64,
    pub fps: f64,
    pub measured_ms: f64,
    pub encoder: String,
    pub pixel_format: String,
    pub hardware_decode: bool,
    pub hardware_decode_requested: bool,
    pub decoder: String,
    pub decoder_fallback_reason: Option<String>,
    pub range_us: Option<[i64; 2]>,
    pub timing_source: &'static str,
    pub total_ms: f64,
    pub decode_ms: f64,
    pub composite_ms: f64,
    pub encode_ms: f64,
    pub finalize_ms: f64,
    pub decode: StagePercentiles,
    pub composite: StagePercentiles,
    pub gpu_composite: Option<StagePercentiles>,
    pub gpu_output: Option<StagePercentiles>,
    pub gpu_wait: StagePercentiles,
    pub readback: StagePercentiles,
    pub encode: StagePercentiles,
    pub frame_interval: StagePercentiles,
    pub upload_copies_per_frame: f64,
    pub readback_copies_per_frame: f64,
    pub pcie_copies_per_frame: f64,
    pub upload_bytes_per_frame: f64,
    pub readback_bytes_per_frame: f64,
    pub pcie_bytes_per_frame: f64,
    pub seeks: u64,
    pub decoded_frames: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub bottleneck: String,
}

/// Complete `kerframe bench` report across selected resolutions or one input file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BenchReport {
    pub render_path: &'static str,
    pub zero_copy_path: &'static str,
    pub fallback_reason: &'static str,
    pub output_tier: &'static str,
    pub adapter: String,
    pub backend: String,
    pub requested_format: String,
    pub format: String,
    pub mode: String,
    pub note: String,
    pub results: Vec<ResolutionBenchReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipelined: Option<PipelinedBenchReport>,
}

/// Executes `kerframe bench` using `args` and prints either JSON or a formatted table.
pub fn run_bench(args: &BenchArgs) -> Result<()> {
    if cfg!(debug_assertions) {
        eprintln!("WARNING: debug build — timings are not representative of release builds");
    }
    if let Some(dir) = &args.output_dir {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create output directory {}", dir.display()))?;
    }
    let format: BenchOutputFormat = args.format.into();
    let requested_range = resolve_range_args(args.range.as_deref(), args.in_us, args.out_us)?;
    let real_mode = args.input.is_some() || args.project.is_some();
    if !real_mode {
        if args.pipelined {
            anyhow::bail!("--pipelined requires --input or --project");
        }
        if args.no_hardware_decode {
            anyhow::bail!("--no-hardware-decode requires --input or --project");
        }
        if requested_range.is_some() {
            anyhow::bail!("--range/--in-us/--out-us require --input or --project");
        }
    }
    let report = if let Some(input) = &args.input {
        execute_pipelined_bench(
            RealBenchSource::Input(input),
            args.frames,
            args.warmup,
            format,
            args.encoder.as_deref(),
            args.encoder_speed.into(),
            args.no_hardware_decode,
            args.output_dir.as_deref(),
            args.fresh_probe,
            requested_range,
        )?
    } else if let Some(project) = &args.project {
        execute_pipelined_bench(
            RealBenchSource::Project(project),
            args.frames,
            args.warmup,
            format,
            args.encoder.as_deref(),
            args.encoder_speed.into(),
            args.no_hardware_decode,
            args.output_dir.as_deref(),
            args.fresh_probe,
            requested_range,
        )?
    } else {
        execute_bench_with_encoder(
            args.scene,
            args.resolution.dimensions(),
            args.frames,
            args.warmup,
            format,
            args.encoder.as_deref(),
            args.encoder_speed.into(),
            args.output_dir.as_deref(),
            args.fresh_probe,
        )?
    };
    if report.pipelined.as_ref().is_some_and(|p| p.frames < 60) || (!real_mode && args.frames < 60)
    {
        eprintln!("WARNING: fewer than 60 frames; startup and flush may dominate");
    }
    if args.json {
        let json =
            serde_json::to_string_pretty(&report).context("failed to serialize bench report")?;
        println!("{json}");
        return Ok(());
    }
    print!("{}", format_bench_report(&report));
    Ok(())
}

fn resolve_range_args(
    range: Option<&str>,
    in_us: Option<i64>,
    out_us: Option<i64>,
) -> Result<Option<(i64, i64)>> {
    if let Some(range) = range {
        let (start, end) = range
            .split_once(':')
            .or_else(|| range.split_once(".."))
            .context("--range expects START:END microseconds")?;
        let start = start
            .trim()
            .parse::<i64>()
            .context("invalid --range start")?;
        let end = end.trim().parse::<i64>().context("invalid --range end")?;
        anyhow::ensure!(
            start >= 0 && end > start,
            "--range requires 0 <= START < END"
        );
        return Ok(Some((start, end)));
    }
    match (in_us, out_us) {
        (Some(start), Some(end)) => {
            anyhow::ensure!(
                start >= 0 && end > start,
                "--in-us/--out-us require 0 <= IN < OUT"
            );
            Ok(Some((start, end)))
        }
        (None, None) => Ok(None),
        _ => anyhow::bail!("--in-us and --out-us must be provided together"),
    }
}

/// Runs the synthetic benchmark with an optional explicit encoder and speed profile.
fn execute_bench_with_encoder(
    scene: Scene,
    targets: &[(&str, u32, u32)],
    frames: u32,
    warmup: u32,
    format: BenchOutputFormat,
    explicit_encoder: Option<&str>,
    encoder_speed: EncoderSpeed,
    output_dir: Option<&Path>,
    fresh: bool,
) -> Result<BenchReport> {
    let frames = frames.max(1);
    let gpu = RenderDevice::new_benchmark().context("failed to initialize headless wgpu device")?;
    let compositor = Compositor::new(&gpu.device).context("failed to initialize compositor")?;
    let detected = if matches!(format, BenchOutputFormat::Rgba8) {
        vec![]
    } else {
        detect_encoder_candidates(&gpu, explicit_encoder, fresh)
    };
    execute_bench_on_gpu(
        scene,
        &gpu,
        &compositor,
        targets,
        frames,
        warmup,
        format,
        &detected,
        explicit_encoder,
        encoder_speed,
        output_dir,
    )
}

fn execute_bench_on_gpu(
    scene: Scene,
    gpu: &RenderDevice,
    compositor: &Compositor,
    targets: &[(&str, u32, u32)],
    frames: u32,
    warmup: u32,
    format: BenchOutputFormat,
    detected: &[EncoderInfo],
    explicit_encoder: Option<&str>,
    encoder_speed: EncoderSpeed,
    output_dir: Option<&Path>,
) -> Result<BenchReport> {
    let mut results = Vec::with_capacity(targets.len());
    for &(label, width, height) in targets {
        compositor.clear_output_buffer_pool();
        results.push(benchmark_single_resolution(
            scene,
            gpu,
            compositor,
            label,
            width,
            height,
            frames,
            warmup,
            format,
            detected,
            explicit_encoder,
            encoder_speed,
            output_dir,
        )?);
    }

    let paths = results.first().context("missing bench resolution")?.paths;
    let common = |field: fn(kerframe_render::FramePaths) -> &'static str| {
        if results.iter().all(|r| field(r.paths) == field(paths)) {
            field(paths)
        } else {
            "mixed"
        }
    };
    Ok(BenchReport {
        requested_format: format!("{format:?}").to_ascii_lowercase(),
        render_path: common(|p| p.render_path),
        zero_copy_path: common(|p| p.zero_copy_path),
        fallback_reason: common(|p| p.fallback_reason),
        output_tier: common(|p| p.output_tier),
        adapter: gpu.info.name.clone(),
        backend: format!("{:?}", gpu.info.backend),
        format: results.first().map_or_else(String::new, |r| {
            if results.iter().all(|e| e.pixel_format == r.pixel_format) {
                r.pixel_format.clone()
            } else {
                "mixed".into()
            }
        }),
        mode: "synthetic-sequential".to_owned(),
        note: format!(
            "Sequential passes. Encode includes flush. render_fps synchronizes each frame without K=3 overlap. GPU composite includes conversion, mips and draws. Output measures GPU compute or CPU time through map completion. GPU wait overlaps these stages. Readback measures only the mapped host copy.{}{}",
            if warmup == 0 {
                " One untimed pipeline probe runs with zero warmup."
            } else {
                ""
            },
            if scene == Scene::Fx {
                " fx is a 5-layer raster blend/transform stress scene with rounded borders; the raster path does not render ColorGrade/DualKawaseBlur yet."
            } else {
                ""
            }
        ),
        results,
        pipelined: None,
    })
}

fn detect_encoder_candidates(
    gpu: &RenderDevice,
    id: Option<&str>,
    fresh: bool,
) -> Vec<EncoderInfo> {
    if !fresh
        && kerframe_media::preload_codec_cache(
            &crate::codec_identity(gpu),
            &crate::diagnostics::codec_cache_path(),
        )
    {
        let cached = kerframe_media::detect_encoders();
        if id.is_some() || cached.iter().any(|info| info.available) {
            return cached;
        }
        return kerframe_media::detect_software_encoders();
    }

    let Ok(executable) = std::env::current_exe() else {
        return kerframe_media::detect_software_encoders();
    };
    if let Some(id) = id {
        return kerframe_media::probe_encoder_candidate(
            &executable,
            &id.trim().to_ascii_lowercase(),
            Duration::from_secs(5),
        )
        .into_iter()
        .collect();
    }
    if let Ok(task) = kerframe_media::spawn_codec_probe_with_refresh(
        executable.clone(),
        crate::codec_identity(gpu),
        crate::diagnostics::codec_cache_path(),
        fresh,
    ) && let Ok(report) = task.recv()
    {
        if report.encoders.iter().any(|info| info.available) {
            return report.encoders;
        }
        return kerframe_media::detect_software_encoders();
    }
    let fresh = probe_encoders_with_timeout(&executable, Duration::from_secs(5));
    if fresh.iter().any(|info| info.available) {
        fresh
    } else {
        kerframe_media::detect_software_encoders()
    }
}

fn bench_encoder_priority() -> &'static [&'static str] {
    &[
        "h264_nvenc",
        "hevc_nvenc",
        "h264_amf",
        "hevc_amf",
        "h264_qsv",
        "hevc_qsv",
        "h264_videotoolbox",
        "hevc_videotoolbox",
        "h264_vaapi",
        "hevc_vaapi",
        "h264_vulkan",
        "hevc_vulkan",
        "av1_nvenc",
        "av1_amf",
        "av1_qsv",
        "av1_videotoolbox",
        "av1_vaapi",
        "libx264",
        "libopenh264",
        "libx265",
        "libsvtav1",
    ]
}

fn source_pixel_candidates(format: BenchOutputFormat) -> &'static [ExportPixelFormat] {
    use ExportPixelFormat::*;
    match format {
        BenchOutputFormat::Rgba8 => &[],
        BenchOutputFormat::Nv12 => &[Nv12, Yuv420p],
        BenchOutputFormat::Yuv420p => &[Yuv420p, Nv12],
        BenchOutputFormat::P010le => &[P010le, Yuv420p10le],
        BenchOutputFormat::Yuv420p10le => &[Yuv420p10le, P010le],
    }
}
fn bench_format(pixel: ExportPixelFormat) -> BenchOutputFormat {
    match pixel {
        ExportPixelFormat::Nv12 => BenchOutputFormat::Nv12,
        ExportPixelFormat::P010le => BenchOutputFormat::P010le,
        ExportPixelFormat::Yuv420p => BenchOutputFormat::Yuv420p,
        ExportPixelFormat::Yuv420p10le => BenchOutputFormat::Yuv420p10le,
    }
}
fn fits_encoder(info: &EncoderInfo, width: u32, height: u32) -> bool {
    info.available
        && (info.capabilities.max_width == 0 || info.capabilities.max_width >= width)
        && (info.capabilities.max_height == 0 || info.capabilities.max_height >= height)
}

fn select_bench_encoder(
    detected: &[EncoderInfo],
    explicit: Option<&str>,
    width: u32,
    height: u32,
    format: BenchOutputFormat,
    speed: EncoderSpeed,
) -> Result<BenchEncoderSpec> {
    let candidates: Vec<&str> = match explicit {
        Some(id) => vec![id.trim()],
        None => bench_encoder_priority().to_vec(),
    };
    for id in candidates {
        if id.is_empty() {
            anyhow::bail!("encoder id must not be empty");
        }
        let Some(info) = detected
            .iter()
            .find(|info| info.id.eq_ignore_ascii_case(id))
        else {
            if explicit.is_some() {
                anyhow::bail!("unknown encoder '{id}'");
            }
            continue;
        };
        if !info.available {
            if explicit.is_some() {
                anyhow::bail!(
                    "encoder '{}' is unavailable: {}",
                    info.id,
                    info.reason.as_deref().unwrap_or("unknown reason")
                );
            }
            continue;
        }
        if !fits_encoder(info, width, height) {
            if explicit.is_some() {
                anyhow::bail!("encoder '{}' does not support {width}x{height}", info.id);
            }
            continue;
        }
        let Some(pixel_format) =
            source_pixel_candidates(format)
                .iter()
                .copied()
                .find(|candidate| {
                    info.capabilities.supported_pixel_formats.is_empty()
                        || info
                            .capabilities
                            .supported_pixel_formats
                            .contains(candidate)
                })
        else {
            if explicit.is_some() {
                anyhow::bail!(
                    "encoder '{}' does not support a pixel format for bench output {:?}",
                    info.id,
                    format
                );
            }
            continue;
        };
        return Ok(BenchEncoderSpec {
            id: info.id.clone(),
            pixel_format,
            speed,
        });
    }
    anyhow::bail!(
        "no available encoder fits {width}x{height} and bench output {format:?}; pass --encoder explicitly"
    )
}

struct BenchEncoderSpec {
    id: String,
    pixel_format: ExportPixelFormat,
    speed: EncoderSpeed,
}
struct BenchOutputGuard(PathBuf);

impl Drop for BenchOutputGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn benchmark_single_resolution(
    scene: Scene,
    gpu: &RenderDevice,
    compositor: &Compositor,
    label: &str,
    width: u32,
    height: u32,
    frames: u32,
    warmup: u32,
    format: BenchOutputFormat,
    detected: &[EncoderInfo],
    explicit_encoder: Option<&str>,
    encoder_speed: EncoderSpeed,
    output_dir: Option<&Path>,
) -> Result<ResolutionBenchReport> {
    let frames = frames.max(1);
    let (project, mut provider) =
        build_synthetic_scene(scene, width, height, frames.saturating_add(warmup));
    provider.phase_origin = warmup as usize;
    let fps = project.canvas.fps;
    let encode_choice = if matches!(format, BenchOutputFormat::Rgba8) {
        None
    } else {
        Some(
            select_bench_encoder(
                detected,
                explicit_encoder,
                width,
                height,
                format,
                encoder_speed,
            )
            .with_context(|| format!("failed to select encoder for {label} {width}x{height}"))?,
        )
    };
    let encoder_id = encode_choice.as_ref().map_or_else(
        || "n/a (compositor-only rgba8)".to_owned(),
        |choice| choice.id.clone(),
    );

    let temp_dir = std::env::temp_dir();
    let base_dir = output_dir.unwrap_or(temp_dir.as_path());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let safe_label: String = label
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    let path = base_dir.join(format!(
        "kerframe-bench-{}-{safe_label}-{width}x{height}-{stamp}.mp4",
        std::process::id()
    ));
    let encode_warmup = if warmup == 0 { 0 } else { warmup.max(28) };
    let spec = if let Some(choice) = &encode_choice {
        let config = bench_config(
            detected,
            choice,
            width,
            height,
            fps,
            path.to_str().context("invalid output path")?.to_owned(),
        )?;
        Some(native_video_spec(
            &plan_export(&project, &config)?,
            &config,
        )?)
    } else {
        None
    };
    let format = spec
        .as_ref()
        .map_or(format, |s| bench_format(s.pixel_format));
    let slots = if spec.is_some() { frames.min(8) } else { 1 } as usize;
    let mut ring = vec![Vec::new(); slots];
    let mut gpu_timing = true;
    for idx in 0..warmup.max(1) {
        let time_us = fps.frame_to_us_round(i64::from(idx));
        let slot = &mut ring[idx as usize % slots];
        let probe = compositor.benchmark_frame_stages(
            &gpu.device,
            &gpu.queue,
            &project,
            time_us,
            &mut provider,
            width,
            height,
            format,
            gpu_timing,
            std::mem::take(slot),
        )?;
        if idx == 0 {
            gpu_timing = !probe.invalid_gpu_sample
                && probe.timing_source != "cpu-wall"
                && !probe.composite.is_zero()
                && !probe.output.is_zero();
        }
        *slot = probe.data;
    }

    let count = frames as usize;
    let mut decode_ms = Vec::with_capacity(count);
    let mut upload_ms = Vec::with_capacity(count);
    let mut composite_ms = Vec::with_capacity(count);
    let mut output_ms = Vec::with_capacity(count);
    let mut gpu_wait_ms = Vec::with_capacity(count);
    let mut readback_ms = Vec::with_capacity(count);
    let mut compose_total_ms = Vec::with_capacity(count);

    let mut encode_prepare_ms = Vec::with_capacity(count);
    let mut encode_ms = Vec::with_capacity(count);
    let mut frame_bytes = 0_usize;
    let mut upload_copies_total = 0_u64;
    let mut readback_copies_total = 0_u64;
    let mut upload_bytes_total = 0_u64;
    let mut readback_bytes_total = 0_u64;
    let mut timing_source = "cpu-wall";
    let mut paths = kerframe_render::FramePaths::default();

    if warmup == 0 {
        compositor.clear_layer_cache();
    }
    let mut invalid_gpu_samples = 0;
    let render_wall = loop {
        let render_started = Instant::now();
        for idx in 0..frames {
            let frame_idx = warmup.saturating_add(idx);
            let time_us = fps.frame_to_us_round(i64::from(frame_idx));
            let started = Instant::now();
            let slot = &mut ring[motion_phase(idx as usize, slots)];
            let measured = compositor
                .benchmark_frame_stages(
                    &gpu.device,
                    &gpu.queue,
                    &project,
                    time_us,
                    &mut provider,
                    width,
                    height,
                    format,
                    gpu_timing,
                    std::mem::take(slot),
                )
                .with_context(|| format!("benchmark failed on {label} frame {idx}"))?;
            frame_bytes = measured.byte_len;
            upload_copies_total =
                upload_copies_total.saturating_add(u64::from(measured.upload_copies));
            readback_copies_total =
                readback_copies_total.saturating_add(u64::from(measured.readback_copies));
            upload_bytes_total = upload_bytes_total.saturating_add(measured.upload_bytes);
            readback_bytes_total = readback_bytes_total.saturating_add(measured.readback_bytes);
            let d = duration_ms(measured.decode);
            let u = duration_ms(measured.upload);
            let c = duration_ms(measured.composite);
            let o = duration_ms(measured.output);
            *slot = measured.data;
            paths = measured.paths;
            timing_source = measured.timing_source;
            decode_ms.push(d);
            upload_ms.push(u);
            gpu_wait_ms.push(duration_ms(measured.gpu_wait));
            readback_ms.push(duration_ms(measured.readback));
            invalid_gpu_samples += usize::from(measured.invalid_gpu_sample);
            composite_ms.push(c);
            output_ms.push(o);
            compose_total_ms.push(duration_ms(started.elapsed()));
        }
        let wall = render_started.elapsed();
        if !gpu_timing
            || (invalid_gpu_samples == 0
                && composite_ms.iter().any(|&v| v > 0.)
                && output_ms.iter().any(|&v| v > 0.))
        {
            break wall;
        }
        // Restart the whole pass so GPU and CPU samples never share a distribution.
        if invalid_gpu_samples == 0 {
            invalid_gpu_samples = count;
        }
        gpu_timing = false;
        compositor.clear_layer_cache();
        for samples in [
            &mut decode_ms,
            &mut upload_ms,
            &mut composite_ms,
            &mut output_ms,
            &mut gpu_wait_ms,
            &mut readback_ms,
            &mut compose_total_ms,
        ] {
            samples.clear();
        }
        upload_copies_total = 0;
        readback_copies_total = 0;
        upload_bytes_total = 0;
        readback_bytes_total = 0;
    };
    drop((project, provider));
    compositor.clear_layer_cache();

    let mut encode_finalize_ms = 0.0;
    let mut encode_total_ms = 0.0;
    let mut encode_fps = 0.0;
    let mut encode_wall = Duration::ZERO;
    if let Some(mut spec) = spec {
        let _guard = BenchOutputGuard(path.clone());
        let mut input = EncodeInputFrame::new(&spec)?;
        if encode_warmup > 0 {
            let warm_path = path.with_extension("warmup.mp4");
            let _warm_guard = BenchOutputGuard(warm_path.clone());
            spec.expected_frames = u64::from(encode_warmup);
            let mut warm = MediaEncoder::create_with_streams(
                &warm_path,
                Some(&spec),
                None,
                MoovPlacement::End,
            )?;
            for data in (0..)
                .map(|i| &ring[motion_phase(i, slots)])
                .take(encode_warmup as usize)
            {
                input.copy_from(data)?;
                warm.write_prepared_video(&mut input)?;
            }
            warm.finish()?;
        }
        spec.expected_frames = u64::from(frames);
        let mut encoder =
            MediaEncoder::create_with_streams(&path, Some(&spec), None, MoovPlacement::End)?;
        let samples = (0..).map(|i| &ring[motion_phase(i, slots)]);
        let pass_started = Instant::now();
        for data in samples.take(count) {
            let prep_started = Instant::now();
            input.copy_from(data)?;
            encode_prepare_ms.push(duration_ms(prep_started.elapsed()));
            let encode_started = Instant::now();
            encoder
                .write_prepared_video(&mut input)
                .context("benchmark encode failed")?;
            encode_ms.push(duration_ms(encode_started.elapsed()));
        }
        let finalize_started = Instant::now();
        encoder
            .finish()
            .context("benchmark encode finalize failed")?;
        encode_finalize_ms = duration_ms(finalize_started.elapsed());
        encode_wall = pass_started.elapsed();
        encode_total_ms = duration_ms(encode_wall);
        if encode_wall.as_secs_f64() > 0.0 {
            encode_fps = f64::from(frames) / encode_wall.as_secs_f64();
        }
    } else {
        encode_prepare_ms = vec![0.0; count];
        encode_ms = vec![0.0; count];
    }
    let render_fps = if render_wall.is_zero() {
        0.
    } else {
        f64::from(frames) / render_wall.as_secs_f64()
    };
    let total_wall = render_wall + encode_wall;
    let fps_measured = if total_wall.as_secs_f64() > 0.0 {
        f64::from(frames) / total_wall.as_secs_f64()
    } else {
        0.0
    };
    let frame_count = f64::from(frames);
    let upload_copies_per_frame = upload_copies_total as f64 / frame_count;
    let readback_copies_per_frame = readback_copies_total as f64 / frame_count;
    let upload_bytes_per_frame = upload_bytes_total as f64 / frame_count;
    let readback_bytes_per_frame = readback_bytes_total as f64 / frame_count;
    Ok(ResolutionBenchReport {
        label: label.to_owned(),
        width,
        height,
        frames,
        warmup,
        frame_bytes,
        fps: fps_measured,
        encoder: encoder_id,
        decode: compute_percentiles(&decode_ms),
        upload: compute_percentiles(&upload_ms),
        composite: compute_percentiles(&composite_ms),
        output: compute_percentiles(&output_ms),
        gpu_wait: compute_percentiles(&gpu_wait_ms),
        readback: compute_percentiles(&readback_ms),
        encode_prepare: compute_percentiles(&encode_prepare_ms),
        encode: compute_percentiles(&encode_ms),
        encode_finalize_ms,
        encode_total_ms,
        encode_fps,
        upload_copies_per_frame,
        readback_copies_per_frame,
        pcie_copies_per_frame: upload_copies_per_frame + readback_copies_per_frame,
        upload_bytes_per_frame,
        readback_bytes_per_frame,
        pcie_bytes_per_frame: upload_bytes_per_frame + readback_bytes_per_frame,
        render_total: compute_percentiles(&compose_total_ms),
        render_fps,
        pipelined_ceiling_fps: encode_choice.as_ref().map(|_| render_fps.min(encode_fps)),
        encode_effective_ms: encode_total_ms / frame_count,
        pixel_format: format!("{format:?}").to_ascii_lowercase(),
        timing_source,
        paths,
        invalid_gpu_samples,
        scene,
        encode_warmup: if encode_choice.is_some() {
            encode_warmup
        } else {
            0
        },
        sequential_ms: duration_ms(total_wall) / frame_count,
    })
}

enum RealBenchSource<'a> {
    Input(&'a Path),
    Project(&'a Path),
}

fn execute_pipelined_bench(
    source: RealBenchSource<'_>,
    frames: u32,
    warmup: u32,
    format: BenchOutputFormat,
    explicit_encoder: Option<&str>,
    encoder_speed: EncoderSpeed,
    no_hardware_decode: bool,
    output_dir: Option<&Path>,
    fresh: bool,
    requested_range: Option<(i64, i64)>,
) -> Result<BenchReport> {
    let _ = export_pixel_format(format)?;
    let requested_frames = frames.max(1);
    let warmup_frames = warmup;
    let has_explicit_range = requested_range.is_some();
    let (source_label, source_kind, width, height, fps, project, project_dir, initial_range) =
        match source {
            RealBenchSource::Input(input) => {
                let executable =
                    std::env::current_exe().context("failed to resolve benchmark executable")?;
                let probe = probe_file_isolated(&executable, input, Duration::from_secs(8))
                    .with_context(|| format!("failed to probe input {}", input.display()))?;
                anyhow::ensure!(
                    probe.kind == AssetKind::Video,
                    "--input requires a video asset, got {:?}",
                    probe.kind
                );
                let (mut width, mut height) = (probe.metadata.width, probe.metadata.height);
                if probe.metadata.rotation_deg.rem_euclid(180) == 90 {
                    std::mem::swap(&mut width, &mut height);
                }
                anyhow::ensure!(
                    width > 0 && height > 0 && width.is_multiple_of(2) && height.is_multiple_of(2),
                    "input video dimensions {width}x{height} must be positive and even"
                );
                let fps = probe.metadata.fps.unwrap_or(Rational::new(30, 1));
                anyhow::ensure!(fps.is_valid(), "input video has invalid fps");
                let project_dir = input
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf();
                let source_duration = probe.metadata.duration_us;
                let (clip_duration_us, range) = if let Some((start, end)) = requested_range {
                    anyhow::ensure!(start >= 0 && end > start, "invalid benchmark range");
                    if source_duration > 0 {
                        anyhow::ensure!(
                            end <= source_duration,
                            "--out-us {end} exceeds input duration {source_duration}"
                        );
                    }
                    let duration = if source_duration > 0 {
                        source_duration.max(end)
                    } else {
                        end
                    };
                    (duration.max(1), (start, end))
                } else {
                    let target_total = i64::from(warmup_frames.saturating_add(requested_frames));
                    let mut clip_duration = fps.frame_to_us_round(target_total).max(1);
                    while fps.frames_ceil(clip_duration) > target_total && clip_duration > 1 {
                        clip_duration -= 1;
                    }
                    if source_duration > 0 {
                        clip_duration = clip_duration.min(source_duration);
                    }
                    anyhow::ensure!(clip_duration > 0, "input video has zero duration");
                    (clip_duration, (0, clip_duration))
                };
                let asset =
                    asset_from_probe(AssetId::from("bench-input"), input, &project_dir, &probe);
                let asset_id = asset.id.clone();
                let mut project = Project::new(CanvasSettings {
                    width,
                    height,
                    fps,
                    sample_rate: 48_000,
                    color_space: ColorSpace::Bt709,
                });
                project.assets.insert(asset_id.clone(), Arc::new(asset));
                let clip = Arc::new(Clip::new_media(
                    ClipId::from("bench-clip"),
                    asset_id,
                    0,
                    0,
                    clip_duration_us,
                ));
                let mut track = Track::new(TrackId::from("bench-video"), TrackKind::Video, "Video");
                track.clips.push(clip);
                project.timeline.tracks = vec![Arc::new(track)];
                (
                    input.display().to_string(),
                    "input",
                    width,
                    height,
                    fps,
                    project,
                    project_dir,
                    Some(range),
                )
            }
            RealBenchSource::Project(project_path) => {
                let project =
                    kerframe_core::load_project_file(project_path).with_context(|| {
                        format!("failed to load project {}", project_path.display())
                    })?;
                let project_dir = project_path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf();
                let width = project.canvas.width;
                let height = project.canvas.height;
                let fps = project.canvas.fps;
                (
                    project_path.display().to_string(),
                    "project",
                    width,
                    height,
                    fps,
                    project,
                    project_dir,
                    requested_range,
                )
            }
        };

    let gpu =
        RenderDevice::new_benchmark().context("failed to initialize benchmark wgpu device")?;
    let compositor = Compositor::new(&gpu.device).context("failed to initialize compositor")?;
    let detected = detect_encoder_candidates(&gpu, explicit_encoder, fresh);
    let encode_choice = select_bench_encoder(
        &detected,
        explicit_encoder,
        width,
        height,
        format,
        encoder_speed,
    )
    .with_context(|| format!("failed to select encoder for {source_label} {width}x{height}"))?;

    let temp_dir = std::env::temp_dir();
    let base_dir = output_dir.unwrap_or(temp_dir.as_path());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let output_path = base_dir.join(format!(
        "kerframe-bench-{source_kind}-{}-{width}x{height}-{stamp}.mp4",
        std::process::id()
    ));
    let _guard = BenchOutputGuard(output_path.clone());
    let output_string = output_path
        .to_str()
        .context("benchmark output path must be valid UTF-8")?
        .to_owned();
    let mut config = bench_config(&detected, &encode_choice, width, height, fps, output_string)?;
    config.range = initial_range;
    if source_kind == "project" && initial_range.is_none() {
        let base_plan = plan_export(&project, &config)?;
        let target_total = i64::from(warmup_frames.saturating_add(requested_frames));
        if base_plan.total_frames > u64::try_from(target_total).unwrap_or(u64::MAX) {
            let start = base_plan.start_us;
            let mut end = start
                .saturating_add(fps.frame_to_us_round(target_total))
                .max(start.saturating_add(1));
            while fps.frames_ceil(end.saturating_sub(start)) > target_total && end > start + 1 {
                end -= 1;
            }
            config.range = Some((start, end));
        }
    }
    let plan = plan_export(&project, &config)?;
    let total_planned = plan.total_frames;
    anyhow::ensure!(
        u64::from(warmup_frames) < total_planned,
        "warmup ({warmup_frames} frames) leaves no measured frames (planned {total_planned})"
    );
    let requested_measured = total_planned - u64::from(warmup_frames);
    let range_us = [
        plan.start_us,
        plan.start_us.saturating_add(plan.duration_us),
    ];
    let video_spec = native_video_spec(&plan, &config)?;
    let output_pixel_format = video_spec.pixel_format.as_str().to_owned();

    let hardware_decode_requested = !no_hardware_decode;
    let options = ExportOptions {
        collect_frame_samples: true,
        gpu_timestamps: true,
        ..ExportOptions::default()
    };
    let report = export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        move || {
            MediaEngine::new()
                .with_project_dir(project_dir)
                .with_hardware_decode(hardware_decode_requested)
        },
        None,
        &options,
        &mut |_status| {},
    )
    .context("pipelined benchmark export failed")?;

    let (cache, decode) = report.source_stats.unwrap_or_default();
    let total_rendered = report.frames_rendered;
    let skip =
        usize::try_from((warmup_frames as u64).min(total_rendered.saturating_sub(1))).unwrap_or(0);
    let measured_frames = total_rendered.saturating_sub(skip as u64);
    anyhow::ensure!(measured_frames > 0, "benchmark produced no measured frames");
    let intervals = report.frame_intervals.get(skip..).unwrap_or(&[]);
    let intervals_ms: Vec<f64> = intervals.iter().map(|d| duration_ms(*d)).collect();
    let measured_ms: f64 = intervals_ms.iter().sum();
    let fps = if measured_ms > 0.0 {
        measured_frames as f64 * 1000.0 / measured_ms
    } else {
        f64::from(report.average_fps())
    };
    let samples = report.frame_samples.get(skip..).unwrap_or(&[]);
    let stage_stats = |f: fn(&kerframe_render::export::ExportFrameSample) -> Duration| {
        let values: Vec<f64> = samples.iter().map(|s| duration_ms(f(s))).collect();
        compute_percentiles(&values)
    };
    let optional_stats =
        |f: fn(&kerframe_render::export::ExportFrameSample) -> Option<Duration>| {
            let values: Vec<f64> = samples
                .iter()
                .filter_map(|s| f(s).map(duration_ms))
                .collect();
            compute_percentiles(&values)
        };
    let timing_source = if !samples.is_empty()
        && samples
            .iter()
            .all(|s| s.gpu_composite.is_some() && s.gpu_output.is_some())
    {
        "gpu-timestamps"
    } else {
        "cpu-wall"
    };
    let decode_stats = if samples.is_empty() {
        single_value_percentiles(duration_ms(report.timings.decode_average()))
    } else {
        stage_stats(|s| s.decode)
    };
    let composite_stats = if samples.is_empty() {
        single_value_percentiles(duration_ms(report.timings.composite_average()))
    } else {
        stage_stats(|s| s.composite)
    };
    let encode_stats = if samples.is_empty() {
        single_value_percentiles(duration_ms(report.timings.encode_average()))
    } else {
        stage_stats(|s| s.encode)
    };
    let readback_stats = stage_stats(|s| s.readback);
    let gpu_wait_stats = stage_stats(|s| s.gpu_wait);
    let (gpu_composite_stats, gpu_output_stats) = if timing_source == "gpu-timestamps" {
        (
            Some(optional_stats(|s| s.gpu_composite)),
            Some(optional_stats(|s| s.gpu_output)),
        )
    } else {
        (None, None)
    };
    let sample_count = samples.len() as f64;
    let upload_copies_per_frame = if sample_count > 0.0 {
        samples
            .iter()
            .map(|s| u64::from(s.upload_copies))
            .sum::<u64>() as f64
            / sample_count
    } else {
        report.timings.upload_copies as f64 / total_rendered.max(1) as f64
    };
    let readback_copies_per_frame = if sample_count > 0.0 {
        samples
            .iter()
            .map(|s| u64::from(s.readback_copies))
            .sum::<u64>() as f64
            / sample_count
    } else {
        report.timings.readback_copies as f64 / total_rendered.max(1) as f64
    };
    let upload_bytes_per_frame = if sample_count > 0.0 {
        samples.iter().map(|s| s.upload_bytes).sum::<u64>() as f64 / sample_count
    } else {
        report.timings.upload_bytes as f64 / total_rendered.max(1) as f64
    };
    let readback_bytes_per_frame = if sample_count > 0.0 {
        samples.iter().map(|s| s.readback_bytes).sum::<u64>() as f64 / sample_count
    } else {
        report.timings.readback_bytes as f64 / total_rendered.max(1) as f64
    };
    let decoder = if decode.video_decoder.is_empty() {
        "none".to_owned()
    } else {
        decode.video_decoder.to_owned()
    };
    let hardware_decode = !matches!(decoder.as_str(), "cpu" | "none");
    let bottleneck = if samples.is_empty() {
        format!("{:?}", report.timings.bottleneck())
    } else {
        let sum_duration = |f: fn(&kerframe_render::export::ExportFrameSample) -> Duration| {
            samples
                .iter()
                .map(f)
                .fold(Duration::ZERO, Duration::saturating_add)
        };
        let measured_timings = kerframe_render::export::ExportTimings {
            frames: measured_frames,
            decode_total: sum_duration(|s| s.decode),
            composite_total: sum_duration(|s| s.composite),
            encode_total: sum_duration(|s| s.encode),
            finalize_total: report.timings.finalize_total,
            audio_total: Duration::ZERO,
            upload_copies: samples.iter().map(|s| u64::from(s.upload_copies)).sum(),
            readback_copies: samples.iter().map(|s| u64::from(s.readback_copies)).sum(),
            upload_bytes: samples.iter().map(|s| s.upload_bytes).sum(),
            readback_bytes: samples.iter().map(|s| s.readback_bytes).sum(),
        };
        format!("{:?}", measured_timings.bottleneck())
    };
    let pipelined = PipelinedBenchReport {
        input: source_label,
        source_kind,
        width: report.width,
        height: report.height,
        requested_frames: if has_explicit_range {
            u32::try_from(requested_measured).unwrap_or(u32::MAX)
        } else {
            requested_frames
        },
        warmup_frames: u32::try_from(skip).unwrap_or(u32::MAX),
        frames: measured_frames,
        fps,
        measured_ms,
        encoder: report.encoder.clone(),
        pixel_format: output_pixel_format,
        hardware_decode,
        hardware_decode_requested: !no_hardware_decode,
        decoder,
        decoder_fallback_reason: decode.decoder_fallback_reason.map(str::to_owned),
        range_us: Some(range_us),
        timing_source,
        total_ms: duration_ms(report.elapsed),
        decode_ms: decode_stats.mean_ms,
        composite_ms: composite_stats.mean_ms,
        encode_ms: encode_stats.mean_ms,
        finalize_ms: duration_ms(report.timings.finalize_total),
        decode: decode_stats,
        composite: composite_stats,
        gpu_composite: gpu_composite_stats,
        gpu_output: gpu_output_stats,
        gpu_wait: gpu_wait_stats,
        readback: readback_stats,
        encode: encode_stats,
        frame_interval: compute_percentiles(&intervals_ms),
        upload_copies_per_frame,
        readback_copies_per_frame,
        pcie_copies_per_frame: upload_copies_per_frame + readback_copies_per_frame,
        upload_bytes_per_frame,
        readback_bytes_per_frame,
        pcie_bytes_per_frame: upload_bytes_per_frame + readback_bytes_per_frame,
        seeks: decode.seeks,
        decoded_frames: decode.frames_decoded,
        cache_hits: cache.hits,
        cache_misses: cache.misses,
        bottleneck,
    };

    Ok(BenchReport {
        requested_format: format!("{format:?}").to_ascii_lowercase(),
        render_path: report.paths.render_path,
        zero_copy_path: report.paths.zero_copy_path,
        fallback_reason: report.paths.fallback_reason,
        output_tier: report.paths.output_tier,
        adapter: gpu.info.name.clone(),
        backend: format!("{:?}", gpu.info.backend),
        format: pipelined.pixel_format.clone(),
        mode: format!("{source_kind}-pipelined"),
        note: "real export pipeline: decode worker → GPU composite/readback → native encoder/mux overlapped; warmup frames are rendered inside the pipeline and excluded from measured FPS/percentiles; source counters (decoded_frames/seeks/cache hits/misses) cover the whole export including warmup; finalize is included in total wall-clock".to_owned(),
        results: Vec::new(),
        pipelined: Some(pipelined),
    })
}

fn single_value_percentiles(ms: f64) -> StagePercentiles {
    StagePercentiles {
        p50_ms: ms,
        p95_ms: ms,
        p99_ms: ms,
        mean_ms: ms,
    }
}

fn export_pixel_format(format: BenchOutputFormat) -> Result<ExportPixelFormat> {
    match format {
        BenchOutputFormat::Nv12 => Ok(ExportPixelFormat::Nv12),
        BenchOutputFormat::P010le => Ok(ExportPixelFormat::P010le),
        BenchOutputFormat::Yuv420p => Ok(ExportPixelFormat::Yuv420p),
        BenchOutputFormat::Yuv420p10le => Ok(ExportPixelFormat::Yuv420p10le),
        BenchOutputFormat::Rgba8 => {
            anyhow::bail!(
                "--input supports only YUV bench formats (nv12, p010le, yuv420p, yuv420p10le)"
            )
        }
    }
}

fn bench_config(
    detected: &[EncoderInfo],
    encode_choice: &BenchEncoderSpec,
    width: u32,
    height: u32,
    fps: Rational,
    output_string: String,
) -> Result<ExportConfig> {
    let rate_control = input_rate_control(detected, &encode_choice.id, width, height, fps);
    let config = ExportConfig {
        output_path: output_string,
        container: ExportContainer::Mp4,
        codec: codec_for_encoder(&encode_choice.id).to_owned(),
        encoder_id: EncoderSelection::Specific(encode_choice.id.clone()),
        rate_control,
        pixel_format: encode_choice.pixel_format,
        encoder_speed: encode_choice.speed,
        include_audio: false,
        target_lufs: None,
        smart_cut: false,
        progressive_download: false,
        ..ExportConfig::default()
    };
    config
        .validate()
        .context("invalid benchmark export config")?;

    Ok(config)
}
fn input_rate_control(
    detected: &[EncoderInfo],
    encoder_id: &str,
    width: u32,
    height: u32,
    fps: Rational,
) -> RateControl {
    let Some(info) = detected
        .iter()
        .find(|info| info.id.eq_ignore_ascii_case(encoder_id))
    else {
        return RateControl::default();
    };
    let rates = &info.capabilities.supported_rate_controls;
    if rates.is_empty() || rates.contains(&RateControlKind::Crf) {
        return RateControl::Crf { crf: 18.0 };
    }
    let bitrate =
        (u128::from(width) * u128::from(height) * fps.num as u128 / fps.den as u128 / 12_800)
            .max(1_500);
    let bitrate_kbps = u32::try_from(bitrate).unwrap_or(u32::MAX);
    if rates.contains(&RateControlKind::Vbr) {
        RateControl::Vbr {
            target_kbps: bitrate_kbps,
            max_kbps: None,
        }
    } else if rates.contains(&RateControlKind::Cbr) {
        RateControl::Cbr { bitrate_kbps }
    } else {
        RateControl::Cqp { qp: 18 }
    }
}

fn codec_for_encoder(id: &str) -> &'static str {
    let lower = id.trim().to_ascii_lowercase();
    if lower.starts_with("hevc") || lower.starts_with("h265") || lower == "libx265" {
        "hevc"
    } else if lower.starts_with("av1") || lower.contains("svt") {
        "av1"
    } else {
        "h264"
    }
}

fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Computes `p50`, `p95`, `p99` and `mean` in milliseconds via linear interpolation.
pub fn compute_percentiles(samples_ms: &[f64]) -> StagePercentiles {
    if samples_ms.is_empty() {
        return StagePercentiles {
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            mean_ms: 0.0,
        };
    }
    let mut sorted: Vec<f64> = samples_ms
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .collect();
    if sorted.is_empty() {
        return StagePercentiles {
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            mean_ms: 0.0,
        };
    }
    sorted.sort_by(f64::total_cmp);
    let mean_ms = sorted.iter().sum::<f64>() / sorted.len() as f64;
    StagePercentiles {
        p50_ms: percentile_at(&sorted, 0.50),
        p95_ms: percentile_at(&sorted, 0.95),
        p99_ms: percentile_at(&sorted, 0.99),
        mean_ms,
    }
}

fn percentile_at(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = fraction.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let weight = pos - lo as f64;
        sorted[lo] * (1.0 - weight) + sorted[hi] * weight
    }
}

fn format_bench_report(report: &BenchReport) -> String {
    let mut out = format!(
        "Kerframe Bench | Adapter: {} ({}) | Format: {} | Mode: {} | {}\n",
        report.adapter, report.backend, report.format, report.mode, report.note
    );
    let _ = writeln!(
        out,
        "{} {} {} ({})",
        report.render_path, report.zero_copy_path, report.output_tier, report.fallback_reason
    );
    if report.requested_format != report.format {
        let _ = writeln!(
            out,
            "Requested {} | actual {}",
            report.requested_format, report.format
        );
    }
    for r in &report.results {
        let ceiling = r
            .pipelined_ceiling_fps
            .map_or_else(|| "n/a".to_owned(), |fps| format!("{fps:.2}"));
        let scene = match r.scene {
            Scene::One => "1layer",
            Scene::Two => "2layer",
            Scene::Fx => "fx",
        };
        let _ = writeln!(
            out,
            "\n[{} {}x{} | {} frames + {} warmup | {:.1} FPS | encoder {} | {} bytes/frame]",
            r.label, r.width, r.height, r.frames, r.warmup, r.fps, r.encoder, r.frame_bytes
        );
        let _ = writeln!(
            out,
            "  {} paths: {} {} {} ({})",
            r.label,
            r.paths.render_path,
            r.paths.zero_copy_path,
            r.paths.output_tier,
            r.paths.fallback_reason
        );
        let _ = writeln!(
            out,
            "  {scene} {} {} | render {:.2} FPS | pipeline ceiling {ceiling} FPS | encode effective {:.3}ms | sequential {:.3}ms",
            r.pixel_format, r.timing_source, r.render_fps, r.encode_effective_ms, r.sequential_ms
        );
        if r.invalid_gpu_samples > 0 {
            let _ = writeln!(
                out,
                "  Invalid GPU samples (full CPU rerun): {}",
                r.invalid_gpu_samples
            );
        }
        for (name, stats) in [
            ("decode", r.decode),
            ("upload", r.upload),
            ("composite", r.composite),
            ("output", r.output),
            ("gpu-wait", r.gpu_wait),
            ("readback", r.readback),
            ("encode-in", r.encode_prepare),
            ("encode-sub", r.encode),
            ("render", r.render_total),
        ] {
            let _ = writeln!(
                out,
                "  {name:<10} p50={:>7.3}ms  p95={:>7.3}ms  p99={:>7.3}ms  mean={:>7.3}ms",
                stats.p50_ms, stats.p95_ms, stats.p99_ms, stats.mean_ms
            );
        }
        let _ = writeln!(
            out,
            "  encode-total        {:.3}ms for {} frames + {} separate warmup ({:.1} FPS; finalize {:.3}ms)",
            r.encode_total_ms, r.frames, r.encode_warmup, r.encode_fps, r.encode_finalize_ms
        );
        let _ = writeln!(
            out,
            "  pcie copies/frame   {:.2} (upload {:.2}, readback {:.2})",
            r.pcie_copies_per_frame, r.upload_copies_per_frame, r.readback_copies_per_frame
        );
        let _ = writeln!(
            out,
            "  pcie bytes/frame    {:.1} MiB (upload {:.1} MiB, readback {:.1} MiB)",
            r.pcie_bytes_per_frame / (1024.0 * 1024.0),
            r.upload_bytes_per_frame / (1024.0 * 1024.0),
            r.readback_bytes_per_frame / (1024.0 * 1024.0)
        );
    }
    if let Some(p) = &report.pipelined {
        let range = p.range_us.map_or_else(
            || "full".to_owned(),
            |[start, end]| format!("{start}..{end} us"),
        );
        let fallback = p.decoder_fallback_reason.as_deref().unwrap_or("none");
        let _ = writeln!(
            out,
            "\n[{} {} | {}x{} | warmup {} + {}/{} measured/requested frames | {:.1} FPS | measured {:.1}ms | total {:.1}ms | encoder {} | {} | decoder {} (hw={}, requested_hw={}, fallback={}) | range {} | timing {}]",
            p.source_kind,
            p.input,
            p.width,
            p.height,
            p.warmup_frames,
            p.frames,
            p.requested_frames,
            p.fps,
            p.measured_ms,
            p.total_ms,
            p.encoder,
            p.pixel_format,
            p.decoder,
            p.hardware_decode,
            p.hardware_decode_requested,
            fallback,
            range,
            p.timing_source
        );
        let _ = writeln!(
            out,
            "  finalize={:.3}ms  bottleneck={}  pcie bytes/frame={:.1} MiB (upload {:.1} MiB, readback {:.1} MiB)",
            p.finalize_ms,
            p.bottleneck,
            p.pcie_bytes_per_frame / (1024.0 * 1024.0),
            p.upload_bytes_per_frame / (1024.0 * 1024.0),
            p.readback_bytes_per_frame / (1024.0 * 1024.0)
        );
        for (name, stats) in [
            ("decode", p.decode),
            ("composite", p.composite),
            ("gpu-wait", p.gpu_wait),
            ("readback", p.readback),
            ("encode-sub", p.encode),
            ("frame-int", p.frame_interval),
        ] {
            let _ = writeln!(
                out,
                "  {name:<13} p50={:>7.3}ms  p95={:>7.3}ms  p99={:>7.3}ms  mean={:>7.3}ms",
                stats.p50_ms, stats.p95_ms, stats.p99_ms, stats.mean_ms
            );
        }
        for (name, stats) in [
            ("gpu-composite", p.gpu_composite),
            ("gpu-output", p.gpu_output),
        ] {
            if let Some(stats) = stats {
                let _ = writeln!(
                    out,
                    "  {name:<13} p50={:>7.3}ms  p95={:>7.3}ms  p99={:>7.3}ms  mean={:>7.3}ms",
                    stats.p50_ms, stats.p95_ms, stats.p99_ms, stats.mean_ms
                );
            } else {
                let _ = writeln!(
                    out,
                    "  {name:<13} n/a (TIMESTAMP_QUERY unavailable; timing source {})",
                    p.timing_source
                );
            }
        }
        let _ = writeln!(
            out,
            "  pcie copies/frame: {:.2} (upload {:.2}, readback {:.2})",
            p.pcie_copies_per_frame, p.upload_copies_per_frame, p.readback_copies_per_frame
        );
        let _ = writeln!(
            out,
            "  source: decoded_frames={}  seeks={}  cache hits={}  misses={}",
            p.decoded_frames, p.seeks, p.cache_hits, p.cache_misses
        );
    }
    out
}

fn motion_phase(index: usize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = len - 1;
    last - (index % (2 * last)).abs_diff(last)
}
struct SyntheticBenchProvider {
    phase_origin: usize,
    bg_template: Vec<VideoFrame>,
    fg_template: VideoFrame,
}

impl FrameProvider for SyntheticBenchProvider {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
        let base = match request.asset.id.as_str() {
            "bg" => {
                let index =
                    ((request.target_pts_us.max(0) as u64 * 30 + 500_000) / 1_000_000) as usize;
                &self.bg_template
                    [motion_phase(index.abs_diff(self.phase_origin), self.bg_template.len())]
            }
            id if id.starts_with("fg") => &self.fg_template,
            _ => return Err(MediaError::AssetOffline(request.asset.id.clone())),
        };
        // Update PTS per requested timestamp so the VRAM cache exercises realistic per-frame churn.
        let mut frame = base.clone();
        frame.meta.pts_us = request.target_pts_us;
        Ok(FrameSet::single(frame))
    }
}

fn pattern(i: usize, width: u32, phase: usize) -> u8 {
    let w = width as usize;
    let x = (i % w + phase * 4) % w;
    let y = i / w;
    let hash = ((x + y * w) as u32).wrapping_mul(2654435761);
    (24 + 120 * x / w + 48 * ((x / 9 + y / 9) % 2) + (hash >> 27) as usize) as u8
}
fn build_synthetic_scene(
    scene: Scene,
    width: u32,
    height: u32,
    total_frames: u32,
) -> (Project, SyntheticBenchProvider) {
    let fps = Rational::new(30, 1);
    let duration_us = fps.frame_to_us_round(i64::from(total_frames.max(1)) + 1);
    let mut project = Project::new(CanvasSettings {
        width,
        height,
        fps,
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    });
    let bg_asset = Arc::new(online_asset(Asset::new(
        AssetId::from("bg"),
        AssetKind::Video,
        "synthetic_bg.yuv",
        "",
        AssetMetadata {
            width,
            height,
            duration_us,
            ..AssetMetadata::default()
        },
    )));
    let fg_w = (width / 2).max(2);
    let fg_h = (height / 2).max(2);
    let fg_asset = Arc::new(online_asset(Asset::new(
        AssetId::from("fg"),
        AssetKind::Video,
        "synthetic_fg.rgba",
        "",
        AssetMetadata {
            width: fg_w,
            height: fg_h,
            duration_us,
            ..AssetMetadata::default()
        },
    )));
    project.assets.insert(bg_asset.id.clone(), bg_asset);
    project.assets.insert(fg_asset.id.clone(), fg_asset);
    if scene == Scene::Fx {
        for id in ["fg-multiply", "fg-screen", "fg-add"] {
            let metadata = AssetMetadata {
                width: fg_w,
                height: fg_h,
                duration_us,
                ..AssetMetadata::default()
            };
            let asset = Arc::new(online_asset(Asset::new(
                AssetId::from(id),
                AssetKind::Video,
                format!("synthetic_{id}.rgba"),
                "",
                metadata,
            )));
            project.assets.insert(asset.id.clone(), asset);
        }
    }

    let bg_clip = Arc::new(Clip::new_media(
        ClipId::from("bg-clip"),
        AssetId::from("bg"),
        0,
        0,
        duration_us,
    ));
    let mut fg_clip = Clip::new_media(
        ClipId::from("fg-clip"),
        AssetId::from("fg"),
        0,
        0,
        duration_us,
    );
    fg_clip.transform = Transform {
        position: Animated::Static(Vec2::new(0.25, 0.2)),
        scale: Animated::Static(0.6),
        rotation: Animated::Static(12.0),
        anchor: Vec2::new(0.5, 0.5),
        opacity: Animated::Static(0.9),
        blend_mode: BlendMode::Normal,
    };

    let mut bg_track = Track::new(TrackId::from("t-bg"), TrackKind::Video, "BG");
    bg_track.clips.push(bg_clip);
    let mut fg_track = Track::new(TrackId::from("t-fg"), TrackKind::Video, "FG");
    fg_track.clips.push(Arc::new(fg_clip));
    let mut tracks = vec![Arc::new(bg_track)];
    if scene != Scene::One {
        tracks.push(Arc::new(fg_track));
    }
    if scene == Scene::Fx {
        let overlays = [
            (
                "fg-multiply",
                "t-fx-multiply",
                Vec2::new(-0.28, -0.18),
                0.55,
                -18.0,
                0.85,
                BlendMode::Multiply,
                0.28,
                0.04,
            ),
            (
                "fg-screen",
                "t-fx-screen",
                Vec2::new(0.30, -0.22),
                0.45,
                24.0,
                0.75,
                BlendMode::Screen,
                0.22,
                0.03,
            ),
            (
                "fg-add",
                "t-fx-add",
                Vec2::new(-0.10, 0.28),
                0.40,
                -35.0,
                0.65,
                BlendMode::Add,
                0.35,
                0.05,
            ),
        ];
        for (
            asset_id,
            track_id,
            position,
            scale,
            rotation,
            opacity,
            blend_mode,
            corner_radius,
            border_width,
        ) in overlays
        {
            let mut clip = Clip::new_media(
                ClipId::from(format!("{track_id}-clip")),
                AssetId::from(asset_id),
                0,
                0,
                duration_us,
            );
            clip.transform = Transform {
                position: Animated::Static(position),
                scale: Animated::Static(scale),
                rotation: Animated::Static(rotation),
                anchor: Vec2::new(0.5, 0.5),
                opacity: Animated::Static(opacity),
                blend_mode,
            };
            clip.layer_params.corner_radius = Animated::Static(corner_radius);
            clip.layer_params.border_width = Animated::Static(border_width);
            let mut track = Track::new(TrackId::from(track_id), TrackKind::Video, track_id);
            track.clips.push(Arc::new(clip));
            tracks.push(Arc::new(track));
        }
    }
    project.timeline.tracks = tracks;

    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    let stride = width as usize;
    let uv_stride = chroma_w as usize * 2;
    let y_base: Vec<_> = (0..stride * height as usize)
        .map(|i| pattern(i, width, 0))
        .collect();
    let uv_base: Vec<_> = (0..uv_stride * chroma_h as usize)
        .map(|i| 96 + pattern(i, width, 0) / 4)
        .collect();
    let bg_template = (0..8)
        .map(|phase| {
            let mut y_plane = y_base.clone();
            let mut uv_plane = uv_base.clone();
            for row in y_plane.chunks_exact_mut(stride) {
                row.rotate_left(phase * 4 % stride);
            }
            for row in uv_plane.chunks_exact_mut(uv_stride) {
                row.rotate_left((phase * 4) % uv_stride);
            }
            VideoFrame::new(
                width,
                height,
                PixelFormat::Nv12,
                vec![
                    Plane::new(y_plane, width as usize),
                    Plane::new(uv_plane, (chroma_w * 2) as usize),
                ],
                ColorMetadata::default(),
                0,
            )
        })
        .collect();
    let fg_bytes = (0..fg_w as usize * fg_h as usize)
        .flat_map(|i| {
            let v = pattern(i, fg_w, 3);
            [v, 255 - v, v.rotate_left(2), 200]
        })
        .collect::<Vec<u8>>();
    let fg_template = VideoFrame::rgba8(fg_w, fg_h, fg_bytes, ColorMetadata::default(), 0);

    (
        project,
        SyntheticBenchProvider {
            phase_origin: 0,
            bg_template,
            fg_template,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_reverses_without_jumps() {
        assert_eq!(motion_phase(42, 1), 0);
        assert_eq!(
            (0..15).map(|i| motion_phase(i, 8)).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4, 5, 6, 7, 6, 5, 4, 3, 2, 1, 0]
        );
    }
    #[test]
    fn animated_scene_has_detail_and_motion() {
        let (_, provider) = build_synthetic_scene(Scene::One, 64, 32, 8);
        let y = |i: usize| provider.bg_template[i].plane(0).expect("luma").data;
        assert!(y(0).windows(2).any(|p| p[0] != p[1]));
        assert_ne!(y(0), y(1));
        for plane in 0..2 {
            let a = provider.bg_template[0].plane(plane).expect("plane");
            let b = provider.bg_template[1].plane(plane).expect("plane");
            assert_eq!(&a.data[4..64], &b.data[..60]);
        }
    }
    #[test]
    fn pixel_candidates_preserve_depth_and_prefer_exact_layout() {
        use ExportPixelFormat::*;
        for (requested, alternate) in [
            (Nv12, Yuv420p),
            (Yuv420p, Nv12),
            (P010le, Yuv420p10le),
            (Yuv420p10le, P010le),
        ] {
            assert_eq!(
                source_pixel_candidates(bench_format(requested)),
                &[requested, alternate]
            );
            assert_eq!(
                export_pixel_format(bench_format(requested)).ok(),
                Some(requested)
            );
        }
        assert!(source_pixel_candidates(BenchOutputFormat::Rgba8).is_empty());
    }
    #[test]
    fn percentile_computation_handles_sorted_and_unsorted_samples() {
        let empty = compute_percentiles(&[]);
        assert_eq!(empty.p50_ms, 0.0);
        assert_eq!(empty.p99_ms, 0.0);

        let single = compute_percentiles(&[4.2]);
        assert!((single.p50_ms - 4.2).abs() < 1e-9);
        assert!((single.p99_ms - 4.2).abs() < 1e-9);

        let samples: Vec<f64> = (1..=100).rev().map(f64::from).collect();
        let stats = compute_percentiles(&samples);
        assert!((stats.p50_ms - 50.5).abs() < 1e-9);
        assert!((stats.p95_ms - 95.05).abs() < 1e-9);
        assert!((stats.p99_ms - 99.01).abs() < 1e-9);
        assert!((stats.mean_ms - 50.5).abs() < 1e-9);
    }

    #[test]
    fn execute_bench_produces_positive_timings_and_fps() {
        let Ok(gpu) = RenderDevice::new_headless() else {
            return;
        };
        let compositor = Compositor::new(&gpu.device).expect("compositor");
        let detected = kerframe_media::detect_software_encoders();
        let report = execute_bench_on_gpu(
            Scene::Two,
            &gpu,
            &compositor,
            &[("320x180", 320, 180)],
            4,
            0,
            BenchOutputFormat::Nv12,
            &detected,
            None,
            EncoderSpeed::Fast,
            None,
        )
        .expect("bench must succeed on headless GPU");
        assert_eq!(report.results.len(), 1);
        let entry = &report.results[0];
        assert_eq!(entry.width, 320);
        assert_eq!(entry.height, 180);
        assert!(entry.readback.mean_ms > 0.);
        assert!(entry.gpu_wait.mean_ms > 0.);
        assert!(entry.output.mean_ms >= entry.gpu_wait.mean_ms);
        let table = format_bench_report(&report);
        let header = table
            .find(&format!("[{} ", entry.label))
            .expect("resolution header");
        let paths = table
            .find(&format!("{} paths:", entry.label))
            .expect("resolution paths");
        assert!(header < paths);
        let json = serde_json::to_value(&report).expect("serialized report");
        assert_eq!(
            json["results"][0]["paths"]["output_tier"],
            report.output_tier
        );
        assert_eq!(json["requested_format"], "nv12");
        assert_eq!(entry.frames, 4);
        assert_eq!(entry.encode_warmup, 0);
        assert_eq!(entry.frame_bytes, 320 * 180 * 3 / 2);
        assert!(entry.fps.is_finite() && entry.fps > 0.0);
        assert!(!entry.encoder.is_empty());
        assert!(entry.composite.p50_ms > 0.0 && entry.output.p50_ms > 0.0);
        assert!((entry.sequential_ms - 1000. / entry.fps).abs() < 1e-6);
        assert!((entry.encode_effective_ms - 1000. / entry.encode_fps).abs() < 1e-6);
        assert!(entry.encode.p50_ms > 0.0);
        assert!(entry.encode_total_ms > 0.0);
        assert!(entry.encode_fps > 0.0);
        assert!(entry.pcie_copies_per_frame > 0.0);
        assert!(entry.render_total.p50_ms > 0.0);
        assert!(entry.render_total.p99_ms >= entry.render_total.p50_ms);
    }

    #[test]
    fn encoder_selection_prefers_hardware_and_respects_explicit_id() {
        let caps = |formats: Vec<ExportPixelFormat>| kerframe_core::EncoderCapabilities {
            supported_pixel_formats: formats,
            max_width: 4096,
            max_height: 4096,
            ..kerframe_core::EncoderCapabilities::default()
        };
        let detected = vec![
            EncoderInfo {
                id: "h264_nvenc".to_owned(),
                codec: "h264".to_owned(),
                kind: kerframe_core::EncoderKind::Hardware,
                available: true,
                reason: None,
                measured_ms: Some(1.0),
                capabilities: caps(vec![ExportPixelFormat::Nv12, ExportPixelFormat::Yuv420p]),
            },
            EncoderInfo {
                id: "libopenh264".to_owned(),
                codec: "h264".to_owned(),
                kind: kerframe_core::EncoderKind::Software,
                available: true,
                reason: None,
                measured_ms: Some(1.0),
                capabilities: caps(vec![ExportPixelFormat::Yuv420p]),
            },
        ];
        let mut bitrate = detected[0].clone();
        bitrate.capabilities.supported_rate_controls = vec![RateControlKind::Cbr];
        for (fps, expected) in [
            (Rational::new(60, 1), 9720),
            (Rational::new(30000, 1001), 4855),
        ] {
            assert_eq!(
                input_rate_control(std::slice::from_ref(&bitrate), &bitrate.id, 1920, 1080, fps),
                RateControl::Cbr {
                    bitrate_kbps: expected
                }
            );
        }
        let auto = select_bench_encoder(
            &detected,
            None,
            1920,
            1080,
            BenchOutputFormat::Nv12,
            EncoderSpeed::Fast,
        )
        .expect("hardware encoder selected");
        assert_eq!(auto.id, "h264_nvenc");
        assert_eq!(auto.pixel_format, ExportPixelFormat::Nv12);

        let explicit = select_bench_encoder(
            &detected,
            Some("libopenh264"),
            1920,
            1080,
            BenchOutputFormat::Nv12,
            EncoderSpeed::Fast,
        )
        .expect("explicit software encoder selected");
        assert_eq!(explicit.id, "libopenh264");
        assert_eq!(explicit.pixel_format, ExportPixelFormat::Yuv420p);
    }
}
