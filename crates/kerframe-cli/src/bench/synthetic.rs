use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use kerframe_core::export::{EncoderInfo, EncoderSpeed};
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, BlendMode, CanvasSettings, Clip, ClipId,
    ColorMetadata, ColorSpace, PixelFormat, Project, Rational, Track, TrackId, TrackKind,
    Transform, Vec2, online_asset,
};
use kerframe_media::{
    EncodeInputFrame, FrameError, FrameProvider, FrameRequest, FrameSet, MediaEncoder,
    MoovPlacement, Plane, VideoEncodeSpec, VideoFrame,
};
use kerframe_render::{BenchFrameTimings, BenchOutputFormat, Compositor, RenderDevice};
use kerframe_session::export::plan_export;

use super::encoder::{
    BenchOutputGuard, bench_config, bench_format, detect_encoder_candidates, select_bench_encoder,
    synthetic_output_path,
};
use super::report::{compute_percentiles, duration_ms};
use super::{BenchReport, ResolutionBenchReport, Scene};

pub(super) fn execute_bench_with_encoder(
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

pub(super) fn execute_bench_on_gpu(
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
    let path = synthetic_output_path(label, width, height, output_dir);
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
        Some(
            plan_export(&project, &config)?
                .video
                .ok_or_else(|| anyhow::anyhow!("benchmark export requires video"))?,
        )
    } else {
        None
    };
    let format = spec
        .as_ref()
        .map_or(format, |s| bench_format(s.pixel_format));
    let slots = if spec.is_some() { frames.min(8) } else { 1 } as usize;
    let mut ring = vec![Vec::new(); slots];
    let has_encoder = encode_choice.is_some();

    let render = {
        let mut pass = SyntheticRenderPass {
            gpu,
            compositor,
            project: &project,
            provider: &mut provider,
            label,
            width,
            height,
            frames,
            warmup,
            format,
            fps,
            slots,
        };
        pass.measure(&mut ring)?
    };
    drop((project, provider));
    compositor.clear_layer_cache();

    let encode = measure_synthetic_encode(&path, spec, &ring, frames, encode_warmup)?;
    Ok(build_resolution_report(ResolutionReportInput {
        label,
        width,
        height,
        frames,
        warmup,
        scene,
        encoder: encoder_id,
        format,
        encode_warmup,
        has_encoder,
        render,
        encode,
    }))
}

struct SyntheticRenderPass<'a> {
    gpu: &'a RenderDevice,
    compositor: &'a Compositor,
    project: &'a Project,
    provider: &'a mut SyntheticBenchProvider,
    label: &'a str,
    width: u32,
    height: u32,
    frames: u32,
    warmup: u32,
    format: BenchOutputFormat,
    fps: Rational,
    slots: usize,
}

struct SyntheticRenderMeasurements {
    decode_ms: Vec<f64>,
    upload_ms: Vec<f64>,
    composite_ms: Vec<f64>,
    output_ms: Vec<f64>,
    gpu_wait_ms: Vec<f64>,
    readback_ms: Vec<f64>,
    compose_total_ms: Vec<f64>,
    frame_bytes: usize,
    upload_copies_total: u64,
    readback_copies_total: u64,
    upload_bytes_total: u64,
    readback_bytes_total: u64,
    timing_source: &'static str,
    paths: kerframe_render::FramePaths,
    invalid_gpu_samples: usize,
    render_wall: Duration,
}

impl SyntheticRenderMeasurements {
    fn new(capacity: usize) -> Self {
        Self {
            decode_ms: Vec::with_capacity(capacity),
            upload_ms: Vec::with_capacity(capacity),
            composite_ms: Vec::with_capacity(capacity),
            output_ms: Vec::with_capacity(capacity),
            gpu_wait_ms: Vec::with_capacity(capacity),
            readback_ms: Vec::with_capacity(capacity),
            compose_total_ms: Vec::with_capacity(capacity),
            frame_bytes: 0,
            upload_copies_total: 0,
            readback_copies_total: 0,
            upload_bytes_total: 0,
            readback_bytes_total: 0,
            timing_source: "cpu-wall",
            paths: kerframe_render::FramePaths::default(),
            invalid_gpu_samples: 0,
            render_wall: Duration::ZERO,
        }
    }

