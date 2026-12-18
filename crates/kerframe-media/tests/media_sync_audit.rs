//! Sequence/image probing and A/V sync audit tests for `kerframe-media`.
//!
//! Covers concrete-first-frame and directory sequences, `.peaks` caching and block boundaries,
//! reference pixel output, audio precision and format changes, encoder autodetect, rotation
//! conventions, printf pattern rules, MPEG-TS shared time bases and MP4 AAC priming.
mod common;
mod common_extra;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use common::{TestDir, ffmpeg_bin, first_rgba, path_str, run_ffmpeg, strs};
use common_extra::{encode_one_frame, recv_peaks};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetStatus, ColorMatrix, ColorRange, EncoderKind, PixelFormat,
    Rational,
};
use kerframe_media::{
    MediaEngine, MediaError, ProbeOptions, asset_from_probe, block_samples, compute_peaks,
    decode_audio_chunk, detect_encoders, detect_software_encoders,
    load_or_compute_peaks_in_cache_dir, load_peaks_cache, peaks_cache_path_for,
    peaks_cache_path_in_cache_dir, probe_file, probe_file_with_options,
    probe_file_with_sequence_fps, resolve_asset_file_in, save_peaks_cache, sequence_frame_paths,
    spawn_peaks_generation_in_cache_dir,
};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Clone, Copy)]
struct H264Choice {
    id: &'static str,
    base: &'static [&'static str],
}

impl H264Choice {
    fn encoder_args(self) -> Vec<String> {
        strs(self.base)
    }

    fn bframe_args(self, depth: u32) -> Vec<String> {
        if self.id == "libx264" {
            vec!["-bf".to_owned(), format!("{depth}")]
        } else {
            Vec::new()
        }
    }

    fn quality_args(self) -> Vec<String> {
        if self.id == "libx264" {
            strs(&["-qp", "0"])
        } else {
            strs(&["-b:v", "4M"])
        }
    }
}

