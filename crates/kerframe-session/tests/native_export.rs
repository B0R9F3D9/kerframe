//! End-to-end GPU composite and native encoder tests.
//!
//! The GPL FFmpeg 8 toolchain provides `ffmpeg` and `ffprobe` for fixture generation
//! and independent verification of the muxed streams.

#![expect(
    clippy::panic,
    reason = "integration test helpers report setup failures directly"
)]

#[path = "../../kerframe-render/tests/common/mod.rs"]
mod common;
#[path = "../../../tests/support/mp4.rs"]
mod mp4;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Duration;

use common::{
    MockProvider, TempDir, canvas, decode_video_frame_raw, max_channel_diff, media_asset,
    media_clip, nv12_to_yuv420p, probe_video, psnr, quadrant_rgba, require_ffmpeg, require_ffprobe,
    solid_rgba, track,
};
use kerframe_core::export::{
    ExportConfig, ExportPixelFormat, ExportStage, ExportStatus, RateControl,
};
use kerframe_core::{
    AssetId, AssetKind, BlendMode, Crop, Project, Rational, TrackKind, Transform, Vec2,
};
use kerframe_render::{Compositor, RenderDevice, RenderError};
use kerframe_session::export::{
    AudioSampleSource, ExportOptions, ExportPlan, ExportReport, available_encoders, export_video,
    export_video_with_options, plan_export,
};

fn setup() -> (RenderDevice, Compositor) {
    let gpu = match RenderDevice::new_headless() {
        Ok(gpu) => gpu,
        Err(error) => panic!("headless wgpu device unavailable: {error}"),
    };
    let compositor = match Compositor::new(&gpu.device) {
        Ok(compositor) => compositor,
        Err(error) => panic!("compositor pipeline creation failed: {error}"),
    };
    (gpu, compositor)
}

fn pick_h264_encoder() -> (String, RateControl) {
    require_ffmpeg();
    let encoders = match available_encoders() {
        Ok(encoders) => encoders,
        Err(error) => panic!("ffmpeg -encoders failed: {error}"),
    };
    if encoders.iter().any(|candidate| candidate == "libx264") {
        return ("libx264".to_owned(), RateControl::Crf { crf: 16.0 });
    }
    if let Some(detected) = kerframe_media::detect_encoders()
        .into_iter()
        .find(|info| info.available && info.codec == "h264" && !info.id.ends_with("_vaapi"))
    {
        let rc = if detected
            .capabilities
            .supported_rate_controls
            .contains(&kerframe_core::export::RateControlKind::Crf)
        {
            RateControl::Crf { crf: 16.0 }
        } else {
            RateControl::Vbr {
                target_kbps: 4_000,
                max_kbps: None,
            }
        };
        return (detected.id, rc);
    }
    panic!("no working H.264 FFmpeg encoder found in {encoders:?}");
}

fn pick_10bit_encoder() -> (&'static str, String, RateControl) {
    require_ffmpeg();
    let encoders = match available_encoders() {
        Ok(encoders) => encoders,
        Err(error) => panic!("ffmpeg -encoders failed: {error}"),
    };
    if encoders.iter().any(|candidate| candidate == "libx265") {
        return ("hevc", "libx265".to_owned(), RateControl::Crf { crf: 10.0 });
    }
    if encoders.iter().any(|candidate| candidate == "libsvtav1") {
        return (
            "av1",
            "libsvtav1".to_owned(),
            RateControl::Crf { crf: 18.0 },
        );
    }
    if let Some(detected) = kerframe_media::detect_encoders().into_iter().find(|info| {
        info.available
            && !info.id.ends_with("_vaapi")
            && info
                .capabilities
                .supported_pixel_formats
                .contains(&ExportPixelFormat::Yuv420p10le)
    }) {
        let codec = if detected.codec == "av1" {
            "av1"
        } else {
            "hevc"
        };
        let rc = if detected
            .capabilities
            .supported_rate_controls
            .contains(&kerframe_core::export::RateControlKind::Crf)
        {
            RateControl::Crf { crf: 18.0 }
        } else {
            RateControl::Vbr {
                target_kbps: 6_000,
                max_kbps: None,
            }
        };
        return (codec, detected.id, rc);
    }
    panic!("no 10-bit yuv420p10le FFmpeg encoder found in {encoders:?}");
}

fn export_project(width: u32, height: u32, duration_us: i64) -> Project {
    let mut project = Project::new(canvas(width, height));
    project.assets.insert(
        AssetId::from("bg"),
        media_asset("bg", AssetKind::Image, width, height, 0),
    );
    project.assets.insert(
        AssetId::from("fg"),
        media_asset("fg", AssetKind::Image, width, height, 0),
    );
    let mut fg_clip = media_clip("fg-clip", "fg", 0, duration_us);
    fg_clip.transform = Transform {
        position: kerframe_core::Animated::Static(Vec2::new(0.2, -0.15)),
        scale: kerframe_core::Animated::Static(0.55),
        rotation: kerframe_core::Animated::Static(18.0),
        anchor: Vec2::new(0.5, 0.5),
        opacity: kerframe_core::Animated::Static(0.85),
        blend_mode: BlendMode::Normal,
        fit: kerframe_core::FitMode::Contain,
        flip_x: false,
        flip_y: false,
    };
    fg_clip.crop = Crop {
        left: 0.1,
        right: 0.1,
        top: 0.05,
        bottom: 0.05,
    };
    project.timeline.tracks = vec![
        track(
            "bg",
            TrackKind::Video,
            vec![media_clip("bg-clip", "bg", 0, duration_us)],
        ),
        track("fg", TrackKind::Video, vec![fg_clip]),
    ];
    project
}

fn export_provider(width: u32, height: u32) -> MockProvider {
    let bg = quadrant_rgba(
        width,
        height,
        [
            [30, 60, 200, 255],
            [200, 90, 40, 255],
            [30, 60, 200, 255],
            [200, 90, 40, 255],
        ],
    );
    MockProvider::new()
        .with("bg", bg)
        .with("fg", solid_rgba(width, height, [220, 180, 60, 200]))
}

fn solid_color_project(width: u32, height: u32) -> Project {
    let mut project = Project::new(canvas(width, height));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    // 33_333 us at 30 fps -> ceil(0.99999) = exactly one exported frame.
    project.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "src", 0, 33_333)],
    )];
    project
}

fn assert_stream_tags(
    info: &BTreeMap<String, String>,
    width: &str,
    height: &str,
    codec: &str,
    pix_fmt: &str,
    frames: &str,
) {
    assert_eq!(
        info.get("width").map(String::as_str),
        Some(width),
        "{info:?}"
    );
    assert_eq!(
        info.get("height").map(String::as_str),
        Some(height),
        "{info:?}"
    );
    assert_eq!(
        info.get("codec_name").map(String::as_str),
        Some(codec),
        "{info:?}"
    );
    assert_eq!(
        info.get("pix_fmt").map(String::as_str),
        Some(pix_fmt),
        "{info:?}"
    );
    assert_eq!(
        info.get("nb_read_frames").map(String::as_str),
        Some(frames),
        "{info:?}"
    );
    assert_eq!(
        info.get("color_space").map(String::as_str),
        Some("bt709"),
        "{info:?}"
    );
    assert_eq!(
        info.get("color_range").map(String::as_str),
        Some("tv"),
        "{info:?}"
    );
    assert_eq!(
        info.get("color_primaries").map(String::as_str),
        Some("bt709"),
        "{info:?}"
    );
    assert_eq!(
        info.get("color_transfer").map(String::as_str),
        Some("bt709"),
        "{info:?}"
    );
    let parsed_w: u32 = width.parse().unwrap_or(0);
    let parsed_h: u32 = height.parse().unwrap_or(0);
    assert_eq!(parsed_w % 2, 0, "export width must be even");
    assert_eq!(parsed_h % 2, 0, "export height must be even");
}

