//! Pipeline benchmark (`kerframe bench`): synthetic per-stage timings for `decode`, `upload`,
//! `composite`, `output` and `encode` at 1080p / 4K, plus a real-file pipelined export mode.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, BlendMode, CanvasSettings, Clip, ClipId,
    ColorMetadata, ColorSpace, EncoderInfo, EncoderKind, EncoderSelection, EncoderSpeed,
    ExportConfig, ExportContainer, ExportPixelFormat, PixelFormat, Project, RateControl,
    RateControlKind, Rational, Track, TrackId, TrackKind, Transform, Vec2, online_asset,
};
use kerframe_media::{
    EncodeInputFrame, FrameOffsets, FrameProvider, FrameRequest, FrameSet, MediaEncoder,
    MediaEngine, MediaError, Plane, VideoEncodeSpec, VideoFrame, asset_from_probe,
    probe_encoders_with_timeout, probe_file_isolated,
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
    #[arg(long, value_enum, default_value_t = BenchResolution::Both)]
    pub resolution: BenchResolution,
    /// Number of timed frames rendered per resolution / input mode
    #[arg(long, default_value_t = 30)]
    pub frames: u32,
    /// Warmup frames rendered before measurement starts (synthetic mode)
    #[arg(long, default_value_t = 3)]
    pub warmup: u32,
    /// Output format to read back in the output stage (and encoder input in input mode)
    #[arg(long, value_enum, default_value_t = BenchFormatArg::Nv12)]
    pub format: BenchFormatArg,
    /// Emit machine-readable JSON instead of the formatted summary table
    #[arg(long)]
    pub json: bool,
    /// Run the synthetic sequential benchmark (default when --input is omitted)
    #[arg(long, conflicts_with = "input")]
    pub synthetic: bool,
    /// Real media file for the pipelined decode → composite → encode benchmark
    #[arg(long, value_name = "FILE")]
    pub input: Option<PathBuf>,
    /// Explicit encoder id (default: hardware-first auto selection, like export)
    #[arg(long, value_name = "ID")]
    pub encoder: Option<String>,
    /// Encoder speed profile for hardware split defaults
    #[arg(long, value_enum, default_value_t = BenchEncoderSpeed::Fast)]
    pub encoder_speed: BenchEncoderSpeed,
    /// Run the real input through the export pipeline (implied by --input)
    #[arg(long, requires = "input")]
    pub pipelined: bool,
    /// Disable hardware video decoding in --input mode
    #[arg(long)]
    pub no_hardware_decode: bool,
    /// Directory for temporary benchmark output files (default: system temp directory)
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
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
    pub encode_prepare: StagePercentiles,
    pub encode: StagePercentiles,
    pub encode_finalize_ms: f64,
    pub encode_total_ms: f64,
    pub encode_fps: f64,
    pub upload_copies_per_frame: f64,
    pub readback_copies_per_frame: f64,
    pub pcie_copies_per_frame: f64,
    pub total: StagePercentiles,
}

/// Real-file pipelined benchmark result (overlapped decode, GPU composite and encode/mux).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PipelinedBenchReport {
    pub input: String,
    pub width: u32,
    pub height: u32,
    pub requested_frames: u32,
    pub frames: u64,
    pub fps: f64,
    pub encoder: String,
    pub pixel_format: String,
    pub hardware_decode: bool,
    pub total_ms: f64,
    pub decode_ms: f64,
    pub composite_ms: f64,
    pub encode_ms: f64,
    pub finalize_ms: f64,
    pub frame_interval: StagePercentiles,
    pub upload_copies_per_frame: f64,
    pub readback_copies_per_frame: f64,
    pub pcie_copies_per_frame: f64,
    pub seeks: u64,
    pub decoded_frames: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub bottleneck: String,
}