fn h264_choice() -> Result<H264Choice, Box<dyn Error>> {
    static CACHE: OnceLock<Result<H264Choice, String>> = OnceLock::new();
    let cached = CACHE.get_or_init(|| {
        const CANDIDATES: &[H264Choice] = &[
            H264Choice {
                id: "libx264",
                base: &["-c:v", "libx264", "-preset", "ultrafast"],
            },
            H264Choice {
                id: "libopenh264",
                base: &["-c:v", "libopenh264", "-b:v", "2M"],
            },
            H264Choice {
                id: "h264_videotoolbox",
                base: &["-c:v", "h264_videotoolbox", "-b:v", "2M"],
            },
            H264Choice {
                id: "h264_nvenc",
                base: &["-c:v", "h264_nvenc", "-b:v", "2M"],
            },
            H264Choice {
                id: "h264_qsv",
                base: &["-c:v", "h264_qsv", "-b:v", "2M"],
            },
            H264Choice {
                id: "h264_amf",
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
            args.extend(candidate.encoder_args());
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

fn ffprobe_bin() -> PathBuf {
    if let Some(configured) = std::env::var_os("KERFRAME_FFPROBE") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return path;
        }
    }
    let ffmpeg = ffmpeg_bin();
    if let Some(parent) = ffmpeg.parent() {
        let sibling = parent.join(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
        if sibling.is_file() {
            return sibling;
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path_var) {
            let candidate = directory.join(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    let pinned = PathBuf::from(format!(
        "/opt/homebrew/opt/ffmpeg@8/bin/ffprobe{}",
        std::env::consts::EXE_SUFFIX
    ));
    if pinned.is_file() {
        pinned
    } else {
        PathBuf::from(format!("ffprobe{}", std::env::consts::EXE_SUFFIX))
    }
}

fn run_ffprobe_json(path: &Path) -> Result<serde_json::Value, Box<dyn Error>> {
    let output = Command::new(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "ffprobe failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn run_ffmpeg_stdout<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Result<Vec<u8>, Box<dyn Error>> {
    let output = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error"])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}

fn probe_asset(dir: &TestDir, id: &str, path: &Path) -> Result<Asset, Box<dyn Error>> {
    let probe = probe_file(path)?;
    let asset = asset_from_probe(AssetId::from(id), path, dir.path(), &probe);
    asset.validate()?;
    Ok(asset)
}

fn yuv_sample(frame: &kerframe_media::VideoFrame, plane: usize, x: u32, y: u32) -> Option<u8> {
    let chroma = plane > 0;
    let px = if chroma { x / 2 } else { x } as usize;
    let py = if chroma { y / 2 } else { y } as usize;
    match frame.meta.format {
        PixelFormat::Yuv420p | PixelFormat::Yuva420p => {
            let p = frame.plane(plane)?;
            p.data
                .get(py.checked_mul(p.stride)?.checked_add(px)?)
                .copied()
        }
        PixelFormat::Nv12 => {
            if plane == 0 {
                let p = frame.plane(0)?;
                p.data
                    .get(py.checked_mul(p.stride)?.checked_add(px)?)
                    .copied()
            } else {
                let p = frame.plane(1)?;
                let offset = py.checked_mul(p.stride)?.checked_add(px * 2)?;
                p.data.get(offset + usize::from(plane == 2)).copied()
            }
        }
        _ => None,
    }
}

fn rgb_at(frame: &kerframe_media::VideoFrame, x: u32, y: u32) -> Option<(f32, f32, f32)> {
    let luma = f32::from(yuv_sample(frame, 0, x, y)?);
    let cb = f32::from(yuv_sample(frame, 1, x, y)?) - 128.0;
    let cr = f32::from(yuv_sample(frame, 2, x, y)?) - 128.0;
    let (r, g, b) = match (frame.meta.color.matrix, frame.meta.color.range) {
        (ColorMatrix::Bt709, ColorRange::Full) => (
            luma + 1.5748 * cr,
            luma - 0.1873 * cb - 0.4681 * cr,
            luma + 1.8556 * cb,
        ),
        (ColorMatrix::Bt709, _) => (
            1.164_383 * (luma - 16.0) + 1.792_741 * cr,
            1.164_383 * (luma - 16.0) - 0.213_249 * cb - 0.532_909 * cr,
            1.164_383 * (luma - 16.0) + 2.112_402 * cb,
        ),
        (_, ColorRange::Full) => (
            luma + 1.402 * cr,
            luma - 0.344_136 * cb - 0.714_136 * cr,
            luma + 1.772 * cb,
        ),
        _ => (
            1.164_383 * (luma - 16.0) + 1.596_027 * cr,
            1.164_383 * (luma - 16.0) - 0.391_762 * cb - 0.812_968 * cr,
            1.164_383 * (luma - 16.0) + 2.017_232 * cb,
        ),
    };
    Some((
        r.clamp(0.0, 255.0),
        g.clamp(0.0, 255.0),
        b.clamp(0.0, 255.0),
    ))
}

#[test]
fn concrete_first_frame_and_natural_directory_sequences_decode_expected_frames() -> TestResult {
    let dir = TestDir::new("sequences")?;
    let seq_dir = dir.join("numbered");
    fs::create_dir_all(&seq_dir)?;
    let colors = ["red", "lime", "blue", "yellow", "cyan"];
    let mut frame_paths = Vec::new();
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
        frame_paths.push(path);
    }
    let first_frame = frame_paths
        .first()
        .ok_or_else(|| std::io::Error::other("missing first frame"))?;
    let probe = probe_file(first_frame)?;
    assert_eq!(
        probe.kind,
        AssetKind::ImageSequence,
        "concrete first frame not sequence"
    );
    assert_eq!((probe.metadata.width, probe.metadata.height), (16, 16));
    assert!(
        (probe.metadata.duration_us - 166_667).abs() <= 2,
        "unexpected sequence duration {}",
        probe.metadata.duration_us
    );

    let concrete_asset = asset_from_probe(
        AssetId::from("concrete-seq"),
        first_frame,
        dir.path(),
        &probe,
    );
    let mut manual_asset = concrete_asset.clone();
    manual_asset.id = AssetId::from("concrete-seq-manual");

    let mut engine = MediaEngine::new();
    let expected_rgba: [(i64, (u8, u8, u8)); 5] = [
        (0, (255, 0, 0)),
        (33_334, (0, 255, 0)),
        (66_667, (0, 0, 255)),
        (100_000, (255, 255, 0)),
        (133_334, (0, 255, 255)),
    ];
    for (index, (time_us, expected)) in expected_rgba.iter().enumerate() {
        let frame = engine.decode_frame_at(&concrete_asset, *time_us)?;
        assert_eq!(frame.meta.format, PixelFormat::Rgba);
        let [r, g, b, a] = first_rgba(&frame)?;
        assert_eq!(a, 255);
        assert_eq!(
            (r, g, b),
            *expected,
            "decoded wrong sibling frame index {index} (color {})",
            colors.get(index).copied().unwrap_or("?")
        );
    }
    let manual_frame = engine.decode_frame_at(&manual_asset, 66_667)?;
    let [r, g, b, _] = first_rgba(&manual_frame)?;
    assert_eq!((r, g, b), (0, 0, 255));

    let pattern_frames = sequence_frame_paths(&seq_dir.join("frame_%04d.png"));
    assert_eq!(pattern_frames, frame_paths);
    assert_eq!(sequence_frame_paths(first_frame), frame_paths);
    assert!(sequence_frame_paths(&seq_dir.join("missing_%04d.png")).is_empty());

    // Unpadded directory names sort numerically (frame_1, frame_2, ..., frame_10).
    let unpadded = dir.join("unpadded");
    fs::create_dir_all(&unpadded)?;
    let mut unpadded_paths = Vec::new();
    for index in 1..=10usize {
        let source = if index % 2 == 1 { "red" } else { "blue" };
        let path = unpadded.join(format!("frame_{index}.png"));
        run_ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={source}:s=16x16,format=rgba"),
            "-frames:v",
            "1",
            path_str(&path)?,
        ])?;
        unpadded_paths.push(path);
    }
    let sorted = sequence_frame_paths(&unpadded);
    assert_eq!(
        sorted, unpadded_paths,
        "directory sequence not naturally sorted"
    );
    let unpadded_probe = probe_file(&unpadded)?;
    assert_eq!(unpadded_probe.kind, AssetKind::ImageSequence);
    assert!(
        (unpadded_probe.metadata.duration_us - 333_333).abs() <= 2,
        "unexpected 10-frame duration {}",
        unpadded_probe.metadata.duration_us
    );
    let unpadded_asset = asset_from_probe(
        AssetId::from("unpadded-seq"),
        &unpadded,
        dir.path(),
        &unpadded_probe,
    );
    // Index 1 must be frame_2 (blue), not frame_10 (lexicographic bug).
    let second = engine.decode_frame_at(&unpadded_asset, 33_334)?;
    let [r, g, b, _] = first_rgba(&second)?;
    assert_eq!(
        (r, g, b),
        (0, 0, 255),
        "natural sort picked frame_10 as second"
    );
    // Index 9 must be frame_10 (blue).
    let tenth = engine.decode_frame_at(&unpadded_asset, 300_001)?;
    let [r, g, b, _] = first_rgba(&tenth)?;
    assert_eq!((r, g, b), (0, 0, 255), "tenth frame mismatch");
    Ok(())
}

#[test]
fn peaks_cache_fingerprint_online_check_sharing_and_cleanup() -> TestResult {
    let dir = TestDir::new("peaks")?;
    let sine = dir.join("sine.wav");
    let silence_src = dir.join("silence_src.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        path_str(&sine)?,
    ])?;
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:cl=stereo",
        "-t",
        "0.5",
        "-c:a",
        "pcm_s16le",
        path_str(&silence_src)?,
    ])?;
    let cache_dir = TestDir::new("peaks-sync-cache")?;
    let asset_a = probe_asset(&dir, "peaks-a", &sine)?;
    let cache_path = peaks_cache_path_in_cache_dir(cache_dir.path(), &sine, 0);
    let computed = load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 10)?;
    assert!(cache_path.is_file());
    let loaded = load_peaks_cache(&cache_path)?;
    assert_eq!(loaded.step_ms, computed.step_ms);
    assert_eq!(loaded.duration_us, computed.duration_us);
    assert_eq!(loaded.peaks, computed.peaks);
    assert!(computed.peaks.iter().any(|peak| peak.max > 0.05));

    // Same source with another asset id shares cache safely and reports its own id.
    let asset_b = {
        let mut cloned = asset_a.clone();
        cloned.id = AssetId::from("peaks-b");
        cloned
    };
    let shared = load_or_compute_peaks_in_cache_dir(&asset_b, None, cache_dir.path(), 0, 10)?;
    assert_eq!(shared.asset_id, AssetId::from("peaks-b"));
    assert_eq!(shared.peaks, computed.peaks);
    let back_to_a = load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 10)?;
    assert_eq!(back_to_a.asset_id, AssetId::from("peaks-a"));
    assert_eq!(back_to_a.peaks, computed.peaks);

    // MissingMedia with an existing cache must error, not return cached data.
    let mut offline = asset_a.clone();
    offline.status = AssetStatus::MissingMedia;
    assert!(matches!(
        load_or_compute_peaks_in_cache_dir(&offline, None, cache_dir.path(), 0, 10),
        Err(MediaError::AssetOffline(id)) if id == asset_a.id
    ));

    // Overwrite source in place with shorter silence and a deterministic mtime change.
    let silence_bytes = fs::read(&silence_src)?;
    fs::write(&sine, silence_bytes)?;
    let sine_file = fs::OpenOptions::new().write(true).open(&sine)?;
    sine_file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))?;
    drop(sine_file);
    let recomputed = load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 10)?;
    assert!(
        recomputed
            .peaks
            .iter()
            .all(|peak| peak.min == 0.0 && peak.max == 0.0),
        "silence peaks must be exact 0.0: {:?}",
        recomputed.peaks.first()
    );
    assert_ne!(recomputed, computed);

    // Distinct stream indices use distinct cache files and do not collide.
    let two_streams = dir.join("two_streams.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=48000:duration=0.5",
        "-filter_complex",
        "[0:a]volume=1.0[a0];[1:a]volume=0.25[a1]",
        "-map",
        "[a0]",
        "-map",
        "[a1]",
        "-c:a",
        "pcm_s16le",
        path_str(&two_streams)?,
    ])?;
    let stream_asset = probe_asset(&dir, "two-streams", &two_streams)?;
    assert_eq!(stream_asset.metadata.audio_streams.len(), 2);
    let stream_a = stream_asset.metadata.audio_streams[0].stream_index;
    let stream_b = stream_asset.metadata.audio_streams[1].stream_index;
    let path_a = peaks_cache_path_in_cache_dir(cache_dir.path(), &two_streams, stream_a);
    let path_b = peaks_cache_path_in_cache_dir(cache_dir.path(), &two_streams, stream_b);
    assert_ne!(path_a, path_b);
    let peaks_a =
        load_or_compute_peaks_in_cache_dir(&stream_asset, None, cache_dir.path(), stream_a, 20)?;
    let peaks_b =
        load_or_compute_peaks_in_cache_dir(&stream_asset, None, cache_dir.path(), stream_b, 20)?;
    assert_ne!(peaks_a.peaks.len(), peaks_b.peaks.len());
    let max_a = peaks_a
        .peaks
        .iter()
        .fold(0.0f32, |max, peak| max.max(peak.max));
    let max_b = peaks_b
        .peaks
        .iter()
        .fold(0.0f32, |max, peak| max.max(peak.max));
    assert!(
        max_a > max_b * 2.0,
        "stream cache collision: {max_a} vs {max_b}"
    );
    assert_eq!(
        load_or_compute_peaks_in_cache_dir(&stream_asset, None, cache_dir.path(), stream_a, 20)?
            .peaks,
        peaks_a.peaks
    );

    // Forced write failure leaves no temp file behind.
    let blocked_dir = dir.join("blocked");
    fs::create_dir_all(&blocked_dir)?;
    let blocked_cache = blocked_dir.join("clip.peaks");
    fs::create_dir_all(&blocked_cache)?;
    assert!(save_peaks_cache(&blocked_cache, &computed).is_err());
    for entry in fs::read_dir(&blocked_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp-"), "leftover peaks temp file: {name}");
    }

    // Invalid step and worker panic paths.
    assert!(matches!(
        compute_peaks(&asset_a, 0, 0),
        Err(MediaError::InvalidData(_))
    ));
    assert!(matches!(
        load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 0),
        Err(MediaError::InvalidData(_))
    ));
    let receiver =
        spawn_peaks_generation_in_cache_dir(asset_a, None, cache_dir.path().to_path_buf(), 0, 0);
    assert!(matches!(
        recv_peaks(&receiver),
        Err(MediaError::InvalidData(_))
    ));
    Ok(())
}