struct SilentSource;

impl AudioSampleSource for SilentSource {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn channels(&self) -> u16 {
        2
    }

    fn next_samples(&mut self, frames: usize) -> Result<Vec<f32>, RenderError> {
        Ok(vec![0.0; frames * 2])
    }
}

struct H264Run {
    gpu: RenderDevice,
    compositor: Compositor,
    dir: TempDir,
    project: Project,
    encoder: String,
    plan: ExportPlan,
    report: ExportReport,
    statuses: Vec<ExportStatus>,
    output_path: String,
}

impl H264Run {
    fn run() -> Self {
        require_ffmpeg();
        require_ffprobe();
        let (encoder, _) = pick_h264_encoder();
        let (gpu, compositor) = setup();
        // 333_333 us at 30 fps -> ceil(9.99999) = 10 frames.
        let project = export_project(320, 180, 333_333);
        let mut provider = export_provider(320, 180);
        let dir = TempDir::new("h264");
        let output_path = dir.join("h264.mp4").to_string_lossy().into_owned();
        let config = ExportConfig {
            output_path: output_path.clone(),
            codec: "h264".to_owned(),
            encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder.clone()),
            rate_control: RateControl::Vbr {
                target_kbps: 5_000,
                max_kbps: None,
            },
            preset: Some("ultrafast".to_owned()),
            ..ExportConfig::default()
        };
        let plan = match plan_export(&project, &config) {
            Ok(plan) => plan,
            Err(error) => panic!("plan_export failed: {error}"),
        };
        assert_eq!(plan.total_frames, 10);
        assert_eq!(plan.encoder, encoder);
        assert_eq!(plan.output_path, output_path);

        let mut statuses: Vec<ExportStatus> = Vec::new();
        let report = match export_video(
            &gpu,
            &compositor,
            &project,
            &config,
            &mut provider,
            None,
            &mut |status| statuses.push(status),
        ) {
            Ok(report) => report,
            Err(error) => panic!("export failed: {error}"),
        };

        Self {
            gpu,
            compositor,
            dir,
            project,
            encoder,
            plan,
            report,
            statuses,
            output_path,
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("h264.mp4")
    }

    fn assert_report_contract(&self) {
        assert_eq!(self.report.total_frames, 10);
        assert_eq!(self.report.frames_rendered, 10);
        assert_eq!(self.report.width, 320);
        assert_eq!(self.report.height, 180);
        assert_eq!(self.report.fps, Rational::new(30, 1));
        assert_eq!(self.report.output_path, self.output_path);
        assert_eq!(self.report.encoder, self.encoder);
        assert_eq!(self.report.timings.frames, 10);
        assert!(self.report.elapsed > Duration::ZERO);
        assert!(self.report.timings.composite_total > Duration::ZERO);
    }

    fn assert_ffmpeg_arg_contract(&self) {
        let Some(spec) = self.plan.video.as_ref() else {
            panic!("video spec");
        };
        assert_eq!(spec.encoder, self.encoder);
        assert_eq!(spec.width, 320);
        assert_eq!(spec.height, 180);
        assert_eq!(spec.fps, Rational::new(30, 1));
        assert_eq!(spec.pixel_format, ExportPixelFormat::Yuv420p);
        assert!(spec.internal_options.contains_key("b"));
    }

    fn assert_status_lifecycle(&self) {
        // Status lifecycle: Preparing -> Rendering x10 -> Finalizing -> Completed.
        let statuses = &self.statuses;
        let Some(first) = statuses.first() else {
            panic!("no status events emitted");
        };
        assert_eq!(first.stage, ExportStage::Preparing);
        assert_eq!(first.total_frames, 10);
        assert_eq!(first.frames_rendered, 0);
        assert_eq!(
            first.output_path.as_deref(),
            Some(self.output_path.as_str())
        );
        let rendering: Vec<&ExportStatus> = statuses
            .iter()
            .filter(|status| status.stage == ExportStage::Rendering)
            .collect();
        assert_eq!(rendering.len(), 10);
        for (index, status) in rendering.iter().enumerate() {
            assert_eq!(status.frames_rendered, index as u64 + 1);
            assert_eq!(status.total_frames, 10);
            assert!(status.progress > 0.0 && status.progress <= 1.0);
            assert!(status.current_fps > 0.0, "sliding FPS must be positive");
            assert!(status.speed > 0.0, "speed must be positive");
            assert!(status.bottleneck.is_some());
            if index + 1 < 10 {
                assert!(status.eta_us.is_some_and(|eta| eta > 0));
            } else {
                assert!(status.eta_us.is_none());
            }
        }
        assert!(
            statuses
                .iter()
                .any(|status| status.stage == ExportStage::Finalizing)
        );
        let Some(last) = statuses.last() else {
            panic!("no final status emitted");
        };
        assert_eq!(last.stage, ExportStage::Completed);
        assert_eq!(last.frames_rendered, 10);
        assert_eq!(last.total_frames, 10);
        assert!((last.progress - 1.0).abs() < 1e-6);
        assert!(last.error.is_none());
        assert!(last.eta_us.is_none());
        assert_eq!(last.output_path.as_deref(), Some(self.output_path.as_str()));
        let finalizing_index = statuses
            .iter()
            .position(|status| status.stage == ExportStage::Finalizing)
            .unwrap_or(usize::MAX);
        let completed_index = statuses
            .iter()
            .position(|status| status.stage == ExportStage::Completed)
            .unwrap_or(0);
        assert!(finalizing_index < completed_index);
    }

    fn assert_output_and_redecoded_frames(&self) {
        let path = self.path();
        // Output file exists and has the expected stream properties and color tags.
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => panic!("exported file missing: {error}"),
        };
        assert!(metadata.len() > 1000, "exported mp4 is suspiciously small");
        let info = match probe_video(&path) {
            Ok(info) => info,
            Err(error) => panic!("ffprobe failed for exported file: {error}"),
        };
        assert_stream_tags(&info, "320", "180", "h264", "yuv420p", "10");

        // Re-decode first and middle frames and compare against the compositor's NV12 output.
        for frame_index in [0_u32, 5] {
            let decoded = decode_video_frame_raw(&path, frame_index, "yuv420p");
            let time_us = self.plan.fps.frame_to_us_round(i64::from(frame_index));
            let mut expected_provider = export_provider(320, 180);
            let yuv = match self.compositor.render_yuv420p(
                &self.gpu.device,
                &self.gpu.queue,
                &self.project,
                time_us,
                &mut expected_provider,
                320,
                180,
            ) {
                Ok(frame) => frame,
                Err(error) => panic!("expected render_yuv420p failed: {error}"),
            };
            let expected = yuv.data();
            assert_eq!(
                decoded.len(),
                expected.len(),
                "frame {frame_index} decoded size mismatch"
            );
            let max_diff = max_channel_diff(&decoded, &expected);
            let quality = psnr(&decoded, &expected);
            let max_allowed_diff = if self.encoder == "libx264" { 12 } else { 20 };
            assert!(
                max_diff <= max_allowed_diff,
                "frame {frame_index}: max channel diff {max_diff} exceeds {max_allowed_diff} (PSNR {quality:.2} dB)"
            );
            assert!(
                quality >= 35.0,
                "frame {frame_index}: PSNR {quality:.2} dB below 35 dB"
            );
        }
    }
}

