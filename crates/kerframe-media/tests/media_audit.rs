//! Adversarial-audit regression tests for `kerframe-media`: P010 MSB-aligned pass-through, MPEG-TS
//! start-time normalization, cache-key semantics, relink/replacement invalidation, VP9/VP8
//! alpha, swscale matrix/range, project-dir path resolution, HW/CPU color metadata, corrupt
//! stream errors, sequence expansion/sorting, `.peaks` fingerprints, reference pixel checks,
//! audio precision and honest encoder autodetect.
mod common;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use common::{TestDir, ffmpeg_bin, first_rgba, path_str, run_ffmpeg, strs};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetStatus, ColorMatrix, ColorMetadata, ColorRange, PixelFormat,
};
use kerframe_media::{
    FrameOffsets, FrameProvider, FramePtsIndex, FrameRequest, MediaEngine, MediaError,
    asset_from_probe, decode_audio_chunk, decode_audio_chunk_in, probe_file, resolve_asset_file,
    resolve_asset_file_in,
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

    fn supports_high444(self) -> bool {
        self.id == "libx264"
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

fn make_color_video(path: &Path, color: &str) -> Result<(), Box<dyn Error>> {
    let encoder = h264_choice()?;
    let filter = format!("color=c={color}:s=160x90:r=30:d=1,format=yuv420p");
    let mut args = strs(&["-f", "lavfi", "-i", filter.as_str(), "-pix_fmt", "yuv420p"]);
    args.extend(encoder.encoder_args());
    args.extend(strs(&[
        "-g",
        "30",
        "-colorspace",
        "bt709",
        "-color_range",
        "tv",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        path_str(path)?,
    ]));
    run_ffmpeg(&args)
}

fn make_hevc_main10(path: &Path) -> Result<bool, Box<dyn Error>> {
    let raw = path.with_extension("yuv");
    let width = 32usize;
    let height = 32usize;
    let mut bytes = Vec::new();
    for _ in 0..width * height {
        bytes.extend_from_slice(&700u16.to_le_bytes());
    }
    for _ in 0..(width / 2) * (height / 2) * 2 {
        bytes.extend_from_slice(&512u16.to_le_bytes());
    }
    fs::write(&raw, &bytes)?;
    const CANDIDATES: &[&[&str]] = &[
        &[
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-x265-params",
            "lossless=1:log-level=error",
        ],
        &[
            "-c:v",
            "hevc_videotoolbox",
            "-b:v",
            "2M",
            "-profile:v",
            "main10",
        ],
        &["-c:v", "hevc_nvenc", "-b:v", "2M", "-profile:v", "main10"],
        &["-c:v", "hevc_qsv", "-b:v", "2M", "-profile:v", "main10"],
        &["-c:v", "hevc_amf", "-b:v", "2M", "-profile:v", "main10"],
    ];
    for encoder_args in CANDIDATES {
        let mut args = strs(&[
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p10le",
            "-s",
            "32x32",
            "-r",
            "30",
            "-i",
            path_str(&raw)?,
            "-frames:v",
            "2",
        ]);
        args.extend(strs(encoder_args));
        args.extend(strs(&[
            "-pix_fmt",
            "yuv420p10le",
            "-color_range",
            "tv",
            path_str(path)?,
        ]));
        if run_ffmpeg(&args).is_ok() {
            let _ = fs::remove_file(&raw);
            return Ok(true);
        }
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_file(&raw);
    Ok(false)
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
fn p010_hevc_main10_words_stay_msb_aligned() -> TestResult {
    let dir = TestDir::new("p010")?;
    let video = dir.join("main10.mp4");
    if !make_hevc_main10(&video)? {
        eprintln!("skipping HEVC Main10 test: no 10-bit HEVC encoder available in active ffmpeg");
        return Ok(());
    }
    let probe = probe_file(&video)?;
    assert_eq!(probe.kind, AssetKind::Video);
    assert_eq!(probe.metadata.color.bit_depth, 10);
    let asset = probe_asset(&dir, "p010", &video)?;

    for allow_hw in [true, false] {
        let mut engine = MediaEngine::new().with_hardware_decode(allow_hw);
        let frame = engine.decode_frame_at(&asset, 0)?;
        assert_eq!(
            frame.meta.format,
            PixelFormat::P010,
            "HEVC Main10 should convert to P010 (hw={allow_hw})"
        );
        frame.validate_layout()?;
        assert_eq!((frame.meta.width, frame.meta.height), (32, 32));
        assert_eq!(frame.meta.color.bit_depth, 10);
        let plane0 = frame
            .plane(0)
            .ok_or_else(|| std::io::Error::other("missing P010 plane 0"))?;
        let plane1 = frame
            .plane(1)
            .ok_or_else(|| std::io::Error::other("missing P010 plane 1"))?;
        let mut luma_sum = 0u64;
        let mut luma_count = 0u64;
        let mut luma_raw_sum = 0u64;
        for pair in plane0.data.as_chunks::<2>().0 {
            let word = u16::from_le_bytes(*pair);
            // P010 low 6 bits are padding/undefined (software decoders zero them, some HW
            // decoders may replicate/garbage); only the MSB-aligned 10-bit sample is defined.
            luma_sum += u64::from(word >> 6);
            luma_raw_sum += u64::from(word);
            luma_count += 1;
        }
        let mut chroma_sum = 0u64;
        let mut chroma_count = 0u64;
        let mut chroma_raw_sum = 0u64;
        for pair in plane1.data.as_chunks::<2>().0 {
            let word = u16::from_le_bytes(*pair);
            // Low 6 padding bits are ignored for the same reason as luma above.
            chroma_sum += u64::from(word >> 6);
            chroma_raw_sum += u64::from(word);
            chroma_count += 1;
        }
        let luma_mean = luma_sum as f64 / luma_count as f64;
        let chroma_mean = chroma_sum as f64 / chroma_count as f64;
        let luma_raw_mean = luma_raw_sum as f64 / luma_count as f64;
        let chroma_raw_mean = chroma_raw_sum as f64 / chroma_count as f64;
        assert!(
            (luma_mean - 700.0).abs() <= 15.0,
            "unexpected P010 luma sample mean {luma_mean} (raw {luma_raw_mean}, hw={allow_hw})"
        );
        assert!(
            (chroma_mean - 512.0).abs() <= 15.0,
            "unexpected P010 chroma sample mean {chroma_mean} (raw {chroma_raw_mean}, hw={allow_hw})"
        );
        // Raw storage must stay MSB-aligned (`sample << 6`), not normalized to 0..=1023.
        assert!(
            (luma_raw_mean - 700.0 * 64.0).abs() <= 15.0 * 64.0,
            "P010 luma words are not MSB-aligned: raw mean {luma_raw_mean} (hw={allow_hw})"
        );
        assert!(
            (chroma_raw_mean - 512.0 * 64.0).abs() <= 15.0 * 64.0,
            "P010 chroma words are not MSB-aligned: raw mean {chroma_raw_mean} (hw={allow_hw})"
        );
    }
    Ok(())
}

#[test]
fn mpegts_nonzero_start_time_normalizes_video_and_audio() -> TestResult {
    let dir = TestDir::new("mpegts")?;
    let ts = dir.join("clip.ts");
    let encoder = h264_choice()?;
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=2",
        "-ac",
        "2",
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
    let video_start = json["streams"]
        .as_array()
        .and_then(|streams| {
            streams.iter().find_map(|stream| {
                (stream["codec_type"].as_str() == Some("video"))
                    .then(|| stream["start_time"].as_str())
                    .flatten()
            })
        })
        .ok_or_else(|| std::io::Error::other("fixture has no video start_time"))?
        .parse::<f64>()?;
    let offset_us = ((video_start - format_start) * 1_000_000.0).round() as i64;
    assert!(
        (0..=40_000).contains(&offset_us),
        "unexpected AAC priming lead: video_start={video_start} format_start={format_start}"
    );

    let asset = probe_asset(&dir, "ts", &ts)?;
    assert_eq!(asset.kind, AssetKind::Video);
    assert!(!asset.metadata.audio_streams.is_empty());
    let audio_index = asset.metadata.audio_streams[0].stream_index;

    let cache_dir = dir.join("pts-cache");
    let index = FramePtsIndex::open(&ts, None, Some(&cache_dir))?;
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(cache_dir);
    let first = index.pts_us()[0];
    assert!(
        first.abs_diff(offset_us) <= 1,
        "header PTS {first}, expected {offset_us}"
    );
    let frame0 = engine.decode_frame_at(&asset, 0)?;
    assert_eq!(
        frame0.meta.pts_us, first,
        "request before first video PTS must hold the first frame"
    );
    let frame_half = engine.decode_frame_at(&asset, 500_000)?;
    let frame_late = engine.decode_frame_at(&asset, 1_500_000)?;
    let expected_frame = |target: i64| -> i64 {
        if target < offset_us {
            offset_us
        } else {
            offset_us + ((target - offset_us) / 33_333) * 33_333
        }
    };
    for (frame, target) in [
        (&frame0, 0i64),
        (&frame_half, 500_000),
        (&frame_late, 1_500_000),
    ] {
        frame.validate_layout()?;
        let expected = expected_frame(target);
        assert!(frame.meta.pts_us <= target.max(first));
        assert!(
            (frame.meta.pts_us - expected).abs() <= 2_000,
            "unexpected normalized pts {} for target {target} (expected {expected})",
            frame.meta.pts_us
        );
    }
    assert_ne!(frame0.meta.pts_us, frame_half.meta.pts_us);
    assert_ne!(frame0.meta.pts_us, frame_late.meta.pts_us);
    assert_ne!(
        frame0.plane(0).map(|p| p.data),
        frame_half.plane(0).map(|p| p.data)
    );
    assert_ne!(
        frame_half.plane(0).map(|p| p.data),
        frame_late.plane(0).map(|p| p.data)
    );
    // Backward seeks must normalize the same way.
    let back = engine.decode_frame_at(&asset, 500_000)?;
    assert_eq!(back.meta.pts_us, frame_half.meta.pts_us);
    assert_eq!(
        back.plane(0).map(|p| p.data),
        frame_half.plane(0).map(|p| p.data)
    );
    let negative = engine.decode_frame_at(&asset, -250_000)?;
    assert_eq!(negative.meta.pts_us, frame0.meta.pts_us);
    let offsets = FrameOffsets::try_new(&[-1, 0, 1])?;
    let held = engine.frames(&FrameRequest::with_offsets(&asset, 0, offsets))?;
    assert_eq!(held.frames[0].meta.pts_us, index.pts_us()[0]);
    assert_eq!(held.frames[1].meta.pts_us, index.pts_us()[0]);
    assert_eq!(held.frames[2].meta.pts_us, index.pts_us()[1]);

    for start_us in [0i64, 500_000, 1_500_000] {
        let chunk = decode_audio_chunk(&asset, audio_index, start_us, 200_000)?;
        assert_eq!(chunk.start_us, start_us);
        assert_eq!(chunk.sample_rate, 48_000);
        assert_eq!(chunk.channels, 2);
        let frames = chunk.channel_stride as i64;
        assert!(
            (frames - 9_600).abs() <= 4,
            "unexpected sample count {frames} at {start_us}us (expected 9600)"
        );
        assert!(
            chunk.samples.iter().any(|sample| sample.abs() > 0.04),
            "empty/silent audio chunk at {start_us}us"
        );
    }
    let negative_audio = decode_audio_chunk(&asset, audio_index, -100_000, 100_000)?;
    assert!(!negative_audio.samples.is_empty());
    Ok(())
}

#[test]
fn cache_key_uses_exact_frame_pts_forward_and_reverse_on_cfr_30fps() -> TestResult {
    let dir = TestDir::new("cache-key")?;
    let video = dir.join("cfr30.mp4");
    let encoder = h264_choice()?;
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=2",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(encoder.encoder_args());
    args.extend(strs(&["-g", "30", path_str(&video)?]));
    run_ffmpeg(&args)?;
    let asset = probe_asset(&dir, "cfr", &video)?;
    let times = [
        0i64, 33_333, 66_667, 100_000, 133_333, 166_667, 200_000, 266_667,
    ];

    let mut forward_engine = MediaEngine::new().with_hardware_decode(false);
    let mut forward_frames = Vec::new();
    for &time_us in &times {
        let frame = forward_engine.decode_frame_at(&asset, time_us)?;
        frame.validate_layout()?;
        assert_eq!(
            frame.meta.pts_us, time_us,
            "request at the actual CFR sample boundary"
        );
        forward_frames.push(frame);
    }
    for left in 0..forward_frames.len() {
        for right in (left + 1)..forward_frames.len() {
            assert_ne!(
                forward_frames[left].meta.pts_us, forward_frames[right].meta.pts_us,
                "distinct requests produced duplicate pts"
            );
            assert_ne!(
                forward_frames[left].plane(0).map(|p| p.data),
                forward_frames[right].plane(0).map(|p| p.data),
                "distinct requests produced duplicate content"
            );
        }
    }
    let stats = forward_engine.cache_stats();
    assert_eq!(stats.hits, 0);
    assert_eq!(stats.misses, times.len() as u64);
    assert_eq!(stats.frames, times.len());

    for &time_us in &times {
        let repeated = forward_engine.decode_frame_at(&asset, time_us)?;
        let index = times
            .iter()
            .position(|candidate| *candidate == time_us)
            .ok_or_else(|| std::io::Error::other("missing time index"))?;
        assert_eq!(repeated, forward_frames[index]);
    }
    let stats_after_hits = forward_engine.cache_stats();
    assert_eq!(stats_after_hits.hits, times.len() as u64);
    assert_eq!(stats_after_hits.misses, times.len() as u64);
    let just_before = forward_engine.decode_frame_at(&asset, 66_666)?;
    assert_eq!(just_before, forward_frames[1]);
    assert_eq!(forward_engine.cache_stats().hits, times.len() as u64 + 1);

    let mut reverse_engine = MediaEngine::new().with_hardware_decode(false);
    for (reverse_index, &time_us) in times.iter().rev().enumerate() {
        let frame = reverse_engine.decode_frame_at(&asset, time_us)?;
        let forward_index = times.len() - 1 - reverse_index;
        assert_eq!(frame.meta.pts_us, forward_frames[forward_index].meta.pts_us);
        assert_eq!(
            frame.plane(0).map(|p| p.data),
            forward_frames[forward_index].plane(0).map(|p| p.data)
        );
    }
    assert_eq!(reverse_engine.cache_stats().hits, 0);
    assert_eq!(reverse_engine.cache_stats().misses, times.len() as u64);

    // Requesting 33333 first must not poison the cache entry for 0.
    let mut alias_engine = MediaEngine::new().with_hardware_decode(false);
    let frame_one = alias_engine.decode_frame_at(&asset, 33_333)?;
    let frame_zero = alias_engine.decode_frame_at(&asset, 0)?;
    assert!((frame_one.meta.pts_us - 33_333).abs() <= 2_000);
    assert_eq!(frame_zero.meta.pts_us, 0);
    assert_ne!(
        frame_one.plane(0).map(|p| p.data),
        frame_zero.plane(0).map(|p| p.data)
    );
    assert_eq!(alias_engine.cache_stats().misses, 2);
    Ok(())
}

#[test]
fn relink_and_atomic_replacement_invalidate_cache_and_sessions() -> TestResult {
    let dir = TestDir::new("relink")?;
    let dir_a = dir.join("dir_a");
    let dir_b = dir.join("dir_b");
    fs::create_dir_all(&dir_a)?;
    fs::create_dir_all(&dir_b)?;
    let clip_a = dir_a.join("clip.mp4");
    let clip_b = dir_b.join("clip.mp4");
    make_color_video(&clip_a, "black")?;
    make_color_video(&clip_b, "red")?;
    let asset_a = probe_asset(&dir, "relink-asset", &clip_a)?;
    let asset_b = probe_asset(&dir, "relink-asset", &clip_b)?;

    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let black = engine.decode_frame_at(&asset_a, 0)?;
    let (r, g, b) =
        rgb_at(&black, 80, 45).ok_or_else(|| std::io::Error::other("missing black pixel"))?;
    assert!(
        r < 30.0 && g < 30.0 && b < 30.0,
        "expected black, got {r},{g},{b}"
    );
    let red = engine.decode_frame_at(&asset_b, 0)?;
    let (r, g, b) =
        rgb_at(&red, 80, 45).ok_or_else(|| std::io::Error::other("missing red pixel"))?;
    assert!(
        r > 200.0 && g < 50.0 && b < 50.0,
        "expected red, got {r},{g},{b}"
    );

    // Same path replaced atomically (rename over the old file).
    let clip_c = dir.join("replace.mp4");
    make_color_video(&clip_c, "black")?;
    let asset_c = probe_asset(&dir, "replace-asset", &clip_c)?;
    let mut replace_engine = MediaEngine::new().with_hardware_decode(false);
    let black = replace_engine.decode_frame_at(&asset_c, 0)?;
    let (r, g, b) =
        rgb_at(&black, 80, 45).ok_or_else(|| std::io::Error::other("missing black pixel"))?;
    assert!(r < 30.0 && g < 30.0 && b < 30.0);

    let temp_red = dir.join("red_tmp.mp4");
    make_color_video(&temp_red, "red")?;
    fs::rename(&temp_red, &clip_c)?;
    let red = replace_engine.decode_frame_at(&asset_c, 0)?;
    let (r, g, b) =
        rgb_at(&red, 80, 45).ok_or_else(|| std::io::Error::other("missing red pixel"))?;
    assert!(
        r > 200.0 && g < 50.0 && b < 50.0,
        "stale frame after rename: {r},{g},{b}"
    );

    let temp_blue = dir.join("blue_tmp.mp4");
    make_color_video(&temp_blue, "blue")?;
    fs::rename(&temp_blue, &clip_c)?;
    replace_engine.clear_cache();
    let blue = replace_engine.decode_frame_at(&asset_c, 0)?;
    let (r, g, b) =
        rgb_at(&blue, 80, 45).ok_or_else(|| std::io::Error::other("missing blue pixel"))?;
    assert!(
        b > 200.0 && r < 50.0 && g < 50.0,
        "stale frame after clear_cache: {r},{g},{b}"
    );

    // Session reuse after replacement must also reopen the new file.
    let temp_green = dir.join("green_tmp.mp4");
    make_color_video(&temp_green, "lime")?;
    fs::rename(&temp_green, &clip_c)?;
    let green = replace_engine.decode_frame_at(&asset_c, 0)?;
    let (r, g, b) =
        rgb_at(&green, 80, 45).ok_or_else(|| std::io::Error::other("missing green pixel"))?;
    assert!(
        g > 180.0 && r < 80.0 && b < 80.0,
        "stale session after rename: {r},{g},{b}"
    );
    Ok(())
}

#[test]
fn vp9_and_vp8_alpha_webm_probe_and_decode_yuva420p() -> TestResult {
    let dir = TestDir::new("alpha-webm")?;
    let mut results = Vec::new();
    for (codec, name) in [("libvpx-vp9", "alpha9.webm"), ("libvpx", "alpha8.webm")] {
        let path = dir.join(name);
        run_ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "color=c=red@0.5:s=32x32:r=30:d=1,format=yuva420p",
            "-c:v",
            codec,
            "-pix_fmt",
            "yuva420p",
            "-auto-alt-ref",
            "0",
            path_str(&path)?,
        ])?;
        let probe = probe_file(&path)?;
        assert_eq!(probe.kind, AssetKind::Video);
        assert!(
            probe.metadata.has_alpha,
            "{codec} alpha probe missed alpha_mode marker: {:?}",
            probe.metadata
        );
        let asset = probe_asset(&dir, &format!("alpha-{codec}"), &path)?;
        let mut engine = MediaEngine::new().with_pts_index_cache_dir(dir.join("pts-cache"));
        let frame = engine.decode_frame_at(&asset, 0)?;
        assert_eq!(
            frame.meta.format,
            PixelFormat::Yuva420p,
            "{codec} decoded as {} instead of Yuva420p",
            frame.meta.format
        );
        frame.validate_layout()?;
        let cpu = frame
            .cpu_planes()
            .ok_or_else(|| std::io::Error::other("missing CPU planes"))?;
        assert_eq!(cpu.len(), 4);
        let w = usize::try_from(frame.meta.width)?;
        let h = usize::try_from(frame.meta.height)?;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let alpha_plane = cpu
            .plane(3)
            .ok_or_else(|| std::io::Error::other("missing alpha plane 3"))?;
        let alpha = common::pack_plane(alpha_plane, w, h);
        assert!(
            alpha.iter().all(|value| (126..=128).contains(value)),
            "{codec} alpha values unexpected: {:?}",
            alpha.iter().min()
        );
        let mean = |plane_idx: usize| -> f64 {
            let (rw, rh) = if matches!(plane_idx, 1 | 2) {
                (cw, ch)
            } else {
                (w, h)
            };
            let data = cpu
                .plane(plane_idx)
                .map(|p| common::pack_plane(p, rw, rh))
                .unwrap_or_default();
            data.iter().map(|value| f64::from(*value)).sum::<f64>() / data.len() as f64
        };
        assert!(
            (mean(0) - 81.0).abs() <= 4.0,
            "{codec} luma mean {}",
            mean(0)
        );
        assert!((mean(1) - 90.0).abs() <= 4.0, "{codec} U mean {}", mean(1));
        assert!((mean(2) - 240.0).abs() <= 4.0, "{codec} V mean {}", mean(2));
        let (r, g, b) = rgb_at(&frame, 16, 16)
            .ok_or_else(|| std::io::Error::other("missing alpha rgb pixel"))?;
        assert!(
            r > 240.0 && g < 20.0 && b < 20.0,
            "{codec} RGB not red: {r},{g},{b}"
        );
        results.push(frame);
    }
    assert_eq!(results.len(), 2);
    Ok(())
}

fn make_yuv444p_ffv1(
    dir: &TestDir,
    name: &str,
    colorspace: &str,
    range: &str,
) -> Result<PathBuf, Box<dyn Error>> {
    let path = dir.join(name);
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x48:rate=30:duration=0.2",
        "-vf",
        "format=yuv444p",
        "-pix_fmt",
        "yuv444p",
        "-colorspace",
        colorspace,
        "-color_range",
        range,
        "-c:v",
        "ffv1",
        "-level",
        "3",
        "-g",
        "1",
        path_str(&path)?,
    ])?;
    Ok(path)
}

