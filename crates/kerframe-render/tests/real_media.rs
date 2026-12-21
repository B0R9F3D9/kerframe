//! Real-media integration tests: FFmpeg-generated MP4/PNG fixtures -> `probe_file` ->
//! `asset_from_probe` -> `MediaEngine` (FrameProvider) -> `Compositor` -> `export_video` ->
//! re-decode of the exported MP4.
//!
//! Requires FFmpeg 8 (`ffmpeg`/`ffprobe`) on PATH; selects available H.264 encoders so
//! tests run on both GPL (`libx264`) and LGPL (`libopenh264`/hardware) FFmpeg builds.

#![expect(
    clippy::panic,
    reason = "integration test helpers report failures directly"
)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use common::{
    TempDir, canvas, decode_video_frame_raw, linear_rgb_to_nv12_codes, max_channel_diff,
    media_clip, nv12_to_yuv420p, pixel_rgba, probe_video, psnr, require_ffmpeg, require_ffprobe,
    run_ffmpeg, srgb8_to_linear, track,
};
use kerframe_core::{
    Asset, AssetId, AssetKind, ExportConfig, PixelFormat, Project, RateControl, TrackKind,
};
use kerframe_media::{
    FrameOffsets, FrameProvider, FrameRequest, MediaEngine, asset_from_probe, probe_file,
};
use kerframe_render::export::{available_encoders, plan_export};
use kerframe_render::{Compositor, RenderDevice, export_video};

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
    if encoders.iter().any(|encoder| encoder == "libx264") {
        return ("libx264".to_owned(), RateControl::Crf { crf: 12.0 });
    }
    if let Some(detected) = kerframe_media::detect_encoders()
        .into_iter()
        .find(|info| info.available && info.codec == "h264" && !info.id.ends_with("_vaapi"))
    {
        let rc = if detected
            .capabilities
            .supported_rate_controls
            .contains(&kerframe_core::RateControlKind::Crf)
        {
            RateControl::Crf { crf: 12.0 }
        } else {
            RateControl::Vbr {
                target_kbps: 6_000,
                max_kbps: None,
            }
        };
        return (detected.id, rc);
    }
    panic!("no working H.264 FFmpeg encoder found in {encoders:?}");
}

fn require_fixture_h264_encoder() -> (&'static str, bool) {
    require_ffmpeg();
    let encoders = match available_encoders() {
        Ok(encoders) => encoders,
        Err(error) => panic!("ffmpeg -encoders failed: {error}"),
    };
    if encoders.iter().any(|encoder| encoder == "libx264") {
        return ("libx264", true);
    }
    if encoders.iter().any(|encoder| encoder == "libopenh264") {
        return ("libopenh264", false);
    }
    if let Some(detected) = kerframe_media::detect_encoders()
        .into_iter()
        .find(|info| info.available && info.codec == "h264" && !info.id.ends_with("_vaapi"))
        && detected.id == "h264_videotoolbox"
    {
        return ("h264_videotoolbox", false);
    }
    ("mpeg4", false)
}

fn decoded_pixel_rgba(frame: &kerframe_media::VideoFrame, x: u32, y: u32) -> [u8; 4] {
    let Some(plane) = frame.plane(0) else {
        panic!("decoded RGBA frame has no plane");
    };
    let bpp = 4_usize;
    let offset = (usize::try_from(y).unwrap_or(usize::MAX) * plane.stride)
        + usize::try_from(x).unwrap_or(usize::MAX).saturating_mul(bpp);
    let bytes = &plane.data[offset..offset + bpp];
    match frame.meta.format {
        PixelFormat::Rgba => [bytes[0], bytes[1], bytes[2], bytes[3]],
        PixelFormat::Bgra => [bytes[2], bytes[1], bytes[0], bytes[3]],
        PixelFormat::Argb => [bytes[1], bytes[2], bytes[3], bytes[0]],
        PixelFormat::Abgr => [bytes[3], bytes[2], bytes[1], bytes[0]],
        ref other => panic!("unexpected decoded PNG pixel format {other}"),
    }
}

fn write_solid_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) -> String {
    let mut raw = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        raw.extend_from_slice(&rgba);
    }
    let size = format!("{width}x{height}");
    let path_string = path.to_string_lossy().into_owned();
    run_ffmpeg(
        &[
            "-y",
            "-v",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            &size,
            "-r",
            "30",
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            &path_string,
        ],
        Some(&raw),
    );
    path_string
}

