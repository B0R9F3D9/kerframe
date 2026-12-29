use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use kerframe_core::export::{EncoderSpeed, ExportConfig};
use kerframe_core::{
    AssetId, AssetKind, CanvasSettings, Clip, ClipId, ColorSpace, Project, Rational, Track,
    TrackId, TrackKind,
};
use kerframe_media::{MediaEngine, asset_from_probe, probe_file_isolated};
use kerframe_render::{BenchOutputFormat, Compositor, RenderDevice};
use kerframe_session::export::{
    ExportFrameSample, ExportOptions, ExportReport, ExportTimings, export_video_prefetched,
    plan_export,
};

use super::encoder::{
    BenchOutputGuard, bench_config, bench_output_path, detect_encoder_candidates,
    export_pixel_format, select_bench_encoder,
};
use super::report::{compute_percentiles, duration_ms, single_value_percentiles};
use super::{BenchReport, PipelinedBenchReport, StagePercentiles};

#[derive(Clone, Copy)]
pub(super) enum RealBenchSource<'a> {
    Input(&'a Path),
    Project(&'a Path),
}

struct RealBenchSetup {
    label: String,
    kind: &'static str,
    width: u32,
    height: u32,
    fps: Rational,
    project: Project,
    project_dir: PathBuf,
    initial_range: Option<(i64, i64)>,
}

pub(super) fn execute_pipelined_bench(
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
    let setup =
        prepare_real_bench_source(source, requested_range, warmup_frames, requested_frames)?;

    let gpu =
        RenderDevice::new_benchmark().context("failed to initialize benchmark wgpu device")?;
    let compositor = Compositor::new(&gpu.device).context("failed to initialize compositor")?;
    let detected = detect_encoder_candidates(&gpu, explicit_encoder, fresh);
    let encode_choice = select_bench_encoder(
        &detected,
        explicit_encoder,
        setup.width,
        setup.height,
        format,
        encoder_speed,
    )
    .with_context(|| {
        format!(
            "failed to select encoder for {} {}x{}",
            setup.label, setup.width, setup.height
        )
    })?;

    let output_path = bench_output_path(setup.kind, setup.width, setup.height, output_dir);
    let _guard = BenchOutputGuard(output_path.clone());
    let output_string = output_path
        .to_str()
        .context("benchmark output path must be valid UTF-8")?
        .to_owned();
    let mut config = bench_config(
        &detected,
        &encode_choice,
        setup.width,
        setup.height,
        setup.fps,
        output_string,
    )?;
    config.range = setup.initial_range;
    if setup.kind == "project" && setup.initial_range.is_none() {
        config.range = project_bench_range(
            &setup.project,
            &config,
            setup.fps,
            warmup_frames,
            requested_frames,
        )?;
    }
    let plan = plan_export(&setup.project, &config)?;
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
    let video_spec = plan
        .video
        .ok_or_else(|| anyhow::anyhow!("pipelined benchmark requires video"))?;
    let output_pixel_format = video_spec.pixel_format.as_str().to_owned();

    let report = run_pipelined_export(&gpu, &compositor, &setup, &config, no_hardware_decode)?;
    build_pipelined_bench_report(PipelinedReportInput {
        setup: &setup,
        report: &report,
        gpu: &gpu,
        format,
        requested_frames,
        has_explicit_range,
        requested_measured,
        output_pixel_format,
        no_hardware_decode,
        range_us,
        warmup_frames,
    })
}

fn prepare_real_bench_source(
    source: RealBenchSource<'_>,
    requested_range: Option<(i64, i64)>,
    warmup_frames: u32,
    requested_frames: u32,
) -> Result<RealBenchSetup> {
    match source {
        RealBenchSource::Input(input) => {
            prepare_input_bench_source(input, requested_range, warmup_frames, requested_frames)
        }
        RealBenchSource::Project(project_path) => {
            prepare_project_bench_source(project_path, requested_range)
        }
    }
}

fn project_parent_dir(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn prepare_input_bench_source(
    input: &Path,
    requested_range: Option<(i64, i64)>,
    warmup_frames: u32,
    requested_frames: u32,
) -> Result<RealBenchSetup> {
    let executable = std::env::current_exe().context("failed to resolve benchmark executable")?;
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
    let project_dir = project_parent_dir(input);
    let (clip_duration_us, range) = input_bench_range(
        probe.metadata.duration_us,
        fps,
        requested_range,
        warmup_frames,
        requested_frames,
    )?;
    let asset = asset_from_probe(AssetId::from("bench-input"), input, &project_dir, &probe);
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

    Ok(RealBenchSetup {
        label: input.display().to_string(),
        kind: "input",
        width,
        height,
        fps,
        project,
        project_dir,
        initial_range: Some(range),
    })
}

fn input_bench_range(
    source_duration: i64,
    fps: Rational,
    requested_range: Option<(i64, i64)>,
    warmup_frames: u32,
    requested_frames: u32,
) -> Result<(i64, (i64, i64))> {
    if let Some((start, end)) = requested_range {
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
        return Ok((duration.max(1), (start, end)));
    }

    let target_total = i64::from(warmup_frames.saturating_add(requested_frames));
    let mut clip_duration = fps.frame_to_us_round(target_total).max(1);
    while fps.frames_ceil(clip_duration) > target_total && clip_duration > 1 {
        clip_duration -= 1;
    }
    if source_duration > 0 {
        clip_duration = clip_duration.min(source_duration);
    }
    anyhow::ensure!(clip_duration > 0, "input video has zero duration");

    Ok((clip_duration, (0, clip_duration)))
}

fn prepare_project_bench_source(
    project_path: &Path,
    requested_range: Option<(i64, i64)>,
) -> Result<RealBenchSetup> {
    let project = kerframe_session::load_project_file(project_path)
        .with_context(|| format!("failed to load project {}", project_path.display()))?;
    let project_dir = project_parent_dir(project_path);
    let width = project.canvas.width;
    let height = project.canvas.height;
    let fps = project.canvas.fps;

    Ok(RealBenchSetup {
        label: project_path.display().to_string(),
        kind: "project",
        width,
        height,
        fps,
        project,
        project_dir,
        initial_range: requested_range,
    })
}

fn project_bench_range(
    project: &Project,
    config: &ExportConfig,
    fps: Rational,
    warmup_frames: u32,
    requested_frames: u32,
) -> Result<Option<(i64, i64)>> {
    let base_plan = plan_export(project, config)?;
    let target_total = i64::from(warmup_frames.saturating_add(requested_frames));
    if base_plan.total_frames <= u64::try_from(target_total).unwrap_or(u64::MAX) {
        return Ok(None);
    }
    let start = base_plan.start_us;
    let mut end = start
        .saturating_add(fps.frame_to_us_round(target_total))
        .max(start.saturating_add(1));
    while fps.frames_ceil(end.saturating_sub(start)) > target_total && end > start + 1 {
        end -= 1;
    }

    Ok(Some((start, end)))
}

fn run_pipelined_export(
    gpu: &RenderDevice,
    compositor: &Compositor,
    setup: &RealBenchSetup,
    config: &ExportConfig,
    no_hardware_decode: bool,
) -> Result<ExportReport> {
    let hardware_decode_requested = !no_hardware_decode;
    let options = ExportOptions {
        collect_frame_samples: true,
        gpu_timestamps: true,
        ..ExportOptions::default()
    };
    let project_dir = setup.project_dir.clone();
    export_video_prefetched(
        gpu,
        compositor,
        &setup.project,
        config,
        move || {
            MediaEngine::new()
                .with_project_dir(project_dir)
                .with_hardware_decode(hardware_decode_requested)
        },
        None,
        &options,
        &mut |_status| {},
    )
    .context("pipelined benchmark export failed")
}

struct PipelinedReportInput<'a> {
    setup: &'a RealBenchSetup,
    report: &'a ExportReport,
    gpu: &'a RenderDevice,
    format: BenchOutputFormat,
    requested_frames: u32,
    has_explicit_range: bool,
    requested_measured: u64,
    output_pixel_format: String,
    no_hardware_decode: bool,
    range_us: [i64; 2],
    warmup_frames: u32,
}

struct PipelinedAnalysis {
    skip: usize,
    measured_frames: u64,
    intervals_ms: Vec<f64>,
    measured_ms: f64,
    fps: f64,
    timing_source: &'static str,
    decode_stats: StagePercentiles,
    composite_stats: StagePercentiles,
    encode_stats: StagePercentiles,
    readback_stats: StagePercentiles,
    gpu_wait_stats: StagePercentiles,
    gpu_composite_stats: Option<StagePercentiles>,
    gpu_output_stats: Option<StagePercentiles>,
    upload_copies_per_frame: f64,
    readback_copies_per_frame: f64,
    upload_bytes_per_frame: f64,
    readback_bytes_per_frame: f64,
    bottleneck: String,
}

fn build_pipelined_bench_report(input: PipelinedReportInput<'_>) -> Result<BenchReport> {
    let report = input.report;
    let analysis = analyze_pipelined_report(report, input.warmup_frames)?;
    let (cache, decode) = report.source_stats.unwrap_or_default();
    let decoder = if decode.video_decoder.is_empty() {
        "none".to_owned()
    } else {
        decode.video_decoder.to_owned()
    };
    let hardware_decode = !matches!(decoder.as_str(), "cpu" | "none");
    let pipelined = PipelinedBenchReport {
        input: input.setup.label.clone(),
        source_kind: input.setup.kind,
        width: report.width,
        height: report.height,
        requested_frames: if input.has_explicit_range {
            u32::try_from(input.requested_measured).unwrap_or(u32::MAX)
        } else {
            input.requested_frames
        },
        warmup_frames: u32::try_from(analysis.skip).unwrap_or(u32::MAX),
        frames: analysis.measured_frames,
        fps: analysis.fps,
        measured_ms: analysis.measured_ms,
        encoder: report.encoder.clone(),
        pixel_format: input.output_pixel_format,
        hardware_decode,
        hardware_decode_requested: !input.no_hardware_decode,
        decoder,
        decoder_fallback_reason: decode.decoder_fallback_reason.map(str::to_owned),
        range_us: Some(input.range_us),
        timing_source: analysis.timing_source,
        total_ms: duration_ms(report.elapsed),
        decode_ms: analysis.decode_stats.mean_ms,
        composite_ms: analysis.composite_stats.mean_ms,
        encode_ms: analysis.encode_stats.mean_ms,
        finalize_ms: duration_ms(report.timings.finalize_total),
        decode: analysis.decode_stats,
        composite: analysis.composite_stats,
        gpu_composite: analysis.gpu_composite_stats,
        gpu_output: analysis.gpu_output_stats,
        gpu_wait: analysis.gpu_wait_stats,
        readback: analysis.readback_stats,
        encode: analysis.encode_stats,
        frame_interval: compute_percentiles(&analysis.intervals_ms),
        upload_copies_per_frame: analysis.upload_copies_per_frame,
        readback_copies_per_frame: analysis.readback_copies_per_frame,
        pcie_copies_per_frame: analysis.upload_copies_per_frame
            + analysis.readback_copies_per_frame,
        upload_bytes_per_frame: analysis.upload_bytes_per_frame,
        readback_bytes_per_frame: analysis.readback_bytes_per_frame,
        pcie_bytes_per_frame: analysis.upload_bytes_per_frame + analysis.readback_bytes_per_frame,
        seeks: decode.seeks,
        decoded_frames: decode.frames_decoded,
        cache_hits: cache.hits,
        cache_misses: cache.misses,
        bottleneck: analysis.bottleneck,
    };

    Ok(BenchReport {
        requested_format: format!("{:?}", input.format).to_ascii_lowercase(),
        render_path: report.paths.render_path,
        zero_copy_path: report.paths.zero_copy_path,
        fallback_reason: report.paths.fallback_reason,
        output_tier: report.paths.output_tier,
        adapter: input.gpu.info.name.clone(),
        backend: format!("{:?}", input.gpu.info.backend),
        format: pipelined.pixel_format.clone(),
        mode: format!("{}-pipelined", input.setup.kind),
        note: "real export pipeline: decode worker → GPU composite/readback → native encoder/mux overlapped; warmup frames are rendered inside the pipeline and excluded from measured FPS/percentiles; source counters (decoded_frames/seeks/cache hits/misses) cover the whole export including warmup; finalize is included in total wall-clock".to_owned(),
        results: Vec::new(),
        pipelined: Some(pipelined),
    })
}

struct PipelinedStageStats {
    timing_source: &'static str,
    decode: StagePercentiles,
    composite: StagePercentiles,
    encode: StagePercentiles,
    readback: StagePercentiles,
    gpu_wait: StagePercentiles,
    gpu_composite: Option<StagePercentiles>,
    gpu_output: Option<StagePercentiles>,
}

fn compute_pipelined_stage_stats(
    report: &ExportReport,
    samples: &[ExportFrameSample],
) -> PipelinedStageStats {
    let stage_stats = |f: fn(&ExportFrameSample) -> Duration| {
        let values: Vec<f64> = samples.iter().map(|s| duration_ms(f(s))).collect();
        compute_percentiles(&values)
    };
    let optional_stats = |f: fn(&ExportFrameSample) -> Option<Duration>| {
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
    let decode = if samples.is_empty() {
        single_value_percentiles(duration_ms(report.timings.decode_average()))
    } else {
        stage_stats(|s| s.decode)
    };
    let composite = if samples.is_empty() {
        single_value_percentiles(duration_ms(report.timings.composite_average()))
    } else {
        stage_stats(|s| s.composite)
    };
    let encode = if samples.is_empty() {
        single_value_percentiles(duration_ms(report.timings.encode_average()))
    } else {
        stage_stats(|s| s.encode)
    };
    let readback = stage_stats(|s| s.readback);
    let gpu_wait = stage_stats(|s| s.gpu_wait);
    let (gpu_composite, gpu_output) = if timing_source == "gpu-timestamps" {
        (
            Some(optional_stats(|s| s.gpu_composite)),
            Some(optional_stats(|s| s.gpu_output)),
        )
    } else {
        (None, None)
    };

    PipelinedStageStats {
        timing_source,
        decode,
        composite,
        encode,
        readback,
        gpu_wait,
        gpu_composite,
        gpu_output,
    }
}

fn analyze_pipelined_report(
    report: &ExportReport,
    warmup_frames: u32,
) -> Result<PipelinedAnalysis> {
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
    let stages = compute_pipelined_stage_stats(report, samples);
    let upload_copies_per_frame = per_frame_average(
        samples,
        total_rendered,
        |s| u64::from(s.upload_copies),
        report.timings.upload_copies,
    );
    let readback_copies_per_frame = per_frame_average(
        samples,
        total_rendered,
        |s| u64::from(s.readback_copies),
        report.timings.readback_copies,
    );
    let upload_bytes_per_frame = per_frame_average(
        samples,
        total_rendered,
        |s| s.upload_bytes,
        report.timings.upload_bytes,
    );
    let readback_bytes_per_frame = per_frame_average(
        samples,
        total_rendered,
        |s| s.readback_bytes,
        report.timings.readback_bytes,
    );
    let bottleneck = pipelined_bottleneck(report, samples, measured_frames);

    Ok(PipelinedAnalysis {
        skip,
        measured_frames,
        intervals_ms,
        measured_ms,
        fps,
        timing_source: stages.timing_source,
        decode_stats: stages.decode,
        composite_stats: stages.composite,
        encode_stats: stages.encode,
        readback_stats: stages.readback,
        gpu_wait_stats: stages.gpu_wait,
        gpu_composite_stats: stages.gpu_composite,
        gpu_output_stats: stages.gpu_output,
        upload_copies_per_frame,
        readback_copies_per_frame,
        upload_bytes_per_frame,
        readback_bytes_per_frame,
        bottleneck,
    })
}

fn per_frame_average(
    samples: &[ExportFrameSample],
    total_rendered: u64,
    sample_value: fn(&ExportFrameSample) -> u64,
    fallback_total: u64,
) -> f64 {
    if samples.is_empty() {
        fallback_total as f64 / total_rendered.max(1) as f64
    } else {
        samples.iter().map(sample_value).sum::<u64>() as f64 / samples.len() as f64
    }
}

fn pipelined_bottleneck(
    report: &ExportReport,
    samples: &[ExportFrameSample],
    measured_frames: u64,
) -> String {
    if samples.is_empty() {
        return format!("{:?}", report.timings.bottleneck());
    }
    let sum_duration = |f: fn(&ExportFrameSample) -> Duration| {
        samples
            .iter()
            .map(f)
            .fold(Duration::ZERO, Duration::saturating_add)
    };
    let measured_timings = ExportTimings {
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
}
