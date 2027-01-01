//! End-to-end Wave 2 integration tests for `kerframe-media`: fixture generation through the
//! FFmpeg 8 CLI, `ffprobe` metadata import, rsmpeg decoding (video, PNG alpha, PNG sequence),
//! LRU frame cache behavior, audio chunk decoding, `.peaks` cache and background generation,
//! encoder autodetect and corrupt/missing-media error paths.
#[expect(
    dead_code,
    reason = "shared test fixture helpers are used by sibling integration tests"
)]
mod common;
mod common_extra;

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
#[cfg(unix)]
use std::time::Duration;

use common::{TestDir, first_rgba, path_str, run_ffmpeg, strs};
use common_extra::{encode_one_frame, recv_peaks};
use kerframe_core::export::EncoderKind;
use kerframe_core::frames::AudioPeaks;
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, ColorMatrix, ColorRange, PixelFormat,
    Rational,
};
#[cfg(unix)]
use kerframe_media::probe_encoders_with_timeout;
use kerframe_media::{
    CpuPlanes, DecodeStats, FrameCacheConfig, FrameOffsets, FrameProvider, FrameRequest,
    MediaEngine, MediaError, ProbeResult, asset_from_probe, compute_peaks, decode_audio_chunk,
    detect_encoders, detect_software_encoders, load_or_compute_peaks_in_cache_dir,
    load_peaks_cache, peaks_cache_path_in_cache_dir, probe_file,
    spawn_peaks_generation_in_cache_dir,
};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Clone, Copy)]
struct H264Choice {
    base: &'static [&'static str],
}

impl H264Choice {
    fn supports_bframes(self) -> bool {
        self.base.get(1).is_some_and(|id| *id == "libx264")
    }
}

fn h264_choice() -> Result<H264Choice, Box<dyn Error>> {
    static CACHE: OnceLock<Result<H264Choice, String>> = OnceLock::new();
    let cached = CACHE.get_or_init(|| {
        const CANDIDATES: &[H264Choice] = &[
            H264Choice {
                base: &["-c:v", "libx264", "-preset", "ultrafast"],
            },
            H264Choice {
                base: &["-c:v", "libopenh264", "-b:v", "2M"],
            },
            H264Choice {
                base: &["-c:v", "h264_videotoolbox", "-b:v", "2M"],
            },
            H264Choice {
                base: &["-c:v", "h264_nvenc", "-b:v", "2M"],
            },
            H264Choice {
                base: &["-c:v", "h264_qsv", "-b:v", "2M"],
            },
            H264Choice {
                base: &["-c:v", "h264_amf", "-b:v", "2M"],
            },
        ];
        for candidate in CANDIDATES {
            let mut args = strs(&[
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:d=0.04",
                "-frames:v",
                "1",
            ]);
            args.extend(strs(candidate.base));
            args.extend(strs(&["-f", "null", "-"]));
            if run_ffmpeg(&args).is_ok() {
                return Ok(*candidate);
            }
        }
        Err("no working H.264 encoder in active ffmpeg".to_owned())
    });
    cached
        .as_ref()
        .map(|choice| *choice)
        .map_err(|message| std::io::Error::other(message.as_str()).into())
}

struct Fixtures {
    dir: TestDir,
    video: PathBuf,
    video_audio: PathBuf,
    vfr: PathBuf,
    rotated: PathBuf,
    alpha_png: PathBuf,
    opaque_png: PathBuf,
    still_jpg: PathBuf,
    sequence_pattern: PathBuf,
    sequence_dir: PathBuf,
    sine_wav: PathBuf,
    silence_wav: PathBuf,
    corrupt_bin: PathBuf,
}

fn create_corrupt_fixture(dir: &TestDir) -> Result<PathBuf, Box<dyn Error>> {
    let corrupt_bin = dir.join("corrupt.bin");
    fs::write(&corrupt_bin, b"this is definitely not a media container")?;
    Ok(corrupt_bin)
}

fn render_fixture(dir: &TestDir, name: &str, args: &[&str]) -> Result<PathBuf, Box<dyn Error>> {
    let path = dir.join(name);
    let mut full = strs(args);
    full.push(path_str(&path)?.to_owned());
    run_ffmpeg(&full)?;
    Ok(path)
}

fn create_video_fixture(dir: &TestDir, encoder: H264Choice) -> Result<PathBuf, Box<dyn Error>> {
    let video = dir.join("video.mp4");
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=2",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(strs(encoder.base));
    args.extend(strs(&[
        "-color_range",
        "tv",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        path_str(&video)?,
    ]));
    run_ffmpeg(&args)?;
    Ok(video)
}

fn create_video_audio_fixture(
    dir: &TestDir,
    encoder: H264Choice,
) -> Result<PathBuf, Box<dyn Error>> {
    let video_audio = dir.join("video_audio.mp4");
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=44100:duration=2",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:a",
        "-ac",
        "2",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(strs(encoder.base));
    args.extend(strs(&[
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-metadata:s:a:0",
        "language=eng",
        path_str(&video_audio)?,
    ]));
    run_ffmpeg(&args)?;
    Ok(video_audio)
}

fn create_vfr_fixture(dir: &TestDir, encoder: H264Choice) -> Result<PathBuf, Box<dyn Error>> {
    let vfr = dir.join("vfr.mp4");
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=2",
        "-vf",
        "setpts='if(lt(N,20),N/30/TB,(N/30+0.4)/TB)'",
        "-fps_mode",
        "vfr",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(strs(encoder.base));
    args.push(path_str(&vfr)?.to_owned());
    run_ffmpeg(&args)?;
    Ok(vfr)
}

fn create_rotated_fixture(dir: &TestDir, video: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let rotated = dir.join("rotated.mp4");
    run_ffmpeg(&[
        "-display_rotation",
        "90",
        "-i",
        path_str(video)?,
        "-c",
        "copy",
        path_str(&rotated)?,
    ])?;
    Ok(rotated)
}

impl Fixtures {
    fn join_missing_sequence(&self) -> PathBuf {
        self.dir.join("seq_missing").join("missing_%04d.png")
    }

    fn create() -> Result<Self, Box<dyn Error>> {
        let dir = TestDir::new("pipeline")?;
        let encoder = h264_choice()?;
        let video = create_video_fixture(&dir, encoder)?;
        let video_audio = create_video_audio_fixture(&dir, encoder)?;
        let vfr = create_vfr_fixture(&dir, encoder)?;
        let rotated = create_rotated_fixture(&dir, &video)?;
        let alpha_png = render_fixture(
            &dir,
            "alpha.png",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=red@0.5:s=32x32,format=rgba",
                "-frames:v",
                "1",
            ],
        )?;
        let opaque_png = render_fixture(
            &dir,
            "opaque.png",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=32x32,format=rgb24",
                "-frames:v",
                "1",
            ],
        )?;
        let still_jpg = render_fixture(
            &dir,
            "still.jpg",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x48:rate=30:duration=1",
                "-frames:v",
                "1",
            ],
        )?;
        let sequence_dir = dir.join("seq");
        fs::create_dir_all(&sequence_dir)?;
        let sequence_pattern = render_fixture(
            &dir,
            "seq/frame_%04d.png",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x48:rate=30:duration=1",
                "-frames:v",
                "5",
            ],
        )?;
        let sine_wav = render_fixture(
            &dir,
            "sine.wav",
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1",
                "-ac",
                "2",
                "-c:a",
                "pcm_s16le",
            ],
        )?;
        let silence_wav = render_fixture(
            &dir,
            "silence.wav",
            &[
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-t",
                "1",
                "-c:a",
                "pcm_s16le",
            ],
        )?;
        let corrupt_bin = create_corrupt_fixture(&dir)?;

        Ok(Self {
            dir,
            video,
            video_audio,
            vfr,
            rotated,
            alpha_png,
            opaque_png,
            still_jpg,
            sequence_pattern,
            sequence_dir,
            sine_wav,
            silence_wav,
            corrupt_bin,
        })
    }
}