fn solid_yuv420p_frame(width: u32, height: u32, y: u8, u: u8, v: u8) -> Vec<u8> {
    let mut frame = Vec::with_capacity((width * height * 3 / 2) as usize);
    frame.extend(std::iter::repeat_n(y, (width * height) as usize));
    frame.extend(std::iter::repeat_n(u, (width * height / 4) as usize));
    frame.extend(std::iter::repeat_n(v, (width * height / 4) as usize));
    frame
}

fn expected_stream_tags(info: &BTreeMap<String, String>, frames: &str) {
    assert_eq!(
        info.get("width").map(String::as_str),
        Some("160"),
        "{info:?}"
    );
    assert_eq!(
        info.get("height").map(String::as_str),
        Some("90"),
        "{info:?}"
    );
    assert_eq!(
        info.get("codec_name").map(String::as_str),
        Some("h264"),
        "{info:?}"
    );
    assert_eq!(
        info.get("pix_fmt").map(String::as_str),
        Some("yuv420p"),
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
}

#[test]
fn real_png_fixtures_probe_decode_composite_export_and_redecode() {
    require_ffmpeg();
    require_ffprobe();
    let (h264_encoder, h264_rc) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("real_png");
    let width = 160_u32;
    let height = 90_u32;

    let red_path = write_solid_png(&dir.join("red.png"), width, height, [255, 0, 0, 255]);
    let green_path = write_solid_png(&dir.join("green.png"), width, height, [0, 255, 0, 255]);

    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let mut assets: Vec<Asset> = Vec::new();
    for (id, path, expected_rgb) in [
        ("red", red_path.as_str(), [255_u8, 0, 0]),
        ("green", green_path.as_str(), [0_u8, 255, 0]),
    ] {
        let probe = match probe_file(Path::new(path)) {
            Ok(probe) => probe,
            Err(error) => panic!("probe_file({path}) failed: {error}"),
        };
        assert_eq!(probe.kind, AssetKind::Image);
        assert_eq!(
            (probe.metadata.width, probe.metadata.height),
            (width, height)
        );
        let asset = asset_from_probe(AssetId::from(id), Path::new(path), dir.path(), &probe);
        assert_eq!(asset.status, kerframe_core::AssetStatus::Online);
        let frame = match engine
            .frames(&FrameRequest::new(&asset, 0))
            .and_then(|set| set.into_current(FrameOffsets::current()))
        {
            Ok(frame) => frame,
            Err(error) => panic!("MediaEngine decode of {path} failed: {error}"),
        };
        assert!(frame.validate_layout().is_ok());
        assert_eq!((frame.meta.width, frame.meta.height), (width, height));
        let pixel = decoded_pixel_rgba(&frame, 80, 45);
        assert_eq!(
            &pixel[..3],
            &expected_rgb[..],
            "PNG fixture must decode to exact pixel colors"
        );
        assert_eq!(pixel[3], 255);
        assets.push(asset);
    }

    let mut project = Project::new(canvas(width, height));
    let mut tracks = Vec::new();
    for asset in &assets {
        project
            .assets
            .insert(asset.id.clone(), Arc::new(asset.clone()));
    }
    let red_clip = media_clip("red-clip", "red", 0, 500_000);
    let green_clip = media_clip("green-clip", "green", 500_000, 500_000);
    tracks.push(track("v", TrackKind::Video, vec![red_clip, green_clip]));
    project.timeline.tracks = tracks;

    // Compositor output at start (red) and after the half-way cut (green) uses exact PNG colors.
    for (time_us, expected) in [(0_i64, [255_u8, 0, 0, 255]), (750_000, [0_u8, 255, 0, 255])] {
        let mut local_engine = MediaEngine::new().with_hardware_decode(false);
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            time_us,
            &mut local_engine,
            width,
            height,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("PNG compositor render failed at {time_us}: {error}"),
        };
        assert_pixel_exact(&frame, width, 80, 45, expected, "PNG composite");
    }

    let export_dir = TempDir::new("real_png_export");
    let out_path = export_dir.join("png_pipeline.mp4");
    let output_path = out_path.to_string_lossy().into_owned();
    let config = ExportConfig {
        output_path,
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::EncoderSelection::Specific(h264_encoder),
        rate_control: h264_rc,
        preset: Some("ultrafast".to_owned()),
        ..ExportConfig::default()
    };
    let plan = match plan_export(&project, &config) {
        Ok(plan) => plan,
        Err(error) => panic!("plan_export failed: {error}"),
    };
    assert_eq!(plan.total_frames, 30);
    let mut provider_engine = MediaEngine::new().with_hardware_decode(false);
    let report = match export_video(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut provider_engine,
        None,
        &mut |_status| {},
    ) {
        Ok(report) => report,
        Err(error) => panic!("PNG pipeline export failed: {error}"),
    };
    assert_eq!(report.frames_rendered, 30);
    let info = probe_video(&out_path).unwrap_or_else(|error| panic!("ffprobe failed: {error}"));
    expected_stream_tags(&info, "30");

    for (frame_index, expected_rgb) in [(0_u32, [255_u8, 0, 0]), (20, [0, 255, 0])] {
        let decoded_yuv = decode_video_frame_raw(&out_path, frame_index, "yuv420p");
        let time_us = plan.fps.frame_to_us_round(i64::from(frame_index));
        let mut expected_engine = MediaEngine::new().with_hardware_decode(false);
        let expected_nv12 = match compositor.render_nv12(
            &gpu.device,
            &gpu.queue,
            &project,
            time_us,
            &mut expected_engine,
            width,
            height,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("expected render_nv12 failed: {error}"),
        };
        let expected_yuv = nv12_to_yuv420p(&expected_nv12);
        assert_eq!(decoded_yuv.len(), expected_yuv.len());
        let max_diff = max_channel_diff(&decoded_yuv, &expected_yuv);
        let quality = psnr(&decoded_yuv, &expected_yuv);
        let max_allowed_diff = if config.encoder_id.specific_id() == Some("libx264") {
            12
        } else {
            16
        };
        assert!(
            max_diff <= max_allowed_diff && quality >= 35.0,
            "frame {frame_index}: re-decoded export differs from PNG composite (max diff {max_diff} > {max_allowed_diff}, PSNR {quality:.2})"
        );
        let decoded_rgb = decode_video_frame_raw(&out_path, frame_index, "rgb24");
        assert_eq!(decoded_rgb.len(), (width * height * 3) as usize);
        let center = ((45 * width + 80) * 3) as usize;
        let pixel = [
            decoded_rgb[center],
            decoded_rgb[center + 1],
            decoded_rgb[center + 2],
        ];
        let [er, eg, _eb] = expected_rgb;
        if er > eg {
            assert!(
                pixel[0] > 200 && pixel[1] < 60 && pixel[2] < 60,
                "frame {frame_index} must be red, got {pixel:?}"
            );
        } else {
            assert!(
                pixel[1] > 200 && pixel[0] < 60 && pixel[2] < 60,
                "frame {frame_index} must be green, got {pixel:?}"
            );
        }
    }
}