fn assert_rgba_matches_ffmpeg_reference(
    frame: &kerframe_media::VideoFrame,
    reference: &[u8],
) -> TestResult {
    assert_eq!(frame.meta.format, PixelFormat::Rgba);
    let width = usize::try_from(frame.meta.width)?;
    let height = usize::try_from(frame.meta.height)?;
    assert_eq!(reference.len(), width * height * 4);
    let plane0 = frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing RGBA plane 0"))?;
    let mut max_difference = 0i32;
    let mut total_difference = 0i64;
    for row in 0..height {
        for column in 0..width {
            let frame_offset = row * plane0.stride + column * 4;
            let reference_offset = (row * width + column) * 4;
            for channel in 0..4 {
                let actual = i32::from(plane0.data[frame_offset + channel]);
                let expected = i32::from(reference[reference_offset + channel]);
                let difference = (actual - expected).abs();
                max_difference = max_difference.max(difference);
                total_difference += i64::from(difference);
            }
        }
    }
    let mean_difference = total_difference as f64 / reference.len() as f64;
    assert!(
        max_difference <= 4 && mean_difference <= 0.75,
        "swscale RGBA mismatch: max={max_difference} mean={mean_difference}"
    );
    Ok(())
}

#[test]
fn swscale_fallback_honors_matrix_and_range_for_yuv444p() -> TestResult {
    let dir = TestDir::new("swscale")?;
    let fixtures = [
        (
            "bt709_limited.mkv",
            "bt709",
            "tv",
            ColorMatrix::Bt709,
            ColorRange::Limited,
        ),
        (
            "bt601_limited.mkv",
            "smpte170m",
            "tv",
            ColorMatrix::Bt601,
            ColorRange::Limited,
        ),
        (
            "bt709_full.mkv",
            "bt709",
            "pc",
            ColorMatrix::Bt709,
            ColorRange::Full,
        ),
    ];
    let mut outputs = Vec::new();
    for (name, colorspace, range, expected_matrix, expected_range) in fixtures {
        let path = make_yuv444p_ffv1(&dir, name, colorspace, range)?;
        let probe = probe_file(&path)?;
        assert_eq!(probe.metadata.color.matrix, expected_matrix, "{name}");
        assert_eq!(probe.metadata.color.range, expected_range, "{name}");
        let reference = run_ffmpeg_stdout(&[
            "-i",
            path_str(&path)?,
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "-",
        ])?;
        let asset = probe_asset(&dir, name, &path)?;
        let mut engine = MediaEngine::new()
            .with_hardware_decode(false)
            .with_pts_index_cache_dir(dir.join("pts-cache"));
        let frame = engine.decode_frame_at(&asset, 0)?;
        assert_eq!(frame.meta.format, PixelFormat::Rgba, "{name}");
        assert_eq!(frame.meta.color.bit_depth, 8, "{name}");
        assert_eq!(frame.meta.color.range, ColorRange::Full, "{name}");
        assert_eq!(frame.meta.color.matrix, ColorMatrix::Unknown, "{name}");
        assert_rgba_matches_ffmpeg_reference(&frame, &reference)?;
        outputs.push(
            frame
                .plane(0)
                .ok_or_else(|| std::io::Error::other("missing plane 0"))?
                .data
                .to_vec(),
        );
    }
    assert_ne!(
        outputs[0], outputs[1],
        "BT.709 and BT.601 converted identically"
    );
    assert_ne!(
        outputs[0], outputs[2],
        "limited and full range converted identically"
    );
    Ok(())
}