fn probe_asset(fixtures: &Fixtures, id: &str, path: &Path) -> Result<Asset, Box<dyn Error>> {
    let probe = probe_file(path)?;
    let asset = asset_from_probe(AssetId::from(id), path, fixtures.dir.path(), &probe);
    asset.validate()?;
    Ok(asset)
}

fn probe_local_asset(dir: &TestDir, id: &str, path: &Path) -> Result<Asset, Box<dyn Error>> {
    let probe = probe_file(path)?;
    let asset = asset_from_probe(AssetId::from(id), path, dir.path(), &probe);
    asset.validate()?;
    Ok(asset)
}

#[test]
fn probe_reports_video_metadata_and_asset_paths() -> TestResult {
    let fixtures = Fixtures::create()?;
    let probe = probe_file(&fixtures.video)?;
    assert_eq!(probe.kind, AssetKind::Video);
    let metadata = &probe.metadata;
    assert_eq!((metadata.width, metadata.height), (160, 90));
    assert_eq!(metadata.fps, Some(Rational::new(30, 1)));
    assert!(!metadata.is_vfr);
    assert!(!metadata.has_alpha);
    assert_eq!(metadata.pixel_format, PixelFormat::Yuv420p);
    assert_eq!(metadata.video_codec.as_deref(), Some("h264"));
    assert!(
        (metadata.duration_us - 2_000_000).abs() <= 60_000,
        "unexpected duration {}",
        metadata.duration_us
    );
    assert_eq!(metadata.color.matrix, ColorMatrix::Bt709);
    assert_eq!(metadata.color.range, ColorRange::Limited);
    assert_eq!(metadata.color.bit_depth, 8);

    let asset = asset_from_probe(
        AssetId::from("video"),
        &fixtures.video,
        fixtures.dir.path(),
        &probe,
    );
    assert_eq!(asset.status, AssetStatus::Online);
    assert_eq!(asset.kind, AssetKind::Video);
    assert_eq!(asset.relative_path, "video.mp4");
    assert!(Path::new(&asset.fallback_absolute_path).is_absolute());
    assert_eq!(asset.metadata, *metadata);
    asset.validate()?;

    let engine = MediaEngine::new();
    assert_eq!(engine.probe(&fixtures.video)?, probe);
    Ok(())
}

#[test]
fn probe_reports_real_audio_stream_indices() -> TestResult {
    let fixtures = Fixtures::create()?;
    let probe = probe_file(&fixtures.video_audio)?;
    assert_eq!(probe.kind, AssetKind::Video);
    let streams = &probe.metadata.audio_streams;
    assert_eq!(streams.len(), 2, "audio streams: {streams:?}");
    assert_eq!(streams[0].stream_index, 1);
    assert_eq!(streams[0].sample_rate, 48_000);
    assert_eq!(streams[0].channels, 2);
    assert_eq!(streams[0].codec, "aac");
    assert_eq!(streams[0].language.as_deref(), Some("eng"));
    assert_eq!(streams[1].stream_index, 2);
    assert_eq!(streams[1].sample_rate, 44_100);
    assert!(probe.metadata.has_audio_stream(1));
    assert!(probe.metadata.has_audio_stream(2));
    assert!(!probe.metadata.has_audio_stream(0));

    let wav_probe = probe_file(&fixtures.sine_wav)?;
    assert_eq!(wav_probe.kind, AssetKind::Audio);
    assert_eq!(wav_probe.metadata.width, 0);
    assert_eq!(wav_probe.metadata.height, 0);
    assert!(wav_probe.metadata.video_codec.is_none());
    assert_eq!(wav_probe.metadata.audio_streams.len(), 1);
    assert_eq!(wav_probe.metadata.audio_streams[0].stream_index, 0);
    assert_eq!(wav_probe.metadata.audio_streams[0].codec, "pcm_s16le");
    assert_eq!(wav_probe.metadata.audio_streams[0].sample_rate, 48_000);
    assert_eq!(wav_probe.metadata.audio_streams[0].channels, 2);
    assert!((wav_probe.metadata.duration_us - 1_000_000).abs() <= 10_000);
    let wav_asset = asset_from_probe(
        AssetId::from("wav"),
        &fixtures.sine_wav,
        fixtures.dir.path(),
        &wav_probe,
    );
    wav_asset.validate()?;
    Ok(())
}

#[test]
fn probe_detects_vfr_rotation_and_alpha_images() -> TestResult {
    let fixtures = Fixtures::create()?;

    let vfr = probe_file(&fixtures.vfr)?;
    assert_eq!(vfr.kind, AssetKind::Video);
    assert!(
        vfr.metadata.is_vfr,
        "VFR was not detected: {:?}",
        vfr.metadata
    );
    assert_eq!(vfr.metadata.fps, Some(Rational::new(25, 1)));

    let rotated = probe_file(&fixtures.rotated)?;
    assert_eq!(rotated.metadata.rotation_deg, 90);
    assert!((0..360).contains(&rotated.metadata.rotation_deg));

    let alpha = probe_file(&fixtures.alpha_png)?;
    assert_eq!(alpha.kind, AssetKind::Image);
    assert_eq!((alpha.metadata.width, alpha.metadata.height), (32, 32));
    assert!(
        alpha.metadata.has_alpha,
        "alpha metadata: {:?}",
        alpha.metadata
    );
    assert_eq!(alpha.metadata.pixel_format, PixelFormat::Rgba);
    assert_eq!(alpha.metadata.duration_us, 0);
    assert!(alpha.metadata.fps.is_none());
    let alpha_asset = asset_from_probe(
        AssetId::from("alpha"),
        &fixtures.alpha_png,
        fixtures.dir.path(),
        &alpha,
    );
    alpha_asset.validate()?;
    assert_eq!(alpha_asset.relative_path, "alpha.png");

    let opaque = probe_file(&fixtures.opaque_png)?;
    assert_eq!(opaque.kind, AssetKind::Image);
    assert!(!opaque.metadata.has_alpha);
    assert_eq!(opaque.metadata.pixel_format, PixelFormat::Rgb24);
    asset_from_probe(
        AssetId::from("opaque"),
        &fixtures.opaque_png,
        fixtures.dir.path(),
        &opaque,
    )
    .validate()?;

    let jpeg = probe_file(&fixtures.still_jpg)?;
    assert_eq!(jpeg.kind, AssetKind::Image);
    assert_eq!(jpeg.metadata.pixel_format, PixelFormat::Yuv420p);
    assert_eq!(jpeg.metadata.color.range, ColorRange::Full);
    assert_eq!((jpeg.metadata.width, jpeg.metadata.height), (64, 48));
    Ok(())
}