#[test]
fn export_h264_mp4_320x180_10_frames_end_to_end() {
    let run = H264Run::run();

    run.assert_report_contract();
    run.assert_ffmpeg_arg_contract();
    run.assert_status_lifecycle();
    run.assert_output_and_redecoded_frames();
}

fn max_u16_code_diff(decoded: &[u8], expected: &[u8]) -> i32 {
    let (decoded_words, _remainder) = decoded.as_chunks::<2>();
    let (expected_words, _remainder) = expected.as_chunks::<2>();
    let mut max_code_diff = 0_i32;
    for (actual, expected) in decoded_words.iter().zip(expected_words.iter()) {
        let actual_code = i32::from(u16::from_le_bytes(*actual));
        let expected_code = i32::from(u16::from_le_bytes(*expected));
        max_code_diff = max_code_diff.max((actual_code - expected_code).abs());
    }

    max_code_diff
}

fn export_solid_h264_target(
    gpu: &RenderDevice,
    compositor: &Compositor,
    path: &Path,
    target: (String, RateControl),
) {
    let (h264_encoder, h264_rc) = target;
    let color = [200_u8, 120, 60, 255];
    let project = solid_color_project(320, 180);
    let mut provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let output_path = path.to_string_lossy().into_owned();
    let config = ExportConfig {
        output_path,
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(h264_encoder),
        rate_control: match h264_rc {
            RateControl::Crf { .. } => RateControl::Crf { crf: 8.0 },
            other => other,
        },
        preset: Some("medium".to_owned()),
        ..ExportConfig::default()
    };
    let plan = match plan_export(&project, &config) {
        Ok(plan) => plan,
        Err(error) => panic!("plan_export failed: {error}"),
    };
    assert_eq!(plan.total_frames, 1);
    let Some(video) = plan.video.as_ref() else {
        panic!("video spec");
    };
    assert_eq!(video.pixel_format, ExportPixelFormat::Yuv420p);
    let report = match export_video(
        gpu,
        compositor,
        &project,
        &config,
        &mut provider,
        None,
        &mut |_status| {},
    ) {
        Ok(report) => report,
        Err(error) => panic!("solid H.264 export failed: {error}"),
    };
    assert_eq!(report.frames_rendered, 1);
    let info = probe_video(path).unwrap_or_else(|error| panic!("ffprobe failed: {error}"));
    assert_stream_tags(&info, "320", "180", "h264", "yuv420p", "1");

    let mut expected_provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let expected_yuv = match compositor.render_yuv420p(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut expected_provider,
        320,
        180,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("expected render_yuv420p failed: {error}"),
    };
    let expected = expected_yuv.data();
    let decoded = decode_video_frame_raw(path, 0, "yuv420p");
    assert_eq!(decoded.len(), expected.len());
    let max_diff = max_channel_diff(&decoded, &expected);
    assert!(
        max_diff <= 4,
        "H.264 exported YUV codes drifted by {max_diff} from render_nv12 (expected <= 4); decoded sample {:?}, expected sample {:?}",
        &decoded[..8],
        &expected[..8]
    );
    assert!(
        decoded[0].abs_diff(expected[0]) <= 4,
        "luma mismatch: decoded {} expected {}",
        decoded[0],
        expected[0]
    );
}

fn export_solid_10bit_target(
    gpu: &RenderDevice,
    compositor: &Compositor,
    path: &Path,
    target: (&str, String, RateControl),
) {
    let (tenbit_codec, tenbit_encoder, tenbit_rc) = target;
    let color = [180_u8, 90, 160, 255];
    let width = 160_u32;
    let height = 90_u32;
    let project = solid_color_project(width, height);
    let mut provider = MockProvider::new().with("src", solid_rgba(width, height, color));
    let output_path = path.to_string_lossy().into_owned();
    let mut encoder_options = BTreeMap::new();
    if tenbit_encoder == "libx265" {
        encoder_options.insert("x265-params".to_owned(), "log-level=error".to_owned());
    }
    let config = ExportConfig {
        output_path,
        codec: tenbit_codec.to_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(tenbit_encoder),
        rate_control: tenbit_rc,
        preset: Some("ultrafast".to_owned()),
        pixel_format: ExportPixelFormat::Yuv420p10le,
        encoder_options,
        ..ExportConfig::default()
    };
    let plan = match plan_export(&project, &config) {
        Ok(plan) => plan,
        Err(error) => panic!("10-bit plan_export failed: {error}"),
    };
    let Some(video) = plan.video.as_ref() else {
        panic!("video spec");
    };
    assert_eq!(video.pixel_format, ExportPixelFormat::Yuv420p10le);
    assert_eq!(plan.total_frames, 1);
    let report = match export_video(
        gpu,
        compositor,
        &project,
        &config,
        &mut provider,
        None,
        &mut |_status| {},
    ) {
        Ok(report) => report,
        Err(error) => panic!("10-bit export failed: {error}"),
    };
    assert_eq!(report.frames_rendered, 1);
    let info = probe_video(path).unwrap_or_else(|error| panic!("ffprobe failed: {error}"));
    assert_stream_tags(&info, "160", "90", tenbit_codec, "yuv420p10le", "1");

    let mut expected_provider = MockProvider::new().with("src", solid_rgba(width, height, color));
    let expected10 = match compositor.render_yuv420p10(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut expected_provider,
        width,
        height,
    ) {
        Ok(frame) => frame,
        Err(error) => panic!("expected render_yuv420p10 failed: {error}"),
    };
    let expected_bytes = expected10.to_le_bytes();
    let decoded = decode_video_frame_raw(path, 0, "yuv420p10le");
    assert_eq!(decoded.len(), expected_bytes.len());
    let max_code_diff = max_u16_code_diff(&decoded, &expected_bytes);
    assert!(
        max_code_diff <= 6,
        "10-bit exported YUV codes drifted by {max_code_diff} from render_yuv420p10 (expected <= 6)"
    );
}

#[test]
fn export_solid_color_h264_preserves_yuv_codes_and_color_tags() {
    require_ffmpeg();
    require_ffprobe();
    let (h264_encoder, h264_rc) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("color_h264");

    // 8-bit H.264 one-frame solid color: decoded YUV equals render_nv12.
    let mut h264_targets = vec![(h264_encoder.clone(), h264_rc)];
    if h264_encoder != "h264_videotoolbox"
        && kerframe_media::detect_encoders()
            .into_iter()
            .any(|info| info.available && info.id == "h264_videotoolbox")
    {
        h264_targets.push((
            "h264_videotoolbox".to_owned(),
            RateControl::Vbr {
                target_kbps: 4_000,
                max_kbps: None,
            },
        ));
    }
    for (idx, target) in h264_targets.into_iter().enumerate() {
        let path = dir.join(&format!("solid_h264_{idx}.mp4"));
        export_solid_h264_target(&gpu, &compositor, &path, target);
    }
}

