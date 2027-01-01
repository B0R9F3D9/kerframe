//! Pipeline benchmark (`kerframe bench`): synthetic per-stage timings for `decode`, `upload`,
//! `composite`, `output` and `encode` at 360p / 1080p / 4K, plus a real-file pipelined export mode.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use kerframe_core::export::EncoderSpeed;
use kerframe_render::BenchOutputFormat;
use serde::Serialize;

mod encoder;
mod pipelined;
mod report;
mod synthetic;
#[cfg(test)]
mod tests;

use crate::bench::pipelined::{RealBenchSource, execute_pipelined_bench};
use crate::bench::report::format_bench_report;
use crate::bench::synthetic::execute_bench_with_encoder;

/// Resolution presets supported by `kerframe bench`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum BenchResolution {
    #[value(name = "360p")]
    P360,
    #[value(name = "1080p")]
    P1080,
    #[value(name = "4k")]
    K4,
    Both,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq, Serialize)]
pub(crate) enum Scene {
    #[value(name = "1layer")]
    #[serde(rename = "1layer")]
    One,
    #[value(name = "2layer")]
    #[serde(rename = "2layer")]
    Two,
    #[value(name = "fx")]
    Fx,
}
impl BenchResolution {
    fn dimensions(self) -> &'static [(&'static str, u32, u32)] {
        match self {
            Self::P360 => &[("360p", 640, 360)],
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
    Yuv422p10le,
    Rgba8,
}

impl From<BenchFormatArg> for BenchOutputFormat {
    fn from(value: BenchFormatArg) -> Self {
        match value {
            BenchFormatArg::Nv12 => Self::Nv12,
            BenchFormatArg::Yuv420p => Self::Yuv420p,
            BenchFormatArg::P010le => Self::P010le,
            BenchFormatArg::Yuv420p10le => Self::Yuv420p10le,
            BenchFormatArg::Yuv422p10le => Self::Yuv422p10le,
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
pub(crate) struct BenchArgs {
    /// Preset resolution to benchmark (360p, 1080p, 4k, or both for 1080p and 4k)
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
pub(crate) struct StagePercentiles {
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub mean_ms: f64,
}

/// Benchmark metrics for one resolution profile.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ResolutionBenchReport {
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
pub(crate) struct PipelinedBenchReport {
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
pub(crate) struct BenchReport {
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
pub(crate) fn run_bench(args: &BenchArgs) -> Result<()> {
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