#[test]
fn reference_pixels_png_jpeg_and_yuv420p_planes_match_ffmpeg() -> TestResult {
    let dir = TestDir::new("reference-pixels")?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);

    // Exact RGBA for translucent red PNG and opaque blue PNG.
    let alpha_png = dir.join("alpha.png");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=red@0.5:s=32x32,format=rgba",
        "-frames:v",
        "1",
        path_str(&alpha_png)?,
    ])?;
    let alpha_asset = probe_asset(&dir, "alpha-png", &alpha_png)?;
    let alpha_frame = engine.decode_frame_at(&alpha_asset, 0)?;
    assert_eq!(alpha_frame.meta.format, PixelFormat::Rgba);
    for pixel in alpha_frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing alpha plane 0"))?
        .data
        .as_chunks::<4>()
        .0
    {
        assert_eq!([pixel[0], pixel[1], pixel[2]], [255, 0, 0]);
        assert!((126..=128).contains(&pixel[3]), "alpha {}", pixel[3]);
    }

    let opaque_png = dir.join("opaque.png");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=blue:s=32x32,format=rgb24",
        "-frames:v",
        "1",
        path_str(&opaque_png)?,
    ])?;
    let opaque_asset = probe_asset(&dir, "opaque-png", &opaque_png)?;
    let opaque_frame = engine.decode_frame_at(&opaque_asset, 0)?;
    assert_eq!(opaque_frame.meta.format, PixelFormat::Rgba);
    for pixel in opaque_frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing opaque plane 0"))?
        .data
        .as_chunks::<4>()
        .0
    {
        assert_eq!([pixel[0], pixel[1], pixel[2], pixel[3]], [0, 0, 255, 255]);
    }

    // Solid red JPEG: normalized to Yuv420p Full and plausible red via planes.
    let red_jpeg = dir.join("red.jpg");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=red:s=32x32,format=yuv420p",
        "-frames:v",
        "1",
        path_str(&red_jpeg)?,
    ])?;
    let jpeg_probe = probe_file(&red_jpeg)?;
    assert_eq!(jpeg_probe.metadata.color.range, ColorRange::Full);
    assert_eq!(jpeg_probe.metadata.pixel_format, PixelFormat::Yuv420p);
    let jpeg_asset = probe_asset(&dir, "red-jpg", &red_jpeg)?;
    let jpeg_frame = engine.decode_frame_at(&jpeg_asset, 0)?;
    assert_eq!(jpeg_frame.meta.format, PixelFormat::Yuv420p);
    assert_eq!(jpeg_frame.meta.color.range, ColorRange::Full);
    let (r, g, b) =
        rgb_at(&jpeg_frame, 16, 16).ok_or_else(|| std::io::Error::other("missing jpeg pixel"))?;
    assert!(
        r > 220.0 && g < 50.0 && b < 50.0,
        "JPEG red got {r},{g},{b}"
    );

    // Color-bar raw RGB fixture: black/white/red/green/blue vertical bars.
    let bars_raw = dir.join("bars.rgb");
    let width = 80usize;
    let height = 16usize;
    let colors = [
        [0u8, 0, 0],
        [255, 255, 255],
        [255, 0, 0],
        [0, 255, 0],
        [0, 0, 255],
    ];
    let mut rgb_bytes = Vec::with_capacity(width * height * 3);
    for _row in 0..height {
        for color in colors {
            for _ in 0..16 {
                rgb_bytes.extend_from_slice(&color);
            }
        }
    }
    fs::write(&bars_raw, rgb_bytes)?;
    for (name, range, pix_fmt, expected_range, black_y, white_y) in [
        (
            "bars_limited.mp4",
            "tv",
            "yuv420p",
            ColorRange::Limited,
            16u8,
            235u8,
        ),
        (
            "bars_full.mp4",
            "pc",
            "yuvj420p",
            ColorRange::Full,
            0u8,
            255u8,
        ),
    ] {
        let path = dir.join(name);
        let encoder = h264_choice()?;
        let mut args = strs(&[
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-s",
            "80x16",
            "-r",
            "30",
            "-i",
            path_str(&bars_raw)?,
            "-frames:v",
            "1",
            "-vf",
            "format=yuv420p",
            "-pix_fmt",
            pix_fmt,
            "-colorspace",
            "bt709",
            "-color_range",
            range,
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ]);
        args.extend(encoder.encoder_args());
        args.extend(encoder.quality_args());
        args.push(path_str(&path)?.to_owned());
        run_ffmpeg(&args)?;
        let probe = probe_file(&path)?;
        assert_eq!(probe.metadata.pixel_format, PixelFormat::Yuv420p, "{name}");
        assert_eq!(probe.metadata.color.range, expected_range, "{name}");
        let asset = probe_asset(&dir, name, &path)?;
        let frame = engine.decode_frame_at(&asset, 0)?;
        assert_eq!(frame.meta.format, PixelFormat::Yuv420p);
        assert_eq!(frame.meta.color.range, expected_range);
        assert_eq!((frame.meta.width, frame.meta.height), (80, 16));
        let reference = run_ffmpeg_stdout(&[
            "-i",
            path_str(&path)?,
            "-frames:v",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "-",
        ])?;
        let channel_len = width * height;
        let chroma_len = (width / 2) * (height / 2);
        assert_eq!(reference.len(), channel_len + 2 * chroma_len);
        let p0 = frame
            .plane(0)
            .ok_or_else(|| std::io::Error::other("missing plane 0"))?;
        let p1 = frame
            .plane(1)
            .ok_or_else(|| std::io::Error::other("missing plane 1"))?;
        let p2 = frame
            .plane(2)
            .ok_or_else(|| std::io::Error::other("missing plane 2"))?;
        let y_packed = common::pack_plane(p0, width, height);
        let u_packed = common::pack_plane(p1, width / 2, height / 2);
        let v_packed = common::pack_plane(p2, width / 2, height / 2);
        assert_eq!(y_packed.len(), channel_len);
        assert_eq!(y_packed, &reference[..channel_len]);
        assert_eq!(u_packed, &reference[channel_len..channel_len + chroma_len]);
        assert_eq!(v_packed, &reference[channel_len + chroma_len..]);
        let black = yuv_sample(&frame, 0, 8, 8)
            .ok_or_else(|| std::io::Error::other("missing black luma"))?;
        let white = yuv_sample(&frame, 0, 24, 8)
            .ok_or_else(|| std::io::Error::other("missing white luma"))?;
        assert!(
            (black as i32 - i32::from(black_y)).abs() <= 1,
            "{name} black luma {black}"
        );
        assert!(
            (white as i32 - i32::from(white_y)).abs() <= 1,
            "{name} white luma {white}"
        );
        // Check all five bars convert to recognizable colors.
        let bar_centers: [(u32, (u8, u8, u8)); 5] = [
            (8, (0, 0, 0)),
            (24, (255, 255, 255)),
            (40, (255, 0, 0)),
            (56, (0, 255, 0)),
            (72, (0, 0, 255)),
        ];
        for (x, expected) in bar_centers {
            let (r, g, b) =
                rgb_at(&frame, x, 8).ok_or_else(|| std::io::Error::other("missing bar pixel"))?;
            let tolerance = 8.0;
            let close = (r - f32::from(expected.0)).abs() <= tolerance
                && (g - f32::from(expected.1)).abs() <= tolerance
                && (b - f32::from(expected.2)).abs() <= tolerance;
            assert!(
                close,
                "{name} bar x={x} got {r},{g},{b} expected {expected:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn audio_sine_precision_stereo_frequency_silence_and_invalid_step() -> TestResult {
    let dir = TestDir::new("audio-precision")?;
    let stereo_sine = dir.join("stereo_sine.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-filter_complex",
        "[0:a]pan=stereo|c0=c0|c1=c0[a]",
        "-map",
        "[a]",
        "-c:a",
        "pcm_s16le",
        path_str(&stereo_sine)?,
    ])?;
    let sine_asset = probe_asset(&dir, "sine-precise", &stereo_sine)?;
    let chunk = decode_audio_chunk(&sine_asset, 0, 0, 1_000_000)?;
    assert_eq!(chunk.channels, 2);
    assert_eq!(chunk.sample_rate, 48_000);
    assert!((chunk.channel_stride as i64 - 48_000).abs() <= 8);
    let left = chunk.channel(0).ok_or("missing left channel")?;
    let right = chunk.channel(1).ok_or("missing right channel")?;
    for (index, (left, right)) in left.iter().zip(right).enumerate() {
        assert!(
            (left - right).abs() <= 1e-5,
            "stereo channels differ at sample {index}: {left} vs {right}"
        );
    }
    let block = 480usize;
    for (block_index, frames) in left.chunks_exact(block).enumerate() {
        let peak = frames
            .iter()
            .fold(0.0f32, |max, sample| max.max(sample.abs()));
        assert!(
            (peak - 0.124_987).abs() <= 0.002,
            "block {block_index} peak {peak} not ~0.124987"
        );
    }

    let silence_wav = dir.join("silence.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:cl=stereo",
        "-t",
        "1",
        "-c:a",
        "pcm_s16le",
        path_str(&silence_wav)?,
    ])?;
    let silence_asset = probe_asset(&dir, "silence-exact", &silence_wav)?;
    let silence_peaks = compute_peaks(&silence_asset, 0, 10)?;
    assert!(!silence_peaks.peaks.is_empty());
    assert!(
        silence_peaks
            .peaks
            .iter()
            .all(|peak| peak.min == 0.0 && peak.max == 0.0),
        "silence peaks not exact zero"
    );

    let multi = dir.join("frequencies.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=48000:duration=1",
        "-filter_complex",
        "[0:a]pan=stereo|c0=c0|c1=c0[a0];[1:a]pan=stereo|c0=c0|c1=c0[a1]",
        "-map",
        "[a0]",
        "-map",
        "[a1]",
        "-c:a",
        "pcm_s16le",
        path_str(&multi)?,
    ])?;
    let multi_asset = probe_asset(&dir, "multi-tone", &multi)?;
    assert_eq!(multi_asset.metadata.audio_streams.len(), 2);
    let index_one = multi_asset.metadata.audio_streams[0].stream_index;
    let index_two = multi_asset.metadata.audio_streams[1].stream_index;
    let crossings = |stream_index: u32| -> Result<usize, Box<dyn Error>> {
        let decoded = decode_audio_chunk(&multi_asset, stream_index, 0, 1_000_000)?;
        let left = decoded.channel(0).ok_or("missing left channel")?;
        let mut count = 0usize;
        for window in left.windows(2) {
            let rising = window[0] < 0.0 && window[1] >= 0.0;
            let falling = window[0] > 0.0 && window[1] <= 0.0;
            if rising || falling {
                count += 1;
            }
        }
        Ok(count)
    };
    let crossings_one = crossings(index_one)?;
    let crossings_two = crossings(index_two)?;
    assert!(
        (700..=1_100).contains(&crossings_one),
        "440Hz crossings {crossings_one}"
    );
    assert!(
        (1_500..=2_100).contains(&crossings_two),
        "880Hz crossings {crossings_two}"
    );
    assert!(crossings_two > crossings_one * 3 / 2);

    assert!(matches!(
        compute_peaks(&sine_asset, 0, 0),
        Err(MediaError::InvalidData(_))
    ));
    assert!(matches!(
        load_or_compute_peaks_in_cache_dir(&sine_asset, None, dir.path(), 0, 0),
        Err(MediaError::InvalidData(_))
    ));
    Ok(())
}