#[test]
fn export_solid_color_10bit_preserves_yuv_codes_and_color_tags() {
    require_ffmpeg();
    require_ffprobe();
    let (tenbit_codec, tenbit_encoder, tenbit_rc) = pick_10bit_encoder();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("color_10bit");

    // 10-bit HEVC/AV1 one-frame solid color: decoded yuv420p10le equals render_yuv420p10.
    let mut tenbit_targets = vec![(tenbit_codec, tenbit_encoder.clone(), tenbit_rc)];
    let installed = available_encoders().unwrap_or_default();
    if tenbit_encoder != "libsvtav1" && installed.iter().any(|candidate| candidate == "libsvtav1") {
        tenbit_targets.push((
            "av1",
            "libsvtav1".to_owned(),
            RateControl::Crf { crf: 18.0 },
        ));
    }
    for (idx, target) in tenbit_targets.into_iter().enumerate() {
        let path = dir.join(&format!("solid_10bit_{idx}.mp4"));
        export_solid_10bit_target(&gpu, &compositor, &path, target);
    }
}

#[test]
fn export_rejects_mismatched_audio_configuration() {
    let (gpu, compositor) = setup();
    let project = export_project(160, 90, 133_333);
    let dir = TempDir::new("export_audio_errors");

    // --- Audio config and adapter must agree: include_audio=true with None ---
    {
        let mut provider = export_provider(160, 90);
        let path = dir.join("audio_flag.mp4");
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder_id: kerframe_core::export::EncoderSelection::Specific("libx264".to_owned()),
            include_audio: true,
            ..ExportConfig::default()
        };
        let mut statuses = Vec::new();
        let result = export_video(
            &gpu,
            &compositor,
            &project,
            &config,
            &mut provider,
            None,
            &mut |s| {
                statuses.push(s);
            },
        );
        assert!(matches!(result, Err(RenderError::AudioUnsupported(_))));
        assert_eq!(
            statuses.last().map(|status| status.stage),
            Some(ExportStage::Failed)
        );
        assert!(
            statuses
                .last()
                .and_then(|status| status.error.as_ref())
                .is_some()
        );
    }

    // --- Audio config and adapter must agree: Some(Box<dyn AudioSampleSource>) ---
    {
        let mut provider = export_provider(160, 90);
        let path = dir.join("audio_source.mp4");
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder_id: kerframe_core::export::EncoderSelection::Specific("libx264".to_owned()),
            include_audio: false,
            ..ExportConfig::default()
        };
        let mut statuses = Vec::new();
        let audio: Option<Box<dyn AudioSampleSource>> = Some(Box::new(SilentSource));
        let result = export_video(
            &gpu,
            &compositor,
            &project,
            &config,
            &mut provider,
            audio,
            &mut |s| statuses.push(s),
        );
        assert!(matches!(result, Err(RenderError::AudioUnsupported(_))));
        assert_eq!(
            statuses.last().map(|status| status.stage),
            Some(ExportStage::Failed)
        );
    }
}

#[test]
fn export_pre_cancelled_does_not_truncate_or_create_output() {
    require_ffmpeg();
    require_ffprobe();
    let (encoder, rate_control) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let project = export_project(160, 90, 133_333);
    let dir = TempDir::new("export_cancel");

    // --- Pre-cancelled export must not spawn ffmpeg or create/truncate the output file ---
    let mut provider = export_provider(160, 90);
    let path = dir.join("cancel_existing.mp4");
    let sentinel = b"pre-existing-output-must-not-be-truncated";
    std::fs::write(&path, sentinel).expect("write sentinel");
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder),
        rate_control,
        ..ExportConfig::default()
    };
    let options = ExportOptions {
        job_id: "job-cancel".to_owned(),
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..ExportOptions::default()
    };
    let mut statuses = Vec::new();
    let result = export_video_with_options(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut provider,
        None,
        &options,
        &mut |s| statuses.push(s),
    );
    assert!(
        matches!(result, Err(RenderError::ExportCancelled)),
        "pre-cancelled export must return Cancelled without spawning ffmpeg, got {result:?}"
    );
    assert!(statuses.iter().all(|status| status.job_id == "job-cancel"));
    assert_eq!(
        statuses.last().map(|status| status.stage),
        Some(ExportStage::Cancelled)
    );
    assert!(
        provider.calls.is_empty(),
        "cancelled export must not render frames"
    );
    let after = std::fs::read(&path).expect("read sentinel");
    assert_eq!(after, sentinel, "pre-cancel must not truncate output");

    // Non-existent destination must not be created either.
    let missing = dir.join("cancel_missing.mp4");
    let mut config_missing = config.clone();
    config_missing.output_path = missing.to_string_lossy().into_owned();
    let result = export_video_with_options(
        &gpu,
        &compositor,
        &project,
        &config_missing,
        &mut provider,
        None,
        &options,
        &mut |_s| {},
    );
    assert!(matches!(result, Err(RenderError::ExportCancelled)));
    assert!(!missing.exists(), "pre-cancel must not create output");
}

#[test]
fn export_invalid_codec_options_fail_without_output() {
    require_ffmpeg();
    require_ffprobe();
    let (encoder, rate_control) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let project = export_project(160, 90, 133_333);
    let dir = TempDir::new("export_invalid_options");

    // --- invalid options fail without publishing a destination ---
    let mut provider = export_provider(160, 90);
    let path = dir.join("fail.mp4");
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder),
        rate_control,
        encoder_options: BTreeMap::from([("flags".to_owned(), "+global_header".to_owned())]),
        ..ExportConfig::default()
    };
    let mut statuses = Vec::new();
    let result = export_video(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut provider,
        None,
        &mut |s| {
            statuses.push(s);
        },
    );
    match result {
        Err(RenderError::ExportConfig(message)) => {
            assert!(message.contains("native codec option"), "{message}");
        }
        other => panic!("expected typed invalid codec arguments, got {other:?}"),
    }
    let Some(last) = statuses.last() else {
        panic!("failure must emit a status");
    };
    assert_eq!(last.stage, ExportStage::Failed);
    assert!(
        last.error
            .as_ref()
            .is_some_and(|error| error.contains("export configuration error"))
    );
}

#[test]
fn export_range_and_encoder_options_work_end_to_end() {
    require_ffmpeg();
    require_ffprobe();
    let (encoder, rate_control) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let project = export_project(320, 180, 1_000_000);
    let dir = TempDir::new("range_and_options");

    // --- Export range [100_000; 300_000) -> 6 frames at 30 fps, plus encoder_options ---
    let mut provider = export_provider(320, 180);
    let path = dir.join("ranged.mp4");
    let mut encoder_options = BTreeMap::new();
    let (expected_flag, expected_val) = if encoder == "libx264" {
        ("tune", "fastdecode")
    } else {
        ("threads", "2")
    };
    encoder_options.insert(expected_flag.to_owned(), expected_val.to_owned());
    let expected_cli_flag = format!("-{expected_flag}");
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder),
        rate_control,
        preset: Some("ultrafast".to_owned()),
        range: Some((100_000, 300_000)),
        encoder_options,
        ..ExportConfig::default()
    };
    let plan = plan_export(&project, &config).expect("ranged plan_export");
    assert_eq!(plan.total_frames, 6);
    assert_eq!(plan.start_us, 100_000);
    let spec = plan.video.as_ref().expect("video spec");
    let key = expected_flag.trim_start_matches('-');
    assert!(
        spec.internal_options.get(key).map(String::as_str) == Some(expected_val)
            || spec.user_options.get(key).map(String::as_str) == Some(expected_val),
        "missing native option {key}={expected_val}: {:?} / {:?}",
        spec.internal_options,
        spec.user_options
    );
    let _ = expected_cli_flag;
    let report = export_video(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut provider,
        None,
        &mut |_| {},
    )
    .expect("ranged export");
    assert_eq!(report.frames_rendered, 6);
    let info = probe_video(&path).expect("ffprobe ranged");
    assert_stream_tags(&info, "320", "180", "h264", "yuv420p", "6");
}