fn assert_pixel_exact(data: &[u8], width: u32, x: u32, y: u32, expected: [u8; 4], label: &str) {
    let actual = pixel_rgba(data, width, x, y);
    for channel in 0..4 {
        assert!(
            actual[channel].abs_diff(expected[channel]) <= 1,
            "{label}: pixel ({x},{y}) channel {channel}: actual {actual:?}, expected {expected:?}"
        );
    }
}

#[test]
fn real_mp4_fixture_probe_decode_composite_export_and_redecode() {
    require_ffmpeg();
    require_ffprobe();
    let (fixture_encoder, fixture_lossless) = require_fixture_h264_encoder();
    let (export_encoder, export_rc) = pick_h264_encoder();
    run_real_mp4_fixture_pipeline(
        fixture_encoder,
        fixture_lossless,
        &export_encoder,
        export_rc,
    );

    if fixture_lossless
        && kerframe_media::detect_encoders()
            .into_iter()
            .any(|info| info.available && info.id == "h264_videotoolbox")
    {
        run_real_mp4_fixture_pipeline(
            "h264_videotoolbox",
            false,
            "h264_videotoolbox",
            RateControl::Vbr {
                target_kbps: 6_000,
                max_kbps: None,
            },
        );
    }
}

fn run_real_mp4_fixture_pipeline(
    fixture_encoder: &str,
    fixture_lossless: bool,
    export_encoder: &str,
    export_rc: RateControl,
) {
    let (gpu, compositor) = setup();
    let dir = TempDir::new("real_mp4");
    let width = 160_u32;
    let height = 90_u32;
    let fps = 30_u32;

    // Two color segments: 15 frames red, 15 frames green, lossless H.264 to preserve YUV codes.
    let red_linear = [srgb8_to_linear(255), srgb8_to_linear(0), srgb8_to_linear(0)];
    let green_linear = [srgb8_to_linear(0), srgb8_to_linear(255), srgb8_to_linear(0)];
    let red_codes = linear_rgb_to_nv12_codes(red_linear);
    let green_codes = linear_rgb_to_nv12_codes(green_linear);
    let red_frame = solid_yuv420p_frame(
        width,
        height,
        red_codes.0.round() as u8,
        red_codes.1.round() as u8,
        red_codes.2.round() as u8,
    );
    let green_frame = solid_yuv420p_frame(
        width,
        height,
        green_codes.0.round() as u8,
        green_codes.1.round() as u8,
        green_codes.2.round() as u8,
    );
    let mut raw_video = Vec::with_capacity((width * height * 3 / 2) as usize * 30);
    for _ in 0..15 {
        raw_video.extend_from_slice(&red_frame);
    }
    for _ in 0..15 {
        raw_video.extend_from_slice(&green_frame);
    }
    let video_path = dir.join("fixture.mp4");
    let video_string = video_path.to_string_lossy().into_owned();
    let size = format!("{width}x{height}");
    let rate = format!("{fps}/1");
    let mut ffmpeg_args = vec![
        "-y",
        "-v",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-s",
        &size,
        "-r",
        &rate,
        "-color_range",
        "tv",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-i",
        "pipe:0",
        "-c:v",
        fixture_encoder,
    ];
    if fixture_lossless {
        ffmpeg_args.extend(["-preset", "ultrafast", "-crf", "0"]);
    } else if fixture_encoder == "mpeg4" {
        ffmpeg_args.extend(["-qscale:v", "1"]);
    } else {
        ffmpeg_args.extend(["-b:v", "8000k"]);
    }
    ffmpeg_args.extend([
        "-pix_fmt",
        "yuv420p",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-color_range",
        "tv",
        &video_string,
    ]);
    run_ffmpeg(&ffmpeg_args, Some(&raw_video));

    let probe = match probe_file(&video_path) {
        Ok(probe) => probe,
        Err(error) => panic!("probe_file(fixture mp4) failed: {error}"),
    };
    assert_eq!(probe.kind, AssetKind::Video);
    assert_eq!(
        (probe.metadata.width, probe.metadata.height),
        (width, height)
    );
    let asset = asset_from_probe(AssetId::from("fixture"), &video_path, dir.path(), &probe);
    assert_eq!(asset.status, kerframe_core::AssetStatus::Online);

    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let frame_start = match engine
        .frames(&FrameRequest::new(&asset, 0))
        .and_then(|set| set.into_current(FrameOffsets::current()))
    {
        Ok(frame) => frame,
        Err(error) => panic!("MediaEngine decode at start failed: {error}"),
    };
    let frame_mid = match engine
        .frames(&FrameRequest::new(&asset, 500_000))
        .and_then(|set| set.into_current(FrameOffsets::current()))
    {
        Ok(frame) => frame,
        Err(error) => panic!("MediaEngine decode at mid failed: {error}"),
    };
    assert!(frame_start.validate_layout().is_ok());
    assert!(frame_mid.validate_layout().is_ok());
    assert_eq!(
        (frame_start.meta.width, frame_start.meta.height),
        (width, height)
    );
    assert_eq!(
        (frame_mid.meta.width, frame_mid.meta.height),
        (width, height)
    );
    let Some(start_y_plane) = frame_start.plane(0) else {
        panic!("start Y plane missing");
    };
    let Some(mid_y_plane) = frame_mid.plane(0) else {
        panic!("mid Y plane missing");
    };
    let start_y = start_y_plane.data[45 * start_y_plane.stride + 80];
    let mid_y = mid_y_plane.data[45 * mid_y_plane.stride + 80];
    let tolerance = if fixture_lossless { 0_u8 } else { 6 };
    assert!(
        start_y.abs_diff(red_codes.0.round() as u8) <= tolerance,
        "start_y={start_y}, expected={}",
        red_codes.0.round()
    );
    assert!(
        mid_y.abs_diff(green_codes.0.round() as u8) <= tolerance,
        "mid_y={mid_y}, expected={}",
        green_codes.0.round()
    );
    assert_ne!(start_y, mid_y);

    let mut project = Project::new(canvas(width, height));
    project
        .assets
        .insert(asset.id.clone(), Arc::new(asset.clone()));
    let clip = media_clip("fixture-clip", "fixture", 0, 1_000_000);
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];

    for (time_us, label) in [(0_i64, "start"), (500_000, "mid")] {
        let mut local_engine = MediaEngine::new().with_hardware_decode(false);
        let frame = match compositor.render_rgba8(
            &gpu.device,
            &gpu.queue,
            &project,
            time_us,
            &mut local_engine,
            width,
            height,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("MP4 fixture composite render failed: {error}"),
        };
        let pixel = pixel_rgba(&frame, width, 80, 45);
        if label == "start" {
            assert!(
                pixel[0] > 200 && pixel[1] < 60 && pixel[2] < 60,
                "start frame must be red, got {pixel:?}"
            );
        } else {
            assert!(
                pixel[1] > 200 && pixel[0] < 60 && pixel[2] < 60,
                "mid frame must be green, got {pixel:?}"
            );
        }
    }

    let export_dir = TempDir::new("real_mp4_export");
    let out_path = export_dir.join("mp4_pipeline.mp4");
    let output_path = out_path.to_string_lossy().into_owned();
    let config = ExportConfig {
        output_path,
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::EncoderSelection::Specific(export_encoder.to_owned()),
        rate_control: export_rc,
        preset: Some("ultrafast".to_owned()),
        ..ExportConfig::default()
    };
    let plan = match plan_export(&project, &config) {
        Ok(plan) => plan,
        Err(error) => panic!("plan_export failed: {error}"),
    };
    assert_eq!(plan.total_frames, 30);
    let mut export_engine = MediaEngine::new().with_hardware_decode(false);
    let report = match export_video(
        &gpu,
        &compositor,
        &project,
        &config,
        &mut export_engine,
        None,
        &mut |_status| {},
    ) {
        Ok(report) => report,
        Err(error) => panic!("MP4 pipeline export failed: {error}"),
    };
    assert_eq!(report.frames_rendered, 30);
    let info = probe_video(&out_path).unwrap_or_else(|error| panic!("ffprobe failed: {error}"));
    expected_stream_tags(&info, "30");

    for (frame_index, want_red) in [(0_u32, true), (20, false)] {
        let decoded_yuv = decode_video_frame_raw(&out_path, frame_index, "yuv420p");
        let time_us = plan.fps.frame_to_us_round(i64::from(frame_index));
        let mut expected_engine = MediaEngine::new().with_hardware_decode(false);
        let expected_nv12 = match compositor.render_nv12(
            &gpu.device,
            &gpu.queue,
            &project,
            time_us,
            &mut expected_engine,
            width,
            height,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("expected render_nv12 failed: {error}"),
        };
        let expected_yuv = nv12_to_yuv420p(&expected_nv12);
        let max_diff = max_channel_diff(&decoded_yuv, &expected_yuv);
        let quality = psnr(&decoded_yuv, &expected_yuv);
        let max_allowed_diff = if export_encoder == "libx264" { 12 } else { 16 };
        assert!(
            max_diff <= max_allowed_diff && quality >= 35.0,
            "MP4 frame {frame_index}: max diff {max_diff} > {max_allowed_diff}, PSNR {quality:.2}"
        );
        let decoded_rgb = decode_video_frame_raw(&out_path, frame_index, "rgb24");
        let center = ((45 * width + 80) * 3) as usize;
        let pixel = [
            decoded_rgb[center],
            decoded_rgb[center + 1],
            decoded_rgb[center + 2],
        ];
        if want_red {
            assert!(
                pixel[0] > 200 && pixel[1] < 60 && pixel[2] < 60,
                "MP4 frame {frame_index} must be red, got {pixel:?}"
            );
        } else {
            assert!(
                pixel[1] > 200 && pixel[0] < 60 && pixel[2] < 60,
                "MP4 frame {frame_index} must be green, got {pixel:?}"
            );
        }
    }
}