#[test]
fn swscale_handles_10_bit_yuv444p_fallback_with_color_metadata() -> TestResult {
    let dir = TestDir::new("swscale-10bit")?;
    let path = dir.join("yuv444p10.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x48:rate=30:duration=0.2",
        "-vf",
        "format=yuv444p10le",
        "-pix_fmt",
        "yuv444p10le",
        "-colorspace",
        "bt709",
        "-color_range",
        "tv",
        "-c:v",
        "ffv1",
        "-level",
        "3",
        "-g",
        "1",
        path_str(&path)?,
    ])?;
    let probe = probe_file(&path)?;
    assert_eq!(probe.metadata.color.bit_depth, 10);
    assert_eq!(probe.metadata.color.matrix, ColorMatrix::Bt709);
    assert_eq!(probe.metadata.color.range, ColorRange::Limited);
    let reference = run_ffmpeg_stdout(&[
        "-i",
        path_str(&path)?,
        "-frames:v",
        "1",
        "-pix_fmt",
        "rgba",
        "-f",
        "rawvideo",
        "-",
    ])?;
    let asset = probe_asset(&dir, "yuv444p10", &path)?;
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    let frame = engine.decode_frame_at(&asset, 0)?;
    assert_eq!(frame.meta.format, PixelFormat::Rgba);
    assert_eq!(frame.meta.color.bit_depth, 8);
    assert_eq!(frame.meta.color.range, ColorRange::Full);
    assert_eq!(frame.meta.color.matrix, ColorMatrix::Unknown);
    assert_rgba_matches_ffmpeg_reference(&frame, &reference)?;
    Ok(())
}