#[test]
fn export_raw_nv12_and_p010_pipelines_are_byte_exact() {
    require_ffmpeg();
    require_ffprobe();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("raw_nv12_p010");

    // --- Unconditional byte-exact NV12 and P010LE readback pipeline via FFmpeg rawvideo ---
    let color = [200_u8, 120, 60, 255];
    let solid = solid_color_project(320, 180);

    let nv12_path = dir.join("out_nv12.yuv");
    let mut nv12_provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let nv12_config = ExportConfig {
        output_path: nv12_path.to_string_lossy().into_owned(),
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific("rawvideo".to_owned()),
        rate_control: RateControl::Vbr {
            target_kbps: 4000,
            max_kbps: None,
        },
        pixel_format: ExportPixelFormat::Nv12,
        ..ExportConfig::default()
    };
    let nv12_plan = plan_export(&solid, &nv12_config).expect("raw nv12 plan");
    assert_eq!(
        nv12_plan.video.as_ref().expect("video").pixel_format,
        ExportPixelFormat::Nv12
    );
    let nv12_report = export_video(
        &gpu,
        &compositor,
        &solid,
        &nv12_config,
        &mut nv12_provider,
        None,
        &mut |_| {},
    )
    .expect("raw nv12 export");
    assert_eq!(nv12_report.frames_rendered, 1);
    let actual_nv12 = std::fs::read(&nv12_path).expect("read out_nv12.yuv");
    let mut exp_nv12_provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let expected_nv12 = compositor
        .render_nv12_on(&gpu, &solid, 0, &mut exp_nv12_provider, 320, 180)
        .expect("render_nv12_on");
    assert_eq!(actual_nv12, expected_nv12.data());

    let p010_path = dir.join("out_p010.yuv");
    let mut p010_provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let p010_config = ExportConfig {
        output_path: p010_path.to_string_lossy().into_owned(),
        codec: "hevc".to_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific("rawvideo".to_owned()),
        rate_control: RateControl::Vbr {
            target_kbps: 8000,
            max_kbps: None,
        },
        pixel_format: ExportPixelFormat::P010le,
        ..ExportConfig::default()
    };
    let p010_plan = plan_export(&solid, &p010_config).expect("raw p010 plan");
    assert_eq!(
        p010_plan.video.as_ref().expect("video").pixel_format,
        ExportPixelFormat::P010le
    );
    let p010_report = export_video(
        &gpu,
        &compositor,
        &solid,
        &p010_config,
        &mut p010_provider,
        None,
        &mut |_| {},
    )
    .expect("raw p010 export");
    assert_eq!(p010_report.frames_rendered, 1);
    let actual_p010 = std::fs::read(&p010_path).expect("read out_p010.yuv");
    let mut exp_p010_provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let expected_p010 = compositor
        .render_p010le_on(&gpu, &solid, 0, &mut exp_p010_provider, 320, 180)
        .expect("render_p010le_on");
    assert_eq!(actual_p010, expected_p010.to_le_bytes());
}

#[test]
fn export_hardware_nv12_mp4_matches_render_nv12() {
    require_ffmpeg();
    require_ffprobe();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("hw_nv12");

    // --- Hardware MP4 Nv12 encode verification when an HW encoder supports it ---
    let detected = kerframe_media::detect_encoders();
    let Some(hw) = detected.iter().find(|info| {
        info.available
            && info.codec == "h264"
            && !info.id.ends_with("_vaapi")
            && info
                .capabilities
                .supported_pixel_formats
                .contains(&ExportPixelFormat::Nv12)
    }) else {
        return;
    };
    let color = [200_u8, 120, 60, 255];
    let solid = solid_color_project(320, 180);
    let path = dir.join("hw_nv12.mp4");
    let mut provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(hw.id.clone()),
        rate_control: RateControl::Vbr {
            target_kbps: 4000,
            max_kbps: None,
        },
        pixel_format: ExportPixelFormat::Nv12,
        ..ExportConfig::default()
    };
    let plan = plan_export(&solid, &config).expect("nv12 plan");
    assert_eq!(
        plan.video.as_ref().expect("video").pixel_format,
        ExportPixelFormat::Nv12
    );
    let report = export_video(
        &gpu,
        &compositor,
        &solid,
        &config,
        &mut provider,
        None,
        &mut |_| {},
    )
    .expect("nv12 export");
    assert_eq!(report.frames_rendered, 1);

    let mut expected_provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let expected_nv12 = compositor
        .render_nv12_on(&gpu, &solid, 0, &mut expected_provider, 320, 180)
        .expect("render_nv12_on");
    let expected = nv12_to_yuv420p(&expected_nv12);
    let decoded = decode_video_frame_raw(&path, 0, "yuv420p");
    assert_eq!(decoded.len(), expected.len());
    let max_diff = max_channel_diff(&decoded, &expected);
    assert!(max_diff <= 12, "HW NV12 max diff {max_diff}");
}

#[test]
fn export_hardware_p010_mp4_matches_render_yuv420p10() {
    require_ffmpeg();
    require_ffprobe();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("hw_p010");

    // --- Hardware MP4 P010le encode verification when an HW encoder supports it ---
    let detected = kerframe_media::detect_encoders();
    let Some(hw_p010) = detected.iter().find(|info| {
        info.available
            && matches!(info.codec.as_str(), "hevc" | "av1")
            && !info.id.ends_with("_vaapi")
            && info
                .capabilities
                .supported_pixel_formats
                .contains(&ExportPixelFormat::P010le)
    }) else {
        return;
    };
    let color = [180_u8, 90, 160, 255];
    let solid = solid_color_project(320, 180);
    let path = dir.join("hw_p010.mp4");
    let mut provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        codec: hw_p010.codec.clone(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(hw_p010.id.clone()),
        rate_control: RateControl::Vbr {
            target_kbps: 8000,
            max_kbps: None,
        },
        pixel_format: ExportPixelFormat::P010le,
        ..ExportConfig::default()
    };
    let plan = plan_export(&solid, &config).expect("p010 plan");
    assert_eq!(
        plan.video.as_ref().expect("video").pixel_format,
        ExportPixelFormat::P010le
    );
    let report = export_video(
        &gpu,
        &compositor,
        &solid,
        &config,
        &mut provider,
        None,
        &mut |_| {},
    )
    .expect("p010 export");
    assert_eq!(report.frames_rendered, 1);

    let mut expected_provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
    let expected_10 = compositor
        .render_yuv420p10_on(&gpu, &solid, 0, &mut expected_provider, 320, 180)
        .expect("render_yuv420p10_on");
    let expected_bytes = expected_10.to_le_bytes();
    let decoded = decode_video_frame_raw(&path, 0, "yuv420p10le");
    assert_eq!(decoded.len(), expected_bytes.len());
    let max_code_diff = max_u16_code_diff(&decoded, &expected_bytes);
    assert!(max_code_diff <= 16, "HW P010 max code diff {max_code_diff}");
}

