//! Container-level timing goldens. FFprobe is an independent test oracle,
//! never a runtime dependency of the media crate.

#[expect(dead_code, reason = "only container fixture helpers are needed here")]
mod common;

use std::fs::OpenOptions;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use common::{TestDir, ffmpeg_bin, path_str, run_ffmpeg, strs};
use kerframe_core::{AssetId, TimeUs, TrackId, seconds_to_us};
use kerframe_media::{
    FrameOffsets, FrameProvider, FramePtsIndex, FrameRequest, MediaEngine, PtsIndexSource,
    asset_from_probe, decode_audio_chunk, probe_file,
};
use serde::Deserialize;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn ffprobe_bin() -> std::path::PathBuf {
    if let Some(configured) = std::env::var_os("KERFRAME_FFPROBE") {
        let path = std::path::PathBuf::from(configured);
        if path.is_file() {
            return path;
        }
    }
    let name = format!("ffprobe{}", std::env::consts::EXE_SUFFIX);
    if let Some(parent) = ffmpeg_bin().parent() {
        let sibling = parent.join(&name);
        if sibling.is_file() {
            return sibling;
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path_var) {
            let candidate = directory.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    let pinned = std::path::PathBuf::from(format!(
        "/opt/homebrew/opt/ffmpeg@8/bin/ffprobe{}",
        std::env::consts::EXE_SUFFIX
    ));
    if pinned.is_file() {
        pinned
    } else {
        std::path::PathBuf::from(name)
    }
}

#[derive(Deserialize)]
struct ProbeFrames {
    frames: Vec<ProbeFrame>,
}

#[derive(Deserialize)]
struct ProbeFrame {
    best_effort_timestamp_time: String,
    key_frame: u8,
}

fn encoder_args() -> TestResult<Vec<String>> {
    static CACHE: OnceLock<Result<&'static str, String>> = OnceLock::new();
    let chosen = CACHE.get_or_init(|| {
        for candidate in ["libx264", "mpeg4"] {
            let mut args = strs(&[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=30:duration=0.2",
                "-c:v",
                candidate,
            ]);
            if candidate == "libx264" {
                args.extend(strs(&["-preset", "ultrafast"]));
            }
            args.extend(strs(&["-bf", "2", "-g", "12", "-f", "null", "-"]));
            if run_ffmpeg(&args).is_ok() {
                return Ok(candidate);
            }
        }
        Err("no libx264 or mpeg4 encoder in the active ffmpeg".to_owned())
    });
    let id = chosen
        .as_ref()
        .copied()
        .map_err(|error| std::io::Error::other(error.clone()))?;
    let mut args = strs(&["-c:v", id]);
    if id == "libx264" {
        args.extend(strs(&["-preset", "ultrafast"]));
    }
    args.extend(strs(&["-bf", "2"]));
    Ok(args)
}

fn oracle(path: &Path) -> TestResult<(Vec<TimeUs>, Vec<usize>)> {
    let output = Command::new(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_frames",
            "-show_entries",
            "frame=best_effort_timestamp_time,key_frame",
            "-of",
            "json",
        ])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "ffprobe oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let decoded: ProbeFrames = serde_json::from_slice(&output.stdout)?;
    let mut times = Vec::new();
    let mut keys = Vec::new();
    for frame in decoded.frames {
        if frame.key_frame != 0 {
            keys.push(times.len());
        }
        times.push(
            seconds_to_us(frame.best_effort_timestamp_time.parse()?).ok_or("invalid oracle PTS")?,
        );
    }
    Ok((times, keys))
}

fn ffprobe_start_us(path: &Path) -> TestResult<TimeUs> {
    let output = Command::new(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=start_time",
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "ffprobe format start query failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let text = String::from_utf8(output.stdout)?;
    let value: f64 = text.trim().parse()?;
    Ok((value * 1_000_000.0).round() as TimeUs)
}

fn short_mp4(path: &Path) -> TestResult {
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=128x72:rate=30:duration=2",
        "-vf",
        r"select=not(eq(mod(n\,4)\,1))",
        "-fps_mode",
        "vfr",
    ]);
    args.extend(encoder_args()?);
    args.extend(strs(&[
        "-threads",
        "1",
        "-g",
        "12",
        "-video_track_timescale",
        "90000",
    ]));
    args.extend([
        "-movflags".to_owned(),
        "+faststart".to_owned(),
        path_str(path)?.to_owned(),
    ]);
    run_ffmpeg(&args)
}