#[test]
fn swscale_ya8_png_preserves_gray_values_and_alpha() -> TestResult {
    let dir = TestDir::new("swscale-ya8")?;
    let raw = dir.join("gray_alpha.ya8");
    let mut bytes = Vec::with_capacity(16 * 16 * 2);
    for _row in 0..16 {
        for column in 0..16 {
            if column < 8 {
                bytes.extend_from_slice(&[0u8, 128]);
            } else {
                bytes.extend_from_slice(&[255u8, 64]);
            }
        }
    }
    fs::write(&raw, bytes)?;
    let png = dir.join("gray_alpha.png");
    run_ffmpeg(&[
        "-f",
        "rawvideo",
        "-pix_fmt",
        "ya8",
        "-s",
        "16x16",
        "-i",
        path_str(&raw)?,
        "-frames:v",
        "1",
        path_str(&png)?,
    ])?;
    let probe = probe_file(&png)?;
    assert_eq!(probe.kind, AssetKind::Image);
    assert!(probe.metadata.has_alpha);
    assert_eq!((probe.metadata.width, probe.metadata.height), (16, 16));
    let reference = run_ffmpeg_stdout(&[
        "-i",
        path_str(&png)?,
        "-frames:v",
        "1",
        "-pix_fmt",
        "rgba",
        "-f",
        "rawvideo",
        "-",
    ])?;
    let asset = probe_asset(&dir, "ya8-png", &png)?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let frame = engine.decode_frame_at(&asset, 0)?;
    assert_eq!(frame.meta.format, PixelFormat::Rgba);
    assert_eq!(frame.meta.color.bit_depth, 8);
    assert_eq!(frame.meta.color.range, ColorRange::Full);
    assert_eq!(frame.meta.color.matrix, ColorMatrix::Unknown);
    assert_rgba_matches_ffmpeg_reference(&frame, &reference)?;
    let plane0 = frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing plane 0"))?;
    let stride = plane0.stride;
    let pixel = |x: usize, y: usize| -> [u8; 4] {
        let offset = y * stride + x * 4;
        [
            plane0.data[offset],
            plane0.data[offset + 1],
            plane0.data[offset + 2],
            plane0.data[offset + 3],
        ]
    };
    let black = pixel(2, 2);
    assert_eq!(&black[..3], &[0, 0, 0], "black was stretched: {black:?}");
    assert_eq!(black[3], 128);
    let white = pixel(12, 2);
    assert_eq!(
        &white[..3],
        &[255, 255, 255],
        "white was stretched: {white:?}"
    );
    assert_eq!(white[3], 64);
    Ok(())
}