#[test]
fn cancel_during_prefetched_export_keeps_existing_destination_intact() {
    let (gpu, compositor) = setup();
    let project = export_project(160, 90, 1_000_000);
    let work = TempDir::new("prefetch_cancel");
    let path = work.join("already.mp4");
    let sentinel = b"previous file must survive";
    std::fs::write(&path, sentinel).expect("sentinel");
    let (encoder, rate_control) = pick_h264_encoder();
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder),
        rate_control,
        ..ExportConfig::default()
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let options = ExportOptions {
        cancel: Some(Arc::clone(&cancel)),
        ..ExportOptions::default()
    };
    let called = Arc::new(AtomicBool::new(false));
    let owner = Arc::clone(&called);
    let main_thread = std::thread::current().id();
    let mut last = ExportStage::Idle;
    let result = kerframe_session::export::export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        move || {
            assert_ne!(std::thread::current().id(), main_thread);
            owner.store(true, std::sync::atomic::Ordering::Release);
            export_provider(160, 90)
        },
        None,
        &options,
        &mut |status| {
            last = status.stage;
            if status.stage == ExportStage::Rendering && status.frames_rendered == 2 {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        },
    );
    assert!(
        matches!(result, Err(RenderError::ExportCancelled)),
        "{result:?}"
    );
    assert!(called.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(last, ExportStage::Cancelled);
    assert_eq!(std::fs::read(path).expect("existing output"), sentinel);
}

struct ShortTone {
    samples_left: usize,
}

impl AudioSampleSource for ShortTone {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn channels(&self) -> u16 {
        2
    }

    fn next_samples(&mut self, frames: usize) -> Result<Vec<f32>, RenderError> {
        let mut block = vec![0.0; frames * 2];
        for pair in block
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .take(self.samples_left)
        {
            pair.fill(if self.samples_left % 48 < 24 {
                0.1
            } else {
                -0.1
            });
            self.samples_left -= 1;
        }
        Ok(block)
    }
}

#[test]
fn short_audio_with_normalization_and_cancel_handle_completes() {
    let (gpu, compositor) = setup();
    let (encoder, rate_control) = pick_h264_encoder();
    let project = export_project(160, 90, 2_000_000);
    let dir = TempDir::new("short_audio");
    let path = dir.join("normalized.mp4");
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder),
        rate_control,
        include_video: true,
        include_audio: true,
        target_lufs: Some(-14.0),
        ..ExportConfig::default()
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let options = ExportOptions {
        cancel: Some(Arc::clone(&cancel)),
        ..ExportOptions::default()
    };
    let mut stages = Vec::new();
    export_video_with_options(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut export_provider(160, 90),
        Some(Box::new(ShortTone {
            samples_left: 24_000,
        })),
        &options,
        &mut |status| stages.push(status.stage),
    )
    .expect("export with short audio");

    assert!(stages.contains(&ExportStage::Finalizing));
    assert_eq!(stages.last(), Some(&ExportStage::Completed));
    assert!(!cancel.load(std::sync::atomic::Ordering::Acquire));
    let probe = kerframe_media::probe_file(&path).expect("probe normalized video");
    assert_eq!(probe.kind, AssetKind::Video);
    assert_eq!(probe.metadata.audio_streams.len(), 1);
}

struct SlowAudio {
    polls_remaining: u32,
    polls: Arc<AtomicUsize>,
}

impl AudioSampleSource for SlowAudio {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn channels(&self) -> u16 {
        2
    }

    fn is_ready(&mut self) -> Result<bool, RenderError> {
        self.polls.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if self.polls_remaining == 0 {
            Ok(true)
        } else {
            self.polls_remaining -= 1;
            Ok(false)
        }
    }

    fn next_samples(&mut self, frames: usize) -> Result<Vec<f32>, RenderError> {
        Ok(vec![0.0; frames * 2])
    }
}

struct NeverReadyAudio;

impl AudioSampleSource for NeverReadyAudio {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn channels(&self) -> u16 {
        2
    }

    fn is_ready(&mut self) -> Result<bool, RenderError> {
        Ok(false)
    }

    fn next_samples(&mut self, frames: usize) -> Result<Vec<f32>, RenderError> {
        Ok(vec![0.0; frames * 2])
    }
}

struct ReadyFailureAudio;

impl AudioSampleSource for ReadyFailureAudio {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn channels(&self) -> u16 {
        2
    }

    fn is_ready(&mut self) -> Result<bool, RenderError> {
        Err(RenderError::AudioUnsupported("ready failed".to_owned()))
    }

    fn next_samples(&mut self, frames: usize) -> Result<Vec<f32>, RenderError> {
        Ok(vec![0.0; frames * 2])
    }
}

struct BlockFailureAudio;

impl AudioSampleSource for BlockFailureAudio {
    fn sample_rate(&self) -> u32 {
        48_000
    }

    fn channels(&self) -> u16 {
        2
    }

    fn next_samples(&mut self, _frames: usize) -> Result<Vec<f32>, RenderError> {
        Err(RenderError::AudioUnsupported("block failed".to_owned()))
    }
}

#[test]
fn slow_audio_pass_spools_video_reports_audio_mix_and_muxes_audio() {
    require_ffmpeg();
    let (encoder, rate_control) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("slow_audio_pass");
    for (index, (target_lufs, normalized)) in [(Some(-14.0_f32), true), (None, false)]
        .into_iter()
        .enumerate()
    {
        let project = export_project(160, 90, 333_333);
        let path = dir.join(&format!("slow_{index}.mp4"));
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder.clone()),
            rate_control: rate_control.clone(),
            preset: Some("ultrafast".to_owned()),
            include_audio: true,
            target_lufs,
            ..ExportConfig::default()
        };
        let mut provider = export_provider(160, 90);
        let polls = Arc::new(AtomicUsize::new(0));
        let source = SlowAudio {
            polls_remaining: 30,
            polls: Arc::clone(&polls),
        };
        let mut statuses: Vec<ExportStatus> = Vec::new();
        let report = export_video(
            &gpu,
            &compositor,
            &project,
            &config,
            &mut provider,
            Some(Box::new(source)),
            &mut |status| statuses.push(status),
        )
        .unwrap_or_else(|error| panic!("slow audio export {normalized} failed: {error}"));
        assert_eq!(report.frames_rendered, report.total_frames);
        assert!(
            statuses.iter().any(|status| status.bottleneck
                == Some(kerframe_core::export::ExportBottleneck::AudioMix)),
            "AudioMix bottleneck was never reported: {statuses:?}"
        );
        if normalized {
            assert!(statuses.iter().any(|status| status.audio_pass == Some(1)));
            assert!(statuses.iter().any(|status| status.audio_pass == Some(2)));
        }
        assert!(
            polls.load(std::sync::atomic::Ordering::Acquire) >= 31,
            "slow audio source must be polled until it reports ready"
        );
        let probe = kerframe_media::probe_file(&path).expect("probe slow audio output");
        assert_eq!(probe.kind, AssetKind::Video);
        assert_eq!(probe.metadata.audio_streams.len(), 1);
    }
}