fn make_cfr(path: &Path, rate: &str, timescale: &str) -> TestResult {
    let input = format!("testsrc2=size=128x72:rate={rate}:duration=2");
    let mut args = strs(&["-f", "lavfi", "-i", &input, "-threads", "1"]);
    args.extend(encoder_args()?);
    args.extend(strs(&["-g", "30", "-video_track_timescale", timescale]));
    args.extend([
        "-movflags".to_owned(),
        "+faststart".to_owned(),
        path_str(path)?.to_owned(),
    ]);
    run_ffmpeg(&args)
}

#[test]
fn mp4_tables_match_every_display_pts_and_keyframe_then_resolve_frame_offsets() -> TestResult {
    let dir = TestDir::new("mp4-vfr-pts")?;
    let path = dir.join("vfr.mp4");
    short_mp4(&path)?;
    let (reference, keys) = oracle(&path)?;
    let began = std::time::Instant::now();
    let index =
        FramePtsIndex::from_mp4_track(&path, 1, 0)?.ok_or("expected direct MP4 sample tables")?;
    eprintln!(
        "direct moov index: {} frames in {:?}",
        index.pts_us().len(),
        began.elapsed()
    );
    assert_eq!(index.source(), PtsIndexSource::Mp4SampleTables);
    assert_eq!(index.pts_us(), reference);
    assert_eq!(index.keyframe_indices(), keys);
    assert!(index.is_vfr());
    let probe = probe_file(&path)?;
    assert!(probe.metadata.is_vfr);
    let asset = asset_from_probe(AssetId::from("vfr"), &path, dir.path(), &probe);
    let mut media = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    let lane_a = TrackId::from("a");
    let lane_b = TrackId::from("b");
    let offsets = FrameOffsets::try_new(&[-1, 0, 1])?;
    for (sample, lane) in [
        (9, &lane_a),
        (29, &lane_b),
        (14, &lane_a),
        (10, &lane_b),
        (22, &lane_a),
    ] {
        let time = (reference[sample] + reference[sample + 1]) / 2;
        let set = media.frames(&FrameRequest::with_offsets(&asset, time, offsets).in_lane(lane))?;
        let actual: Vec<_> = set.frames.iter().map(|frame| frame.meta.pts_us).collect();
        assert_eq!(
            actual,
            reference[sample - 1..=sample + 1],
            "sample {sample}"
        );
    }
    Ok(())
}

#[test]
fn cfr_quantized_timebases_are_not_vfr() -> TestResult {
    let dir = TestDir::new("cfr-timebases")?;
    for (name, rate, timescale) in [
        ("ntsc24.mp4", "24000/1001", "90000"),
        ("ntsc60.mp4", "60000/1001", "90000"),
        ("ms30.mp4", "30", "1000"),
    ] {
        let path = dir.join(name);
        make_cfr(&path, rate, timescale)?;
        let index = FramePtsIndex::open(&path, Some(0), None)?;
        assert_eq!(index.source(), PtsIndexSource::Mp4SampleTables);
        assert!(!index.is_vfr(), "{name} misclassified as VFR by index");
        let probe = probe_file(&path)?;
        assert!(
            !probe.metadata.is_vfr,
            "{name} misclassified as VFR by probe"
        );
    }
    Ok(())
}