#[test]
fn probe_detects_image_sequences_from_pattern_and_directory() -> TestResult {
    let fixtures = Fixtures::create()?;
    let sequence = probe_file(&fixtures.sequence_pattern)?;
    assert_eq!(sequence.kind, AssetKind::ImageSequence);
    assert_eq!(
        (sequence.metadata.width, sequence.metadata.height),
        (64, 48)
    );
    assert_eq!(sequence.metadata.fps, Some(Rational::new(30, 1)));
    assert!(
        (sequence.metadata.duration_us - 166_667).abs() <= 2,
        "sequence duration {}",
        sequence.metadata.duration_us
    );
    assert!(!sequence.metadata.is_vfr);
    let sequence_asset = asset_from_probe(
        AssetId::from("sequence"),
        &fixtures.sequence_pattern,
        fixtures.dir.path(),
        &sequence,
    );
    sequence_asset.validate()?;
    assert!(sequence_asset.relative_path.contains("frame_%04d.png"));

    let directory_sequence = probe_file(&fixtures.sequence_dir)?;
    assert_eq!(directory_sequence.kind, AssetKind::ImageSequence);
    assert_eq!(
        directory_sequence.metadata.duration_us,
        sequence.metadata.duration_us
    );
    let directory_asset = asset_from_probe(
        AssetId::from("sequence-dir"),
        &fixtures.sequence_dir,
        fixtures.dir.path(),
        &directory_sequence,
    );
    directory_asset.validate()?;
    Ok(())
}

#[test]
fn probe_rejects_missing_and_corrupt_files() -> TestResult {
    let fixtures = Fixtures::create()?;
    let missing = fixtures.dir.join("missing.mp4");
    assert!(matches!(
        probe_file(&missing),
        Err(MediaError::Probe { .. })
    ));
    assert!(matches!(
        probe_file(&fixtures.corrupt_bin),
        Err(MediaError::Probe { .. })
    ));
    assert!(matches!(
        probe_file(&fixtures.join_missing_sequence()),
        Err(MediaError::Probe { .. })
    ));
    Ok(())
}

#[test]
fn decodes_video_frames_normalized_and_deterministic() -> TestResult {
    let fixtures = Fixtures::create()?;
    let asset = probe_asset(&fixtures, "video", &fixtures.video)?;
    let mut engine = MediaEngine::new();

    let frame0 = engine.decode_frame_at(&asset, 0)?;
    assert_eq!((frame0.meta.width, frame0.meta.height), (160, 90));
    assert!(
        matches!(frame0.meta.format, PixelFormat::Yuv420p | PixelFormat::Nv12),
        "unexpected frame format {}",
        frame0.meta.format
    );
    frame0.validate_layout()?;
    assert!(
        frame0
            .plane(0)
            .ok_or_else(|| std::io::Error::other("missing plane 0"))?
            .data
            .iter()
            .any(|byte| *byte != 0)
    );
    assert_eq!(frame0.meta.color.matrix, ColorMatrix::Bt709);
    assert_eq!(frame0.meta.color.range, ColorRange::Limited);
    assert_eq!(frame0.meta.color.bit_depth, 8);
    assert_eq!(frame0.meta.pts_us, 0);

    let frame0_repeat = engine.decode_frame_at(&asset, 0)?;
    assert_eq!(frame0, frame0_repeat);
    let stats = engine.cache_stats();
    assert_eq!(stats.hits, 1);
    assert_eq!(stats.misses, 1);
    assert_eq!(stats.frames, 1);

    let frame_half = engine.decode_frame_at(&asset, 500_000)?;
    assert_ne!(frame_half, frame0);
    frame_half.validate_layout()?;
    assert!(
        (frame_half.meta.pts_us - 500_000).abs() <= 2_000,
        "unexpected pts {}",
        frame_half.meta.pts_us
    );
    assert_eq!(engine.cache_stats().misses, 2);

    let frame_late = engine.decode_frame_at(&asset, 1_500_000)?;
    frame_late.validate_layout()?;
    assert!(
        (frame_late.meta.pts_us - 1_500_000).abs() <= 2_000,
        "unexpected pts {}",
        frame_late.meta.pts_us
    );

    let frame_past_end = engine.decode_frame_at(&asset, 5_000_000)?;
    frame_past_end.validate_layout()?;
    assert!(frame_past_end.meta.pts_us >= 1_900_000);

    let mut second_engine = MediaEngine::new();
    assert_eq!(frame0, second_engine.decode_frame_at(&asset, 0)?);

    let mut cpu_engine = MediaEngine::new().with_hardware_decode(false);
    let cpu_frame = cpu_engine.decode_frame_at(&asset, 100_000)?;
    cpu_frame.validate_layout()?;
    assert_eq!(cpu_frame.meta.format, PixelFormat::Yuv420p);
    assert!((cpu_frame.meta.pts_us - 100_000).abs() <= 2_000);
    Ok(())
}