    fn record(&mut self, measured: &BenchFrameTimings, elapsed: Duration) {
        self.frame_bytes = measured.byte_len;
        self.upload_copies_total = self
            .upload_copies_total
            .saturating_add(u64::from(measured.upload_copies));
        self.readback_copies_total = self
            .readback_copies_total
            .saturating_add(u64::from(measured.readback_copies));
        self.upload_bytes_total = self
            .upload_bytes_total
            .saturating_add(measured.upload_bytes);
        self.readback_bytes_total = self
            .readback_bytes_total
            .saturating_add(measured.readback_bytes);
        self.paths = measured.paths;
        self.timing_source = measured.timing_source;
        self.decode_ms.push(duration_ms(measured.decode));
        self.upload_ms.push(duration_ms(measured.upload));
        self.composite_ms.push(duration_ms(measured.composite));
        self.output_ms.push(duration_ms(measured.output));
        self.gpu_wait_ms.push(duration_ms(measured.gpu_wait));
        self.readback_ms.push(duration_ms(measured.readback));
        self.invalid_gpu_samples += usize::from(measured.invalid_gpu_sample);
        self.compose_total_ms.push(duration_ms(elapsed));
    }

    fn reset(&mut self) {
        for samples in [
            &mut self.decode_ms,
            &mut self.upload_ms,
            &mut self.composite_ms,
            &mut self.output_ms,
            &mut self.gpu_wait_ms,
            &mut self.readback_ms,
            &mut self.compose_total_ms,
        ] {
            samples.clear();
        }
        self.upload_copies_total = 0;
        self.readback_copies_total = 0;
        self.upload_bytes_total = 0;
        self.readback_bytes_total = 0;
    }
}