/// Complete `kerframe bench` report across selected resolutions or one input file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BenchReport {
    pub adapter: String,
    pub backend: String,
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
    let report = if let Some(input) = &args.input {
        execute_pipelined_bench(
            input,
            args.frames,
            format,
            args.encoder.as_deref(),
            args.encoder_speed.into(),
            args.no_hardware_decode,
            args.output_dir.as_deref(),
        )?
    } else {
        execute_bench_with_encoder(
            args.resolution.dimensions(),
            args.frames,
            args.warmup,
            format,
            args.encoder.as_deref(),
            args.encoder_speed.into(),
            args.output_dir.as_deref(),
        )?
    };
    if args.json {
        let json =
            serde_json::to_string_pretty(&report).context("failed to serialize bench report")?;
        println!("{json}");
        return Ok(());
    }
    print!("{}", format_bench_report(&report));
    Ok(())
}

/// Runs the synthetic benchmark with an optional explicit encoder and speed profile.
pub fn execute_bench_with_encoder(
    targets: &[(&str, u32, u32)],
    frames: u32,
    warmup: u32,
    format: BenchOutputFormat,
    explicit_encoder: Option<&str>,
    encoder_speed: EncoderSpeed,
    output_dir: Option<&Path>,
) -> Result<BenchReport> {
    let frames = frames.max(1);
    let gpu = RenderDevice::new_headless().context("failed to initialize headless wgpu device")?;
    let compositor = Compositor::new(&gpu.device).context("failed to initialize compositor")?;
    let detected = detect_encoder_candidates();
    execute_bench_on_gpu(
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
        results.push(benchmark_single_resolution(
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

    Ok(BenchReport {
        adapter: gpu.info.name.clone(),
        backend: format!("{:?}", gpu.info.backend),
        format: format!("{format:?}").to_ascii_lowercase(),
        mode: "synthetic-sequential".to_owned(),
        note: "synthetic sequential stages with per-frame GPU synchronization; decode is an in-memory provider, upload is CPU staging/command recording, encode is measured in a dedicated encode-only pass including finalize/flush".to_owned(),
        results,
        pipelined: None,
    })
}

fn detect_encoder_candidates() -> Vec<EncoderInfo> {
    let Ok(executable) = std::env::current_exe() else {
        return kerframe_media::detect_software_encoders();
    };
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

fn source_pixel_candidates(
    kind: EncoderKind,
    format: BenchOutputFormat,
) -> &'static [ExportPixelFormat] {
    match (kind, format) {
        (_, BenchOutputFormat::Rgba8) => &[ExportPixelFormat::Yuv420p],
        (EncoderKind::Hardware, BenchOutputFormat::Nv12 | BenchOutputFormat::Yuv420p) => {
            &[ExportPixelFormat::Nv12]
        }
        (EncoderKind::Hardware, BenchOutputFormat::P010le | BenchOutputFormat::Yuv420p10le) => {
            &[ExportPixelFormat::P010le]
        }
        (EncoderKind::Software, BenchOutputFormat::Nv12 | BenchOutputFormat::Yuv420p) => {
            &[ExportPixelFormat::Yuv420p, ExportPixelFormat::Nv12]
        }
        (EncoderKind::Software, BenchOutputFormat::P010le | BenchOutputFormat::Yuv420p10le) => {
            &[ExportPixelFormat::Yuv420p10le, ExportPixelFormat::P010le]
        }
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
        let Some(pixel_format) = source_pixel_candidates(info.kind, format)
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
        return Ok(build_bench_encoder_spec(
            &info.id,
            pixel_format,
            width,
            height,
            speed,
        ));
    }
    anyhow::bail!(
        "no available encoder fits {width}x{height} and bench output {format:?}; pass --encoder explicitly"
    )
}

struct BenchEncoderSpec {
    id: String,
    pixel_format: ExportPixelFormat,
    options: BTreeMap<String, String>,
}

fn build_bench_encoder_spec(
    id: &str,
    pixel_format: ExportPixelFormat,
    width: u32,
    height: u32,
    speed: EncoderSpeed,
) -> BenchEncoderSpec {
    let mut options = BTreeMap::new();
    match id {
        "libx264" | "libx265" => {
            options.insert("preset".to_owned(), "ultrafast".to_owned());
        }
        "libsvtav1" => {
            options.insert("preset".to_owned(), "8".to_owned());
        }
        "libopenh264" => {
            let pins = u64::from(width) * u64::from(height) * 30;
            let bitrate = (pins / 12_800).max(1_500);
            options.insert("b".to_owned(), format!("{bitrate}k"));
        }
        id if id.ends_with("_nvenc") => {
            let (preset, multipass, lookahead, bf) = match speed {
                EncoderSpeed::Fast => ("p4", "disabled", "8", "2"),
                EncoderSpeed::Quality => ("p6", "qres", "24", "3"),
            };
            options.insert("preset".to_owned(), preset.to_owned());
            options.insert("multipass".to_owned(), multipass.to_owned());
            options.insert("rc-lookahead".to_owned(), lookahead.to_owned());
            options.insert("bf".to_owned(), bf.to_owned());
            options.insert("spatial-aq".to_owned(), "1".to_owned());
            if speed == EncoderSpeed::Quality {
                options.insert("temporal-aq".to_owned(), "1".to_owned());
            }
            options.insert("rc".to_owned(), "vbr".to_owned());
            options.insert("cq".to_owned(), "18".to_owned());
            options.insert("b".to_owned(), "0".to_owned());
        }
        _ => {}
    }
    BenchEncoderSpec {
        id: id.to_owned(),
        pixel_format,
        options,
    }
}

fn bench_encode_bytes(format: ExportPixelFormat, width: u32, height: u32) -> usize {
    let pixels = width as usize * height as usize;
    match format {
        ExportPixelFormat::Nv12 | ExportPixelFormat::Yuv420p => pixels * 3 / 2,
        ExportPixelFormat::P010le | ExportPixelFormat::Yuv420p10le => pixels * 3,
    }
}

fn bench_source_matches_target(format: BenchOutputFormat, target: ExportPixelFormat) -> bool {
    matches!(
        (format, target),
        (BenchOutputFormat::Nv12, ExportPixelFormat::Nv12)
            | (BenchOutputFormat::Yuv420p, ExportPixelFormat::Yuv420p)
            | (BenchOutputFormat::P010le, ExportPixelFormat::P010le)
            | (
                BenchOutputFormat::Yuv420p10le,
                ExportPixelFormat::Yuv420p10le
            )
    )
}

fn bench_encode_input_into(
    target: ExportPixelFormat,
    source: BenchOutputFormat,
    width: u32,
    height: u32,
    data: &[u8],
    out: &mut Vec<u8>,
) {
    let pixels = width as usize * height as usize;
    let chroma = pixels / 4;
    out.clear();
    out.resize(bench_encode_bytes(target, width, height), 0_u8);
    match (source, target) {
        (BenchOutputFormat::Yuv420p, ExportPixelFormat::Yuv420p)
        | (BenchOutputFormat::Yuv420p10le, ExportPixelFormat::Yuv420p10le)
        | (BenchOutputFormat::Nv12, ExportPixelFormat::Nv12)
        | (BenchOutputFormat::P010le, ExportPixelFormat::P010le) => {
            let len = data.len().min(out.len());
            out[..len].copy_from_slice(&data[..len]);
        }
        (BenchOutputFormat::Nv12, ExportPixelFormat::Yuv420p) => {
            if data.len() >= pixels * 3 / 2 {
                out[..pixels].copy_from_slice(&data[..pixels]);
                let uv = &data[pixels..pixels + pixels / 2];
                for i in 0..chroma {
                    out[pixels + i] = uv[i * 2];
                    out[pixels + chroma + i] = uv[i * 2 + 1];
                }
            }
        }
        (BenchOutputFormat::P010le, ExportPixelFormat::Yuv420p10le) => {
            if data.len() >= pixels * 3 {
                out[..pixels * 2].copy_from_slice(&data[..pixels * 2]);
                let uv = &data[pixels * 2..pixels * 3];
                for i in 0..chroma {
                    let u = u16::from_le_bytes([uv[i * 4], uv[i * 4 + 1]]) >> 6;
                    let v = u16::from_le_bytes([uv[i * 4 + 2], uv[i * 4 + 3]]) >> 6;
                    out[pixels * 2 + i * 2..pixels * 2 + i * 2 + 2]
                        .copy_from_slice(&u.to_le_bytes());
                    out[pixels * 2 + chroma * 2 + i * 2..pixels * 2 + chroma * 2 + i * 2 + 2]
                        .copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        _ => {
            // RGBA8 bench readback has no direct planar YUV encoder input; feed a
            // deterministic non-zero gradient instead of zero/skip frames.
            for (index, sample) in out.iter_mut().enumerate() {
                *sample = match index {
                    i if i < pixels => (32 + ((i * 31) % 192)) as u8,
                    _ => (64 + ((index * 17) % 128)) as u8,
                };
            }
        }
    }
}

struct BenchOutputGuard(PathBuf);

impl Drop for BenchOutputGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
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
    detected: &[EncoderInfo],
    explicit_encoder: Option<&str>,
    encoder_speed: EncoderSpeed,
    output_dir: Option<&Path>,
) -> Result<ResolutionBenchReport> {
    let (project, mut provider) =
        build_synthetic_scene(width, height, frames.saturating_add(warmup));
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

    let temp_dir = std::env::temp_dir();
    let base_dir = output_dir.unwrap_or(temp_dir.as_path());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let safe_label: String = label
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    let (mut encoder, mut input, encode_pixel_format, _guard) = match encode_choice {
        Some(choice) => {
            let pixel_format = choice.pixel_format;
            let spec = VideoEncodeSpec {
                encoder: choice.id.clone(),
                width,
                height,
                fps,
                pixel_format,
                expected_frames: u64::from(frames),
                user_options: BTreeMap::new(),
                internal_options: choice.options,
            };
            let path = base_dir.join(format!(
                "kerframe-bench-{}-{safe_label}-{width}x{height}-{stamp}.mp4",
                std::process::id()
            ));
            let guard = BenchOutputGuard(path.clone());
            let encoder = MediaEncoder::create(&path, &spec, None)?;
            let input = EncodeInputFrame::new(&spec)?;
            (Some(encoder), Some(input), Some(pixel_format), Some(guard))
        }
        None => (None, None, None, None),
    };

    let count = frames as usize;
    let mut decode_ms = Vec::with_capacity(count);
    let mut upload_ms = Vec::with_capacity(count);
    let mut composite_ms = Vec::with_capacity(count);
    let mut output_ms = Vec::with_capacity(count);
    let mut compose_total_ms = Vec::with_capacity(count);
    let mut total_ms = Vec::with_capacity(count);
    let mut encode_prepare_ms = Vec::with_capacity(count);
    let mut encode_ms = Vec::with_capacity(count);
    let mut frame_bytes = 0_usize;
    let mut upload_copies_total = 0_u64;
    let mut readback_copies_total = 0_u64;
    let mut first_frame: Option<Vec<u8>> = None;

    let render_started = Instant::now();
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
        upload_copies_total = upload_copies_total.saturating_add(u64::from(measured.upload_copies));
        readback_copies_total =
            readback_copies_total.saturating_add(u64::from(measured.readback_copies));
        let d = duration_ms(measured.decode);
        let u = duration_ms(measured.upload);
        let c = duration_ms(measured.composite);
        let o = duration_ms(measured.output);
        if encoder.is_some() && first_frame.is_none() {
            first_frame = Some(measured.data);
        }
        decode_ms.push(d);
        upload_ms.push(u);
        composite_ms.push(c);
        output_ms.push(o);
        compose_total_ms.push(d + u + c + o);
    }
    let render_wall = render_started.elapsed();

    let mut encode_finalize_ms = 0.0;
    let mut encode_total_ms = 0.0;
    let mut encode_fps = 0.0;
    let mut encode_wall = Duration::ZERO;
    if let (Some(mut encoder), Some(mut input), Some(pixel_format)) =
        (encoder.take(), input.take(), encode_pixel_format)
    {
        let frame_data = first_frame.as_deref().unwrap_or(&[]);
        let mut scratch = Vec::new();
        let pass_started = Instant::now();
        for _ in 0..count {
            let prep_started = Instant::now();
            if bench_source_matches_target(format, pixel_format) {
                input
                    .copy_from(frame_data)
                    .context("benchmark encode input copy failed")?;
            } else {
                bench_encode_input_into(
                    pixel_format,
                    format,
                    width,
                    height,
                    frame_data,
                    &mut scratch,
                );
                input
                    .copy_from(&scratch)
                    .context("benchmark encode input copy failed")?;
            }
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
    for (index, compose) in compose_total_ms.into_iter().enumerate() {
        total_ms.push(compose + encode_prepare_ms[index] + encode_ms[index]);
    }
    let total_wall = render_wall + encode_wall;
    let fps_measured = if total_wall.as_secs_f64() > 0.0 {
        f64::from(frames) / total_wall.as_secs_f64()
    } else {
        0.0
    };
    let frame_count = f64::from(frames);
    let upload_copies_per_frame = upload_copies_total as f64 / frame_count;
    let readback_copies_per_frame = readback_copies_total as f64 / frame_count;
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
        encode_prepare: compute_percentiles(&encode_prepare_ms),
        encode: compute_percentiles(&encode_ms),
        encode_finalize_ms,
        encode_total_ms,
        encode_fps,
        upload_copies_per_frame,
        readback_copies_per_frame,
        pcie_copies_per_frame: upload_copies_per_frame + readback_copies_per_frame,
        total: compute_percentiles(&total_ms),
    })
}

fn execute_pipelined_bench(
    input: &Path,
    frames: u32,
    format: BenchOutputFormat,
    explicit_encoder: Option<&str>,
    encoder_speed: EncoderSpeed,
    no_hardware_decode: bool,
    output_dir: Option<&Path>,
) -> Result<BenchReport> {
    let _ = export_pixel_format(format)?;
    let executable = std::env::current_exe().context("failed to resolve benchmark executable")?;
    let probe = probe_file_isolated(&executable, input, Duration::from_secs(8))
        .with_context(|| format!("failed to probe input {}", input.display()))?;
    anyhow::ensure!(
        probe.kind == AssetKind::Video,
        "--input requires a video asset, got {:?}",
        probe.kind
    );
    let width = probe.metadata.width;
    let height = probe.metadata.height;
    anyhow::ensure!(
        width > 0 && height > 0 && width.is_multiple_of(2) && height.is_multiple_of(2),
        "input video dimensions {width}x{height} must be positive and even"
    );
    let fps = probe.metadata.fps.unwrap_or(Rational::new(30, 1));
    anyhow::ensure!(fps.is_valid(), "input video has invalid fps");
    let requested_frames = frames.max(1);
    let requested_frame_count = i64::from(requested_frames);
    let mut clip_duration_us = fps.frame_to_us_round(requested_frame_count).max(1);
    while fps.frames_ceil(clip_duration_us) > requested_frame_count && clip_duration_us > 1 {
        clip_duration_us -= 1;
    }
    if probe.metadata.duration_us > 0 {
        clip_duration_us = clip_duration_us.min(probe.metadata.duration_us);
    }
    anyhow::ensure!(clip_duration_us > 0, "input video has zero duration");

    let gpu = RenderDevice::new_headless().context("failed to initialize headless wgpu device")?;
    let compositor = Compositor::new(&gpu.device).context("failed to initialize compositor")?;
    let detected = detect_encoder_candidates();
    let encode_choice = select_bench_encoder(
        &detected,
        explicit_encoder,
        width,
        height,
        format,
        encoder_speed,
    )
    .with_context(|| format!("failed to select encoder for input {width}x{height}"))?;

    let mut project = Project::new(CanvasSettings {
        width,
        height,
        fps,
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    });
    let project_dir = input
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let asset = asset_from_probe(AssetId::from("bench-input"), input, &project_dir, &probe);
    let asset_id = asset.id.clone();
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

    let temp_dir = std::env::temp_dir();
    let base_dir = output_dir.unwrap_or(temp_dir.as_path());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let output_path = base_dir.join(format!(
        "kerframe-bench-input-{}-{width}x{height}-{stamp}.mp4",
        std::process::id()
    ));
    let _guard = BenchOutputGuard(output_path.clone());
    let output_string = output_path
        .to_str()
        .context("benchmark output path must be valid UTF-8")?
        .to_owned();

    let hardware_decode = !no_hardware_decode;
    let rate_control = input_rate_control(&detected, &encode_choice.id, width, height);
    let config = ExportConfig {
        output_path: output_string,
        container: ExportContainer::Mp4,
        codec: codec_for_encoder(&encode_choice.id).to_owned(),
        encoder_id: EncoderSelection::Specific(encode_choice.id.clone()),
        rate_control,
        pixel_format: encode_choice.pixel_format,
        encoder_speed,
        include_audio: false,
        target_lufs: None,
        smart_cut: false,
        progressive_download: false,
        ..ExportConfig::default()
    };
    config
        .validate()
        .context("invalid benchmark export config")?;

    let report = export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        move || {
            MediaEngine::new()
                .with_project_dir(project_dir)
                .with_hardware_decode(hardware_decode)
        },
        None,
        &ExportOptions::default(),
        &mut |_status| {},
    )
    .context("pipelined benchmark export failed")?;
    let (cache, decode) = report.source_stats.unwrap_or_default();
    let timings = report.timings;
    let rendered = report.frames_rendered;
    let frame_intervals_ms: Vec<f64> = report
        .frame_intervals
        .iter()
        .map(|interval| duration_ms(*interval))
        .collect();
    let rendered_f64 = rendered as f64;
    let upload_copies_per_frame = if rendered > 0 {
        timings.upload_copies as f64 / rendered_f64
    } else {
        0.0
    };
    let readback_copies_per_frame = if rendered > 0 {
        timings.readback_copies as f64 / rendered_f64
    } else {
        0.0
    };
    let encode_ms = if rendered > 0 {
        duration_ms(timings.encode_total) / rendered_f64
    } else {
        0.0
    };
    let pipelined = PipelinedBenchReport {
        input: input.display().to_string(),
        width: report.width,
        height: report.height,
        requested_frames,
        frames: rendered,
        fps: f64::from(report.average_fps()),
        encoder: report.encoder.clone(),
        pixel_format: encode_choice.pixel_format.as_str().to_owned(),
        hardware_decode,
        total_ms: report.elapsed.as_secs_f64() * 1000.0,
        decode_ms: duration_ms(timings.decode_average()),
        composite_ms: duration_ms(timings.composite_average()),
        encode_ms,
        finalize_ms: duration_ms(timings.finalize_total),
        frame_interval: compute_percentiles(&frame_intervals_ms),
        upload_copies_per_frame,
        readback_copies_per_frame,
        pcie_copies_per_frame: upload_copies_per_frame + readback_copies_per_frame,
        seeks: decode.seeks,
        decoded_frames: decode.frames_decoded,
        cache_hits: cache.hits,
        cache_misses: cache.misses,
        bottleneck: format!("{:?}", timings.bottleneck()),
    };

    Ok(BenchReport {
        adapter: gpu.info.name.clone(),
        backend: format!("{:?}", gpu.info.backend),
        format: format!("{format:?}").to_ascii_lowercase(),
        mode: "input-pipelined".to_owned(),
        note: "real-file export pipeline: decode worker → GPU composite/readback → native encoder/mux overlapped; encode_ms is per-frame submission latency, finalize_ms and wall-clock FPS include encoder finalize/flush".to_owned(),
        results: Vec::new(),
        pipelined: Some(pipelined),
    })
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

fn input_rate_control(
    detected: &[EncoderInfo],
    encoder_id: &str,
    width: u32,
    height: u32,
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
    let bitrate = (u64::from(width) * u64::from(height) * 30 / 12_800).max(1_500);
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
    for r in &report.results {
        let _ = writeln!(
            out,
            "\n[{} {}x{} | {} frames + {} warmup | {:.1} FPS | encoder {} | {} bytes/frame]",
            r.label, r.width, r.height, r.frames, r.warmup, r.fps, r.encoder, r.frame_bytes
        );
        for (name, stats) in [
            ("decode", r.decode),
            ("upload", r.upload),
            ("composite", r.composite),
            ("output", r.output),
            ("encode-in", r.encode_prepare),
            ("encode-sub", r.encode),
            ("total", r.total),
        ] {
            let _ = writeln!(
                out,
                "  {name:<10} p50={:>7.3}ms  p95={:>7.3}ms  p99={:>7.3}ms  mean={:>7.3}ms",
                stats.p50_ms, stats.p95_ms, stats.p99_ms, stats.mean_ms
            );
        }
        let _ = writeln!(
            out,
            "  encode-total        {:.3}ms for {} frames ({:.1} FPS; finalize {:.3}ms)",
            r.encode_total_ms, r.frames, r.encode_fps, r.encode_finalize_ms
        );
        let _ = writeln!(
            out,
            "  pcie copies/frame   {:.2} (upload {:.2}, readback {:.2})",
            r.pcie_copies_per_frame, r.upload_copies_per_frame, r.readback_copies_per_frame
        );
    }
    if let Some(p) = &report.pipelined {
        let _ = writeln!(
            out,
            "\n[input {} | {}x{} | {}/{} frames (rendered/requested) | {:.1} FPS | encoder {} | {} | hw-decode {} | total {:.1}ms]",
            p.input,
            p.width,
            p.height,
            p.frames,
            p.requested_frames,
            p.fps,
            p.encoder,
            p.pixel_format,
            p.hardware_decode,
            p.total_ms
        );
        let _ = writeln!(
            out,
            "  stages avg: decode={:.3}ms  composite={:.3}ms  encode-sub={:.3}ms  finalize={:.3}ms  bottleneck={}",
            p.decode_ms, p.composite_ms, p.encode_ms, p.finalize_ms, p.bottleneck
        );
        let _ = writeln!(
            out,
            "  frame interval ms: p50={:.3}  p95={:.3}  p99={:.3}  mean={:.3}",
            p.frame_interval.p50_ms,
            p.frame_interval.p95_ms,
            p.frame_interval.p99_ms,
            p.frame_interval.mean_ms
        );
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
        let Ok(gpu) = RenderDevice::new_headless() else {
            return;
        };
        let compositor = Compositor::new(&gpu.device).expect("compositor");
        let detected = kerframe_media::detect_software_encoders();
        let report = execute_bench_on_gpu(
            &gpu,
            &compositor,
            &[("320x180", 320, 180)],
            4,
            1,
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
        assert_eq!(entry.frames, 4);
        assert_eq!(entry.frame_bytes, 320 * 180 * 3 / 2);
        assert!(entry.fps.is_finite() && entry.fps > 0.0);
        assert!(!entry.encoder.is_empty());
        assert!(entry.encode.p50_ms > 0.0);
        assert!(entry.encode_total_ms > 0.0);
        assert!(entry.encode_fps > 0.0);
        assert!(entry.pcie_copies_per_frame > 0.0);
        assert!(entry.total.p50_ms > 0.0);
        assert!(entry.total.p99_ms >= entry.total.p50_ms);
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
                kind: EncoderKind::Hardware,
                available: true,
                reason: None,
                measured_ms: Some(1.0),
                capabilities: caps(vec![ExportPixelFormat::Nv12, ExportPixelFormat::Yuv420p]),
            },
            EncoderInfo {
                id: "libopenh264".to_owned(),
                codec: "h264".to_owned(),
                kind: EncoderKind::Software,
                available: true,
                reason: None,
                measured_ms: Some(1.0),
                capabilities: caps(vec![ExportPixelFormat::Yuv420p]),
            },
        ];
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
        assert_eq!(auto.options.get("preset").map(String::as_str), Some("p4"));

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
