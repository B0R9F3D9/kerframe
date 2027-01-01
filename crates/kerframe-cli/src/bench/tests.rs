//! Tests for synthetic benchmark rendering.

use kerframe_core::Rational;
use kerframe_core::export::{
    EncoderInfo, EncoderSpeed, ExportPixelFormat, RateControl, RateControlKind,
};
use kerframe_render::{BenchOutputFormat, Compositor, RenderDevice};

use super::encoder::{
    bench_format, export_pixel_format, input_rate_control, select_bench_encoder,
    source_pixel_candidates,
};
use super::report::{compute_percentiles, format_bench_report};
use super::synthetic::{build_synthetic_scene, execute_bench_on_gpu, motion_phase};
use super::{BenchResolution, Scene};

#[test]
fn smoke_resolution_is_separate_from_benchmark_defaults() {
    assert_eq!(BenchResolution::P360.dimensions(), &[("360p", 640, 360)]);
    assert_eq!(
        BenchResolution::Both.dimensions(),
        &[("1080p", 1920, 1080), ("4k", 3840, 2160)]
    );
}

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
    let caps = |formats: Vec<ExportPixelFormat>| kerframe_core::export::EncoderCapabilities {
        supported_pixel_formats: formats,
        max_width: 4096,
        max_height: 4096,
        ..kerframe_core::export::EncoderCapabilities::default()
    };
    let detected = vec![
        EncoderInfo {
            id: "h264_nvenc".to_owned(),
            codec: "h264".to_owned(),
            kind: kerframe_core::export::EncoderKind::Hardware,
            available: true,
            reason: None,
            measured_ms: Some(1.0),
            capabilities: caps(vec![ExportPixelFormat::Nv12, ExportPixelFormat::Yuv420p]),
        },
        EncoderInfo {
            id: "libopenh264".to_owned(),
            codec: "h264".to_owned(),
            kind: kerframe_core::export::EncoderKind::Software,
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
