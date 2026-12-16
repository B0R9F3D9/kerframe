//! Synthetic GPU compositor benchmark (`kerframe bench`): measures `decode`, `composite` and
//! `output` stages at 1080p / 4K with p50 / p95 / p99 latencies and effective throughput FPS.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, BlendMode, CanvasSettings, Clip, ClipId,
    ColorMetadata, ColorSpace, PixelFormat, Project, Rational, Track, TrackId, TrackKind,
    Transform, Vec2, online_asset,
};
use kerframe_media::{
    FrameOffsets, FrameProvider, FrameRequest, FrameSet, MediaError, Plane, VideoFrame,
};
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

/// CLI arguments for `kerframe bench`.
#[derive(Debug, Args)]
pub struct BenchArgs {
    /// Preset resolution to benchmark (1080p, 4k, or both)
    #[arg(long, value_enum, default_value_t = BenchResolution::Both)]
    pub resolution: BenchResolution,
    /// Number of timed frames rendered per resolution
    #[arg(long, default_value_t = 30)]
    pub frames: u32,
    /// Warmup frames rendered before measurement starts
    #[arg(long, default_value_t = 3)]
    pub warmup: u32,
    /// Output format to read back in the output stage
    #[arg(long, value_enum, default_value_t = BenchFormatArg::Nv12)]
    pub format: BenchFormatArg,
    /// Emit machine-readable JSON instead of the formatted summary table
    #[arg(long)]
    pub json: bool,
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
    pub decode: StagePercentiles,
    pub composite: StagePercentiles,
    pub output: StagePercentiles,
    pub total: StagePercentiles,
}

/// Complete `kerframe bench` report across selected resolutions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BenchReport {
    pub adapter: String,
    pub backend: String,
    pub format: String,
    pub note: String,
    pub results: Vec<ResolutionBenchReport>,
}

/// Executes `kerframe bench` using `args` and prints either JSON or a formatted table.
pub fn run_bench(args: &BenchArgs) -> Result<()> {
    let report = execute_bench(
        args.resolution.dimensions(),
        args.frames,
        args.warmup,
        args.format.into(),
    )?;
    if args.json {
        let json =
            serde_json::to_string_pretty(&report).context("failed to serialize bench report")?;
        println!("{json}");
        return Ok(());
    }
    print!("{}", format_bench_report(&report));
    Ok(())
}

/// Runs the synthetic benchmark for arbitrary `(label, width, height)` targets.
pub fn execute_bench(
    targets: &[(&str, u32, u32)],
    frames: u32,
    warmup: u32,
    format: BenchOutputFormat,
) -> Result<BenchReport> {
    let frames = frames.max(1);
    let gpu = RenderDevice::new_headless().context("failed to initialize headless wgpu device")?;
    let compositor = Compositor::new(&gpu.device).context("failed to initialize compositor")?;

    let mut results = Vec::with_capacity(targets.len());
    for &(label, width, height) in targets {
        results.push(benchmark_single_resolution(
            &gpu,
            &compositor,
            label,
            width,
            height,
            frames,
            warmup,
            format,
        )?);
    }

    Ok(BenchReport {
        adapter: gpu.info.name.clone(),
        backend: format!("{:?}", gpu.info.backend),
        format: format!("{format:?}").to_ascii_lowercase(),
        note: "encode stage attaches with MediaEncoder".to_owned(),
        results,
    })
}

