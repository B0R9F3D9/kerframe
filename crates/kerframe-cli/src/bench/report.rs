use std::fmt::Write as _;
use std::time::Duration;

use super::{BenchReport, PipelinedBenchReport, ResolutionBenchReport, Scene, StagePercentiles};

pub(super) fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

pub(super) fn single_value_percentiles(ms: f64) -> StagePercentiles {
    StagePercentiles {
        p50_ms: ms,
        p95_ms: ms,
        p99_ms: ms,
        mean_ms: ms,
    }
}

/// Computes `p50`, `p95`, `p99` and `mean` in milliseconds via linear interpolation.
pub(crate) fn compute_percentiles(samples_ms: &[f64]) -> StagePercentiles {
    if samples_ms.is_empty() {
        return single_value_percentiles(0.0);
    }
    let mut sorted: Vec<f64> = samples_ms
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .collect();
    if sorted.is_empty() {
        return single_value_percentiles(0.0);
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

pub(super) fn format_bench_report(report: &BenchReport) -> String {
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
        write_resolution_report(&mut out, r);
    }
    if let Some(p) = &report.pipelined {
        write_pipelined_report(&mut out, p);
    }
    out
}

fn scene_label(scene: Scene) -> &'static str {
    match scene {
        Scene::One => "1layer",
        Scene::Two => "2layer",
        Scene::Fx => "fx",
    }
}

fn write_stage_percentiles(
    out: &mut String,
    name_width: usize,
    name: &str,
    stats: &StagePercentiles,
) {
    let _ = writeln!(
        out,
        "  {name:<name_width$} p50={:>7.3}ms  p95={:>7.3}ms  p99={:>7.3}ms  mean={:>7.3}ms",
        stats.p50_ms, stats.p95_ms, stats.p99_ms, stats.mean_ms
    );
}

fn write_resolution_report(out: &mut String, r: &ResolutionBenchReport) {
    let ceiling = r
        .pipelined_ceiling_fps
        .map_or_else(|| "n/a".to_owned(), |fps| format!("{fps:.2}"));
    let scene = scene_label(r.scene);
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
        write_stage_percentiles(out, 10, name, &stats);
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

fn write_pipelined_report(out: &mut String, p: &PipelinedBenchReport) {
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
        write_stage_percentiles(out, 13, name, &stats);
    }
    for (name, stats) in [
        ("gpu-composite", p.gpu_composite),
        ("gpu-output", p.gpu_output),
    ] {
        if let Some(stats) = stats {
            write_stage_percentiles(out, 13, name, &stats);
        } else {
            let _ = writeln!(out, "  {name:<13} n/a (timing source {})", p.timing_source);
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