#[test]
fn audio_source_errors_and_cancel_clean_temp_files() {
    require_ffmpeg();
    let (encoder, rate_control) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("audio_source_errors");
    let base_config = |name: &str| {
        let path = dir.join(name);
        ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder.clone()),
            rate_control: rate_control.clone(),
            preset: Some("ultrafast".to_owned()),
            include_audio: true,
            target_lufs: None,
            ..ExportConfig::default()
        }
    };
    let failures: [(&str, Box<dyn AudioSampleSource>, &str); 2] = [
        (
            "ready_error.mp4",
            Box::new(ReadyFailureAudio),
            "ready failed",
        ),
        (
            "block_error.mp4",
            Box::new(BlockFailureAudio),
            "block failed",
        ),
    ];
    for (name, source, needle) in failures {
        let project = export_project(160, 90, 133_333);
        let config = base_config(name);
        let mut provider = export_provider(160, 90);
        let result = export_video(
            &gpu,
            &compositor,
            &project,
            &config,
            &mut provider,
            Some(source),
            &mut |_| {},
        );
        let error = result.expect_err("audio failure must propagate");
        assert!(error.to_string().contains(needle), "{error}");
        assert!(!dir.join(name).exists());
    }

    let project = export_project(160, 90, 333_333);
    let config = base_config("cancelled.mp4");
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let options = ExportOptions {
        cancel: Some(cancel),
        ..ExportOptions::default()
    };
    let mut provider = export_provider(160, 90);
    let result = export_video_with_options(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut provider,
        Some(Box::new(NeverReadyAudio)),
        &options,
        &mut |status| {
            if status.stage == ExportStage::Rendering && status.frames_rendered >= 1 {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }
        },
    );
    assert!(
        matches!(result, Err(RenderError::ExportCancelled)),
        "{result:?}"
    );
    assert!(!dir.join("cancelled.mp4").exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read temp dir")
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            name.to_str()
                .is_some_and(|name| name.starts_with(".kerframe-export-"))
                .then(|| entry.path())
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "leftover export temp files: {leftovers:?}"
    );
}

#[test]
fn audio_only_skips_video_probe_decode_and_mux() {
    let (gpu, compositor) = setup();
    let dir = TempDir::new("audio_only");
    let project = export_project(160, 90, 300_000);
    let path = dir.join("sound.mp4");
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        include_video: false,
        include_audio: true,
        encoder_id: kerframe_core::export::EncoderSelection::Specific("unavailable".into()),
        ..ExportConfig::default()
    };
    let report = kerframe_session::export::export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        || -> MockProvider { panic!("audio-only export started a decode worker") },
        Some(Box::new(SilentSource)),
        &ExportOptions::default(),
        &mut |_| {},
    )
    .expect("audio-only export");
    assert_eq!((report.frames_rendered, report.total_frames), (0, 0));
    let probe = kerframe_media::probe_file(&path).expect("probe audio-only output");
    assert_eq!(probe.kind, AssetKind::Audio);
    assert_eq!(probe.metadata.audio_streams.len(), 1);
}

#[test]
fn export_applies_output_geometry_fps_and_nonprogressive_m4v() {
    let (gpu, compositor) = setup();
    let dir = TempDir::new("output_geometry");
    let project = export_project(160, 90, 200_000);
    let path = dir.join("scaled.m4v");
    let (encoder, _) = pick_h264_encoder();
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder),
        rate_control: RateControl::Cbr { bitrate_kbps: 1000 },
        output_width: Some(320),
        output_height: Some(180),
        output_fps: Some(Rational::new(60, 1)),
        progressive_download: false,
        ..ExportConfig::default()
    };
    let report = kerframe_session::export::export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        || export_provider(160, 90),
        None,
        &ExportOptions::default(),
        &mut |_| {},
    )
    .expect("scaled export");
    assert_eq!(report.frames_rendered, 12);
    let info = probe_video(&path).expect("ffprobe scaled export");
    assert_stream_tags(&info, "320", "180", "h264", "yuv420p", "12");
    assert_eq!(info["avg_frame_rate"], "60/1");
    let bytes = std::fs::read(path).unwrap();
    let boxes = mp4::top_level_boxes(&bytes).expect("valid M4V box layout");
    assert_eq!(boxes[0].0, b"ftyp");
    let media_and_index: Vec<_> = boxes
        .iter()
        .map(|b| b.0)
        .filter(|kind| *kind == b"mdat" || *kind == b"moov")
        .collect();
    assert_eq!(media_and_index, [b"mdat", b"moov"]);
}

#[test]
fn smart_cut_stats_follow_config_and_invalid_configs_never_create_output() {
    require_ffmpeg();
    let (encoder, rate_control) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("smart_cut_stats");
    let project = export_project(160, 90, 100_000);

    for (enabled, file, expect_stats) in [
        (true, "smart_on.mp4", true),
        (false, "smart_off.mp4", false),
    ] {
        let path = dir.join(file);
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder.clone()),
            rate_control: rate_control.clone(),
            preset: Some("ultrafast".to_owned()),
            smart_cut: enabled,
            ..ExportConfig::default()
        };
        let mut statuses = Vec::new();
        let report = kerframe_session::export::export_video_prefetched(
            &gpu,
            &compositor,
            &project,
            &config,
            || export_provider(160, 90),
            None,
            &ExportOptions::default(),
            &mut |status| statuses.push(status),
        )
        .expect("smart cut status export");
        let last = statuses.last().expect("terminal status");
        assert_eq!(last.stage, ExportStage::Completed);
        if expect_stats {
            let stats = last.smart_cut.as_ref().expect("smart cut stats present");
            assert_eq!(stats.total_frames, report.total_frames);
            assert!(
                stats
                    .fallback_reason
                    .as_deref()
                    .is_some_and(|reason| !reason.is_empty())
            );
        } else {
            assert!(last.smart_cut.is_none());
        }
    }

    let invalid_path = dir.join("invalid.mp4");
    for (label, config) in [
        (
            "openh264 CRF",
            ExportConfig {
                output_path: invalid_path.to_string_lossy().into_owned(),
                codec: "h264".to_owned(),
                encoder_id: kerframe_core::export::EncoderSelection::Specific(
                    "libopenh264".to_owned(),
                ),
                rate_control: RateControl::Crf { crf: 18.0 },
                ..ExportConfig::default()
            },
        ),
        (
            "openh264 10-bit",
            ExportConfig {
                output_path: invalid_path.to_string_lossy().into_owned(),
                codec: "h264".to_owned(),
                encoder_id: kerframe_core::export::EncoderSelection::Specific(
                    "libopenh264".to_owned(),
                ),
                pixel_format: ExportPixelFormat::Yuv420p10le,
                rate_control: RateControl::Cbr { bitrate_kbps: 2000 },
                ..ExportConfig::default()
            },
        ),
        (
            "alpha without support",
            ExportConfig {
                output_path: invalid_path.to_string_lossy().into_owned(),
                container: kerframe_core::export::ExportContainer::Mov,
                codec: "h264".to_owned(),
                export_alpha: true,
                ..ExportConfig::default()
            },
        ),
    ] {
        let result = export_video(
            &gpu,
            &compositor,
            &project,
            &config,
            &mut export_provider(160, 90),
            None,
            &mut |_| {},
        );
        assert!(
            matches!(result, Err(RenderError::ExportConfig(_))),
            "{label}: {result:?}"
        );
        assert!(!invalid_path.exists(), "{label} left an output file");
    }
}