fn benchmark_single_resolution(
    gpu: &RenderDevice,
    compositor: &Compositor,
    label: &str,
    width: u32,
    height: u32,
    frames: u32,
    warmup: u32,
    format: BenchOutputFormat,
) -> Result<ResolutionBenchReport> {
    let (project, mut provider) =
        build_synthetic_scene(width, height, frames.saturating_add(warmup));
    let fps = project.canvas.fps;

    for idx in 0..warmup {
        let time_us = fps.frame_to_us_round(i64::from(idx));
        let _ = compositor.benchmark_frame_stages(
            &gpu.device,
            &gpu.queue,
            &project,
            time_us,
            &mut provider,
            width,
            height,
            format,
        )?;
    }

    let count = frames as usize;
    let mut decode_ms = Vec::with_capacity(count);
    let mut composite_ms = Vec::with_capacity(count);
    let mut output_ms = Vec::with_capacity(count);
    let mut total_ms = Vec::with_capacity(count);
    let mut frame_bytes = 0_usize;

    let wall_start = Instant::now();
    for idx in 0..frames {
        let frame_idx = warmup.saturating_add(idx);
        let time_us = fps.frame_to_us_round(i64::from(frame_idx));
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
            )
            .with_context(|| format!("benchmark failed on {label} frame {idx}"))?;
        frame_bytes = measured.byte_len;
        let d = duration_ms(measured.decode);
        let c = duration_ms(measured.composite);
        let o = duration_ms(measured.output);
        decode_ms.push(d);
        composite_ms.push(c);
        output_ms.push(o);
        total_ms.push(d + c + o);
    }
    let elapsed_secs = wall_start.elapsed().as_secs_f64();
    let fps_measured = if elapsed_secs > 0.0 {
        f64::from(frames) / elapsed_secs
    } else {
        0.0
    };

    Ok(ResolutionBenchReport {
        label: label.to_owned(),
        width,
        height,
        frames,
        warmup,
        frame_bytes,
        fps: fps_measured,
        decode: compute_percentiles(&decode_ms),
        composite: compute_percentiles(&composite_ms),
        output: compute_percentiles(&output_ms),
        total: compute_percentiles(&total_ms),
    })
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
        "Kerframe Bench | Adapter: {} ({}) | Format: {} | {}\n",
        report.adapter, report.backend, report.format, report.note
    );
    for r in &report.results {
        let _ = writeln!(
            out,
            "\n[{} {}x{} | {} frames + {} warmup | {:.1} FPS | {} bytes/frame]",
            r.label, r.width, r.height, r.frames, r.warmup, r.fps, r.frame_bytes
        );
        for (name, stats) in [
            ("decode", r.decode),
            ("composite", r.composite),
            ("output", r.output),
            ("total", r.total),
        ] {
            let _ = writeln!(
                out,
                "  {name:<10} p50={:>7.3}ms  p95={:>7.3}ms  p99={:>7.3}ms  mean={:>7.3}ms",
                stats.p50_ms, stats.p95_ms, stats.p99_ms, stats.mean_ms
            );
        }
    }
    out
}

struct SyntheticBenchProvider {
    bg_template: VideoFrame,
    fg_template: VideoFrame,
}

impl FrameProvider for SyntheticBenchProvider {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
        let _ = FrameOffsets::current();
        let base = match request.asset.id.as_str() {
            "bg" => &self.bg_template,
            "fg" => &self.fg_template,
            _ => return Err(MediaError::AssetOffline(request.asset.id.clone())),
        };
        // Update PTS per requested timestamp so the VRAM cache exercises realistic per-frame churn.
        let mut frame = base.clone();
        frame.meta.pts_us = request.target_pts_us;
        Ok(FrameSet::single(frame))
    }
}

fn build_synthetic_scene(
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
    project.timeline.tracks = vec![Arc::new(bg_track), Arc::new(fg_track)];

    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    let y_plane = vec![120_u8; (width * height) as usize];
    let uv_plane = vec![128_u8; (chroma_w * 2 * chroma_h) as usize];
    let bg_template = VideoFrame::new(
        width,
        height,
        PixelFormat::Nv12,
        vec![
            Plane::new(y_plane, width as usize),
            Plane::new(uv_plane, (chroma_w * 2) as usize),
        ],
        ColorMetadata::default(),
        0,
    );
    let fg_bytes = vec![200_u8; (fg_w * fg_h * 4) as usize];
    let fg_template = VideoFrame::rgba8(fg_w, fg_h, fg_bytes, ColorMetadata::default(), 0);

    (
        project,
        SyntheticBenchProvider {
            bg_template,
            fg_template,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let report = execute_bench(&[("320x180", 320, 180)], 4, 1, BenchOutputFormat::Nv12)
            .expect("bench must succeed on headless GPU");
        assert_eq!(report.results.len(), 1);
        let entry = &report.results[0];
        assert_eq!(entry.width, 320);
        assert_eq!(entry.height, 180);
        assert_eq!(entry.frames, 4);
        assert_eq!(entry.frame_bytes, 320 * 180 * 3 / 2);
        assert!(entry.fps.is_finite() && entry.fps > 0.0);
        assert!(entry.total.p50_ms > 0.0);
        assert!(entry.total.p99_ms >= entry.total.p50_ms);
    }
}