#[test]
fn encoder_autodetect_has_meaningful_reasons_and_can_encode_a_real_frame() -> TestResult {
    let cached = detect_encoders();
    let fresh = detect_software_encoders();
    assert_eq!(cached.len(), 21);
    assert_eq!(fresh.len(), cached.len());
    let expected = [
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
    ];
    for info in &cached {
        assert!(expected.contains(&info.id.as_str()));
        assert!(matches!(
            info.kind,
            EncoderKind::Hardware | EncoderKind::Software
        ));
        assert!(
            info.measured_ms
                .is_some_and(|ms| ms.is_finite() && ms >= 0.0)
        );
    }
    for (cached_info, fresh_info) in cached.iter().zip(fresh.iter()) {
        assert_eq!(cached_info.id, fresh_info.id);
        assert_eq!(cached_info.codec, fresh_info.codec);
        assert_eq!(cached_info.kind, fresh_info.kind);
        assert_eq!(cached_info.available, fresh_info.available);
        assert_eq!(cached_info.reason.is_some(), fresh_info.reason.is_some());
        if !cached_info.available {
            let meaningful_phrases = [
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
            ];
            for (label, reason_opt) in [
                ("cached", &cached_info.reason),
                ("fresh", &fresh_info.reason),
            ] {
                let reason = reason_opt.as_deref().unwrap_or("");
                assert!(
                    !reason.is_empty(),
                    "{label} reason should be populated for {}",
                    cached_info.id
                );
                let meaningful = meaningful_phrases
                    .iter()
                    .any(|needle| reason.contains(needle));
                assert!(
                    meaningful,
                    "unhelpful {label} encoder reason for {}: {reason}",
                    cached_info.id
                );
            }
        }
    }
    let available: Vec<&str> = cached
        .iter()
        .filter(|info| info.available)
        .map(|info| info.id.as_str())
        .collect();
    assert!(!available.is_empty(), "no available encoders: {cached:?}");
    let chosen = available
        .iter()
        .find(|id| {
            !id.ends_with("_vaapi")
                && matches!(**id, "libx264" | "libopenh264" | "libx265" | "libsvtav1")
        })
        .or_else(|| available.iter().find(|id| !id.ends_with("_vaapi")))
        .or_else(|| available.first())
        .copied()
        .ok_or_else(|| std::io::Error::other("no available encoder for encode"))?;
    let dir = TestDir::new("encoder-encode")?;
    let out = dir.join("one_frame.mkv");
    encode_one_frame(chosen, &out)?;
    let probe = probe_file(&out)?;
    assert_eq!(probe.kind, AssetKind::Video);
    assert_eq!((probe.metadata.width, probe.metadata.height), (64, 64));
    Ok(())
}

fn write_test_png(path: &Path, color: &str, size: &str) -> Result<(), Box<dyn Error>> {
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("color=c={color}:s={size},format=rgba"),
        "-frames:v",
        "1",
        path_str(path)?,
    ])
}

#[test]
fn rotation_canonical_side_data_and_matroska_tag_conventions() -> TestResult {
    let dir = TestDir::new("rotation-convention")?;
    let base = dir.join("base.mp4");
    let encoder = h264_choice()?;
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=32x32:d=0.1",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(encoder.encoder_args());
    args.push(path_str(&base)?.to_owned());
    run_ffmpeg(&args)?;
    for (degrees, expected) in [(90i32, 90i32), (-90, 270), (270, 270), (-270, 90)] {
        let rotated = dir.join(format!("side_{degrees}.mp4"));
        let rotation = degrees.to_string();
        run_ffmpeg(&[
            "-display_rotation",
            rotation.as_str(),
            "-i",
            path_str(&base)?,
            "-c",
            "copy",
            path_str(&rotated)?,
        ])?;
        let probe = probe_file(&rotated)?;
        assert_eq!(
            probe.metadata.rotation_deg, expected,
            "side_data rotation {degrees}"
        );
        assert!((0..360).contains(&probe.metadata.rotation_deg));
    }
    for (tag, expected) in [("90", 270), ("270", 90)] {
        let mkv = dir.join(format!("tag_{tag}.mkv"));
        let metadata = format!("rotate={tag}");
        run_ffmpeg(&[
            "-i",
            path_str(&base)?,
            "-c",
            "copy",
            "-metadata:s:v:0",
            metadata.as_str(),
            path_str(&mkv)?,
        ])?;
        let probe = probe_file(&mkv)?;
        assert_eq!(
            probe.metadata.rotation_deg, expected,
            "Matroska ROTATE tag {tag}"
        );
    }
    Ok(())
}