#[test]
fn matroska_and_fragmented_mp4_index_fallback_cache_tracks_fingerprint() -> TestResult {
    let dir = TestDir::new("packet-pts-index")?;
    let input = dir.join("plain.mp4");
    short_mp4(&input)?;
    for (name, flags) in [
        ("sample.mkv", None),
        ("frag_empty.mp4", Some("+frag_keyframe+empty_moov")),
        ("frag_hybrid.mp4", Some("+frag_keyframe")),
    ] {
        let path = dir.join(name);
        let mut args = strs(&["-i", path_str(&input)?, "-map", "0:v:0", "-c", "copy"]);
        if let Some(flags) = flags {
            args.extend(["-movflags".to_owned(), flags.to_owned()]);
        }
        args.push(path_str(&path)?.to_owned());
        run_ffmpeg(&args)?;
        if name == "frag_hybrid.mp4" {
            assert!(
                FramePtsIndex::from_mp4_track(&path, 1, 0)?.is_none(),
                "moov with mvex must defer to packet headers"
            );
        }
        let cache = dir.join(format!("{name}-index"));
        let first = FramePtsIndex::open(&path, Some(0), Some(&cache))?;
        assert_eq!(first.source(), PtsIndexSource::PacketHeaders);
        let (reference, _) = oracle(&path)?;
        // Normalize the ffprobe timeline to the container base used by FramePtsIndex.
        let start = ffprobe_start_us(&path)?;
        let normalized: Vec<TimeUs> = reference.iter().map(|&time| time - start).collect();
        assert_eq!(first.pts_us(), normalized, "{name} packet index mismatch");
        let saved = std::fs::read_dir(&cache)?.collect::<Result<Vec<_>, _>>()?;
        assert_eq!(saved.len(), 1);
        assert!(
            saved[0]
                .path()
                .extension()
                .is_some_and(|ext| ext == "ptsidx")
        );
        let second = FramePtsIndex::open(&path, Some(0), Some(&cache))?;
        assert_eq!(second.source(), PtsIndexSource::CachedPacketHeaders);
        assert_eq!(first.pts_us(), second.pts_us());
        assert_eq!(first.keyframe_indices(), second.keyframe_indices());
        let file = OpenOptions::new().write(true).open(&path)?;
        file.set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(86_400),
        )?;
        let third = FramePtsIndex::open(&path, Some(0), Some(&cache))?;
        assert_eq!(third.source(), PtsIndexSource::PacketHeaders);
        assert_eq!(first.pts_us(), third.pts_us());
    }
    Ok(())
}

#[test]
fn indexed_keyframe_seek_lands_on_the_selected_90000_tick() -> TestResult {
    let dir = TestDir::new("keyframe-seek-90k")?;
    let path = dir.join("ntsc.mp4");
    let input = "testsrc2=size=96x54:rate=24000/1001:duration=2";
    let mut args = strs(&["-f", "lavfi", "-i", input, "-threads", "1"]);
    args.extend(encoder_args()?);
    args.extend(strs(&["-g", "7", "-video_track_timescale", "90000"]));
    args.extend([
        "-movflags".to_owned(),
        "+faststart".to_owned(),
        path_str(&path)?.to_owned(),
    ]);
    run_ffmpeg(&args)?;
    let index = FramePtsIndex::open(&path, None, None)?;
    let keys = index.keyframe_indices();
    assert!(
        keys.len() >= 3,
        "fixture needs multiple keyframes: {keys:?}"
    );
    let (previous, key_ordinal) = keys
        .windows(2)
        .find_map(|pair| {
            let key = pair[1];
            let pts = index.pts_us()[key];
            ((i128::from(pts) * 90_000) % 1_000_000 > 500_000).then_some((pair[0], key))
        })
        .ok_or("fixture needs a keyframe exercising microsecond rounding")?;
    let gap = key_ordinal - previous;
    let keyframe_us = index.pts_us()[key_ordinal];
    let probe = probe_file(&path)?;
    let asset = asset_from_probe(AssetId::from("seek"), &path, dir.path(), &probe);
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    let frame = engine.decode_frame_at(&asset, keyframe_us)?;
    assert_eq!(frame.meta.pts_us, keyframe_us);
    assert!(
        engine.decode_stats().frames_decoded <= (gap as u64 / 2).max(4),
        "seek landed in the previous GOP: gap={gap}, stats={:?}",
        engine.decode_stats()
    );
    Ok(())
}