impl SyntheticRenderPass<'_> {
    fn measure(&mut self, ring: &mut [Vec<u8>]) -> Result<SyntheticRenderMeasurements> {
        let gpu_timing = self.warmup_probe(ring)?;
        self.measure_frames(ring, gpu_timing)
    }

    fn warmup_probe(&mut self, ring: &mut [Vec<u8>]) -> Result<bool> {
        let mut gpu_timing = true;
        for idx in 0..self.warmup.max(1) {
            let time_us = self.fps.frame_to_us_round(i64::from(idx));
            let slot = &mut ring[idx as usize % self.slots];
            let probe = self.compositor.benchmark_frame_stages(
                &self.gpu.device,
                &self.gpu.queue,
                self.project,
                time_us,
                self.provider,
                self.width,
                self.height,
                self.format,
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
        Ok(gpu_timing)
    }

    fn measure_frames(
        &mut self,
        ring: &mut [Vec<u8>],
        mut gpu_timing: bool,
    ) -> Result<SyntheticRenderMeasurements> {
        let count = self.frames as usize;
        let mut timings = SyntheticRenderMeasurements::new(count);
        if self.warmup == 0 {
            self.compositor.clear_layer_cache();
        }
        let render_wall = loop {
            let render_started = Instant::now();
            for idx in 0..self.frames {
                let frame_idx = self.warmup.saturating_add(idx);
                let time_us = self.fps.frame_to_us_round(i64::from(frame_idx));
                let started = Instant::now();
                let slot = &mut ring[motion_phase(idx as usize, self.slots)];
                let measured = self
                    .compositor
                    .benchmark_frame_stages(
                        &self.gpu.device,
                        &self.gpu.queue,
                        self.project,
                        time_us,
                        self.provider,
                        self.width,
                        self.height,
                        self.format,
                        gpu_timing,
                        std::mem::take(slot),
                    )
                    .with_context(|| format!("benchmark failed on {} frame {idx}", self.label))?;
                timings.record(&measured, started.elapsed());
                *slot = measured.data;
            }
            let wall = render_started.elapsed();
            if !gpu_timing
                || (timings.invalid_gpu_samples == 0
                    && timings.composite_ms.iter().any(|&v| v > 0.)
                    && timings.output_ms.iter().any(|&v| v > 0.))
            {
                break wall;
            }
            // Restart the whole pass so GPU and CPU samples never share a distribution.
            if timings.invalid_gpu_samples == 0 {
                timings.invalid_gpu_samples = count;
            }
            gpu_timing = false;
            self.compositor.clear_layer_cache();
            timings.reset();
        };
        timings.render_wall = render_wall;
        Ok(timings)
    }
}

struct SyntheticEncodeMeasurements {
    prepare_ms: Vec<f64>,
    encode_ms: Vec<f64>,
    finalize_ms: f64,
    total_ms: f64,
    fps: f64,
    wall: Duration,
}

fn measure_synthetic_encode(
    path: &Path,
    spec: Option<VideoEncodeSpec>,
    ring: &[Vec<u8>],
    frames: u32,
    encode_warmup: u32,
) -> Result<SyntheticEncodeMeasurements> {
    let Some(mut spec) = spec else {
        return Ok(SyntheticEncodeMeasurements {
            prepare_ms: vec![0.0; frames as usize],
            encode_ms: vec![0.0; frames as usize],
            finalize_ms: 0.0,
            total_ms: 0.0,
            fps: 0.0,
            wall: Duration::ZERO,
        });
    };
    let slots = ring.len();
    let count = frames as usize;
    let _guard = BenchOutputGuard(path.to_path_buf());
    let mut input = EncodeInputFrame::new(&spec)?;
    if encode_warmup > 0 {
        let warm_path = path.with_extension("warmup.mp4");
        let _warm_guard = BenchOutputGuard(warm_path.clone());
        spec.expected_frames = u64::from(encode_warmup);
        let mut warm =
            MediaEncoder::create_with_streams(&warm_path, Some(&spec), None, MoovPlacement::End)?;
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
        MediaEncoder::create_with_streams(path, Some(&spec), None, MoovPlacement::End)?;
    let mut prepare_ms = Vec::with_capacity(count);
    let mut encode_ms = Vec::with_capacity(count);
    let samples = (0..).map(|i| &ring[motion_phase(i, slots)]);
    let pass_started = Instant::now();
    for data in samples.take(count) {
        let prep_started = Instant::now();
        input.copy_from(data)?;
        prepare_ms.push(duration_ms(prep_started.elapsed()));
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
    let finalize_ms = duration_ms(finalize_started.elapsed());
    let wall = pass_started.elapsed();
    let total_ms = duration_ms(wall);
    let fps = if wall.as_secs_f64() > 0.0 {
        f64::from(frames) / wall.as_secs_f64()
    } else {
        0.0
    };
    Ok(SyntheticEncodeMeasurements {
        prepare_ms,
        encode_ms,
        finalize_ms,
        total_ms,
        fps,
        wall,
    })
}

struct ResolutionReportInput<'a> {
    label: &'a str,
    width: u32,
    height: u32,
    frames: u32,
    warmup: u32,
    scene: Scene,
    encoder: String,
    format: BenchOutputFormat,
    encode_warmup: u32,
    has_encoder: bool,
    render: SyntheticRenderMeasurements,
    encode: SyntheticEncodeMeasurements,
}

fn build_resolution_report(input: ResolutionReportInput<'_>) -> ResolutionBenchReport {
    let render_fps = if input.render.render_wall.is_zero() {
        0.
    } else {
        f64::from(input.frames) / input.render.render_wall.as_secs_f64()
    };
    let total_wall = input.render.render_wall + input.encode.wall;
    let fps_measured = if total_wall.as_secs_f64() > 0.0 {
        f64::from(input.frames) / total_wall.as_secs_f64()
    } else {
        0.0
    };
    let frame_count = f64::from(input.frames);
    let upload_copies_per_frame = input.render.upload_copies_total as f64 / frame_count;
    let readback_copies_per_frame = input.render.readback_copies_total as f64 / frame_count;
    let upload_bytes_per_frame = input.render.upload_bytes_total as f64 / frame_count;
    let readback_bytes_per_frame = input.render.readback_bytes_total as f64 / frame_count;
    ResolutionBenchReport {
        label: input.label.to_owned(),
        width: input.width,
        height: input.height,
        frames: input.frames,
        warmup: input.warmup,
        frame_bytes: input.render.frame_bytes,
        fps: fps_measured,
        encoder: input.encoder,
        decode: compute_percentiles(&input.render.decode_ms),
        upload: compute_percentiles(&input.render.upload_ms),
        composite: compute_percentiles(&input.render.composite_ms),
        output: compute_percentiles(&input.render.output_ms),
        gpu_wait: compute_percentiles(&input.render.gpu_wait_ms),
        readback: compute_percentiles(&input.render.readback_ms),
        encode_prepare: compute_percentiles(&input.encode.prepare_ms),
        encode: compute_percentiles(&input.encode.encode_ms),
        encode_finalize_ms: input.encode.finalize_ms,
        encode_total_ms: input.encode.total_ms,
        encode_fps: input.encode.fps,
        upload_copies_per_frame,
        readback_copies_per_frame,
        pcie_copies_per_frame: upload_copies_per_frame + readback_copies_per_frame,
        upload_bytes_per_frame,
        readback_bytes_per_frame,
        pcie_bytes_per_frame: upload_bytes_per_frame + readback_bytes_per_frame,
        render_total: compute_percentiles(&input.render.compose_total_ms),
        render_fps,
        pipelined_ceiling_fps: input.has_encoder.then(|| render_fps.min(input.encode.fps)),
        encode_effective_ms: input.encode.total_ms / frame_count,
        pixel_format: format!("{:?}", input.format).to_ascii_lowercase(),
        paths: input.render.paths,
        invalid_gpu_samples: input.render.invalid_gpu_samples,
        timing_source: input.render.timing_source,
        scene: input.scene,
        encode_warmup: if input.has_encoder {
            input.encode_warmup
        } else {
            0
        },
        sequential_ms: duration_ms(total_wall) / frame_count,
    }
}

pub(super) fn motion_phase(index: usize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = len - 1;
    last - (index % (2 * last)).abs_diff(last)
}

pub(super) struct SyntheticBenchProvider {
    pub(super) phase_origin: usize,
    pub(super) bg_template: Vec<VideoFrame>,
    pub(super) fg_template: VideoFrame,
}

impl FrameProvider for SyntheticBenchProvider {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        let base = match request.asset.id.as_str() {
            "bg" => {
                let index =
                    ((request.target_pts_us.max(0) as u64 * 30 + 500_000) / 1_000_000) as usize;
                &self.bg_template
                    [motion_phase(index.abs_diff(self.phase_origin), self.bg_template.len())]
            }
            id if id.starts_with("fg") => &self.fg_template,
            _ => return Err(FrameError::Offline(request.asset.id.clone())),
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

pub(super) fn build_synthetic_scene(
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
    let (fg_w, fg_h) = insert_synthetic_assets(&mut project, scene, width, height, duration_us);
    project.timeline.tracks = synthetic_tracks(scene, duration_us);
    let (bg_template, fg_template) = synthetic_frames(width, height, fg_w, fg_h);

    (
        project,
        SyntheticBenchProvider {
            phase_origin: 0,
            bg_template,
            fg_template,
        },
    )
}

fn insert_synthetic_assets(
    project: &mut Project,
    scene: Scene,
    width: u32,
    height: u32,
    duration_us: i64,
) -> (u32, u32) {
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
    (fg_w, fg_h)
}

fn synthetic_transform(
    position: Vec2,
    scale: f32,
    rotation: f32,
    opacity: f32,
    blend_mode: BlendMode,
) -> Transform {
    Transform {
        position: Animated::Static(position),
        scale: Animated::Static(scale),
        rotation: Animated::Static(rotation),
        anchor: Vec2::new(0.5, 0.5),
        opacity: Animated::Static(opacity),
        blend_mode,
        fit: kerframe_core::FitMode::Contain,
        flip_x: false,
        flip_y: false,
    }
}

fn synthetic_tracks(scene: Scene, duration_us: i64) -> Vec<Arc<Track>> {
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
    fg_clip.transform =
        synthetic_transform(Vec2::new(0.25, 0.2), 0.6, 12.0, 0.9, BlendMode::Normal);

    let mut bg_track = Track::new(TrackId::from("t-bg"), TrackKind::Video, "BG");
    bg_track.clips.push(bg_clip);
    let mut fg_track = Track::new(TrackId::from("t-fg"), TrackKind::Video, "FG");
    fg_track.clips.push(Arc::new(fg_clip));
    let mut tracks = vec![Arc::new(bg_track)];
    if scene != Scene::One {
        tracks.push(Arc::new(fg_track));
    }
    if scene == Scene::Fx {
        tracks.extend(fx_overlay_tracks(duration_us));
    }
    tracks
}

fn fx_overlay_tracks(duration_us: i64) -> Vec<Arc<Track>> {
    let mut tracks = Vec::new();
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
        clip.transform = synthetic_transform(position, scale, rotation, opacity, blend_mode);
        clip.layer_params.corner_radius = Animated::Static(corner_radius);
        clip.layer_params.border_width = Animated::Static(border_width);
        let mut track = Track::new(TrackId::from(track_id), TrackKind::Video, track_id);
        track.clips.push(Arc::new(clip));
        tracks.push(Arc::new(track));
    }
    tracks
}

fn synthetic_frames(
    width: u32,
    height: u32,
    fg_w: u32,
    fg_h: u32,
) -> (Vec<VideoFrame>, VideoFrame) {
    let bg_template = synthetic_bg_template(width, height);
    let fg_bytes = (0..fg_w as usize * fg_h as usize)
        .flat_map(|i| {
            let v = pattern(i, fg_w, 3);
            [v, 255 - v, v.rotate_left(2), 200]
        })
        .collect::<Vec<u8>>();
    let fg_template = VideoFrame::rgba8(fg_w, fg_h, fg_bytes, ColorMetadata::default(), 0);
    (bg_template, fg_template)
}

fn synthetic_bg_template(width: u32, height: u32) -> Vec<VideoFrame> {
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
    (0..8)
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
        .collect()
}
