//! Shared fixtures and assertions for the media/sync audit integration suite.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use kerframe_core::{Asset, AssetId, ColorMatrix, ColorRange, PixelFormat};
use kerframe_media::{asset_from_probe, probe_file};

use crate::common::{TestDir, ffmpeg_command, ffprobe_command, path_str, run_ffmpeg, strs};

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

#[derive(Clone, Copy)]
pub(crate) struct H264Choice {
    pub(crate) id: &'static str,
    pub(crate) base: &'static [&'static str],
}

impl H264Choice {
    pub(crate) fn encoder_args(self) -> Vec<String> {
        strs(self.base)
    }

    pub(crate) fn bframe_args(self, depth: u32) -> Vec<String> {
        if self.id == "libx264" {
            vec!["-bf".to_owned(), format!("{depth}")]
        } else {
            Vec::new()
        }
    }

    pub(crate) fn quality_args(self) -> Vec<String> {
        if self.id == "libx264" {
            strs(&["-qp", "0"])
        } else {
            strs(&["-b:v", "4M"])
        }
    }
}

pub(crate) fn h264_choice() -> Result<H264Choice, Box<dyn Error>> {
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

pub(crate) fn run_ffprobe_json(path: &Path) -> Result<serde_json::Value, Box<dyn Error>> {
    let output = ffprobe_command()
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

pub(crate) fn run_ffmpeg_stdout<S: AsRef<std::ffi::OsStr>>(
    args: &[S],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let output = ffmpeg_command()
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

pub(crate) fn probe_asset(dir: &TestDir, id: &str, path: &Path) -> Result<Asset, Box<dyn Error>> {
    let probe = probe_file(path)?;
    let asset = asset_from_probe(AssetId::from(id), path, dir.path(), &probe);
    asset.validate()?;
    Ok(asset)
}

pub(crate) fn yuv_sample(
    frame: &kerframe_media::VideoFrame,
    plane: usize,
    x: u32,
    y: u32,
) -> Option<u8> {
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

pub(crate) fn rgb_at(
    frame: &kerframe_media::VideoFrame,
    x: u32,
    y: u32,
) -> Option<(f32, f32, f32)> {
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
pub(crate) fn write_sine_wav(path: &Path, frequency: u32, duration: &str) -> TestResult {
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency={frequency}:sample_rate=48000:duration={duration}"),
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        path_str(path)?,
    ])
}

pub(crate) fn write_silence_wav(path: &Path, duration: &str) -> TestResult {
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:cl=stereo",
        "-t",
        duration,
        "-c:a",
        "pcm_s16le",
        path_str(path)?,
    ])
}
pub(crate) struct ColorBarsFixture {
    pub(crate) name: &'static str,
    pub(crate) range: &'static str,
    pub(crate) pix_fmt: &'static str,
    pub(crate) expected_range: ColorRange,
    pub(crate) black_y: u8,
    pub(crate) white_y: u8,
}

pub(crate) fn write_color_bars_rgb(path: &Path) -> TestResult {
    // Color-bar raw RGB fixture: black/white/red/green/blue vertical bars.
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
    Ok(fs::write(path, rgb_bytes)?)
}

pub(crate) fn encode_color_bars_clip(
    dir: &TestDir,
    bars_raw: &Path,
    fixture: &ColorBarsFixture,
) -> Result<PathBuf, Box<dyn Error>> {
    let path = dir.join(fixture.name);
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
        path_str(bars_raw)?,
        "-frames:v",
        "1",
        "-vf",
        "format=yuv420p",
        "-pix_fmt",
        fixture.pix_fmt,
        "-colorspace",
        "bt709",
        "-color_range",
        fixture.range,
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
    ]);
    args.extend(encoder.encoder_args());
    args.extend(encoder.quality_args());
    args.push(path_str(&path)?.to_owned());
    run_ffmpeg(&args)?;
    Ok(path)
}