#[test]
fn cache_hit_resolves_index_without_reopening_decoder_session() -> TestResult {
    let dir = TestDir::new("cache-hit-no-session")?;
    let path = dir.join("vfr.mp4");
    short_mp4(&path)?;
    let probe = probe_file(&path)?;
    let asset = asset_from_probe(AssetId::from("cache-hit"), &path, dir.path(), &probe);
    let index = FramePtsIndex::open(&path, None, None)?;
    let reference = index.pts_us();
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    let first = engine.decode_frame_at(&asset, reference[10])?;
    assert_eq!(first.meta.pts_us, reference[10]);
    engine.close_decoder_sessions();
    let stats = engine.decode_stats();
    let hits = engine.cache_stats().hits;
    let between = (reference[10] + reference[11]) / 2;
    let cached = engine.decode_frame_at(&asset, between)?;
    assert_eq!(cached.meta.pts_us, first.meta.pts_us);
    assert_eq!(
        engine.decode_stats(),
        stats,
        "cache hit reopened a decoder session"
    );
    assert!(engine.cache_stats().hits > hits);
    let lane = TrackId::from("another-lane");
    let set = engine.frames(&FrameRequest::new(&asset, between).in_lane(&lane))?;
    assert_eq!(set.frames[0].meta.pts_us, first.meta.pts_us);
    assert_eq!(
        engine.decode_stats(),
        stats,
        "lane cache hit reopened a decoder session"
    );
    let offsets = FrameOffsets::try_new(&[-1, 0, 1])?;
    let negative =
        engine.frames(&FrameRequest::with_offsets(&asset, -50_000, offsets).in_lane(&lane))?;
    let pts: Vec<_> = negative
        .frames
        .iter()
        .map(|frame| frame.meta.pts_us)
        .collect();
    assert_eq!(pts, vec![reference[0], reference[0], reference[1]]);
    Ok(())
}

#[test]
fn mp4_magic_detection_accepts_renamed_files() -> TestResult {
    let dir = TestDir::new("mp4-magic")?;
    let path = dir.join("original.mp4");
    short_mp4(&path)?;
    let renamed = dir.join("renamed.bin");
    std::fs::copy(&path, &renamed)?;
    let index = FramePtsIndex::open(&renamed, Some(0), None)?;
    assert_eq!(index.source(), PtsIndexSource::Mp4SampleTables);
    assert!(index.is_vfr());
    let probe = probe_file(&renamed)?;
    assert!(probe.metadata.is_vfr);
    Ok(())
}