#[test]
fn prefetched_export_isolates_shared_asset_tracks_by_virtual_lane() {
    require_ffmpeg();
    let (fixture_encoder, _) = require_fixture_h264_encoder();
    let (export_encoder, export_rc) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("lane_isolation");
    let width = 160_u32;
    let height = 90_u32;
    let video_path = dir.join("lane.mp4");
    let output = video_path.to_string_lossy().into_owned();
    run_ffmpeg(
        &[
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=30:duration=2",
            "-c:v",
            fixture_encoder,
            "-pix_fmt",
            "yuv420p",
            &output,
        ],
        None,
    );
    let probe = probe_file(&video_path).expect("probe lane fixture");
    let asset = asset_from_probe(AssetId::from("lane"), &video_path, dir.path(), &probe);
    let mut project = Project::new(canvas(width, height));
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    let mut top = media_clip("top", "lane", 0, 1_000_000);
    top.source_in = 0;
    let mut bottom = media_clip("bottom", "lane", 0, 1_000_000);
    bottom.source_in = 500_000;
    project.timeline.tracks = vec![
        track("t-bottom", TrackKind::Video, vec![bottom]),
        track("t-top", TrackKind::Video, vec![top]),
    ];
    let out_path = dir.join("lane_export.mp4");
    let config = ExportConfig {
        output_path: out_path.to_string_lossy().into_owned(),
        encoder_id: kerframe_core::EncoderSelection::Specific(export_encoder),
        rate_control: export_rc,
        preset: Some("ultrafast".to_owned()),
        ..ExportConfig::default()
    };
    let report = kerframe_render::export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        || MediaEngine::new().with_hardware_decode(false),
        None,
        &kerframe_render::ExportOptions::default(),
        &mut |_| {},
    )
    .expect("prefetched export with shared asset tracks");
    assert_eq!(report.frames_rendered, 30);
    let (_, decode) = report.source_stats.expect("provider stats");
    assert!(
        decode.seeks <= 8,
        "shared asset tracks thrashed decoder seeks: {decode:?}"
    );
}