#[test]
fn sequence_patterns_enforce_printf_width_and_probe_options() -> TestResult {
    let dir = TestDir::new("sequence-patterns")?;
    let src16 = dir.join("src16.png");
    write_test_png(&src16, "red", "16x16")?;
    let src32 = dir.join("src32.png");
    write_test_png(&src32, "blue", "32x16")?;
    let copy_frame = |target: &Path, source: &Path| -> Result<(), Box<dyn Error>> {
        fs::copy(source, target)?;
        Ok(())
    };

    let w4 = dir.join("w4");
    fs::create_dir_all(&w4)?;
    for name in [
        "frame_1.png",
        "frame_0002.png",
        "frame_00001.png",
        "frame_10000.png",
    ] {
        copy_frame(&w4.join(name), &src16)?;
    }
    let w4_pattern = w4.join("frame_%04d.png");
    let matched = sequence_frame_paths(&w4_pattern);
    let names: Vec<&str> = matched
        .iter()
        .filter_map(|path| path.file_name()?.to_str())
        .collect();
    assert_eq!(names, vec!["frame_0002.png", "frame_10000.png"]);
    let w4_probe = probe_file(&w4_pattern)?;
    assert_eq!(w4_probe.kind, AssetKind::ImageSequence);
    assert_eq!(w4_probe.metadata.fps, Some(Rational::new(30, 1)));
    assert_eq!(
        w4_probe.metadata.duration_us,
        Rational::new(30, 1).frame_to_us_round(2)
    );
    let custom_options = ProbeOptions {
        sequence_fps: Rational::new(24, 1),
        auto_detect_concrete_sequence: true,
    };
    let custom = probe_file_with_options(&w4_pattern, custom_options)?;
    assert_eq!(custom.kind, AssetKind::ImageSequence);
    assert_eq!(custom.metadata.fps, Some(Rational::new(24, 1)));
    assert_eq!(
        custom.metadata.duration_us,
        Rational::new(24, 1).frame_to_us_round(2)
    );
    let wrapper = probe_file_with_sequence_fps(&w4_pattern, Rational::new(24, 1))?;
    assert_eq!(wrapper, custom);

    let d = dir.join("d");
    fs::create_dir_all(&d)?;
    for name in [
        "frame_02.png",
        "frame_2.png",
        "frame_0002.png",
        "frame_10.png",
    ] {
        copy_frame(&d.join(name), &src16)?;
    }
    let d_names: Vec<String> = sequence_frame_paths(&d.join("frame_%d.png"))
        .iter()
        .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
        .collect();
    assert_eq!(d_names, vec!["frame_2.png", "frame_10.png"]);

    let w10 = dir.join("w10");
    fs::create_dir_all(&w10)?;
    copy_frame(&w10.join("frame_0000000001.png"), &src16)?;
    assert_eq!(sequence_frame_paths(&w10.join("frame_%010d.png")).len(), 1);
    assert!(sequence_frame_paths(&w10.join("frame_%012d.png")).is_empty());
    let w12 = dir.join("w12");
    fs::create_dir_all(&w12)?;
    copy_frame(&w12.join("frame_000000000001.png"), &src16)?;
    assert_eq!(sequence_frame_paths(&w12.join("frame_%012d.png")).len(), 1);

    let percent = dir.join("percent");
    fs::create_dir_all(&percent)?;
    for name in ["frame_%_0001.png", "frame_%_0002.png"] {
        copy_frame(&percent.join(name), &src16)?;
    }
    let percent_pattern = percent.join("frame_%%_%04d.png");
    assert_eq!(sequence_frame_paths(&percent_pattern).len(), 2);
    let percent_probe = probe_file(&percent_pattern)?;
    assert_eq!(percent_probe.kind, AssetKind::ImageSequence);
    assert_eq!(
        (percent_probe.metadata.width, percent_probe.metadata.height),
        (16, 16)
    );

    let invalid_dir = dir.join("invalid");
    fs::create_dir_all(&invalid_dir)?;
    copy_frame(&invalid_dir.join("frame_0001.png"), &src16)?;
    for pattern in [
        "frame_%0d.png",
        "frame_%00d.png",
        "frame_%004d.png",
        "frame_%13d.png",
        "frame_%013d.png",
        "frame_%100d.png",
        "frame_%4s.png",
        "frame_%04",
        "frame_%-4d.png",
    ] {
        let path = invalid_dir.join(pattern);
        assert!(
            sequence_frame_paths(&path).is_empty(),
            "invalid pattern {pattern} matched frames"
        );
        let result = probe_file(&path);
        assert!(
            matches!(
                result,
                Err(MediaError::Probe { .. }) | Err(MediaError::Unsupported(_))
            ),
            "invalid pattern {pattern} did not fail typed: {result:?}"
        );
    }

    let defaults = ProbeOptions::default();
    assert_eq!(defaults.sequence_fps, Rational::new(30, 1));
    assert!(defaults.auto_detect_concrete_sequence);

    let auto = dir.join("auto");
    fs::create_dir_all(&auto)?;
    copy_frame(&auto.join("frame_0001.png"), &src16)?;
    copy_frame(&auto.join("frame_0002.png"), &src16)?;
    let first = auto.join("frame_0001.png");
    assert_eq!(probe_file(&first)?.kind, AssetKind::ImageSequence);
    let no_auto = ProbeOptions {
        sequence_fps: Rational::new(30, 1),
        auto_detect_concrete_sequence: false,
    };
    let image_probe = probe_file_with_options(&first, no_auto)?;
    assert_eq!(image_probe.kind, AssetKind::Image);
    assert_eq!(image_probe.metadata.duration_us, 0);
    assert!(image_probe.metadata.fps.is_none());
    let custom_auto = ProbeOptions {
        sequence_fps: Rational::new(24, 1),
        auto_detect_concrete_sequence: true,
    };
    let auto_custom = probe_file_with_options(&first, custom_auto)?;
    assert_eq!(auto_custom.kind, AssetKind::ImageSequence);
    assert_eq!(auto_custom.metadata.fps, Some(Rational::new(24, 1)));
    assert_eq!(
        auto_custom.metadata.duration_us,
        Rational::new(24, 1).frame_to_us_round(2)
    );

    let mismatch = dir.join("mismatch");
    fs::create_dir_all(&mismatch)?;
    copy_frame(&mismatch.join("frame_0001.png"), &src16)?;
    copy_frame(&mismatch.join("frame_0002.png"), &src32)?;
    let mismatch_probe = probe_file(&mismatch.join("frame_0001.png"))?;
    assert_eq!(
        mismatch_probe.kind,
        AssetKind::Image,
        "mismatched sibling dimensions must not auto-detect a sequence"
    );
    Ok(())
}

fn parse_ffprobe_seconds(value: &serde_json::Value) -> Result<f64, Box<dyn Error>> {
    let text = value
        .as_str()
        .ok_or_else(|| std::io::Error::other(format!("missing ffprobe timestamp: {value:?}")))?;
    Ok(text.parse::<f64>()?)
}