pub(crate) fn assert_yuv420p_frame_matches_reference(
    frame: &kerframe_media::VideoFrame,
    reference: &[u8],
    name: &str,
) -> TestResult {
    let width = 80usize;
    let height = 16usize;
    let channel_len = width * height;
    let chroma_len = (width / 2) * (height / 2);
    assert_eq!(reference.len(), channel_len + 2 * chroma_len, "{name}");
    let p0 = frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing plane 0"))?;
    let p1 = frame
        .plane(1)
        .ok_or_else(|| std::io::Error::other("missing plane 1"))?;
    let p2 = frame
        .plane(2)
        .ok_or_else(|| std::io::Error::other("missing plane 2"))?;
    let y_packed = crate::common::pack_plane(p0, width, height);
    let u_packed = crate::common::pack_plane(p1, width / 2, height / 2);
    let v_packed = crate::common::pack_plane(p2, width / 2, height / 2);
    assert_eq!(y_packed.len(), channel_len, "{name}");
    assert_eq!(y_packed, &reference[..channel_len], "{name}");
    assert_eq!(
        u_packed,
        &reference[channel_len..channel_len + chroma_len],
        "{name}"
    );
    assert_eq!(v_packed, &reference[channel_len + chroma_len..], "{name}");
    Ok(())
}

pub(crate) fn assert_color_bars_lumas_and_colors(
    frame: &kerframe_media::VideoFrame,
    fixture: &ColorBarsFixture,
) -> TestResult {
    let name = fixture.name;
    let black =
        yuv_sample(frame, 0, 8, 8).ok_or_else(|| std::io::Error::other("missing black luma"))?;
    let white =
        yuv_sample(frame, 0, 24, 8).ok_or_else(|| std::io::Error::other("missing white luma"))?;
    // Lossy H.264 encoders such as OpenH264 can shift extreme luma codes by a few levels
    // while still preserving the limited/full range separation.
    assert!(
        (black as i32 - i32::from(fixture.black_y)).abs() <= 4,
        "{name} black luma {black}"
    );
    assert!(
        (white as i32 - i32::from(fixture.white_y)).abs() <= 4,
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
            rgb_at(frame, x, 8).ok_or_else(|| std::io::Error::other("missing bar pixel"))?;
        let tolerance = 8.0;
        let close = (r - f32::from(expected.0)).abs() <= tolerance
            && (g - f32::from(expected.1)).abs() <= tolerance
            && (b - f32::from(expected.2)).abs() <= tolerance;
        assert!(
            close,
            "{name} bar x={x} got {r},{g},{b} expected {expected:?}"
        );
    }
    Ok(())
}
pub(crate) const ENCODER_IDS: [&str; 24] = [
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

pub(crate) const ENCODER_REASON_PHRASES: [&str; 17] = [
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

pub(crate) fn assert_meaningful_encoder_reason(label: &str, reason: Option<&str>, id: &str) {
    let reason = reason.unwrap_or("");
    assert!(
        !reason.is_empty(),
        "{label} reason should be populated for {id}"
    );
    let meaningful = ENCODER_REASON_PHRASES
        .iter()
        .any(|needle| reason.contains(needle));
    assert!(
        meaningful,
        "unhelpful {label} encoder reason for {id}: {reason}"
    );
}
pub(crate) fn write_test_png(path: &Path, color: &str, size: &str) -> Result<(), Box<dyn Error>> {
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
pub(crate) fn copy_frame(target: &Path, source: &Path) -> TestResult {
    fs::copy(source, target)?;
    Ok(())
}
pub(crate) fn parse_ffprobe_seconds(value: &serde_json::Value) -> Result<f64, Box<dyn Error>> {
    let text = value
        .as_str()
        .ok_or_else(|| std::io::Error::other(format!("missing ffprobe timestamp: {value:?}")))?;
    Ok(text.parse::<f64>()?)
}

pub(crate) fn encode_offset_mpegts(dir: &TestDir) -> Result<PathBuf, Box<dyn Error>> {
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
    Ok(ts)
}

pub(crate) fn offset_mpegts_delay(ts: &Path) -> Result<f64, Box<dyn Error>> {
    let json = run_ffprobe_json(ts)?;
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
    Ok(delay_s)
}
pub(crate) fn encode_priming_mp4(dir: &TestDir) -> Result<PathBuf, Box<dyn Error>> {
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
    Ok(mp4)
}

pub(crate) fn first_audio_packet_pts(path: &Path) -> Result<f64, Box<dyn Error>> {
    let output = ffprobe_command()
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
        .arg(path)
        .output()?;
    assert!(output.status.success());
    let packets = String::from_utf8_lossy(&output.stdout);
    let first_pts_text = packets
        .lines()
        .next()
        .ok_or_else(|| std::io::Error::other("fixture has no audio packets"))?;
    first_pts_text
        .trim()
        .trim_end_matches(',')
        .parse()
        .map_err(|err| std::io::Error::other(format!("bad packet pts: {err}")).into())
}
pub(crate) fn write_pcm16_wav(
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