#[test]
fn swscale_16_bit_rgb_png_normalizes_to_rgba8_full_metadata() -> TestResult {
    let dir = TestDir::new("swscale-16bit-rgb")?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    for (pix_fmt, channels, name) in [
        ("rgb48be", 3usize, "rgb48.png"),
        ("rgba64be", 4usize, "rgba64.png"),
    ] {
        let raw = dir.join(format!("{name}.raw"));
        let mut bytes = Vec::new();
        let colors: &[[u16; 4]] = if channels == 3 {
            &[
                [0, 0, 0, 65535],
                [65535, 65535, 65535, 65535],
                [65535, 0, 0, 65535],
                [0, 32768, 65535, 65535],
            ]
        } else {
            &[
                [0, 0, 0, 0],
                [65535, 65535, 65535, 65535],
                [65535, 0, 0, 32768],
                [0, 65535, 0, 16384],
            ]
        };
        for _row in 0..16 {
            for column in 0..16 {
                let color = colors[column / 4];
                for value in color.iter().take(channels) {
                    bytes.extend_from_slice(&value.to_be_bytes());
                }
            }
        }
        fs::write(&raw, bytes)?;
        let png = dir.join(name);
        run_ffmpeg(&[
            "-f",
            "rawvideo",
            "-pix_fmt",
            pix_fmt,
            "-s",
            "16x16",
            "-i",
            path_str(&raw)?,
            "-frames:v",
            "1",
            path_str(&png)?,
        ])?;
        let probe = probe_file(&png)?;
        assert_eq!(probe.kind, AssetKind::Image);
        assert_eq!(
            probe.metadata.has_alpha,
            channels == 4,
            "alpha flag for {pix_fmt}"
        );
        let reference = run_ffmpeg_stdout(&[
            "-i",
            path_str(&png)?,
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "-",
        ])?;
        let asset = probe_asset(&dir, pix_fmt, &png)?;
        let frame = engine.decode_frame_at(&asset, 0)?;
        assert_eq!(frame.meta.format, PixelFormat::Rgba, "{pix_fmt}");
        assert_eq!(frame.meta.color.bit_depth, 8, "{pix_fmt}");
        assert_eq!(frame.meta.color.range, ColorRange::Full, "{pix_fmt}");
        assert_eq!(frame.meta.color.matrix, ColorMatrix::Unknown, "{pix_fmt}");
        assert_rgba_matches_ffmpeg_reference(&frame, &reference)?;
        let [r, g, b, a] = first_rgba(&frame)?;
        assert_eq!((r, g, b), (0, 0, 0));
        if channels == 3 {
            assert_eq!(a, 255);
        } else {
            assert_eq!(a, 0);
            let plane0 = frame
                .plane(0)
                .ok_or_else(|| std::io::Error::other("missing plane 0"))?;
            let pixel_offset = 10 * plane0.stride + 10 * 4;
            let alpha = plane0.data[pixel_offset + 3];
            assert!((alpha as i32 - 128).abs() <= 2, "16-bit alpha {alpha}");
        }
    }
    Ok(())
}