#[test]
fn mpegts_distinct_stream_starts_share_container_time_base() -> TestResult {
    let dir = TestDir::new("mpegts-offset")?;
    let ts = dir.join("offset.ts");
    let encoder = h264_choice()?;
    let audio_filter = "aevalsrc=if(gte(t\\,0.25)\\,0.5*sin(2*PI*440*t)\\,0):s=48000:d=2";
    let filter_complex =
        "[0:v]setpts=PTS+0.05/TB[v];[1:a]asetpts=PTS+0.10/TB,pan=stereo|c0=c0|c1=c0[a]";
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=2",
        "-f",
        "lavfi",
        "-i",
        audio_filter,
        "-filter_complex",
        filter_complex,
        "-map",
        "[v]",
        "-map",
        "[a]",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(encoder.encoder_args());
    args.extend(encoder.bframe_args(2));
    args.extend(strs(&[
        "-g",
        "30",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-f",
        "mpegts",
        path_str(&ts)?,
    ]));
    run_ffmpeg(&args)?;

    let json = run_ffprobe_json(&ts)?;
    let format_start = parse_ffprobe_seconds(&json["format"]["start_time"])?;
    let streams = json["streams"]
        .as_array()
        .ok_or_else(|| std::io::Error::other("ffprobe JSON missing streams"))?;
    let mut video_start = None;
    let mut audio_start = None;
    for stream in streams {
        let kind = stream["codec_type"].as_str().unwrap_or("");
        match kind {
            "video" => video_start = Some(parse_ffprobe_seconds(&stream["start_time"])?),
            "audio" => audio_start = Some(parse_ffprobe_seconds(&stream["start_time"])?),
            _ => {}
        }
    }
    let video_start =
        video_start.ok_or_else(|| std::io::Error::other("fixture has no video start_time"))?;
    let audio_start =
        audio_start.ok_or_else(|| std::io::Error::other("fixture has no audio start_time"))?;
    let delay_s = audio_start - video_start;
    assert!(
        delay_s > 0.02 && delay_s < 0.2,
        "fixture lacks distinct stream starts: video={video_start} audio={audio_start} format={format_start}"
    );
    assert!(
        (video_start - format_start).abs() < 0.002,
        "fixture format start is not the video start: format={format_start} video={video_start}"
    );

    let asset = probe_asset(&dir, "ts-offset", &ts)?;
    let audio_index = asset.metadata.audio_streams[0].stream_index;
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    let frame0 = engine.decode_frame_at(&asset, 0)?;
    let frame_half = engine.decode_frame_at(&asset, 500_000)?;
    let frame_late = engine.decode_frame_at(&asset, 1_500_000)?;
    for (frame, expected) in [
        (&frame0, 0i64),
        (&frame_half, 500_000),
        (&frame_late, 1_500_000),
    ] {
        frame.validate_layout()?;
        assert!(
            (frame.meta.pts_us - expected).abs() <= 2_000,
            "unexpected normalized offset pts {} for target {expected}",
            frame.meta.pts_us
        );
    }
    assert_ne!(
        frame0.plane(0).map(|p| p.data),
        frame_half.plane(0).map(|p| p.data)
    );
    assert_ne!(
        frame_half.plane(0).map(|p| p.data),
        frame_late.plane(0).map(|p| p.data)
    );

    let start_chunk = decode_audio_chunk(&asset, audio_index, 0, 500_000)?;
    assert_eq!(start_chunk.start_us, 0);
    let start_frames = start_chunk.channel_stride as i64;
    assert!(
        (19_000..=24_000).contains(&start_frames),
        "start audio chunk has unexpected frame count {start_frames}"
    );
    assert!(start_chunk.samples.iter().any(|sample| sample.abs() > 0.02));
    let delayed_frames = (delay_s * 48_000.0).floor() as usize;
    for channel in 0..2 {
        let plane = start_chunk
            .channel(channel)
            .ok_or("missing in delayed audio")?;
        assert!(
            plane[..delayed_frames.saturating_sub(2)]
                .iter()
                .all(|&sample| sample == 0.0),
            "leading silence missing from channel {channel}"
        );
    }

    let mid_chunk = decode_audio_chunk(&asset, audio_index, 500_000, 200_000)?;
    assert_eq!(mid_chunk.sample_rate, 48_000);
    assert_eq!(mid_chunk.channels, 2);
    assert_eq!(mid_chunk.start_us, 500_000);
    let mid_frames = mid_chunk.channel_stride as i64;
    assert!(
        (mid_frames - 9_600).abs() <= 4,
        "mid chunk frames {mid_frames} != 9600"
    );
    assert!(mid_chunk.samples.iter().any(|sample| sample.abs() > 0.02));

    // Audio content is silent for 0.25s inside the stream, and the stream starts
    // delay_s after the container base: the tone begins at delay_s + 0.25s.
    let tone_start_us = (delay_s * 1_000_000.0).round() as i64 + 250_000;
    let request_start = tone_start_us - 30_000;
    let transition = decode_audio_chunk(&asset, audio_index, request_start, 70_000)?;
    assert_eq!(transition.start_us, request_start);
    let left = transition.channel(0).ok_or("missing left channel")?;
    assert!(
        left.len() > 2_000,
        "transition chunk too short: {}",
        left.len()
    );
    let leading_peak = left[..480]
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
    assert!(
        leading_peak < 0.05,
        "audio shifted earlier than shared container base: leading peak {leading_peak}"
    );
    let tail_peak = left[left.len() - 720..]
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
    assert!(
        tail_peak > 0.1,
        "audio missing expected tone after relative offset: tail peak {tail_peak}"
    );
    Ok(())
}

#[test]
fn mp4_aac_negative_priming_filters_priming_samples() -> TestResult {
    let dir = TestDir::new("mp4-priming")?;
    let mp4 = dir.join("priming.mp4");
    let encoder = h264_choice()?;
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-ac",
        "2",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(encoder.encoder_args());
    args.extend(strs(&[
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-movflags",
        "+faststart",
        path_str(&mp4)?,
    ]));
    run_ffmpeg(&args)?;

    let output = Command::new(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "packet=pts_time",
            "-of",
            "csv=p=0",
        ])
        .arg(&mp4)
        .output()?;
    assert!(output.status.success());
    let packets = String::from_utf8_lossy(&output.stdout);
    let first_pts_text = packets
        .lines()
        .next()
        .ok_or_else(|| std::io::Error::other("fixture has no audio packets"))?;
    let first_pts: f64 = first_pts_text
        .trim()
        .trim_end_matches(',')
        .parse()
        .map_err(|err| std::io::Error::other(format!("bad packet pts: {err}")))?;
    assert!(
        first_pts < 0.0,
        "fixture AAC priming is not negative: first packet pts={first_pts}"
    );

    let asset = probe_asset(&dir, "priming", &mp4)?;
    let audio_index = asset.metadata.audio_streams[0].stream_index;
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let frame0 = engine.decode_frame_at(&asset, 0)?;
    frame0.validate_layout()?;
    assert_eq!(frame0.meta.pts_us, 0);

    let chunk = decode_audio_chunk(&asset, audio_index, 0, 500_000)?;
    assert_eq!(chunk.start_us, 0);
    assert_eq!(chunk.sample_rate, 48_000);
    assert_eq!(chunk.channels, 2);
    let frames = chunk.channel_stride as i64;
    assert!(
        (frames - 24_000).abs() <= 4,
        "priming samples leaked into chunk: {frames} frames (expected 24000)"
    );
    for channel in 0..2 {
        let plane = chunk
            .channel(channel)
            .ok_or("missing channel after priming")?;
        assert!(plane.iter().take(4_800).any(|sample| sample.abs() > 0.02));
    }

    let reference = run_ffmpeg_stdout(&[
        "-i",
        path_str(&mp4)?,
        "-map",
        "0:a:0",
        "-t",
        "0.5",
        "-f",
        "f32le",
        "-",
    ])?;
    assert!(reference.len() >= 2048 * 2 * 4);
    let mut max_difference = 0.0f32;
    let planes = [
        chunk.channel(0).ok_or("missing left channel")?,
        chunk.channel(1).ok_or("missing right channel")?,
    ];
    for (index, expected_bytes) in reference
        .as_chunks::<4>()
        .0
        .iter()
        .take(2048 * 2)
        .enumerate()
    {
        let expected = f32::from_le_bytes(*expected_bytes);
        let sample = planes[index % 2][index / 2];
        max_difference = max_difference.max((sample - expected).abs());
    }
    assert!(
        max_difference < 0.02,
        "decoded audio is phase-shifted from primed reference: max diff {max_difference}"
    );
    Ok(())
}

#[test]
fn audio_chunk_rejects_midstream_channel_and_rate_change_typed() -> TestResult {
    let dir = TestDir::new("audio-change")?;
    let first = dir.join("first.aac");
    let second = dir.join("second.aac");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-ac",
        "2",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-f",
        "adts",
        path_str(&first)?,
    ])?;
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=44100:duration=1",
        "-ac",
        "1",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-f",
        "adts",
        path_str(&second)?,
    ])?;
    let changing = dir.join("changing.aac");
    let mut bytes = fs::read(&first)?;
    bytes.extend(fs::read(&second)?);
    fs::write(&changing, bytes)?;
    let probe = probe_file(&changing)?;
    assert_eq!(probe.kind, AssetKind::Audio);
    assert_eq!(probe.metadata.audio_streams[0].sample_rate, 48_000);
    assert_eq!(probe.metadata.audio_streams[0].channels, 2);
    let asset = probe_asset(&dir, "changing-aac", &changing)?;

    let initial = decode_audio_chunk(&asset, 0, 0, 200_000)?;
    assert_eq!(initial.start_us, 0);
    assert_eq!(initial.sample_rate, 48_000);
    assert_eq!(initial.channels, 2);
    assert!(!initial.samples.is_empty());

    let result = decode_audio_chunk(&asset, 0, 0, 1_500_000);
    assert!(
        matches!(
            result,
            Err(MediaError::Decode(_))
                | Err(MediaError::InvalidData(_))
                | Err(MediaError::Unsupported(_))
        ),
        "expected typed error for mid-stream channel/rate change, got {result:?}"
    );
    Ok(())
}

fn write_pcm16_wav(
    path: &Path,
    channels: u16,
    sample_rate: u32,
    samples: impl IntoIterator<Item = i16>,
) -> TestResult {
    let pcm: Vec<u8> = samples.into_iter().flat_map(i16::to_le_bytes).collect();
    let data_size = u32::try_from(pcm.len())?;
    let frame_bytes = channels * 2;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36 + data_size).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * u32::from(frame_bytes)).to_le_bytes());
    wav.extend_from_slice(&frame_bytes.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    wav.extend_from_slice(&pcm);
    Ok(fs::write(path, wav)?)
}