#[test]
fn audio_only_entry_does_not_require_gpu() {
    let dir = TempDir::new("audio_only_no_gpu");
    let project = export_project(160, 90, 300_000);
    let path = dir.join("sound.mp4");
    let config = ExportConfig {
        output_path: path.to_string_lossy().into_owned(),
        include_video: false,
        include_audio: true,
        target_lufs: None,
        ..ExportConfig::default()
    };
    let report = kerframe_session::export::export_audio_only(
        &project,
        &config,
        Some(Box::new(SilentSource)),
        &ExportOptions::default(),
        &mut |status| assert!(status.smart_cut.is_none()),
    )
    .expect("audio-only export without GPU");
    assert_eq!((report.width, report.height), (0, 0));
    assert_eq!(report.frames_rendered, 0);
    let probe = kerframe_media::probe_file(&path).expect("probe audio-only output");
    assert_eq!(probe.kind, AssetKind::Audio);
    assert_eq!(probe.metadata.audio_streams.len(), 1);
}

#[test]
fn export_prores_dnxhr_and_vp9_with_native_formats() -> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::export::ExportContainer;
    use kerframe_session::export::resolve_export_config;

    let (gpu, compositor) = setup();
    let dir = TempDir::new("native_formats");
    let project = export_project(320, 180, 100_000);

    for (id, container, alpha) in [
        ("prores_ks", ExportContainer::Mov, true),
        ("prores_ks", ExportContainer::Mov, false),
        ("dnxhd", ExportContainer::Mov, false),
        ("libvpx-vp9", ExportContainer::Webm, true),
    ] {
        let info =
            kerframe_media::detect_encoder_candidate(id).ok_or("missing encoder candidate")?;
        if !info.available {
            eprintln!("Skipping {id}: {:?}", info.reason);
            continue;
        }

        let path = dir.join(&format!("{id}-{alpha}.{}", container.extension()));
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            container,
            codec: info.codec.clone(),
            export_alpha: alpha,
            include_audio: false,
            progressive_download: false,
            rate_control: RateControl::Vbr {
                target_kbps: 800,
                max_kbps: None,
            },
            ..ExportConfig::default()
        };
        let resolved = resolve_export_config(&project, &config, &[info])?;
        let report = export_video(
            &gpu,
            &compositor,
            &project,
            &resolved,
            &mut export_provider(320, 180),
            None,
            &mut |_| {},
        )?;

        assert_eq!(report.frames_rendered, 3);
        assert_eq!(kerframe_media::probe_file(&path)?.kind, AssetKind::Video);
    }
    Ok(())
}

#[test]
fn svt_av1_vertical_export_rate_controls() -> Result<(), Box<dyn std::error::Error>> {
    if !kerframe_media::MediaEncoder::is_encoder_linked(c"libsvtav1") {
        return Ok(());
    }

    let (gpu, compositor) = setup();
    let project = export_project(576, 1024, 100_000);
    let work = TempDir::new("svt_vertical");
    let run = |config: &ExportConfig| {
        kerframe_session::export::export_video_prefetched(
            &gpu,
            &compositor,
            &project,
            config,
            || export_provider(576, 1024),
            None,
            &ExportOptions::default(),
            &mut |_| {},
        )
    };
    let mut config = ExportConfig {
        codec: "av1".into(),
        encoder_id: kerframe_core::export::EncoderSelection::Specific("libsvtav1".into()),
        include_audio: false,
        preset: Some("fast".into()),
        ..ExportConfig::default()
    };

    for (format, expected) in [
        (ExportPixelFormat::Yuv420p, "yuv420p"),
        (ExportPixelFormat::Yuv420p10le, "yuv420p10le"),
    ] {
        config.pixel_format = format;
        for rate in [
            RateControl::Cbr { bitrate_kbps: 2000 },
            RateControl::Crf { crf: 30.0 },
            RateControl::Cqp { qp: 28 },
            RateControl::Vbr {
                target_kbps: 2000,
                max_kbps: Some(4000),
            },
        ] {
            let path = work.join(&format!("{expected}-{:?}.mp4", rate.kind()));
            config.output_path = path.to_string_lossy().into_owned();
            config.rate_control = rate;

            let plan = plan_export(&project, &config)?;
            let spec = plan.video.as_ref().expect("video spec");
            assert!(
                !spec
                    .internal_options
                    .keys()
                    .any(|key| matches!(key.as_str(), "maxrate" | "minrate" | "bufsize")),
                "SVT-AV1 must not emit maxrate/minrate/bufsize: {:?}",
                spec.internal_options
            );
            run(&config)?;

            let stream = probe_video(&path)?;
            assert_eq!(stream["codec_name"], "av1");
            assert_eq!(stream["pix_fmt"], expected);
            assert_eq!(stream["nb_read_frames"], plan.total_frames.to_string());
        }
    }

    config.output_path = work.join("invalid.mp4").to_string_lossy().into_owned();
    config
        .encoder_options
        .insert("maxrate".into(), "4000k".into());
    let error = run(&config).expect_err("manual maxrate must fail before opening SVT");
    assert!(error.to_string().contains("only in CRF mode"), "{error}");
    assert!(!work.join("invalid.mp4").exists());
    Ok(())
}

#[test]
fn software_422_export_preserves_format_and_frame_count_across_rate_controls()
-> Result<(), Box<dyn std::error::Error>> {
    let (gpu, compositor) = setup();
    let project = export_project(162, 90, 300_000);
    let work = TempDir::new("software_422");

    for (codec, encoder, profile) in [
        ("h264", "libx264", "high422"),
        ("hevc", "libx265", "main422-10"),
    ] {
        for rate in [
            RateControl::Crf { crf: 21.0 },
            RateControl::Cbr { bitrate_kbps: 800 },
            RateControl::Cqp { qp: 24 },
            RateControl::Vbr {
                target_kbps: 800,
                max_kbps: Some(1200),
            },
        ] {
            let path = work.join(&format!("{codec}-{:?}.mp4", rate.kind()));
            let mut config = ExportConfig {
                output_path: path.to_string_lossy().into_owned(),
                codec: codec.into(),
                encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder.into()),
                pixel_format: ExportPixelFormat::Yuv422p10le,
                profile: Some(profile.into()),
                b_frames: Some(2),
                lookahead_frames: Some(8),
                aq_strength: Some(1),
                rate_control: rate,
                ..ExportConfig::default()
            };
            if encoder == "libx265" {
                config.encoder_options.insert(
                    "x265-params".into(),
                    "pools=none:frame-threads=1:log-level=error".into(),
                );
            }

            let report = kerframe_session::export::export_video_prefetched(
                &gpu,
                &compositor,
                &project,
                &config,
                || export_provider(162, 90),
                None,
                &ExportOptions::default(),
                &mut |_| {},
            )?;
            let stream = probe_video(&path)?;

            assert_eq!(stream["codec_name"], codec);
            assert_eq!(stream["pix_fmt"], "yuv422p10le");
            assert_eq!(stream["nb_read_frames"], report.total_frames.to_string());
        }
    }
    Ok(())
}
