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

#[path = "../../kerframe-render/tests/common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{
    TempDir, canvas, decode_video_frame_raw, linear_rgb_to_nv12_codes, max_channel_diff,
    media_clip, nv12_to_yuv420p, pixel_rgba, probe_video, psnr, require_ffmpeg, require_ffprobe,
    run_ffmpeg, srgb8_to_linear, track,
};
use kerframe_core::ProjectSnapshot;
use kerframe_core::export::{ExportConfig, RateControl};
use kerframe_core::model::render::{FrameOutput, FrameRenderRequest, RenderQuality};
use kerframe_core::{Asset, AssetId, AssetKind, PixelFormat, Project, TrackKind};
use kerframe_media::{
    FrameOffsets, FrameProvider, FrameRequest, MediaEngine, asset_from_probe, probe_file,
};
use kerframe_render::{Compositor, GpuContext, RenderDevice};
use kerframe_session::control::render::RenderSource;
use kerframe_session::export::{available_encoders, export_video, plan_export};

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
            .contains(&kerframe_core::export::RateControlKind::Crf)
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

const FIXTURE_WIDTH: u32 = 160;
const FIXTURE_HEIGHT: u32 = 90;

struct PngFixture {
    dir: TempDir,
    red_path: String,
    green_path: String,
}

fn write_png_fixture() -> PngFixture {
    let dir = TempDir::new("real_png");
    let red_path = write_solid_png(
        &dir.join("red.png"),
        FIXTURE_WIDTH,
        FIXTURE_HEIGHT,
        [255, 0, 0, 255],
    );
    let green_path = write_solid_png(
        &dir.join("green.png"),
        FIXTURE_WIDTH,
        FIXTURE_HEIGHT,
        [0, 255, 0, 255],
    );

    PngFixture {
        dir,
        red_path,
        green_path,
    }
}

fn probe_png_assets(fixture: &PngFixture) -> Vec<Asset> {
    let mut assets = Vec::new();
    for (id, path) in [
        ("red", fixture.red_path.as_str()),
        ("green", fixture.green_path.as_str()),
    ] {
        let probe = match probe_file(Path::new(path)) {
            Ok(probe) => probe,
            Err(error) => panic!("probe_file({path}) failed: {error}"),
        };
        assert_eq!(probe.kind, AssetKind::Image);
        assert_eq!(
            (probe.metadata.width, probe.metadata.height),
            (FIXTURE_WIDTH, FIXTURE_HEIGHT)
        );
        let asset = asset_from_probe(
            AssetId::from(id),
            Path::new(path),
            fixture.dir.path(),
            &probe,
        );
        assert_eq!(asset.status, kerframe_core::AssetStatus::Online);
        assets.push(asset);
    }
    assets
}

fn png_project(fixture: &PngFixture) -> Project {
    let assets = probe_png_assets(fixture);
    let mut project = Project::new(canvas(FIXTURE_WIDTH, FIXTURE_HEIGHT));
    for asset in &assets {
        project
            .assets
            .insert(asset.id.clone(), Arc::new(asset.clone()));
    }
    let red_clip = media_clip("red-clip", "red", 0, 500_000);
    let green_clip = media_clip("green-clip", "green", 500_000, 500_000);
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![red_clip, green_clip])];

    project
}

struct RenderTarget<'a> {
    gpu: &'a RenderDevice,
    compositor: &'a Compositor,
    project: &'a Project,
    width: u32,
    height: u32,
}