fn make_yuv444p_unknown_fixture(
    dir: &TestDir,
    name: &str,
    width: u32,
    height: u32,
) -> Result<PathBuf, Box<dyn Error>> {
    let path = dir.join(name);
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=size={width}x{height}:rate=1:duration=0.1"),
        "-frames:v",
        "1",
        "-vf",
        "format=yuv444p",
        "-pix_fmt",
        "yuv444p",
        "-c:v",
        "ffv1",
        "-level",
        "3",
        "-g",
        "1",
        path_str(&path)?,
    ])?;
    Ok(path)
}

#[test]
fn swscale_unknown_matrix_falls_back_bt709_for_hd_and_bt601_for_sd() -> TestResult {
    let dir = TestDir::new("swscale-fallback-matrix")?;
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    for (name, width, height, fallback_matrix) in [
        ("hd444.mkv", 1280u32, 720u32, ColorMatrix::Bt709),
        ("sd444.mkv", 640u32, 480u32, ColorMatrix::Bt601),
    ] {
        let path = make_yuv444p_unknown_fixture(&dir, name, width, height)?;
        let probe = probe_file(&path)?;
        let mut default_asset = asset_from_probe(
            AssetId::from(format!("{name}-default")),
            &path,
            dir.path(),
            &probe,
        );
        default_asset.metadata.color = ColorMetadata::default();
        let fallback_frame = engine.decode_frame_at(&default_asset, 0)?;
        assert_eq!(fallback_frame.meta.format, PixelFormat::Rgba);

        let mut explicit_reference = default_asset.clone();
        explicit_reference.id = AssetId::from(format!("{name}-reference"));
        explicit_reference.metadata.color = ColorMetadata {
            matrix: fallback_matrix,
            range: ColorRange::Limited,
            bit_depth: 8,
            ..ColorMetadata::default()
        };
        let reference_frame = engine.decode_frame_at(&explicit_reference, 0)?;
        assert_eq!(
            fallback_frame.plane(0).map(|p| p.data),
            reference_frame.plane(0).map(|p| p.data),
            "{name}: unknown matrix did not use {fallback_matrix:?}"
        );

        if fallback_matrix == ColorMatrix::Bt709 {
            let mut wrong = default_asset.clone();
            wrong.id = AssetId::from("hd444-wrong");
            wrong.metadata.color = ColorMetadata {
                matrix: ColorMatrix::Bt601,
                range: ColorRange::Limited,
                bit_depth: 8,
                ..ColorMetadata::default()
            };
            let wrong_frame = engine.decode_frame_at(&wrong, 0)?;
            assert_ne!(
                fallback_frame.plane(0).map(|p| p.data),
                wrong_frame.plane(0).map(|p| p.data),
                "HD fallback must differ from BT.601"
            );
        }
    }
    Ok(())
}