#[test]
fn decodes_alpha_png_images_and_png_sequences() -> TestResult {
    let fixtures = Fixtures::create()?;
    let mut engine = MediaEngine::new();

    let alpha_asset = probe_asset(&fixtures, "alpha", &fixtures.alpha_png)?;
    let alpha_frame = engine.decode_frame_at(&alpha_asset, 0)?;
    assert_eq!((alpha_frame.meta.width, alpha_frame.meta.height), (32, 32));
    assert_eq!(alpha_frame.meta.format, PixelFormat::Rgba);
    assert!(alpha_frame.is_alpha());
    alpha_frame.validate_layout()?;
    let alpha_values: Vec<u8> = alpha_frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing alpha plane 0"))?
        .data
        .iter()
        .skip(3)
        .step_by(4)
        .copied()
        .collect();
    assert!(
        alpha_values.iter().any(|alpha| *alpha > 0 && *alpha < 255),
        "alpha channel has no translucent pixels: {alpha_values:?}"
    );
    let alpha_later = engine.decode_frame_at(&alpha_asset, 5_000_000)?;
    assert_eq!(alpha_frame, alpha_later);

    let opaque_asset = probe_asset(&fixtures, "opaque", &fixtures.opaque_png)?;
    let opaque_frame = engine.decode_frame_at(&opaque_asset, 0)?;
    assert_eq!(opaque_frame.meta.format, PixelFormat::Rgba);
    opaque_frame.validate_layout()?;
    assert_eq!(
        (opaque_frame.meta.width, opaque_frame.meta.height),
        (32, 32)
    );

    let jpeg_asset = probe_asset(&fixtures, "jpeg", &fixtures.still_jpg)?;
    let jpeg_frame = engine.decode_frame_at(&jpeg_asset, 0)?;
    assert_eq!(jpeg_frame.meta.format, PixelFormat::Yuv420p);
    assert_eq!(jpeg_frame.meta.color.range, ColorRange::Full);
    jpeg_frame.validate_layout()?;
    assert_eq!((jpeg_frame.meta.width, jpeg_frame.meta.height), (64, 48));

    let sequence_probe = probe_file(&fixtures.sequence_pattern)?;
    let sequence_asset = asset_from_probe(
        AssetId::from("sequence"),
        &fixtures.sequence_pattern,
        fixtures.dir.path(),
        &sequence_probe,
    );
    sequence_asset.validate()?;
    let first = engine.decode_frame_at(&sequence_asset, 0)?;
    first.validate_layout()?;
    assert_eq!((first.meta.width, first.meta.height), (64, 48));
    assert_eq!(first.meta.pts_us, 0);

    let second = engine.decode_frame_at(&sequence_asset, 100_000)?;
    second.validate_layout()?;
    assert_eq!(second.meta.pts_us, 100_000);
    assert_ne!(
        first.plane(0).map(|p| p.data),
        second.plane(0).map(|p| p.data)
    );

    let last = engine.decode_frame_at(&sequence_asset, 2_000_000)?;
    last.validate_layout()?;
    assert_eq!(last.meta.pts_us, 133_333);

    let directory_probe = probe_file(&fixtures.sequence_dir)?;
    let directory_asset = asset_from_probe(
        AssetId::from("sequence-dir"),
        &fixtures.sequence_dir,
        fixtures.dir.path(),
        &directory_probe,
    );
    let directory_second = engine.decode_frame_at(&directory_asset, 100_000)?;
    assert_eq!(
        directory_second.plane(0).map(|p| p.data),
        second.plane(0).map(|p| p.data)
    );
    assert_eq!(directory_second.meta.pts_us, second.meta.pts_us);
    Ok(())
}

#[test]
fn frame_cache_hits_and_evicts_deterministically() -> TestResult {
    let fixtures = Fixtures::create()?;
    let asset = probe_asset(&fixtures, "cache-video", &fixtures.video)?;
    let mut engine = MediaEngine::with_cache_config(FrameCacheConfig::new(2, 0));

    let _ = engine.decode_frame_at(&asset, 0)?;
    let _ = engine.decode_frame_at(&asset, 0)?;
    assert_eq!(engine.cache_stats().hits, 1);
    assert_eq!(engine.cache_stats().misses, 1);

    let _ = engine.decode_frame_at(&asset, 100_000)?;
    let _ = engine.decode_frame_at(&asset, 500_000)?;
    assert_eq!(engine.cache_stats().evictions, 1);
    assert_eq!(engine.cache_stats().frames, 2);

    let _ = engine.decode_frame_at(&asset, 0)?;
    let stats = engine.cache_stats();
    assert_eq!(stats.misses, 4);
    assert_eq!(stats.evictions, 2);
    assert_eq!(stats.frames, 2);

    let _ = engine.decode_frame_at(&asset, 500_000)?;
    assert_eq!(engine.cache_stats().hits, 2);

    engine.clear_cache();
    assert_eq!(engine.cache_stats().frames, 0);
    Ok(())
}

#[test]
fn computes_peaks_and_decodes_sine_audio_chunks() -> TestResult {
    let fixtures = Fixtures::create()?;
    let sine = probe_asset(&fixtures, "sine", &fixtures.sine_wav)?;
    let peaks = compute_peaks(&sine, 0, 10)?;
    assert_eq!(peaks.asset_id, sine.id);
    assert_eq!(peaks.step_ms, 10);
    assert!(
        (peaks.peaks.len() as i64 - 100).abs() <= 2,
        "unexpected peak count {}",
        peaks.peaks.len()
    );
    assert!(
        (peaks.duration_us - 1_000_000).abs() <= 5_000,
        "unexpected peaks duration {}",
        peaks.duration_us
    );
    assert!(peaks.peaks.iter().any(|peak| peak.max > 0.05));
    assert!(peaks.peaks.iter().any(|peak| peak.min < -0.05));
    assert!(peaks.peaks.iter().all(|peak| peak.min <= peak.max));
    assert!(compute_peaks(&sine, 0, 0).is_err());

    let chunk = decode_audio_chunk(&sine, 0, 0, 500_000)?;
    assert_eq!(chunk.sample_rate, 48_000);
    assert_eq!(chunk.channels, 2);
    assert_eq!(chunk.start_us, 0);
    assert!(
        (chunk.channel_stride as i64 - 24_000).abs() <= 2,
        "unexpected frames per channel {}",
        chunk.channel_stride
    );
    assert!(chunk.samples.iter().any(|sample| sample.abs() > 0.05));

    let later = decode_audio_chunk(&sine, 0, 250_000, 100_000)?;
    assert_eq!(later.start_us, 250_000);
    assert!(
        (later.channel_stride as i64 - 4_800).abs() <= 2,
        "unexpected frames per channel {}",
        later.channel_stride
    );
    assert!(later.samples.iter().any(|sample| sample.abs() > 0.05));

    assert_sine_chunk_edge_cases(&sine)?;
    Ok(())
}

fn assert_sine_chunk_edge_cases(sine: &Asset) -> TestResult {
    let empty = decode_audio_chunk(sine, 0, 0, 0)?;
    assert!(empty.samples.is_empty());
    assert_eq!(empty.channel_stride, 0);
    assert_eq!(empty.start_us, 0);
    assert_eq!(empty.sample_rate, 48_000);
    assert_eq!(empty.channels, 2);

    assert!(matches!(
        decode_audio_chunk(sine, 9, 0, 100_000),
        Err(MediaError::AudioStreamNotFound(9))
    ));
    assert!(matches!(
        compute_peaks(sine, 9, 10),
        Err(MediaError::AudioStreamNotFound(9))
    ));
    Ok(())
}