impl RenderTarget<'_> {
    fn render_rgba8(&self, time_us: i64) -> Vec<u8> {
        let mut engine = MediaEngine::new().with_hardware_decode(false);
        match self.compositor.render_rgba8(
            &self.gpu.device,
            &self.gpu.queue,
            self.project,
            time_us,
            &mut engine,
            self.width,
            self.height,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("compositor render failed at {time_us}: {error}"),
        }
    }

    fn expected_nv12_yuv(&self, time_us: i64) -> Vec<u8> {
        let mut engine = MediaEngine::new().with_hardware_decode(false);
        let nv12 = match self.compositor.render_nv12(
            &self.gpu.device,
            &self.gpu.queue,
            self.project,
            time_us,
            &mut engine,
            self.width,
            self.height,
        ) {
            Ok(frame) => frame,
            Err(error) => panic!("expected render_nv12 failed at {time_us}: {error}"),
        };

        nv12_to_yuv420p(&nv12)
    }

    fn assert_exported_yuv_frame(
        &self,
        out_path: &Path,
        frame_index: u32,
        time_us: i64,
        max_allowed_diff: u8,
    ) {
        let decoded_yuv = decode_video_frame_raw(out_path, frame_index, "yuv420p");
        let expected_yuv = self.expected_nv12_yuv(time_us);
        assert_eq!(decoded_yuv.len(), expected_yuv.len());
        let max_diff = max_channel_diff(&decoded_yuv, &expected_yuv);
        let quality = psnr(&decoded_yuv, &expected_yuv);
        assert!(
            max_diff <= max_allowed_diff && quality >= 35.0,
            "frame {frame_index}: re-decoded export differs from compositor (max diff {max_diff} > {max_allowed_diff}, PSNR {quality:.2})"
        );
    }

    fn export_and_verify_h264(
        &self,
        export_dir: &TempDir,
        encoder: &str,
        rate_control: RateControl,
    ) {
        let out_path = export_dir.join("pipeline.mp4");
        let config = ExportConfig {
            output_path: out_path.to_string_lossy().into_owned(),
            codec: "h264".to_owned(),
            encoder_id: kerframe_core::export::EncoderSelection::Specific(encoder.to_owned()),
            rate_control,
            preset: Some("ultrafast".to_owned()),
            ..ExportConfig::default()
        };
        let plan = match plan_export(self.project, &config) {
            Ok(plan) => plan,
            Err(error) => panic!("plan_export failed: {error}"),
        };
        assert_eq!(plan.total_frames, 30);

        let mut export_engine = MediaEngine::new().with_hardware_decode(false);
        let report = match export_video(
            self.gpu,
            self.compositor,
            self.project,
            &config,
            &mut export_engine,
            None,
            &mut |_status| {},
        ) {
            Ok(report) => report,
            Err(error) => panic!("pipeline export failed: {error}"),
        };
        assert_eq!(report.frames_rendered, 30);

        let info = probe_video(&out_path).unwrap_or_else(|error| panic!("ffprobe failed: {error}"));
        expected_stream_tags(&info, "30");
        let max_allowed_diff = if encoder == "libx264" { 12 } else { 16 };
        for (frame_index, want_red) in [(0_u32, true), (20, false)] {
            let time_us = plan.fps.frame_to_us_round(i64::from(frame_index));
            self.assert_exported_yuv_frame(&out_path, frame_index, time_us, max_allowed_diff);
            assert_export_center_color(&out_path, self.width, frame_index, want_red);
        }
    }
}