#[test]
fn mp4_nonzero_start_time_normalizes_and_seeks_backward() -> TestResult {
    let dir = TestDir::new("mp4-offset")?;
    let video = dir.join("offset.mp4");
    let encoder = h264_choice()?;
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=1.5",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(encoder.encoder_args());
    args.extend(encoder.bframe_args(2));
    args.extend(strs(&[
        "-g",
        "15",
        "-output_ts_offset",
        "1.5",
        path_str(&video)?,
    ]));
    run_ffmpeg(&args)?;
    let asset = probe_asset(&dir, "mp4-offset", &video)?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let late = engine.decode_frame_at(&asset, 1_000_000)?;
    let early = engine.decode_frame_at(&asset, 200_000)?;
    let zero = engine.decode_frame_at(&asset, 0)?;
    assert!(
        (late.meta.pts_us - 1_000_000).abs() <= 2_000,
        "late pts {}",
        late.meta.pts_us
    );
    assert!(
        (early.meta.pts_us - 200_000).abs() <= 2_000,
        "early pts {}",
        early.meta.pts_us
    );
    assert_eq!(zero.meta.pts_us, 0);
    assert_ne!(
        late.plane(0).map(|p| p.data),
        early.plane(0).map(|p| p.data)
    );
    assert_ne!(
        early.plane(0).map(|p| p.data),
        zero.plane(0).map(|p| p.data)
    );
    Ok(())
}

#[test]
fn project_dir_resolution_prefers_relative_then_fallback_everywhere() -> TestResult {
    let dir = TestDir::new("project-dir")?;
    let project_a = dir.join("project_a");
    let project_b = dir.join("project_b");
    let project_c = dir.join("project_c");
    fs::create_dir_all(project_a.join("media"))?;
    fs::create_dir_all(project_b.join("media"))?;
    fs::create_dir_all(project_c.join("media"))?;
    let clip_a = project_a.join("media").join("clip.mp4");
    let clip_b = project_b.join("media").join("clip.mp4");
    let clip_c = project_c.join("media").join("clip.mp4");
    make_color_video(&clip_a, "black")?;
    make_color_video(&clip_b, "red")?;
    make_color_video(&clip_c, "blue")?;

    let probe_a = probe_file(&clip_a)?;
    let mut asset = asset_from_probe(AssetId::from("project-clip"), &clip_a, &project_a, &probe_a);
    assert_eq!(asset.relative_path, "media/clip.mp4");
    asset.fallback_absolute_path = clip_a.to_string_lossy().into_owned();

    // Relative path wins over the fallback even when both exist.
    assert_eq!(
        resolve_asset_file_in(&asset, Some(&project_b)),
        Some(clip_b)
    );
    assert_eq!(
        resolve_asset_file_in(&asset, Some(&project_c)),
        Some(clip_c)
    );
    assert_eq!(
        resolve_asset_file_in(&asset, Some(&project_a)),
        Some(clip_a.clone())
    );
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_project_dir(&project_b);
    assert_eq!(engine.project_dir(), Some(project_b.as_path()));
    let frame = engine.decode_frame_at(&asset, 0)?;
    let (r, g, b) =
        rgb_at(&frame, 80, 45).ok_or_else(|| std::io::Error::other("missing project pixel"))?;
    assert!(
        r > 200.0 && g < 50.0 && b < 50.0,
        "project B should be red: {r},{g},{b}"
    );

    engine.set_project_dir(Some(project_c.clone()));
    assert_eq!(engine.project_dir(), Some(project_c.as_path()));
    let frame = engine.decode_frame_at(&asset, 0)?;
    let (r, g, b) =
        rgb_at(&frame, 80, 45).ok_or_else(|| std::io::Error::other("missing moved pixel"))?;
    assert!(
        b > 200.0 && r < 50.0 && g < 50.0,
        "moved project should be blue: {r},{g},{b}"
    );

    // Relative-only asset (fallback missing) works only with configured project dir.
    let mut relative_only = asset.clone();
    relative_only.fallback_absolute_path = dir.join("missing.mp4").to_string_lossy().into_owned();
    let mut no_project_engine = MediaEngine::new().with_hardware_decode(false);
    assert!(matches!(
        no_project_engine.decode_frame_at(&relative_only, 0),
        Err(MediaError::AssetOffline(_))
    ));
    let mut project_engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_project_dir(&project_a);
    let decoded = project_engine.decode_frame_at(&relative_only, 0)?;
    decoded.validate_layout()?;

    // Missing relative resolves through the fallback.
    let mut fallback_asset = asset.clone();
    fallback_asset.relative_path = "moved/clip.mp4".to_owned();
    assert_eq!(
        resolve_asset_file_in(&fallback_asset, Some(&project_b)),
        Some(clip_a.clone())
    );
    assert_eq!(resolve_asset_file(&fallback_asset), Some(clip_a));

    // Audio and peaks also honor the project directory.
    let tone = project_a.join("tone.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=0.5",
        "-c:a",
        "pcm_s16le",
        path_str(&tone)?,
    ])?;
    let tone_probe = probe_file(&tone)?;
    let mut tone_asset = asset_from_probe(
        AssetId::from("project-tone"),
        &tone,
        &project_a,
        &tone_probe,
    );
    tone_asset.fallback_absolute_path = dir.join("gone.wav").to_string_lossy().into_owned();
    assert_eq!(tone_asset.relative_path, "tone.wav");
    let audio_engine = MediaEngine::new()
        .with_project_dir(&project_a)
        .with_peaks_cache_dir(dir.join("peaks-cache"));
    let chunk = decode_audio_chunk_in(&tone_asset, audio_engine.project_dir(), 0, 0, 50_000)?;
    assert_eq!(chunk.start_us, 0);
    assert!(!chunk.samples.is_empty());
    let peaks = audio_engine.load_or_compute_peaks(&tone_asset, 0, 10)?;
    assert!(!peaks.peaks.is_empty());
    let peaks_again = audio_engine.load_or_compute_peaks(&tone_asset, 0, 10)?;
    assert_eq!(peaks, peaks_again);
    Ok(())
}