#[test]
fn silence_and_multistream_video_audio_decode_chunks() -> TestResult {
    let fixtures = Fixtures::create()?;
    let silence = probe_asset(&fixtures, "silence", &fixtures.silence_wav)?;
    let silent_peaks = compute_peaks(&silence, 0, 10)?;
    assert!(!silent_peaks.peaks.is_empty());
    assert!(
        silent_peaks
            .peaks
            .iter()
            .all(|peak| peak.min.abs() < 1e-4 && peak.max.abs() < 1e-4),
        "silence should produce zero peaks"
    );

    let video_audio = probe_asset(&fixtures, "video-audio", &fixtures.video_audio)?;
    let stream_one = decode_audio_chunk(&video_audio, 1, 0, 200_000)?;
    let stream_two = decode_audio_chunk(&video_audio, 2, 0, 200_000)?;
    assert_eq!(stream_one.start_us, 0);
    assert_eq!(stream_two.start_us, 0);
    assert_eq!(stream_one.sample_rate, 48_000);
    assert_eq!(stream_one.channels, 2);
    assert_eq!(stream_two.sample_rate, 44_100);
    assert_eq!(stream_two.channels, 2);
    assert!(stream_one.samples.iter().any(|sample| sample.abs() > 0.02));
    assert!(stream_two.samples.iter().any(|sample| sample.abs() > 0.02));
    let stream_one_mid = decode_audio_chunk(&video_audio, 1, 500_000, 100_000)?;
    assert_eq!(stream_one_mid.start_us, 500_000);
    assert_eq!(stream_one_mid.sample_rate, 48_000);
    assert!(
        (stream_one_mid.channel_stride as i64 - 4_800).abs() <= 4,
        "unexpected mid-stream frames per channel {}",
        stream_one_mid.channel_stride
    );
    assert!(
        stream_one_mid
            .samples
            .iter()
            .any(|sample| sample.abs() > 0.02)
    );
    let video_audio_peaks = compute_peaks(&video_audio, 1, 50)?;
    assert!(video_audio_peaks.peaks.len() >= 35);
    assert!(video_audio_peaks.peaks.iter().any(|peak| peak.max > 0.02));
    assert!(matches!(
        decode_audio_chunk(&video_audio, 0, 0, 100_000),
        Err(MediaError::AudioStreamNotFound(0))
    ));
    assert!(matches!(
        compute_peaks(&video_audio, 0, 50),
        Err(MediaError::AudioStreamNotFound(0))
    ));
    Ok(())
}

#[test]
fn peaks_cache_recovers_from_corruption_and_runs_in_background() -> TestResult {
    let fixtures = Fixtures::create()?;
    let cache_root = TestDir::new("peaks-cache")?;
    let sine = probe_asset(&fixtures, "sine-cache", &fixtures.sine_wav)?;
    let cache_path = peaks_cache_path_in_cache_dir(cache_root.path(), &fixtures.sine_wav, 0);
    assert!(!cache_path.starts_with(fixtures.dir.path()));
    assert!(!fixtures.dir.join("sine.wav.peaks").exists());

    let computed = load_or_compute_peaks_in_cache_dir(&sine, None, cache_root.path(), 0, 10)?;
    assert!(cache_path.is_file());
    assert!(!fixtures.dir.join("sine.wav.peaks").exists());
    let loaded = load_peaks_cache(&cache_path)?;
    assert_eq!(loaded.step_ms, computed.step_ms);
    assert_eq!(loaded.duration_us, computed.duration_us);
    assert_eq!(loaded.peaks, computed.peaks);

    fs::write(&cache_path, b"not binary peaks v1")?;
    assert!(matches!(
        load_peaks_cache(&cache_path),
        Err(MediaError::InvalidData(_))
    ));
    let recomputed = load_or_compute_peaks_in_cache_dir(&sine, None, cache_root.path(), 0, 10)?;
    assert_eq!(recomputed, computed);
    assert_eq!(load_peaks_cache(&cache_path)?.peaks, computed.peaks);

    let step_twenty = load_or_compute_peaks_in_cache_dir(&sine, None, cache_root.path(), 0, 20)?;
    assert_eq!(step_twenty.step_ms, 20);
    assert!(
        (step_twenty.peaks.len() as i64 - 50).abs() <= 2,
        "unexpected 20ms peak count {}",
        step_twenty.peaks.len()
    );

    let receiver = spawn_peaks_generation_in_cache_dir(
        sine.clone(),
        None,
        cache_root.path().to_path_buf(),
        0,
        20,
    );
    let background = recv_peaks(&receiver)?;
    assert_eq!(background.step_ms, 20);
    assert_eq!(background.peaks, step_twenty.peaks);

    let bad_receiver =
        spawn_peaks_generation_in_cache_dir(sine, None, cache_root.path().to_path_buf(), 0, 0);
    assert!(matches!(
        recv_peaks(&bad_receiver),
        Err(MediaError::InvalidData(_))
    ));
    Ok(())
}

fn assert_valid_encoder_reason(info: &kerframe_core::export::EncoderInfo) -> TestResult {
    if info.available {
        assert!(
            info.reason.is_none(),
            "available encoder has reason: {info:?}"
        );
        return Ok(());
    }

    let reason = info
        .reason
        .as_deref()
        .filter(|reason| !reason.is_empty())
        .ok_or_else(|| {
            std::io::Error::other(format!("unavailable encoder has no reason: {info:?}"))
        })?;

    assert!(
        !reason.contains('\0') && reason.chars().count() <= 320,
        "garbage reason for {}: {reason:?}",
        info.id
    );

    let meaningful = [
        "Unknown encoder",
        "Error opening output",
        "No capable devices",
        "not found",
        "not available",
        "failed",
        "Error",
        "Cannot",
        "No such",
        "timed out",
        "unsupported",
        "Unsupported",
        "Device creation failed",
        "No device",
        "Invalid argument",
        "Function not implemented",
        "error code:",
    ]
    .iter()
    .any(|needle| reason.contains(needle));

    assert!(
        meaningful,
        "unhelpful encoder reason for {}: {reason}",
        info.id
    );

    Ok(())
}

const EXPECTED_ENCODER_IDS: [&str; 24] = [
    "h264_nvenc",
    "hevc_nvenc",
    "av1_nvenc",
    "h264_amf",
    "hevc_amf",
    "av1_amf",
    "h264_qsv",
    "hevc_qsv",
    "av1_qsv",
    "h264_videotoolbox",
    "hevc_videotoolbox",
    "av1_videotoolbox",
    "h264_vaapi",
    "hevc_vaapi",
    "av1_vaapi",
    "h264_vulkan",
    "hevc_vulkan",
    "libopenh264",
    "libsvtav1",
    "libx264",
    "libx265",
    "libvpx-vp9",
    "prores_ks",
    "dnxhd",
];

#[test]
fn encoder_autodetection_uses_linked_libraries() -> TestResult {
    let first = detect_encoders();
    assert_eq!(first.len(), kerframe_media::encoder_candidate_ids().count());
    let ids: Vec<&str> = first.iter().map(|info| info.id.as_str()).collect();
    for candidate in EXPECTED_ENCODER_IDS {
        assert!(
            ids.contains(&candidate),
            "missing encoder candidate {candidate}"
        );
    }
    assert!(
        first
            .iter()
            .all(|info| EXPECTED_ENCODER_IDS.contains(&info.id.as_str()))
    );
    assert!(
        first.iter().any(|info| info.available),
        "no encoder worked with active ffmpeg: {first:?}"
    );
    for info in &first {
        assert!(
            ["h264", "hevc", "av1", "prores", "dnxhr", "vp9"].contains(&info.codec.as_str()),
            "unexpected codec {} for {}",
            info.codec,
            info.id
        );
        assert!(
            matches!(info.kind, EncoderKind::Hardware | EncoderKind::Software),
            "unexpected kind for {}",
            info.id
        );
        let measured = info
            .measured_ms
            .ok_or_else(|| std::io::Error::other(format!("missing timing for {}", info.id)))?;
        assert!(
            measured.is_finite() && measured >= 0.0,
            "invalid timing {measured} for {}",
            info.id
        );
        assert_valid_encoder_reason(info)?;
    }
    Ok(())
}