fn assert_export_center_color(out_path: &Path, width: u32, frame_index: u32, want_red: bool) {
    let decoded_rgb = decode_video_frame_raw(out_path, frame_index, "rgb24");
    assert_eq!(decoded_rgb.len(), (width * FIXTURE_HEIGHT * 3) as usize);
    let center = ((45 * width + 80) * 3) as usize;
    let pixel = [
        decoded_rgb[center],
        decoded_rgb[center + 1],
        decoded_rgb[center + 2],
    ];
    if want_red {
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
fn real_png_fixtures_probe_and_decode_to_exact_pixels() {
    require_ffmpeg();
    require_ffprobe();
    let fixture = write_png_fixture();
    let assets = probe_png_assets(&fixture);

    let mut engine = MediaEngine::new().with_hardware_decode(false);
    for (asset, expected_rgb) in assets.iter().zip([[255_u8, 0, 0], [0_u8, 255, 0]]) {
        let frame = match engine
            .frames(&FrameRequest::new(asset, 0))
            .and_then(|set| set.into_current(FrameOffsets::current()))
        {
            Ok(frame) => frame,
            Err(error) => panic!("MediaEngine decode of {} failed: {error}", asset.id),
        };
        assert!(frame.validate_layout().is_ok());
        assert_eq!(
            (frame.meta.width, frame.meta.height),
            (FIXTURE_WIDTH, FIXTURE_HEIGHT)
        );
        let pixel = decoded_pixel_rgba(&frame, 80, 45);
        assert_eq!(
            &pixel[..3],
            &expected_rgb[..],
            "PNG fixture must decode to exact pixel colors"
        );
        assert_eq!(pixel[3], 255);
    }
}

#[test]
fn real_png_fixtures_composite_to_exact_colors() {
    require_ffmpeg();
    require_ffprobe();
    let fixture = write_png_fixture();
    let project = png_project(&fixture);
    let (gpu, compositor) = setup();
    let target = RenderTarget {
        gpu: &gpu,
        compositor: &compositor,
        project: &project,
        width: FIXTURE_WIDTH,
        height: FIXTURE_HEIGHT,
    };

    for (time_us, expected) in [(0_i64, [255_u8, 0, 0, 255]), (750_000, [0_u8, 255, 0, 255])] {
        let frame = target.render_rgba8(time_us);
        assert_pixel_exact(&frame, FIXTURE_WIDTH, 80, 45, expected, "PNG composite");
    }
}

#[test]
fn real_png_fixtures_export_and_redecode() {
    require_ffmpeg();
    require_ffprobe();
    let (h264_encoder, h264_rc) = pick_h264_encoder();
    let fixture = write_png_fixture();
    let project = png_project(&fixture);
    let (gpu, compositor) = setup();
    let target = RenderTarget {
        gpu: &gpu,
        compositor: &compositor,
        project: &project,
        width: FIXTURE_WIDTH,
        height: FIXTURE_HEIGHT,
    };

    target.export_and_verify_h264(&TempDir::new("real_png_export"), &h264_encoder, h264_rc);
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

fn write_fixture_mp4(dir: &TempDir, encoder: &str, lossless: bool) -> PathBuf {
    let red_linear = [srgb8_to_linear(255), srgb8_to_linear(0), srgb8_to_linear(0)];
    let green_linear = [srgb8_to_linear(0), srgb8_to_linear(255), srgb8_to_linear(0)];
    let red_codes = linear_rgb_to_nv12_codes(red_linear);
    let green_codes = linear_rgb_to_nv12_codes(green_linear);
    let red_frame = solid_yuv420p_frame(
        FIXTURE_WIDTH,
        FIXTURE_HEIGHT,
        red_codes.0.round() as u8,
        red_codes.1.round() as u8,
        red_codes.2.round() as u8,
    );
    let green_frame = solid_yuv420p_frame(
        FIXTURE_WIDTH,
        FIXTURE_HEIGHT,
        green_codes.0.round() as u8,
        green_codes.1.round() as u8,
        green_codes.2.round() as u8,
    );
    let mut raw_video = Vec::with_capacity((FIXTURE_WIDTH * FIXTURE_HEIGHT * 3 / 2) as usize * 30);
    for _ in 0..15 {
        raw_video.extend_from_slice(&red_frame);
    }
    for _ in 0..15 {
        raw_video.extend_from_slice(&green_frame);
    }

    let video_path = dir.join("fixture.mp4");
    let video_string = video_path.to_string_lossy().into_owned();
    let size = format!("{FIXTURE_WIDTH}x{FIXTURE_HEIGHT}");
    let rate = "30/1";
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
        rate,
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
        encoder,
    ];
    if lossless {
        ffmpeg_args.extend(["-preset", "ultrafast", "-crf", "0"]);
    } else if encoder == "mpeg4" {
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

    video_path
}

fn decode_fixture_asset(video_path: &Path, dir: &TempDir, lossless: bool) -> Asset {
    let probe = match probe_file(video_path) {
        Ok(probe) => probe,
        Err(error) => panic!("probe_file(fixture mp4) failed: {error}"),
    };
    assert_eq!(probe.kind, AssetKind::Video);
    assert_eq!(
        (probe.metadata.width, probe.metadata.height),
        (FIXTURE_WIDTH, FIXTURE_HEIGHT)
    );
    let asset = asset_from_probe(AssetId::from("fixture"), video_path, dir.path(), &probe);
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
        (FIXTURE_WIDTH, FIXTURE_HEIGHT)
    );
    assert_eq!(
        (frame_mid.meta.width, frame_mid.meta.height),
        (FIXTURE_WIDTH, FIXTURE_HEIGHT)
    );
    let Some(start_y_plane) = frame_start.plane(0) else {
        panic!("start Y plane missing");
    };
    let Some(mid_y_plane) = frame_mid.plane(0) else {
        panic!("mid Y plane missing");
    };
    let start_y = start_y_plane.data[45 * start_y_plane.stride + 80];
    let mid_y = mid_y_plane.data[45 * mid_y_plane.stride + 80];
    let red_linear = [srgb8_to_linear(255), srgb8_to_linear(0), srgb8_to_linear(0)];
    let green_linear = [srgb8_to_linear(0), srgb8_to_linear(255), srgb8_to_linear(0)];
    let red_codes = linear_rgb_to_nv12_codes(red_linear);
    let green_codes = linear_rgb_to_nv12_codes(green_linear);
    let tolerance = if lossless { 0_u8 } else { 6 };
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

    asset
}

fn mp4_fixture_project(asset: Asset) -> Project {
    let mut project = Project::new(canvas(FIXTURE_WIDTH, FIXTURE_HEIGHT));
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    let clip = media_clip("fixture-clip", "fixture", 0, 1_000_000);
    project.timeline.tracks = vec![track("v", TrackKind::Video, vec![clip])];

    project
}

fn assert_fixture_composite_colors(target: &RenderTarget<'_>) {
    for (time_us, want_red) in [(0_i64, true), (500_000, false)] {
        let frame = target.render_rgba8(time_us);
        let pixel = pixel_rgba(&frame, target.width, 80, 45);
        if want_red {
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
}

fn run_real_mp4_fixture_pipeline(
    fixture_encoder: &str,
    fixture_lossless: bool,
    export_encoder: &str,
    export_rc: RateControl,
) {
    let (gpu, compositor) = setup();
    let dir = TempDir::new("real_mp4");
    let video_path = write_fixture_mp4(&dir, fixture_encoder, fixture_lossless);
    let asset = decode_fixture_asset(&video_path, &dir, fixture_lossless);
    let project = mp4_fixture_project(asset);
    let target = RenderTarget {
        gpu: &gpu,
        compositor: &compositor,
        project: &project,
        width: FIXTURE_WIDTH,
        height: FIXTURE_HEIGHT,
    };

    assert_fixture_composite_colors(&target);
    target.export_and_verify_h264(&TempDir::new("real_mp4_export"), export_encoder, export_rc);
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
        encoder_id: kerframe_core::export::EncoderSelection::Specific(export_encoder),
        rate_control: export_rc,
        preset: Some("ultrafast".to_owned()),
        ..ExportConfig::default()
    };
    let report = kerframe_session::export::export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        || MediaEngine::new().with_hardware_decode(false),
        None,
        &kerframe_session::export::ExportOptions::default(),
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
        encoder_id: kerframe_core::export::EncoderSelection::Specific(export_encoder),
        rate_control: export_rc,
        preset: Some("ultrafast".to_owned()),
        ..ExportConfig::default()
    };
    let report = kerframe_session::export::export_video_prefetched(
        &gpu,
        &compositor,
        &project,
        &config,
        || MediaEngine::new().with_hardware_decode(false),
        None,
        &kerframe_session::export::ExportOptions::default(),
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

fn preview_pixel(
    gpu: &GpuContext,
    texture: &wgpu::Texture,
) -> Result<[u8; 3], Box<dyn std::error::Error>> {
    let buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("preview center pixel"),
        size: 4,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device().create_command_encoder(&Default::default());
    let mut copy = texture.as_image_copy();
    copy.origin.x = texture.width() / 2;
    copy.origin.y = texture.height() / 2;
    encoder.copy_texture_to_buffer(
        copy,
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: Default::default(),
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );

    gpu.queue().submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    gpu.device().poll(wgpu::PollType::wait_indefinitely())?;
    rx.recv()??;
    let mapped = buffer.slice(..).get_mapped_range();

    Ok(mapped[..3].try_into()?)
}

#[test]
fn paced_batch_and_sheet_match_preview_and_export_during_active_export()
-> Result<(), Box<dyn std::error::Error>> {
    require_ffmpeg();
    let (encoder, lossless) = require_fixture_h264_encoder();
    let dir = TempDir::new("paced_frames");
    let path = write_fixture_mp4(&dir, encoder, lossless);
    let project = mp4_fixture_project(decode_fixture_asset(&path, &dir, lossless));
    let gpu = Arc::new(GpuContext::new()?);
    let source = RenderSource {
        gpu: Arc::clone(&gpu),
        snapshot: Arc::new(ProjectSnapshot::new(1, project)),
        project_dir: None,
        hardware: Default::default(),
        scheduler: None,
        export_active: true,
    };
    let times_us = vec![500_000, 0, 500_000];
    let request = FrameRenderRequest {
        times_us: times_us.clone(),
        output: FrameOutput::Frames {
            max_width: None,
            quality: RenderQuality::HighQuality,
        },
    };
    let texture = gpu.allocate_preview_target(FIXTURE_WIDTH, FIXTURE_HEIGHT);
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let project = source.snapshot.project();

    gpu.set_foreground_active(true);
    gpu.foreground_frame_completed();
    let batch = std::thread::scope(|scope| -> Result<_, Box<dyn std::error::Error>> {
        let worker = scope.spawn(|| source.render(request));
        while gpu.background_pacing_state().1 && !worker.is_finished() {
            std::thread::yield_now();
        }
        let preview = gpu.render_preview_to_view(
            project,
            0,
            &mut engine,
            FIXTURE_WIDTH,
            FIXTURE_HEIGHT,
            None,
            Default::default(),
            &texture.create_view(&Default::default()),
        );
        if preview.is_err() {
            gpu.close();
        }
        preview?;
        worker
            .join()
            .map_err(|_| "sampling thread failed")?
            .map_err(Into::into)
    })?;

    assert_eq!(gpu.background_pacing_state(), (true, false));
    gpu.set_foreground_active(false);
    assert_eq!(batch.times_us, times_us);
    assert_eq!(batch.jpeg[0], batch.jpeg[2]);
    assert_eq!((batch.width, batch.height), (160, 90));
    let red = image::load_from_memory(&batch.jpeg[1])?
        .to_rgb8()
        .get_pixel(80, 45)
        .0;
    let green = image::load_from_memory(&batch.jpeg[0])?
        .to_rgb8()
        .get_pixel(80, 45)
        .0;
    assert!(red[0] > 200 && green[1] > 200 && green[0] < 60);
    let preview = preview_pixel(&gpu, &texture)?;
    assert!(
        max_channel_diff(&red, &preview) <= 5,
        "JPEG {red:?} preview {preview:?}"
    );

    let export = Compositor::new(gpu.device())?.render_nv12(
        gpu.device(),
        gpu.queue(),
        project,
        0,
        &mut engine,
        FIXTURE_WIDTH,
        FIXTURE_HEIGHT,
    )?;
    let y = 16.
        + 219. / 255.
            * (0.2126 * f32::from(red[0])
                + 0.7152 * f32::from(red[1])
                + 0.0722 * f32::from(red[2]));
    assert!((f32::from(export.y[45 * 160 + 80]) - y).abs() < 4.);

    let sheet = source.render(FrameRenderRequest {
        times_us,
        output: FrameOutput::ContactSheet {
            tile_width: 80,
            columns: 3,
        },
    })?;
    let image = image::load_from_memory(&sheet.jpeg[0])?.to_rgb8();

    assert_eq!(image.dimensions(), (240, 138));
    for (x, color) in [(40, green), (120, red), (200, green)] {
        assert!(max_channel_diff(&image.get_pixel(x, 23).0, &color) <= 6);
    }
    assert_eq!(image.get_pixel(120, 100).0, [0, 0, 0]);
    Ok(())
}