#[test]
fn prefetched_export_reuses_session_across_jump_cut_clips() {
    require_ffmpeg();
    let (fixture_encoder, _) = require_fixture_h264_encoder();
    let (export_encoder, export_rc) = pick_h264_encoder();
    let (gpu, compositor) = setup();
    let dir = TempDir::new("jump_cuts");
    let width = 160_u32;
    let height = 90_u32;
    let video_path = dir.join("jump.mp4");
    let output = video_path.to_string_lossy().into_owned();
    run_ffmpeg(
        &[
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=30:duration=2",
            "-c:v",
            fixture_encoder,
            "-pix_fmt",
            "yuv420p",
            &output,
        ],
        None,
    );
    let probe = probe_file(&video_path).expect("probe jump-cut fixture");
    let asset = asset_from_probe(AssetId::from("lane"), &video_path, dir.path(), &probe);
    let mut project = Project::new(canvas(width, height));
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    let mut clips = Vec::new();
    for index in 0..10_i64 {
        let mut clip = media_clip(&format!("clip-{index}"), "lane", index * 100_000, 100_000);
        clip.source_in = index * 100_000;
        clips.push(clip);
    }
    project.timeline.tracks = vec![track("t1", TrackKind::Video, clips)];
    let out_path = dir.join("jump_export.mp4");
    let config = ExportConfig {
        output_path: out_path.to_string_lossy().into_owned(),
        encoder_id: kerframe_core::EncoderSelection::Specific(export_encoder),
        rate_control: export_rc,
        preset: Some("ultrafast".to_owned()),
        ..ExportConfig::default()
    };
    let report = kerframe_render::export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        || MediaEngine::new().with_hardware_decode(false),
        None,
        &kerframe_render::ExportOptions::default(),
        &mut |_| {},
    )
    .expect("jump-cut export with shared asset");
    assert_eq!(report.frames_rendered, 30);
    let (_, decode) = report.source_stats.expect("provider stats");
    assert!(
        decode.seeks <= 2,
        "sequential jump-cut clips reopened decoder sessions: {decode:?}"
    );
}