#[test]
fn encoder_autodetection_caches_and_encodes_a_real_frame() -> TestResult {
    let first = detect_encoders();
    let cached_again = detect_encoders();
    assert_eq!(cached_again, first);
    let engine = MediaEngine::new();
    assert_eq!(engine.detect_encoders(), first);
    let fresh = detect_software_encoders();
    assert_eq!(fresh.len(), first.len());
    for (cached_info, fresh_info) in first.iter().zip(fresh.iter()) {
        assert_eq!(cached_info.id, fresh_info.id);
        assert_eq!(cached_info.codec, fresh_info.codec);
        assert_eq!(cached_info.kind, fresh_info.kind);
        assert_eq!(cached_info.available, fresh_info.available);
        assert_eq!(cached_info.reason.is_some(), fresh_info.reason.is_some());
        assert_valid_encoder_reason(fresh_info)?;
        assert!(fresh_info.measured_ms.is_some());
    }

    let available: Vec<&str> = first
        .iter()
        .filter(|info| info.available)
        .map(|info| info.id.as_str())
        .collect();
    let chosen = available
        .iter()
        .find(|id| {
            !id.ends_with("_vaapi")
                && matches!(**id, "libx264" | "libopenh264" | "libx265" | "libsvtav1")
        })
        .or_else(|| available.iter().find(|id| !id.ends_with("_vaapi")))
        .or_else(|| available.first())
        .copied()
        .ok_or_else(|| std::io::Error::other("no available encoder for smoke encode"))?;
    let dir = TestDir::new("encoder-encode")?;
    let out = dir.join("one_frame.mkv");
    encode_one_frame(chosen, &out)?;
    let probe = probe_file(&out)?;
    assert_eq!(probe.kind, AssetKind::Video);
    assert_eq!((probe.metadata.width, probe.metadata.height), (64, 64));
    assert!(probe.metadata.video_codec.is_some());
    Ok(())
}

#[cfg(unix)]
#[test]
fn encoder_probe_respects_passed_timeout() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TestDir::new("encoder-timeout")?;
    let script = dir.join("slow-kerframe-worker");
    fs::write(&script, "#!/bin/sh\nexec sleep 5\n")?;
    let mut permissions = fs::metadata(&script)?.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions)?;
    let results = probe_encoders_with_timeout(&script, Duration::from_millis(200));
    assert_eq!(
        results.len(),
        kerframe_media::encoder_candidate_ids().count()
    );
    for info in &results {
        assert!(
            !info.available,
            "slow fake codec worker succeeded: {info:?}"
        );
        let reason = info.reason.as_deref().unwrap_or("");
        assert!(
            reason.contains("timed out"),
            "missing timeout reason: {reason}"
        );
    }
    Ok(())
}

#[test]
fn corrupt_and_missing_media_return_errors_without_panicking() -> TestResult {
    let fixtures = Fixtures::create()?;
    let mut engine = MediaEngine::new();

    let offline = Asset::new(
        AssetId::from("offline"),
        AssetKind::Video,
        "missing.mp4",
        fixtures
            .dir
            .join("missing.mp4")
            .to_string_lossy()
            .into_owned(),
        AssetMetadata {
            width: 16,
            height: 16,
            duration_us: 1_000_000,
            fps: Some(Rational::new(30, 1)),
            ..AssetMetadata::default()
        },
    );
    assert_eq!(offline.status, AssetStatus::MissingMedia);
    assert!(matches!(
        engine.decode_frame_at(&offline, 0),
        Err(MediaError::AssetOffline(id)) if id == AssetId::from("offline")
    ));

    let corrupt_probe = ProbeResult {
        kind: AssetKind::Video,
        metadata: AssetMetadata {
            width: 64,
            height: 64,
            duration_us: 1_000_000,
            fps: Some(Rational::new(30, 1)),
            pixel_format: PixelFormat::Yuv420p,
            video_codec: Some("h264".to_owned()),
            ..AssetMetadata::default()
        },
    };
    let corrupt_asset = asset_from_probe(
        AssetId::from("corrupt"),
        &fixtures.corrupt_bin,
        fixtures.dir.path(),
        &corrupt_probe,
    );
    assert_eq!(corrupt_asset.status, AssetStatus::Online);
    assert!(matches!(
        engine.decode_frame_at(&corrupt_asset, 0),
        Err(MediaError::Decode(_)) | Err(MediaError::Unsupported(_))
    ));

    let broken_png = fixtures.dir.join("broken.png");
    fs::write(&broken_png, b"definitely not a PNG file")?;
    let broken_asset = asset_from_probe(
        AssetId::from("broken-png"),
        &broken_png,
        fixtures.dir.path(),
        &ProbeResult {
            kind: AssetKind::Image,
            metadata: AssetMetadata {
                width: 32,
                height: 32,
                ..AssetMetadata::default()
            },
        },
    );
    assert!(matches!(
        engine.decode_frame_at(&broken_asset, 0),
        Err(MediaError::Decode(_)) | Err(MediaError::Unsupported(_))
    ));

    let audio_only = probe_asset(&fixtures, "audio-only", &fixtures.sine_wav)?;
    assert!(matches!(
        engine.decode_frame_at(&audio_only, 0),
        Err(MediaError::Unsupported(_))
    ));

    let video = probe_asset(&fixtures, "video-provider", &fixtures.video)?;
    let set = FrameProvider::frames(&mut engine, &FrameRequest::new(&video, 0))?;
    assert_eq!(set.frames.len(), 1);
    assert!(set.frames[0].validate_layout().is_ok());
    Ok(())
}

#[test]
fn sequential_decode_tracks_seeks_and_frames() -> TestResult {
    let dir = TestDir::new("sequential-stats")?;
    let video = dir.join("sequential.mp4");
    let encoder = h264_choice()?;
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=3",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(strs(encoder.base));
    if encoder.supports_bframes() {
        args.extend(strs(&["-bf", "2"]));
    }
    args.extend(strs(&["-g", "30", path_str(&video)?]));
    run_ffmpeg(&args)?;
    let asset = probe_local_asset(&dir, "sequential", &video)?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    engine.reset_decode_stats();
    let zero: DecodeStats = engine.decode_stats();
    assert_eq!((zero.seeks, zero.frames_decoded), (0, 0));

    let mut seen = BTreeSet::new();
    for index in 0..30i64 {
        let time_us = Rational::new(30, 1).frame_to_us_round(index);
        let frame = engine.decode_frame_at(&asset, time_us)?;
        frame.validate_layout()?;
        assert_eq!(
            frame.meta.pts_us, time_us,
            "request at the actual CFR sample boundary"
        );
        seen.insert(frame.meta.pts_us);
    }
    assert_eq!(seen.len(), 30, "sequential frames must have distinct PTS");
    let stats: DecodeStats = engine.decode_stats();
    assert!(
        stats.seeks <= 2,
        "sequential decode performed {} seeks",
        stats.seeks
    );
    assert!(
        (30..=60).contains(&stats.frames_decoded),
        "sequential decode decoded {} frames",
        stats.frames_decoded
    );

    let far = engine.decode_frame_at(&asset, 2_500_000)?;
    far.validate_layout()?;
    assert!((far.meta.pts_us - 2_500_000).abs() <= 2_000);
    engine.clear_cache();
    let before_reverse = engine.decode_stats().seeks;
    let back = engine.decode_frame_at(&asset, 200_000)?;
    back.validate_layout()?;
    assert!((back.meta.pts_us - 200_000).abs() <= 2_000);
    assert!(
        engine.decode_stats().seeks > before_reverse,
        "backward seek did not trigger a seek"
    );
    assert_ne!(back.plane(0).map(|p| p.data), far.plane(0).map(|p| p.data));
    Ok(())
}