#[test]
fn hardware_and_cpu_decode_agree_on_color_metadata_with_cleared_fallback() -> TestResult {
    let dir = TestDir::new("hw-color")?;
    let video = dir.join("video.mp4");
    make_color_video(&video, "red")?;
    let mut asset = probe_asset(&dir, "hw-color", &video)?;
    asset.metadata.color = ColorMetadata::default();

    let mut hw_engine = MediaEngine::new().with_hardware_decode(true);
    let hw_frame = hw_engine.decode_frame_at(&asset, 100_000)?;
    let mut cpu_engine = MediaEngine::new().with_hardware_decode(false);
    let cpu_frame = cpu_engine.decode_frame_at(&asset, 100_000)?;
    hw_frame.validate_layout()?;
    cpu_frame.validate_layout()?;
    assert_eq!(hw_frame.meta.color, cpu_frame.meta.color);
    assert_eq!(hw_frame.meta.color.matrix, ColorMatrix::Bt709);
    assert_eq!(hw_frame.meta.color.range, ColorRange::Limited);
    assert_eq!(hw_frame.meta.color.bit_depth, 8);
    assert_eq!(
        (hw_frame.meta.width, hw_frame.meta.height),
        (cpu_frame.meta.width, cpu_frame.meta.height)
    );
    assert!(matches!(
        hw_frame.meta.format,
        PixelFormat::Nv12 | PixelFormat::Yuv420p
    ));
    assert!(matches!(
        cpu_frame.meta.format,
        PixelFormat::Nv12 | PixelFormat::Yuv420p
    ));
    Ok(())
}

#[test]
fn h264_yuv444p_decodes_with_hardware_decode_enabled() -> TestResult {
    let dir = TestDir::new("h264-444")?;
    let video = dir.join("h444.mp4");
    let encoder = h264_choice()?;
    if !encoder.supports_high444() {
        eprintln!(
            "skipping H.264 yuv444p test: active encoder {} does not support High 4:4:4",
            encoder.id
        );
        return Ok(());
    }
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x48:rate=30:duration=0.5",
        "-pix_fmt",
        "yuv444p",
    ]);
    args.extend(encoder.encoder_args());
    args.extend(strs(&["-profile:v", "high444", path_str(&video)?]));
    run_ffmpeg(&args)?;
    let asset = probe_asset(&dir, "h444", &video)?;
    let mut engine = MediaEngine::new().with_hardware_decode(true);
    let frame = engine.decode_frame_at(&asset, 0)?;
    frame.validate_layout()?;
    assert_eq!(frame.meta.format, PixelFormat::Rgba);
    Ok(())
}

#[test]
fn truncated_and_corrupt_streams_error_instead_of_returning_stale_frames() -> TestResult {
    let dir = TestDir::new("corrupt")?;
    let full = dir.join("full_bf.mp4");
    let encoder = h264_choice()?;
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=2",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(encoder.encoder_args());
    args.extend(encoder.bframe_args(2));
    args.extend(strs(&[
        "-g",
        "30",
        "-movflags",
        "+faststart",
        path_str(&full)?,
    ]));
    run_ffmpeg(&args)?;
    let probe = probe_file(&full)?;
    let full_asset = probe_asset(&dir, "bf-full", &full)?;

    // Backward seek with B-frames returns the correct frame both ways.
    let mut bf_engine = MediaEngine::new().with_hardware_decode(false);
    let late = bf_engine.decode_frame_at(&full_asset, 1_500_000)?;
    let early = bf_engine.decode_frame_at(&full_asset, 200_000)?;
    assert!(
        (late.meta.pts_us - 1_500_000).abs() <= 2_000,
        "late pts {}",
        late.meta.pts_us
    );
    assert!(
        (early.meta.pts_us - 200_000).abs() <= 2_000,
        "early pts {}",
        early.meta.pts_us
    );
    assert_ne!(
        late.plane(0).map(|p| p.data),
        early.plane(0).map(|p| p.data)
    );
    let late_again = bf_engine.decode_frame_at(&full_asset, 1_500_000)?;
    assert_eq!(late, late_again);

    let bytes = fs::read(&full)?;
    let truncated = dir.join("truncated.mp4");
    let cut = bytes.len() * 55 / 100;
    fs::write(&truncated, &bytes[..cut])?;
    let mut truncated_asset =
        asset_from_probe(AssetId::from("truncated"), &truncated, dir.path(), &probe);
    truncated_asset.status = AssetStatus::Online;
    let truncated_probe = probe_file(&truncated)?;
    assert!(truncated_probe.metadata.width > 0);
    assert!(truncated_probe.metadata.height > 0);
    assert!(truncated_probe.metadata.duration_us > 0);
    for allow_hw in [true, false] {
        let mut engine = MediaEngine::new().with_hardware_decode(allow_hw);
        let result = engine.decode_frame_at(&truncated_asset, 1_800_000);
        match result {
            Err(MediaError::Decode(_)) => {}
            Ok(frame) => {
                assert!(
                    (frame.meta.pts_us - 1_800_000).abs() <= 100_000,
                    "stale frame {} from truncated stream",
                    frame.meta.pts_us
                );
            }
            Err(other) => {
                return Err(format!("unexpected error from truncated stream: {other}").into());
            }
        }
    }

    let corrupt = dir.join("corrupt_mid.mp4");
    let mut corrupt_bytes = bytes;
    let start = corrupt_bytes.len() * 55 / 100;
    let end = (start + 4096).min(corrupt_bytes.len());
    for byte in &mut corrupt_bytes[start..end] {
        *byte ^= 0xff;
    }
    fs::write(&corrupt, &corrupt_bytes)?;
    let mut corrupt_asset =
        asset_from_probe(AssetId::from("corrupt"), &corrupt, dir.path(), &probe);
    corrupt_asset.status = AssetStatus::Online;
    for allow_hw in [true, false] {
        let mut engine = MediaEngine::new().with_hardware_decode(allow_hw);
        let result = engine.decode_frame_at(&corrupt_asset, 1_700_000);
        match result {
            Err(MediaError::Decode(_)) => {}
            Ok(frame) => {
                assert!(
                    (frame.meta.pts_us - 1_700_000).abs() <= 100_000,
                    "stale frame {} from corrupt stream",
                    frame.meta.pts_us
                );
            }
            Err(other) => {
                return Err(format!("unexpected error from corrupt stream: {other}").into());
            }
        }
    }
    Ok(())
}

fn parse_ffprobe_seconds(value: &serde_json::Value) -> Result<f64, Box<dyn Error>> {
    let text = value
        .as_str()
        .ok_or_else(|| std::io::Error::other(format!("missing ffprobe timestamp: {value:?}")))?;
    Ok(text.parse::<f64>()?)
}
