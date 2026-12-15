//! End-to-end export tests: GPU composite -> NV12 / 10-bit planar output -> `ffmpeg` pipe.
//!
//! These tests require FFmpeg 8 (`ffmpeg` and `ffprobe`) on `PATH` (the workspace test env
//! supplies Homebrew `ffmpeg@8`) and fail clearly instead of skipping when the tools or the
//! required encoders are missing. Temporary files are managed by an RAII [`TempDir`].

mod common;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::{
    MockProvider, TempDir, canvas, decode_video_frame_raw, max_channel_diff, media_asset,
    media_clip, nv12_to_yuv420p, probe_video, psnr, quadrant_rgba, require_ffmpeg, require_ffprobe,
    solid_rgba, track,
};
use kerframe_core::{
    AssetId, AssetKind, BlendMode, Crop, ExportConfig, ExportPixelFormat, ExportStage,
    ExportStatus, Project, RateControl, Rational, TrackKind, Transform, Vec2,
};
use kerframe_render::export::{ExportOptions, available_encoders, plan_export};
use kerframe_render::{
    AudioSampleSource, Compositor, RawVideoFormat, RenderDevice, RenderError, export_video,
    export_video_with_options,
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

fn require_encoder(encoder: &str) -> String {
    require_ffmpeg();
    let encoders = match available_encoders() {
        Ok(encoders) => encoders,
        Err(error) => panic!("ffmpeg -encoders failed: {error}"),
    };
    assert!(
        encoders.iter().any(|candidate| candidate == encoder),
        "required FFmpeg encoder {encoder} is missing from the active ffmpeg build"
    );
    encoder.to_owned()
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
    info: &std::collections::BTreeMap<String, String>,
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

#[test]
fn export_h264_mp4_320x180_10_frames_end_to_end() {
    require_ffmpeg();
    require_ffprobe();
    let encoder = require_encoder("libx264");
    let (gpu, compositor) = setup();
    // 333_333 us at 30 fps -> ceil(9.99999) = 10 frames.
    let project = export_project(320, 180, 333_333);
    let mut provider = export_provider(320, 180);
    let dir = TempDir::new("h264");
    let path = dir.join("h264.mp4");
    let output_path = path.to_string_lossy().into_owned();
    let config = ExportConfig {
        output_path: output_path.clone(),
        codec: "h264".to_owned(),
        encoder: Some(encoder.clone()),
        rate_control: RateControl::Crf { value: 16.0 },
        preset: Some("ultrafast".to_owned()),
        ..ExportConfig::default()
    };

    // The plan built before export is identical to what export_video uses.
    let plan = match plan_export(&project, &config) {
        Ok(plan) => plan,
        Err(error) => panic!("plan_export failed: {error}"),
    };
    assert_eq!(plan.total_frames, 10);
    assert_eq!(plan.encoder, encoder);
    assert_eq!(plan.ffmpeg_args.last(), Some(&output_path));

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

    assert_eq!(report.total_frames, 10);
    assert_eq!(report.frames_rendered, 10);
    assert_eq!(report.width, 320);
    assert_eq!(report.height, 180);
    assert_eq!(report.fps, Rational::new(30, 1));
    assert_eq!(report.output_path, output_path);
    assert_eq!(report.encoder, encoder);
    assert_eq!(report.timings.frames, 10);
    assert_eq!(report.ffmpeg_args, plan.ffmpeg_args);
    assert!(report.elapsed > Duration::ZERO);
    assert!(report.timings.composite_total > Duration::ZERO);

    // ffmpeg argument contract: raw input color flags before -i, output tags after.
    let args = &report.ffmpeg_args;
    let joined = args.join(" ");
    assert!(
        joined.contains(
            "-f rawvideo -pix_fmt nv12 -s 320x180 -r 30/1 -color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709 -i pipe:0 -an -c:v libx264"
        ),
        "{joined}"
    );
    let input_index = args.iter().position(|arg| arg == "-i").expect("-i present");
    for flag in [
        "-color_range",
        "-colorspace",
        "-color_primaries",
        "-color_trc",
    ] {
        assert!(
            args[..input_index].iter().any(|arg| arg == flag),
            "missing input-side {flag} before -i: {joined}"
        );
        assert!(
            args[input_index..].iter().any(|arg| arg == flag),
            "missing output-side {flag} after -i: {joined}"
        );
    }
    assert!(joined.contains("-pix_fmt yuv420p"));
    assert!(
        joined
            .contains("-colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv")
    );
    assert!(joined.contains("-movflags +faststart"));
    assert!(args.last().map(String::as_str) == Some(output_path.as_str()));

    // Status lifecycle: Preparing -> Rendering x10 -> Finalizing -> Completed.
    let Some(first) = statuses.first() else {
        panic!("no status events emitted");
    };
    assert_eq!(first.stage, ExportStage::Preparing);
    assert_eq!(first.total_frames, 10);
    assert_eq!(first.frames_rendered, 0);
    assert_eq!(first.output_path.as_deref(), Some(output_path.as_str()));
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
    assert_eq!(last.output_path.as_deref(), Some(output_path.as_str()));
    let finalizing_index = statuses
        .iter()
        .position(|status| status.stage == ExportStage::Finalizing)
        .unwrap_or(usize::MAX);
    let completed_index = statuses
        .iter()
        .position(|status| status.stage == ExportStage::Completed)
        .unwrap_or(0);
    assert!(finalizing_index < completed_index);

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
        let time_us = plan.fps.frame_to_us_round(i64::from(frame_index));
        let mut expected_provider = export_provider(320, 180);
        let nv12 = match compositor.render_nv12(
            &gpu.device,
            &gpu.queue,
            &project,
            time_us,
            &mut expected_provider,
            320,
            180,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("expected render_nv12 failed: {error}"),
        };
        let expected = nv12_to_yuv420p(&nv12);
        assert_eq!(
            decoded.len(),
            expected.len(),
            "frame {frame_index} decoded size mismatch"
        );
        let max_diff = max_channel_diff(&decoded, &expected);
        let quality = psnr(&decoded, &expected);
        assert!(
            max_diff <= 12,
            "frame {frame_index}: max channel diff {max_diff} exceeds 12 (PSNR {quality:.2} dB)"
        );
        assert!(
            quality >= 35.0,
            "frame {frame_index}: PSNR {quality:.2} dB below 35 dB"
        );
    }
}

#[test]
fn export_solid_color_h264_and_10bit_hevc_preserve_yuv_codes_and_color_tags() {
    require_ffmpeg();
    require_ffprobe();
    let h264_encoder = require_encoder("libx264");
    let hevc_encoder = require_encoder("libx265");
    let (gpu, compositor) = setup();
    let dir = TempDir::new("color");

    // --- 8-bit H.264 one-frame solid color: decoded YUV equals render_nv12 ---
    {
        let color = [200_u8, 120, 60, 255];
        let project = solid_color_project(320, 180);
        let mut provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
        let path = dir.join("solid_h264.mp4");
        let output_path = path.to_string_lossy().into_owned();
        let config = ExportConfig {
            output_path,
            codec: "h264".to_owned(),
            encoder: Some(h264_encoder),
            rate_control: RateControl::Crf { value: 8.0 },
            preset: Some("medium".to_owned()),
            ..ExportConfig::default()
        };
        let plan = match plan_export(&project, &config) {
            Ok(plan) => plan,
            Err(error) => panic!("plan_export failed: {error}"),
        };
        assert_eq!(plan.total_frames, 1);
        assert_eq!(plan.raw_pixel_format, RawVideoFormat::Nv12);
        let report = match export_video(
            &gpu,
            &compositor,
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
        let info = probe_video(&path).unwrap_or_else(|error| panic!("ffprobe failed: {error}"));
        assert_stream_tags(&info, "320", "180", "h264", "yuv420p", "1");

        let mut expected_provider = MockProvider::new().with("src", solid_rgba(320, 180, color));
        let expected_nv12 = match compositor.render_nv12(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut expected_provider,
            320,
            180,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("expected render_nv12 failed: {error}"),
        };
        let expected = nv12_to_yuv420p(&expected_nv12);
        let decoded = decode_video_frame_raw(&path, 0, "yuv420p");
        assert_eq!(decoded.len(), expected.len());
        let max_diff = max_channel_diff(&decoded, &expected);
        assert!(
            max_diff <= 4,
            "H.264 exported YUV codes drifted by {max_diff} from render_nv12 (expected <= 4); decoded sample {:?}, expected sample {:?}",
            &decoded[..8],
            &expected[..8]
        );
        // Sanity: decoded YUV differs from the pre-fix unknown->bt709 shifted codes.
        assert!(
            decoded[0].abs_diff(expected[0]) <= 4,
            "luma mismatch: decoded {} expected {}",
            decoded[0],
            expected[0]
        );
    }

    // --- 10-bit HEVC one-frame solid color: decoded yuv420p10le equals render_yuv420p10 ---
    {
        let color = [180_u8, 90, 160, 255];
        let width = 160_u32;
        let height = 90_u32;
        let project = solid_color_project(width, height);
        let mut provider = MockProvider::new().with("src", solid_rgba(width, height, color));
        let path = dir.join("solid_hevc10.mp4");
        let output_path = path.to_string_lossy().into_owned();
        let config = ExportConfig {
            output_path,
            codec: "hevc".to_owned(),
            encoder: Some(hevc_encoder),
            rate_control: RateControl::Crf { value: 10.0 },
            preset: Some("ultrafast".to_owned()),
            pixel_format: ExportPixelFormat::Yuv420p10le,
            extra_ffmpeg_args: vec!["-x265-params".to_owned(), "log-level=error".to_owned()],
            ..ExportConfig::default()
        };
        let plan = match plan_export(&project, &config) {
            Ok(plan) => plan,
            Err(error) => panic!("10-bit plan_export failed: {error}"),
        };
        assert_eq!(plan.raw_pixel_format, RawVideoFormat::Yuv420p10le);
        assert_eq!(plan.total_frames, 1);
        let joined = plan.ffmpeg_args.join(" ");
        assert!(
            joined.contains(
                "-f rawvideo -pix_fmt yuv420p10le -s 160x90 -r 30/1 -color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709 -i pipe:0"
            ),
            "{joined}"
        );
        let report = match export_video(
            &gpu,
            &compositor,
            &project,
            &config,
            &mut provider,
            None,
            &mut |_status| {},
        ) {
            Ok(report) => report,
            Err(error) => panic!("10-bit HEVC export failed: {error}"),
        };
        assert_eq!(report.frames_rendered, 1);
        let info = probe_video(&path).unwrap_or_else(|error| panic!("ffprobe failed: {error}"));
        assert_stream_tags(&info, "160", "90", "hevc", "yuv420p10le", "1");

        let mut expected_provider =
            MockProvider::new().with("src", solid_rgba(width, height, color));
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
        let decoded = decode_video_frame_raw(&path, 0, "yuv420p10le");
        assert_eq!(decoded.len(), expected_bytes.len());
        let (decoded_words, _remainder) = decoded.as_chunks::<2>();
        let (expected_words, _remainder) = expected_bytes.as_chunks::<2>();
        let mut max_code_diff = 0_i32;
        for (actual, expected) in decoded_words.iter().zip(expected_words.iter()) {
            let actual_code = i32::from(u16::from_le_bytes(*actual));
            let expected_code = i32::from(u16::from_le_bytes(*expected));
            max_code_diff = max_code_diff.max((actual_code - expected_code).abs());
        }
        assert!(
            max_code_diff <= 6,
            "10-bit exported YUV codes drifted by {max_code_diff} from render_yuv420p10 (expected <= 6)"
        );
    }
}

#[test]
fn export_reports_audio_unsupported_cancel_and_ffmpeg_failures() {
    let (gpu, compositor) = setup();
    let project = export_project(160, 90, 133_333);
    let dir = TempDir::new("export_errors");

    // --- Audio is unsupported in Phase 1: include_audio=true with None ---
    {
        let mut provider = export_provider(160, 90);
        let path = dir.join("audio_flag.mp4");
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder: Some("libx264".to_owned()),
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

    // --- Audio is unsupported in Phase 1: Some(Box<dyn AudioSampleSource>) ---
    {
        let mut provider = export_provider(160, 90);
        let path = dir.join("audio_source.mp4");
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder: Some("libx264".to_owned()),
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

    require_ffmpeg();
    require_ffprobe();
    let encoder = require_encoder("libx264");

    // --- Pre-cancelled export must not spawn ffmpeg or create/truncate the output file ---
    {
        let mut provider = export_provider(160, 90);
        let path = dir.join("cancel_existing.mp4");
        let sentinel = b"pre-existing-output-must-not-be-truncated";
        std::fs::write(&path, sentinel).expect("write sentinel");
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder: Some(encoder.clone()),
            ..ExportConfig::default()
        };
        let options = ExportOptions {
            job_id: "job-cancel".to_owned(),
            cancel: Some(Arc::new(AtomicBool::new(true))),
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

    // --- ffmpeg failure surfaces stderr tail in RenderError::FfmpegFailed ---
    {
        let mut provider = export_provider(160, 90);
        let path = dir.join("fail.mp4");
        let config = ExportConfig {
            output_path: path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder: Some(encoder),
            extra_ffmpeg_args: vec!["-definitely_not_a_real_ffmpeg_option".to_owned()],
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
            Err(RenderError::FfmpegFailed { stderr, status }) => {
                assert!(!status.is_empty());
                assert!(!stderr.trim().is_empty(), "stderr tail must be captured");
            }
            other => panic!("expected FfmpegFailed, got {other:?}"),
        }
        let Some(last) = statuses.last() else {
            panic!("failure must emit a status");
        };
        assert_eq!(last.stage, ExportStage::Failed);
        assert!(
            last.error
                .as_ref()
                .is_some_and(|error| error.contains("ffmpeg"))
        );
    }
}