#[test]
fn image_sequence_cache_quantizes_times_and_invalidates_fingerprint() -> TestResult {
    let dir = TestDir::new("sequence-cache")?;
    let seq_dir = dir.join("frames");
    fs::create_dir_all(&seq_dir)?;
    let colors = ["red", "lime", "blue", "yellow"];
    for (index, color) in colors.iter().enumerate() {
        let path = seq_dir.join(format!("frame_{:04}.png", index + 1));
        run_ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={color}:s=16x16,format=rgba"),
            "-frames:v",
            "1",
            path_str(&path)?,
        ])?;
    }
    let probe = probe_file(&seq_dir)?;
    assert_eq!(probe.kind, AssetKind::ImageSequence);
    let asset = asset_from_probe(AssetId::from("seq-cache"), &seq_dir, dir.path(), &probe);
    let mut engine = MediaEngine::new();
    let first = engine.decode_frame_at(&asset, 0)?;
    assert_eq!(first_rgba(&first)?, [255, 0, 0, 255]);
    assert_eq!(engine.cache_stats().misses, 1);
    assert_eq!(engine.cache_stats().hits, 0);
    let same_interval = engine.decode_frame_at(&asset, 10_000)?;
    assert_eq!(same_interval.meta.pts_us, 0);
    assert_eq!(
        same_interval.plane(0).map(|p| p.data),
        first.plane(0).map(|p| p.data)
    );
    let stats = engine.cache_stats();
    assert_eq!(stats.hits, 1);
    assert_eq!(stats.misses, 1);
    assert_eq!(stats.frames, 1);

    let second = engine.decode_frame_at(&asset, 40_000)?;
    assert_eq!(first_rgba(&second)?, [0, 255, 0, 255]);
    assert_eq!(second.meta.pts_us, 33_333);
    let repeated = engine.decode_frame_at(&asset, 45_000)?;
    assert_eq!(
        repeated.plane(0).map(|p| p.data),
        second.plane(0).map(|p| p.data)
    );
    assert_eq!(engine.cache_stats().hits, 2);
    assert_eq!(engine.cache_stats().misses, 2);

    let clamped = engine.decode_frame_at(&asset, 2_000_000)?;
    assert_eq!(first_rgba(&clamped)?, [255, 255, 0, 255]);

    let replacement = dir.join("replacement.png");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=white:s=16x16,format=rgba",
        "-frames:v",
        "1",
        path_str(&replacement)?,
    ])?;
    fs::rename(replacement, seq_dir.join("frame_0002.png"))?;
    let refreshed = engine.decode_frame_at(&asset, 40_000)?;
    assert_eq!(
        first_rgba(&refreshed)?,
        [255, 255, 255, 255],
        "replaced sequence frame was served stale"
    );
    Ok(())
}

#[test]
fn evicts_sessions_beyond_max_open_sessions() -> TestResult {
    let fixtures = Fixtures::create()?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let mut assets = Vec::new();
    for index in 0..10usize {
        let path = fixtures.dir.join(format!("session_{index}.mp4"));
        fs::copy(&fixtures.video, &path)?;
        let asset = probe_asset(&fixtures, &format!("session-{index}"), &path)?;
        assets.push(asset);
    }
    for (index, asset) in assets.iter().enumerate() {
        let frame = engine.decode_frame_at(asset, 0)?;
        frame.validate_layout()?;
        assert_eq!(frame.meta.pts_us, 0, "session {index} first frame");
    }
    let first = assets
        .first()
        .ok_or_else(|| std::io::Error::other("missing first session asset"))?;
    let reopened = engine.decode_frame_at(first, 1_000_000)?;
    reopened.validate_layout()?;
    assert!(
        (reopened.meta.pts_us - 1_000_000).abs() <= 2_000,
        "evicted session reopen pts {}",
        reopened.meta.pts_us
    );
    engine.close_decoder_sessions();
    let reopened_after_close = engine.decode_frame_at(first, 1_500_000)?;
    reopened_after_close.validate_layout()?;
    Ok(())
}

#[test]
fn colon_filenames_work_and_protocol_paths_fail_typed() -> TestResult {
    let fixtures = Fixtures::create()?;
    #[cfg(unix)]
    {
        let colon = fixtures.dir.join("clip_12:30.mp4");
        fs::copy(&fixtures.video, &colon)?;
        let probe = probe_file(&colon)?;
        assert_eq!(probe.kind, AssetKind::Video);
        assert_eq!((probe.metadata.width, probe.metadata.height), (160, 90));
        let asset = asset_from_probe(
            AssetId::from("colon-clip"),
            &colon,
            fixtures.dir.path(),
            &probe,
        );
        assert_eq!(asset.relative_path, "clip_12:30.mp4");
        let mut engine = MediaEngine::new().with_hardware_decode(false);
        let frame = engine.decode_frame_at(&asset, 0)?;
        frame.validate_layout()?;
        assert_eq!(frame.meta.pts_us, 0);
    }
    #[cfg(not(unix))]
    eprintln!("skipping colon filename fixture on non-unix platform");

    for remote in [
        "http://example.invalid/x.mp4",
        "concat:missing.mp4|other.mp4",
    ] {
        let result = probe_file(Path::new(remote));
        assert!(
            matches!(
                result,
                Err(MediaError::Probe { .. })
                    | Err(MediaError::Unsupported(_))
                    | Err(MediaError::InvalidData(_))
                    | Err(MediaError::Decode(_))
            ),
            "protocol path did not fail typed: {result:?}"
        );
    }

    let mut protocol_asset = probe_asset(&fixtures, "protocol", &fixtures.video)?;
    protocol_asset.relative_path = "http://example.invalid/x.mp4".to_owned();
    protocol_asset.fallback_absolute_path.clear();
    let result = MediaEngine::new().decode_frame_at(&protocol_asset, 0);
    assert!(
        matches!(
            result,
            Err(MediaError::AssetOffline(_))
                | Err(MediaError::Unsupported(_))
                | Err(MediaError::InvalidData(_))
                | Err(MediaError::Decode(_))
        ),
        "protocol asset did not fail typed: {result:?}"
    );

    let mut audio_asset = probe_asset(&fixtures, "protocol-audio", &fixtures.sine_wav)?;
    audio_asset.relative_path = "concat:missing.wav".to_owned();
    audio_asset.fallback_absolute_path.clear();
    assert!(matches!(
        decode_audio_chunk(&audio_asset, 0, 0, 100_000),
        Err(MediaError::AssetOffline(_))
            | Err(MediaError::Unsupported(_))
            | Err(MediaError::InvalidData(_))
            | Err(MediaError::Decode(_))
    ));
    Ok(())
}