#[test]
fn engine_builds_packet_index_in_background_and_persists_cache() -> TestResult {
    let dir = TestDir::new("lazy-pts-index")?;
    let mkv = dir.join("source.mkv");
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=128x72:rate=30:duration=4",
        "-threads",
        "1",
    ]);
    args.extend(encoder_args()?);
    args.extend(strs(&["-g", "150"]));
    args.push(path_str(&mkv)?.to_owned());
    run_ffmpeg(&args)?;
    let probe = probe_file(&mkv)?;
    let asset = asset_from_probe(AssetId::from("lazy"), &mkv, dir.path(), &probe);
    let cache = dir.join("pts-cache");
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(cache.clone());
    let frame = engine.decode_frame_at(&asset, 100_000)?;
    frame.validate_layout()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    // The .ptsidx rename precedes delivery to the decoder. Only an adopted index
    // maps a time between frames back to the cached frame's exact PTS.
    let hits = engine.cache_stats().hits;
    loop {
        let probe = engine.decode_frame_at(&asset, frame.meta.pts_us + 1)?;
        if engine.cache_stats().hits > hits {
            assert_eq!(probe.meta.pts_us, frame.meta.pts_us);
            break;
        }
        if std::time::Instant::now() >= deadline {
            return Err("engine did not adopt the background packet index".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let cached = FramePtsIndex::open(&mkv, Some(0), Some(&cache))?;
    assert_eq!(cached.source(), PtsIndexSource::CachedPacketHeaders);
    let pts = cached.pts_us();
    let keys = cached.keyframe_indices();
    let from = keys.first().copied().unwrap_or(0);
    let next_key = keys.get(1).copied().unwrap_or(pts.len());
    let to = (from..next_key)
        .find(|&index| pts[index].saturating_sub(pts[from]) > 2_100_000)
        .ok_or("fixture needs a >2.1 s same-GOP forward span")?;
    let start = engine.decode_frame_at(&asset, pts[from])?;
    assert_eq!(start.meta.pts_us, pts[from]);
    let seeks = engine.decode_stats().seeks;
    let later = engine.decode_frame_at(&asset, pts[to])?;
    assert_eq!(later.meta.pts_us, pts[to]);
    assert_eq!(
        engine.decode_stats().seeks,
        seeks,
        "engine did not adopt the completed background PTS index"
    );
    Ok(())
}

#[test]
fn mp4_edit_lists_match_ffprobe_and_do_not_poison_frame_cache() -> TestResult {
    let dir = TestDir::new("mp4-edit-list")?;
    let base = dir.join("base.mp4");
    make_cfr(&base, "30", "90000")?;
    let cut = dir.join("cut.mp4");
    run_ffmpeg(&strs(&[
        "-ss",
        "0.1",
        "-i",
        path_str(&base)?,
        "-map",
        "0:v:0",
        "-c",
        "copy",
        "-movflags",
        "+faststart",
        path_str(&cut)?,
    ]))?;
    let index = FramePtsIndex::open(&cut, None, None)?;
    assert_eq!(index.source(), PtsIndexSource::Mp4SampleTables);
    let (reference, keys) = oracle(&cut)?;
    assert_eq!(index.pts_us(), reference);
    assert_eq!(index.keyframe_indices(), keys);
    let frag_cut = dir.join("cut-fragmented.mp4");
    run_ffmpeg(&strs(&[
        "-i",
        path_str(&cut)?,
        "-map",
        "0:v:0",
        "-c",
        "copy",
        "-movflags",
        "+frag_keyframe",
        path_str(&frag_cut)?,
    ]))?;
    let frag_index = FramePtsIndex::open(&frag_cut, Some(0), None)?;
    assert_eq!(frag_index.source(), PtsIndexSource::PacketHeaders);
    let frag_start = ffprobe_start_us(&frag_cut)?;
    let (frag_raw, _) = oracle(&frag_cut)?;
    let frag_normalized: Vec<TimeUs> = frag_raw.iter().map(|&time| time - frag_start).collect();
    assert_eq!(frag_index.pts_us(), frag_normalized);
    let probe = probe_file(&cut)?;
    let asset = asset_from_probe(AssetId::from("cut"), &cut, dir.path(), &probe);
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    for (i, &expected) in reference.iter().enumerate() {
        let target = reference
            .get(i + 1)
            .map_or(expected, |&next| (expected + next) / 2);
        let frame = engine.decode_frame_at(&asset, target)?;
        assert_eq!(frame.meta.pts_us, expected, "cut frame {i}");
    }
    assert!(
        engine.decode_stats().seeks <= 2,
        "first-GOP edit-list playback thrashed seeks: {:?}",
        engine.decode_stats()
    );

    let delayed = dir.join("delayed.mp4");
    run_ffmpeg(&strs(&[
        "-itsoffset",
        "0.101",
        "-i",
        path_str(&base)?,
        "-map",
        "0:v:0",
        "-c",
        "copy",
        "-movflags",
        "+faststart",
        path_str(&delayed)?,
    ]))?;
    let index = FramePtsIndex::open(&delayed, None, None)?;
    assert_eq!(index.source(), PtsIndexSource::Mp4SampleTables);
    let (raw_reference, _) = oracle(&delayed)?;
    let start = ffprobe_start_us(&delayed)?;
    let reference: Vec<TimeUs> = raw_reference.iter().map(|&time| time - start).collect();
    assert_eq!(index.pts_us(), reference);
    let probe = probe_file(&delayed)?;
    let asset = asset_from_probe(AssetId::from("delayed"), &delayed, dir.path(), &probe);
    for &expected in reference.iter().take(5) {
        let frame = engine.decode_frame_at(&asset, expected)?;
        assert_eq!(frame.meta.pts_us, expected);
    }
    Ok(())
}

#[test]
fn long_variable_rate_video_and_audio_marker_share_the_same_absolute_timeline() -> TestResult {
    let dir = TestDir::new("vfr-long-sync")?;
    let path = dir.join("long-vfr.mp4");
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=32x32:rate=5:duration=602",
        "-f",
        "lavfi",
        "-i",
        r"aevalsrc=if(between(t\,599.5\,600.5)\,0.25*sin(2*PI*440*t)\,0):s=16000:d=602",
        "-vf",
        r"select=not(eq(mod(n\,7)\,0))",
        "-fps_mode",
        "vfr",
    ]);
    args.extend(encoder_args()?);
    args.extend(strs(&[
        "-threads",
        "1",
        "-g",
        "40",
        "-c:a",
        "aac",
        "-b:a",
        "48k",
        "-movflags",
        "+faststart",
    ]));
    args.push(path_str(&path)?.to_owned());
    run_ffmpeg(&args)?;
    let info = probe_file(&path)?;
    assert!(info.metadata.is_vfr);
    let asset = asset_from_probe(AssetId::from("long"), &path, dir.path(), &info);
    let index = FramePtsIndex::open(&path, None, None)?;
    assert_eq!(index.source(), PtsIndexSource::Mp4SampleTables);
    let (reference, _) = oracle(&path)?;
    assert!(reference.len() > 2_500);
    assert_eq!(index.pts_us(), reference);
    let middle = 600_000_000;
    let target = index
        .at(middle)
        .ok_or("missing video frame before the marker")?;
    let mut engine = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    assert_eq!(engine.decode_frame_at(&asset, middle)?.meta.pts_us, target);

    let mut forward = MediaEngine::new()
        .with_hardware_decode(false)
        .with_pts_index_cache_dir(dir.join("pts-cache"));
    if reference[0] > 0 {
        let first = forward.decode_frame_at(&asset, reference[0] - 1)?;
        assert_eq!(first.meta.pts_us, reference[0]);
    }
    assert_eq!(
        forward.decode_frame_at(&asset, reference[4])?.meta.pts_us,
        reference[4]
    );
    let seeks = forward.decode_stats().seeks;
    assert!(reference[25] - reference[4] > 2_000_000);
    assert_eq!(
        forward.decode_frame_at(&asset, reference[25])?.meta.pts_us,
        reference[25]
    );
    assert_eq!(
        forward.decode_stats().seeks,
        seeks,
        "same indexed GOP needs no extra seek"
    );
    let stream = info.metadata.audio_streams[0].stream_index;
    let quiet = decode_audio_chunk(&asset, stream, 599_000_000, 250_000)?;
    let marker = decode_audio_chunk(&asset, stream, middle, 250_000)?;
    let rms = |samples: &[f32]| {
        (samples.iter().map(|value| value * value).sum::<f32>() / samples.len().max(1) as f32)
            .sqrt()
    };
    assert!(rms(quiet.channel(0).ok_or("quiet channel")?) < 0.002);
    assert!(rms(marker.channel(0).ok_or("marker channel")?) > 0.12);
    Ok(())
}