#[test]
fn matroska_coarse_pts_do_not_drop_or_insert_pcm_samples() -> TestResult {
    let dir = TestDir::new("audio-matroska-pts")?;
    let wav = dir.join("ramps.wav");
    let mkv = dir.join("ramps.mkv");
    write_pcm16_wav(
        &wav,
        2,
        44_100,
        (0..13_230i16).flat_map(|n| [1_000 + n, -2_000 - n]),
    )?;
    run_ffmpeg(&[
        "-i",
        path_str(&wav)?,
        "-af",
        "asetnsamples=n=1024:p=0",
        "-c:a",
        "pcm_s16le",
        path_str(&mkv)?,
    ])?;
    let json = run_ffprobe_json(&mkv)?;
    assert_eq!(json["streams"][0]["time_base"], "1/1000");
    let asset = probe_asset(&dir, "coarse-pts", &mkv)?;
    let wav_asset = probe_asset(&dir, "reference-wav", &wav)?;
    let chunk = decode_audio_chunk(&asset, 0, 0, 300_000)?;
    let reference = decode_audio_chunk(&wav_asset, 0, 0, 300_000)?;
    assert_eq!(chunk.channel_stride, 13_230);
    for channel in 0..2 {
        let plane = chunk.channel(channel).ok_or("missing output plane")?;
        let expected = reference
            .channel(channel)
            .ok_or("missing reference plane")?;
        assert!(
            plane.iter().eq(expected),
            "PCM differs on channel {channel}"
        );
    }
    Ok(())
}

#[test]
fn mpegts_44khz_pts_rounding_does_not_insert_silence() -> TestResult {
    let dir = TestDir::new("audio-mpegts-pts")?;
    let ts = dir.join("tone.ts");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=0.25|-0.5:s=44100:d=0.5",
        "-c:a",
        "aac",
        "-b:a",
        "160k",
        "-f",
        "mpegts",
        path_str(&ts)?,
    ])?;
    let json = run_ffprobe_json(&ts)?;
    assert_eq!(json["streams"][0]["time_base"], "1/90000");
    let asset = probe_asset(&dir, "ts-44k", &ts)?;
    let stream_index = asset.metadata.audio_streams[0].stream_index;
    let chunk = decode_audio_chunk(&asset, stream_index, 0, 450_000)?;
    assert_eq!(chunk.sample_rate, 44_100);
    assert_eq!(chunk.channel_stride, 19_845);
    for (channel, sign) in [(0, 1.0), (1, -1.0)] {
        let plane = chunk.channel(channel).ok_or("missing output plane")?;
        // Skip AAC priming and let the constant signal expose any inserted zero samples.
        assert!(
            plane[3_000..].iter().all(|&sample| sample * sign > 0.1),
            "discontinuity on channel {channel} despite a constant input"
        );
    }
    Ok(())
}

#[test]
fn planar_pcm_keeps_mono_and_surround_channels_separate() -> TestResult {
    let dir = TestDir::new("audio-planes")?;
    for channels in [1u16, 6, 10] {
        let wav = dir.join(format!("channels-{channels}.wav"));
        let sample = |channel| 1_000 + 500 * channel;
        let values = (0..4_410).flat_map(|_| (0..channels).map(|ch| sample(ch as i16)));
        write_pcm16_wav(&wav, channels, 44_100, values)?;
        let asset = probe_asset(&dir, "distinct-channels", &wav)?;
        let chunk = decode_audio_chunk(&asset, 0, 0, 100_000)?;
        assert_eq!(chunk.channels, channels);
        assert_eq!(chunk.channel_stride, 4_410);
        assert_eq!(chunk.samples.len(), 4_410 * usize::from(channels));
        for ch in 0..channels {
            let plane = chunk.channel(usize::from(ch)).ok_or("missing channel")?;
            let expected = f32::from(sample(ch as i16)) / 32_768.0;
            assert!(plane.iter().all(|&value| value == expected), "channel {ch}");
        }
    }
    Ok(())
}

#[test]
fn adjacent_44khz_pcm_ranges_cover_each_sample_once() -> TestResult {
    let dir = TestDir::new("audio-adjacent-44k")?;
    let wav = dir.join("ramps.wav");
    write_pcm16_wav(
        &wav,
        2,
        44_100,
        (0..8_820i16).flat_map(|n| [1_000 + n, -2_000 - n]),
    )?;

    let asset = probe_asset(&dir, "ramps", &wav)?;
    let whole = decode_audio_chunk(&asset, 0, 0, 50_000)?;
    let first = decode_audio_chunk(&asset, 0, 0, 25_000)?;
    let second = decode_audio_chunk(&asset, 0, 25_000, 25_000)?;
    assert_eq!(whole.sample_rate, 44_100);
    assert_eq!(whole.channels, 2);
    assert_eq!(whole.channel_stride, 2_205);
    assert_eq!(whole.samples.len(), 2_205 * 2);
    assert_eq!(first.channel_stride, 1_102);
    assert_eq!(second.channel_stride, 1_103);
    assert_eq!(second.start_us, 25_000);
    assert!(whole.channel(2).is_none());
    let ramps = [(1_000i16, 1i16), (-2_000, -1)];
    for (channel, (initial, direction)) in ramps.into_iter().enumerate() {
        let plane = whole.channel(channel).ok_or("missing whole channel")?;
        assert_eq!(
            first.channel(channel).ok_or("missing first channel")?,
            &plane[..1_102]
        );
        assert_eq!(
            second.channel(channel).ok_or("missing second channel")?,
            &plane[1_102..]
        );
        for (frame, &sample) in (0..2_205i16).zip(plane) {
            assert_eq!(sample, f32::from(initial + direction * frame) / 32_768.0);
        }
    }

    let engine = MediaEngine::new();
    let tiny = engine.decode_audio_chunk(&asset, 0, 150_000, 1)?;
    assert_eq!(tiny.sample_rate, 44_100);
    assert_eq!(tiny.channels, 2);
    assert_eq!(tiny.channel_stride, 0);
    assert_eq!(tiny.channel(0), Some([].as_slice()));
    assert_eq!(engine.decode_stats().seeks, 0, "empty PCM interval sought");

    let sought = engine.decode_audio_chunk(&asset, 0, 125_000, 25_000)?;
    assert!(
        engine.decode_stats().seeks > 0,
        "did not exercise a real seek"
    );
    let contiguous = decode_audio_chunk(&asset, 0, 0, 200_000)?;
    for channel in 0..2 {
        let plane = contiguous.channel(channel).ok_or("missing full channel")?;
        assert_eq!(sought.channel(channel), Some(&plane[5_512..6_615]));
    }
    let tail = decode_audio_chunk(&asset, 0, 175_000, 50_000)?;
    assert_eq!(tail.channel_stride, 1_102);

    let peaks = compute_peaks(&asset, 0, 25)?;
    assert_eq!(peaks.peaks.len(), 8);
    // .peaks retains its own v1 bin boundaries, including half-up rounding at 25 ms.
    assert_eq!(peaks.peaks[0].min, -3_102.0 / 32_768.0);
    assert_eq!(peaks.peaks[0].max, 2_102.0 / 32_768.0);
    Ok(())
}

#[test]
fn peaks_below_one_sample_per_ms_contain_only_real_extrema() -> TestResult {
    let dir = TestDir::new("peaks-low-rate")?;
    let wav = dir.join("peaks-500hz.wav");
    let frames: [[i16; 2]; 4] = [
        [1_000, -4_000],
        [-1_200, 600],
        [2_000, -3_000],
        [4_500, -5_000],
    ];
    write_pcm16_wav(&wav, 2, 500, frames.into_iter().flatten())?;
    let asset = probe_asset(&dir, "500hz", &wav)?;
    let peaks = compute_peaks(&asset, 0, 1)?;
    assert_eq!(peaks.step_ms, 1);
    assert_eq!(block_samples(500, 1), 1);
    assert_eq!(peaks.duration_us, 8_000);
    assert_eq!(peaks.peaks.len(), frames.len());
    for (peak, [left, right]) in peaks.peaks.iter().zip(frames) {
        assert_eq!(peak.min, f32::from(left.min(right)) / 32_768.0);
        assert_eq!(peak.max, f32::from(left.max(right)) / 32_768.0);
    }
    Ok(())
}