#[test]
fn background_peaks_generation_bounded_concurrency() -> TestResult {
    let fixtures = Fixtures::create()?;
    let cache_dir = TestDir::new("peaks-concurrent-cache")?;
    let asset = probe_asset(&fixtures, "peaks-concurrent", &fixtures.sine_wav)?;
    let receivers: Vec<_> = (0..40)
        .map(|_| {
            spawn_peaks_generation_in_cache_dir(
                asset.clone(),
                None,
                cache_dir.path().to_path_buf(),
                0,
                20,
            )
        })
        .collect();
    let mut expected: Option<AudioPeaks> = None;
    for receiver in receivers {
        let peaks = recv_peaks(&receiver)?;
        assert_eq!(peaks.step_ms, 20);
        assert!(peaks.peaks.len() >= 45);
        if let Some(expected) = &expected {
            assert_eq!(&peaks, expected);
        } else {
            expected = Some(peaks);
        }
    }
    Ok(())
}

#[test]
fn temporary_directories_cleanup_on_drop() -> TestResult {
    let dir = TestDir::new("cleanup")?;
    let path = dir.path().to_path_buf();
    fs::write(dir.join("payload.bin"), b"temporary")?;
    drop(dir);
    assert!(!path.exists(), "TestDir left {} behind", path.display());
    Ok(())
}

#[test]
fn native_video_decode_uses_zero_copy_owned_av_frame_and_multi_offset_request() -> TestResult {
    let fixtures = Fixtures::create()?;
    let asset = probe_asset(&fixtures, "zero-copy-video", &fixtures.video)?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);

    let offsets = FrameOffsets::try_new(&[-1, 0, 1])?;
    let set = FrameProvider::frames(
        &mut engine,
        &FrameRequest::with_offsets(&asset, 500_000, offsets),
    )?;
    assert_eq!(set.frames.len(), 3);
    for frame in &set.frames {
        frame.validate_layout()?;
        assert!(
            frame
                .cpu_planes()
                .is_some_and(CpuPlanes::is_zero_copy_av_frame)
        );
        let y = frame
            .plane(0)
            .ok_or_else(|| std::io::Error::other("missing y plane"))?;
        let packed = common::pack_plane(
            y,
            usize::try_from(frame.meta.width)?,
            usize::try_from(frame.meta.height)?,
        );
        assert!(packed.iter().any(|&b| b != 0));
    }
    assert!(set.frames[0].meta.pts_us < set.frames[1].meta.pts_us);
    assert!(set.frames[1].meta.pts_us < set.frames[2].meta.pts_us);
    assert_eq!(engine.buffer_pool_stats().allocations, 0);

    // Unordered offsets `[1, 0, -1]` decode monotonically ascending without extra backward seeks,
    // returning frames strictly in caller offset order `[t+1, t, t-1]`.
    let mut unordered_engine = MediaEngine::new().with_hardware_decode(false);
    let unordered_offsets = FrameOffsets::try_new(&[1, 0, -1])?;
    let unordered_set = FrameProvider::frames(
        &mut unordered_engine,
        &FrameRequest::with_offsets(&asset, 500_000, unordered_offsets),
    )?;
    assert_eq!(unordered_set.frames.len(), 3);
    assert_eq!(
        unordered_set.frames[0].meta.pts_us,
        set.frames[2].meta.pts_us
    );
    assert_eq!(
        unordered_set.frames[1].meta.pts_us,
        set.frames[1].meta.pts_us
    );
    assert_eq!(
        unordered_set.frames[2].meta.pts_us,
        set.frames[0].meta.pts_us
    );
    assert!(
        unordered_engine.decode_stats().seeks <= 1,
        "sorted offset decoding must not issue per-offset backward seeks: {:?}",
        unordered_engine.decode_stats()
    );

    // Clip boundary t = 0 and past-EOF clamping with `[-1, 0, 1]`.
    let edge_offsets = FrameOffsets::try_new(&[-1, 0, 1])?;
    let start_set = FrameProvider::frames(
        &mut unordered_engine,
        &FrameRequest::with_offsets(&asset, 0, edge_offsets),
    )?;
    assert_eq!(start_set.frames.len(), 3);
    assert_eq!(
        start_set.frames[0].meta.pts_us,
        start_set.frames[1].meta.pts_us
    );
    assert!(start_set.frames[2].meta.pts_us > start_set.frames[1].meta.pts_us);

    let past_eof_target = asset.metadata.duration_us.saturating_add(33_333);
    let end_set = FrameProvider::frames(
        &mut unordered_engine,
        &FrameRequest::with_offsets(&asset, past_eof_target, edge_offsets),
    )?;
    assert_eq!(end_set.frames.len(), 3);
    assert!(end_set.frames[0].meta.pts_us <= end_set.frames[1].meta.pts_us);
    assert_eq!(end_set.frames[1].meta.pts_us, end_set.frames[2].meta.pts_us);

    // AssetKind::Lut returns Err(MediaError::Unsupported).
    let mut lut_asset = asset.clone();
    lut_asset.kind = AssetKind::Lut;
    assert!(matches!(
        FrameProvider::frames(&mut unordered_engine, &FrameRequest::new(&lut_asset, 0)),
        Err(kerframe_core::frames::FrameError::Unsupported(_))
    ));
    Ok(())
}

#[test]
fn explicit_primary_stream_reuses_primary_session_and_frame_cache() -> TestResult {
    let fixtures = Fixtures::create()?;
    let asset = probe_asset(&fixtures, "video", &fixtures.video)?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let from_default = engine
        .frames(&FrameRequest::new(&asset, 0))?
        .into_current(FrameOffsets::current())?;
    assert_eq!(engine.cache_stats().misses, 1);
    let from_explicit = engine
        .frames(&FrameRequest::new(&asset, 0).from_stream(0))?
        .into_current(FrameOffsets::current())?;
    assert_eq!(from_default, from_explicit);
    assert_eq!(engine.cache_stats().hits, 1);
    assert_eq!(engine.cache_stats().misses, 1);

    let mut reverse = MediaEngine::new().with_hardware_decode(false);
    let explicit_first = reverse
        .frames(&FrameRequest::new(&asset, 0).from_stream(0))?
        .into_current(FrameOffsets::current())?;
    assert_eq!(reverse.cache_stats().misses, 1);
    let default_after = reverse
        .frames(&FrameRequest::new(&asset, 0))?
        .into_current(FrameOffsets::current())?;
    assert_eq!(explicit_first, default_after);
    assert_eq!(reverse.cache_stats().hits, 1);
    assert_eq!(reverse.cache_stats().misses, 1);
    Ok(())
}