#[test]
fn peaks_44khz_25ms_blocks_match_decoded_pcm_without_drift() -> TestResult {
    let dir = TestDir::new("peaks-44k")?;
    let wav = dir.join("tone44.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=44100:duration=1",
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        path_str(&wav)?,
    ])?;
    let asset = probe_asset(&dir, "tone44", &wav)?;
    let peaks = compute_peaks(&asset, 0, 25)?;
    assert_eq!(peaks.step_ms, 25);
    assert_eq!(block_samples(44_100, 25), 1_103);
    let chunk = decode_audio_chunk(&asset, 0, 0, 1_000_000)?;
    assert_eq!(chunk.start_us, 0);
    assert_eq!(chunk.sample_rate, 44_100);
    assert_eq!(chunk.channels, 2);
    let frames = chunk.channel_stride;
    assert_eq!(frames, 44_100, "44.1k sample count drift");
    let expected_blocks = 40;
    assert_eq!(
        peaks.peaks.len(),
        expected_blocks,
        "unexpected 25ms block count {}",
        peaks.peaks.len()
    );
    assert_eq!(peaks.duration_us, 1_000_000);
    let planes = [
        chunk.channel(0).ok_or("missing left channel")?,
        chunk.channel(1).ok_or("missing right channel")?,
    ];
    let boundary = |index: usize| (index * 44_100 * 25 + 500) / 1_000;
    for (index, peak) in peaks.peaks.iter().enumerate() {
        let start = boundary(index);
        let end = boundary(index + 1).min(frames);
        let mut expected_min = f32::INFINITY;
        let mut expected_max = f32::NEG_INFINITY;
        for plane in planes {
            for &sample in &plane[start..end] {
                expected_min = expected_min.min(sample);
                expected_max = expected_max.max(sample);
            }
        }
        assert!(
            (peak.min - expected_min).abs() <= 1e-6 && (peak.max - expected_max).abs() <= 1e-6,
            "block {index} drift: peak=({},{}) reference=({expected_min},{expected_max})",
            peak.min,
            peak.max
        );
        assert!(
            peak.max > 0.05 && peak.min < -0.05,
            "block {index} amplitude"
        );
    }
    Ok(())
}

#[test]
fn peaks_source_path_handles_extensionless_and_s_dot_stream_names() -> TestResult {
    let dir = TestDir::new("peaks-names")?;
    let noext = dir.join("noext");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        "-f",
        "wav",
        path_str(&noext)?,
    ])?;
    let silence = dir.join("silence.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:cl=stereo",
        "-t",
        "0.5",
        "-c:a",
        "pcm_s16le",
        path_str(&silence)?,
    ])?;
    let silence_bytes = fs::read(&silence)?;

    let asset = probe_asset(&dir, "noext-audio", &noext)?;
    assert_eq!(asset.kind, AssetKind::Audio);
    assert_eq!(asset.relative_path, "noext");
    let path0 = peaks_cache_path_for(&asset, 0)
        .ok_or_else(|| std::io::Error::other("missing noext cache path"))?;
    let path2 = peaks_cache_path_for(&asset, 2)
        .ok_or_else(|| std::io::Error::other("missing noext stream cache path"))?;
    assert!(!path0.starts_with(dir.path()));
    assert!(!path2.starts_with(dir.path()));
    assert_ne!(path0, path2);
    assert!(path0.to_string_lossy().ends_with("-s0.peaks"));
    assert!(path2.to_string_lossy().ends_with("-s2.peaks"));
    let _ = fs::remove_file(&path0);
    let _ = fs::remove_file(&path2);

    let cache_dir = dir.join("cache");
    let peaks0 = load_or_compute_peaks_in_cache_dir(&asset, Some(dir.path()), &cache_dir, 0, 10)?;
    assert!(peaks0.peaks.iter().any(|p| p.max > 0.05));
    assert!(!dir.join("noext.peaks").exists());
    let local_cache0 = peaks_cache_path_in_cache_dir(&cache_dir, &noext, 0);
    assert!(local_cache0.is_file());
    let header0 = kerframe_media::load_peaks_header(&local_cache0)?;
    assert_eq!(header0.path_hash, kerframe_media::peaks_path_hash(&noext));

    // Same cache entry handles overwriting stream cache with corrupt binary header safely.
    fs::write(&local_cache0, b"bad_binary_peaks")?;
    let recomputed0 =
        load_or_compute_peaks_in_cache_dir(&asset, Some(dir.path()), &cache_dir, 0, 10)?;
    assert_eq!(recomputed0.peaks, peaks0.peaks);

    let clip = dir.join("clip.s2");
    fs::copy(&noext, &clip)?;
    let clip_asset = probe_asset(&dir, "clip-s2", &clip)?;
    let clip_cache = peaks_cache_path_for(&clip_asset, 0)
        .ok_or_else(|| std::io::Error::other("missing clip.s2 cache path"))?;
    assert_ne!(clip_cache, path0);
    assert_ne!(
        kerframe_media::peaks_path_hash(&clip),
        kerframe_media::peaks_path_hash(&noext)
    );
    let loaded =
        load_or_compute_peaks_in_cache_dir(&clip_asset, Some(dir.path()), &cache_dir, 0, 10)?;
    assert!(loaded.peaks.iter().any(|p| p.max > 0.05));
    assert!(!dir.join("clip.s2.peaks").exists());

    fs::write(&clip, &silence_bytes)?;
    let clip_file = fs::OpenOptions::new().write(true).open(&clip)?;
    clip_file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))?;
    drop(clip_file);
    let refreshed =
        load_or_compute_peaks_in_cache_dir(&clip_asset, Some(dir.path()), &cache_dir, 0, 10)?;
    assert!(
        refreshed
            .peaks
            .iter()
            .all(|peak| peak.min == 0.0 && peak.max == 0.0),
        "stale clip.s2 cache was not invalidated"
    );
    for entry in fs::read_dir(&cache_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp-"), "leftover peaks temp file: {name}");
    }
    Ok(())
}

#[test]
fn asset_from_probe_uses_forward_slashes_and_absolute_fallback_outside_project() -> TestResult {
    let dir = TestDir::new("asset-paths")?;
    let project = dir.join("project");
    fs::create_dir_all(project.join("media/sub"))?;
    let outside_dir = dir.join("outside");
    fs::create_dir_all(&outside_dir)?;
    let source = dir.join("source.png");
    write_test_png(&source, "red", "16x16")?;

    let nested = project.join("media").join("sub").join("clip.png");
    fs::copy(&source, &nested)?;
    let probe = probe_file(&nested)?;
    let asset = asset_from_probe(AssetId::from("nested"), &nested, &project, &probe);
    assert_eq!(asset.relative_path, "media/sub/clip.png");
    assert!(!asset.relative_path.contains('\\'));
    let abs_nested = std::path::absolute(&nested)?;
    assert_eq!(
        Path::new(&asset.fallback_absolute_path),
        abs_nested.as_path()
    );
    assert_eq!(
        resolve_asset_file_in(&asset, Some(&project)),
        Some(nested.clone())
    );
    assert_eq!(
        kerframe_core::resolve_asset_path(&project, &asset),
        Some(nested)
    );

    let outside = outside_dir.join("clip.png");
    fs::copy(&source, &outside)?;
    let outside_probe = probe_file(&outside)?;
    let outside_asset =
        asset_from_probe(AssetId::from("outside"), &outside, &project, &outside_probe);
    assert!(
        outside_asset.relative_path.is_empty(),
        "outside project path leaked relative_path {:?}",
        outside_asset.relative_path
    );
    assert!(Path::new(&outside_asset.fallback_absolute_path).is_absolute());
    assert_eq!(
        resolve_asset_file_in(&outside_asset, Some(&project)),
        Some(outside.clone())
    );
    assert_eq!(
        kerframe_core::resolve_asset_path(&project, &outside_asset),
        Some(outside)
    );

    let dotted = project.join("..").join("outside").join("clip.png");
    let dotted_probe = probe_file(&dotted)?;
    let dotted_asset = asset_from_probe(AssetId::from("dotted"), &dotted, &project, &dotted_probe);
    assert!(
        dotted_asset.relative_path.is_empty(),
        "dotted outside path leaked relative_path {:?}",
        dotted_asset.relative_path
    );
    assert!(Path::new(&dotted_asset.fallback_absolute_path).is_absolute());
    assert!(resolve_asset_file_in(&dotted_asset, Some(&project)).is_some());
    Ok(())
}
