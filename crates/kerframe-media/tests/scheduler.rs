//! Async `MediaScheduler`, shared packet-ring and scrub/hardware-policy coverage.
#![allow(
    dead_code,
    reason = "shared test helper module exports utilities unused by this integration target"
)]

mod common;

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::{TestDir, path_str, run_ffmpeg, strs};
use kerframe_core::settings::{HardwareSettings, HwDecodePolicy, SessionLimit};
use kerframe_core::{
    Asset, AssetId, CanvasSettings, Clip, ClipId, Project, Rational, Track, TrackId, TrackKind,
};
use kerframe_media::{
    CUT_LOOKAHEAD_FRAMES, FrameProvider, FrameRequest, MediaDecodeMode, MediaPriority,
    MediaRequest, MediaScheduler, MediaSchedulerConfig, asset_from_probe, probe_file,
};

type TestResult = Result<(), Box<dyn Error>>;

fn encoder_args_with_gop(gop: &str, lock_gop: bool) -> Vec<String> {
    for candidate in ["libx264", "mpeg4"] {
        let mut args = strs(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=30:duration=3.2",
            "-c:v",
            candidate,
        ]);
        if candidate == "libx264" {
            args.extend(strs(&["-preset", "ultrafast", "-bf", "2", "-g", gop]));
            if lock_gop {
                args.extend(strs(&["-keyint_min", gop, "-sc_threshold", "0"]));
            }
        } else {
            args.extend(strs(&["-bf", "2", "-g", gop]));
        }
        args.extend(strs(&["-f", "null", "-"]));
        if run_ffmpeg(&args).is_ok() {
            let mut out = strs(&["-c:v", candidate]);
            if candidate == "libx264" {
                out.extend(strs(&["-preset", "ultrafast", "-bf", "2", "-g", gop]));
                if lock_gop {
                    out.extend(strs(&["-keyint_min", gop, "-sc_threshold", "0"]));
                }
            } else {
                out.extend(strs(&["-bf", "2", "-g", gop]));
            }
            out.extend(strs(&["-pix_fmt", "yuv420p"]));
            return out;
        }
    }
    strs(&["-c:v", "mpeg4", "-g", gop])
}

fn encoder_args() -> Vec<String> {
    encoder_args_with_gop("30", false)
}

fn make_video(dir: &TestDir, name: &str) -> Result<std::path::PathBuf, Box<dyn Error>> {
    make_video_with(dir, name, "3.2", "30", false)
}

fn make_video_with(
    dir: &TestDir,
    name: &str,
    duration_s: &str,
    gop: &str,
    lock_gop: bool,
) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let path = dir.join(name);
    let input = format!("testsrc2=size=160x90:rate=30:duration={duration_s}");
    let mut args = strs(&["-f", "lavfi", "-i", &input]);
    args.extend(encoder_args_with_gop(gop, lock_gop));
    args.push(path_str(&path)?.to_owned());
    run_ffmpeg(&args)?;
    Ok(path)
}

fn make_av_video(
    dir: &TestDir,
    name: &str,
    duration_s: &str,
    gop: &str,
    lock_gop: bool,
) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let path = dir.join(name);
    let video_input = format!("testsrc2=size=160x90:rate=30:duration={duration_s}");
    let audio_input = format!("sine=frequency=440:sample_rate=48000:duration={duration_s}");
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        &video_input,
        "-f",
        "lavfi",
        "-i",
        &audio_input,
    ]);
    args.extend(encoder_args_with_gop(gop, lock_gop));
    args.extend(strs(&["-c:a", "aac", "-b:a", "64k", "-shortest"]));
    args.push(path_str(&path)?.to_owned());
    run_ffmpeg(&args)?;
    Ok(path)
}

fn probe_asset(dir: &TestDir, id: &str, path: &Path) -> Result<Asset, Box<dyn Error>> {
    let probe = probe_file(path)?;
    let asset = asset_from_probe(AssetId::from(id), path, dir.path(), &probe);
    asset.validate()?;
    Ok(asset)
}

fn cpu_scheduler_with_rings(
    dir: &TestDir,
    rings: Arc<kerframe_media::SharedPacketRingCache>,
) -> MediaScheduler {
    MediaScheduler::with_config_and_shared_rings(
        MediaSchedulerConfig {
            project_dir: Some(dir.path().to_path_buf()),
            pts_cache_dir: Some(dir.join("pts-cache")),
            hardware_decode_enabled: false,
            ..MediaSchedulerConfig::default()
        },
        rings,
    )
}

fn cpu_scheduler(dir: &TestDir) -> MediaScheduler {
    cpu_scheduler_with_rings(dir, Arc::new(kerframe_media::SharedPacketRingCache::new()))
}

#[test]
fn exact_scrub_share_ring_window_and_return_exact_frames_on_stop() -> TestResult {
    let dir = TestDir::new("scheduler-ring")?;
    let path = make_video(&dir, "clip.mp4")?;
    let asset = probe_asset(&dir, "clip", &path)?;
    let scheduler = cpu_scheduler(&dir);

    let exact = scheduler.decode(MediaRequest::new(asset.clone(), 100_000))?;
    let first_pts = exact.frames[0].meta.pts_us;
    assert!((first_pts - 100_000).abs() <= 34_000, "pts={first_pts}");
    let after_exact = scheduler.stats();
    assert_eq!(
        after_exact.packet_rings.seeks, 0,
        "{:?}",
        after_exact.packet_rings
    );
    assert!(after_exact.packet_rings.reads > 0);
    assert_eq!(
        scheduler
            .shared_packet_rings()
            .reader_count_for_asset(&asset.id),
        1
    );

    // Backward scrub inside the cached 4 s window must not issue av_seek_frame/read_frame.
    let read_before = scheduler.stats().packet_rings.reads;
    let seek_before = scheduler.stats().packet_rings.seeks;
    let scrub = scheduler.decode(MediaRequest::scrub(asset.clone(), 2_500_000))?;
    let scrub_pts = scrub.frames[0].meta.pts_us;
    assert!(
        scrub_pts <= 2_500_000 && 2_500_000 - scrub_pts <= 1_100_000,
        "scrub keyframe pts={scrub_pts}"
    );
    let after_scrub = scheduler.stats();
    assert_eq!(
        after_scrub.packet_rings.reads, read_before,
        "scrub scanned P/B packets"
    );
    assert_eq!(
        after_scrub.packet_rings.seeks, seek_before,
        "scrub issued a seek"
    );
    assert!(after_scrub.packet_rings.hits >= 1);

    // The exact request after scrub resumes from the indexed keyframe and returns the exact
    // target frame rather than the cached scrub keyframe.
    let exact_mid = scheduler.decode(MediaRequest::new(asset.clone(), 2_500_000))?;
    let exact_pts = exact_mid.frames[0].meta.pts_us;
    assert!(
        (exact_pts - 2_500_000).abs() <= 34_000 && exact_pts > scrub_pts,
        "exact pts={exact_pts}, scrub pts={scrub_pts}"
    );
    let stats = scheduler.stats();
    assert_eq!(stats.packet_rings.seeks, 0);
    assert_eq!(stats.packet_rings.reads, read_before);
    assert!(stats.completed >= 3);
    assert!(stats.frames_decoded >= stats.completed);

    // Scrub-forward at the same cluster stays on one reader; a far cluster opens an independent
    // reader (break > 4 s), bounded by MAX_SHARED_PACKET_READERS.
    let cluster0 = scheduler
        .shared_packet_rings()
        .ring_for(&asset.id, &path, 3_500_000)?;
    let cluster1 = scheduler
        .shared_packet_rings()
        .ring_for(&asset.id, &path, 8_500_000)?;
    assert_eq!(cluster0.key().time_cluster, 0);
    assert_eq!(cluster1.key().time_cluster, 2);
    assert_eq!(
        scheduler
            .shared_packet_rings()
            .reader_count_for_asset(&asset.id),
        2
    );
    Ok(())
}

#[test]
fn latest_wins_scrubs_cancel_superseded_requests_and_priorities_order_work() -> TestResult {
    let dir = TestDir::new("scheduler-latest-wins")?;
    let path = make_video(&dir, "clip.mp4")?;
    let asset = probe_asset(&dir, "clip", &path)?;
    let scheduler = cpu_scheduler(&dir);
    let mut handles = Vec::new();
    for index in 0..64 {
        let target = 100_000 + index * 40_000;
        handles.push(scheduler.submit(MediaRequest::scrub(asset.clone(), i64::from(target))));
    }
    let last = handles.pop().ok_or("last handle")?;
    let frame = last
        .wait_timeout(Duration::from_secs(5))
        .ok_or("latest scrub timed out")??;
    assert_eq!(frame.frames.len(), 1);
    assert!(frame.frames[0].meta.pts_us <= 100_000 + 63 * 40_000);
    let stats = scheduler.stats();
    assert!(
        stats.superseded > 0,
        "latest-wins did not supersede queued scrubs: {stats:?}"
    );
    assert!(stats.cancelled > 0);
    assert_eq!(
        stats.priority_counts[usize::from(MediaPriority::ScrubCurrent.rank())],
        64
    );

    // Explicit FrameRequest path and FrameProvider implementation still decode exact frames.
    let request = FrameRequest::new(&asset, 1_000_000);
    let set = scheduler.decode_frame(
        &request,
        MediaPriority::PlaybackPrefetch,
        MediaDecodeMode::Exact,
    )?;
    assert_eq!(set.frames.len(), 1);
    assert!((set.frames[0].meta.pts_us - 1_000_000).abs() <= 34_000);
    Ok(())
}

#[test]
fn cut_lookahead_prefetches_next_clip_frames_and_respects_bounds() -> TestResult {
    let dir = TestDir::new("scheduler-cut-lookahead")?;
    let path_a = make_video(&dir, "a.mp4")?;
    let path_b = make_video(&dir, "b.mp4")?;
    let asset_a = probe_asset(&dir, "a", &path_a)?;
    let asset_b = probe_asset(&dir, "b", &path_b)?;
    let mut project = Project::new(CanvasSettings {
        width: 160,
        height: 90,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(asset_a.clone());
    project.insert_asset(asset_b.clone());
    let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    track.push_clip(Clip::new_media(
        ClipId::from("c1"),
        asset_a.id.clone(),
        0,
        500_000,
        900_000,
    ));
    track.push_clip(Clip::new_media(
        ClipId::from("c2"),
        asset_b.id.clone(),
        900_000,
        0,
        1_200_000,
    ));
    project.push_track(track);

    let scheduler = cpu_scheduler(&dir);
    // 0.6 s before the cut: inside the 0.5–1.5 s Cut Lookahead horizon.
    let scheduled = scheduler.prefetch_project(&project, 300_000, CUT_LOOKAHEAD_FRAMES);
    assert!(scheduled > 0);
    assert_eq!(
        scheduler.stats().cut_lookahead_scheduled,
        u64::try_from(CUT_LOOKAHEAD_FRAMES)?
    );
    assert!(
        scheduler
            .shared_packet_rings()
            .reader_count_for_asset(&asset_a.id)
            <= 1
    );
    // A foreground exact request waits behind any same-priority prefetch and then observes the
    // next clip's already-opened shared reader/cache.
    let exact = scheduler.decode(MediaRequest::new(asset_b.clone(), 0))?;
    assert_eq!(exact.frames[0].meta.pts_us, 0);
    assert_eq!(
        scheduler
            .shared_packet_rings()
            .reader_count_for_asset(&asset_b.id),
        1
    );
    let submitted = scheduler.stats().submitted;
    assert!(submitted > scheduled as u64);
    assert!(scheduler.stats().completed >= 1);
    Ok(())
}

#[test]
fn hardware_cpu_only_and_session_limit_settings_are_applied() -> TestResult {
    let dir = TestDir::new("scheduler-hardware")?;
    let path = make_video(&dir, "clip.mp4")?;
    let asset = probe_asset(&dir, "clip", &path)?;

    let hardware = HardwareSettings {
        hw_decode: HwDecodePolicy::CpuOnly,
        hw_decode_sessions: SessionLimit::Limit(1),
        cpu_decode_threads: kerframe_core::settings::ThreadLimit::Manual(2),
        ..HardwareSettings::default()
    };
    let mut config = MediaSchedulerConfig {
        hardware,
        hardware_decode_enabled: true,
        pts_cache_dir: Some(dir.join("pts")),
        project_dir: Some(dir.path().to_path_buf()),
        ..MediaSchedulerConfig::default()
    };
    config.frame_cache.max_frames = 16;
    let scheduler = MediaScheduler::with_config(config);
    let mut provider = scheduler.clone();
    let first = FrameProvider::frames(&mut provider, &FrameRequest::new(&asset, 0))?;
    let second = FrameProvider::frames(&mut provider, &FrameRequest::new(&asset, 1_000_000))?;
    assert_eq!(first.frames.len(), 1);
    assert_eq!(second.frames.len(), 1);
    let stats = scheduler.stats();
    assert!(stats.completed >= 2);
    assert!(stats.frames_decoded >= 2);
    Ok(())
}

#[test]
fn probe_extracts_sar_and_uses_large_custom_avio_buffer() -> TestResult {
    let dir = TestDir::new("scheduler-sar-io")?;
    let path = dir.join("sar.mp4");
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=0.5,setsar=2/1",
    ]);
    args.extend(encoder_args());
    args.push(path_str(&path)?.to_owned());
    run_ffmpeg(&args)?;
    let before = kerframe_media::media_io_stats();
    let probe = probe_file(&path)?;
    assert_eq!(probe.metadata.sar, Rational::new(2, 1));
    assert_eq!(kerframe_media::MEDIA_IO_BUFFER_BYTES, 2 * 1024 * 1024);
    let after = kerframe_media::media_io_stats();
    assert_eq!(after.buffer_bytes, kerframe_media::MEDIA_IO_BUFFER_BYTES);
    assert!(after.reads > before.reads || before.reads > 0);
    assert!(after.bytes_read >= before.bytes_read);
    Ok(())
}

#[test]
fn shared_packet_ring_serves_audio_fallback_and_hub_can_share_it() -> TestResult {
    let dir = TestDir::new("scheduler-audio-ring")?;
    let path = dir.join("tone.m4a");
    run_ffmpeg(&strs(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1.2",
        "-c:a",
        "aac",
        "-b:a",
        "64k",
        path_str(&path)?,
    ]))?;
    let asset = probe_asset(&dir, "tone", &path)?;
    let rings = Arc::new(kerframe_media::SharedPacketRingCache::new());
    let mut decoder =
        kerframe_media::MixerAudioDecoder::default().with_shared_packet_rings(Arc::clone(&rings));
    let chunk = decoder.decode(&asset, Some(dir.path()), 0, 100_000, 500_000)?;
    assert!(chunk.channel_stride > 0);
    assert!(
        chunk
            .channel(0)
            .ok_or("missing audio channel")?
            .iter()
            .any(|sample| sample.abs() > 0.05)
    );
    assert_eq!(rings.reader_count_for_asset(&asset.id), 1);
    let stats = rings.aggregate_stats();
    assert!(
        stats.reads > 0,
        "audio fallback did not use shared packet ring"
    );

    let hub = kerframe_media::AudioStreamHub::new_with_shared_packet_rings(
        None,
        Some(dir.path().to_path_buf()),
        Arc::clone(&rings),
    )?;
    assert!(Arc::ptr_eq(hub.shared_packet_rings(), &rings));
    Ok(())
}

#[test]
fn fractional_ntsc_frame_boundaries_do_not_duplicate_or_skip_frames() -> TestResult {
    let dir = TestDir::new("scheduler-ntsc")?;
    for (name, rate, timescale) in [
        ("ntsc24.mp4", "24000/1001", "24000"),
        ("ntsc60.mp4", "60000/1001", "60000"),
    ] {
        let path = dir.join(name);
        let input = format!("testsrc2=size=128x72:rate={rate}:duration=1");
        let mut args = strs(&["-f", "lavfi", "-i", &input]);
        args.extend(encoder_args());
        args.extend(strs(&["-g", "12", "-video_track_timescale", timescale]));
        args.push(path_str(&path)?.to_owned());
        run_ffmpeg(&args)?;
        let probe = probe_file(&path)?;
        let _ = probe.metadata.fps.ok_or("missing fps")?;
        let fps = Rational::parse(rate).ok_or("fixture fps")?;
        assert!(fps.is_fractional_ntsc());
        let asset = asset_from_probe(AssetId::from(name), &path, dir.path(), &probe);
        let scheduler = cpu_scheduler(&dir);
        let mut seen = BTreeSet::new();
        for frame in 0..12_i64 {
            let target = fps.frame_to_us_round(frame);
            let set = scheduler.decode(MediaRequest::new(asset.clone(), target))?;
            let pts = set.frames[0].meta.pts_us;
            assert!(
                (pts - target).abs() <= 2_000,
                "{name} frame {frame} target {target} got {pts}"
            );
            assert!(
                seen.insert(pts),
                "{name} duplicate PTS {pts} at frame {frame}"
            );
        }
        assert_eq!(seen.len(), 12, "{name} skipped a frame: {seen:?}");
    }
    Ok(())
}

#[test]
fn cold_scrub_then_exact_returns_exact_frame_not_cached_keyframe() -> TestResult {
    let dir = TestDir::new("scheduler-cold-scrub")?;
    let path = make_video(&dir, "clip.mp4")?;
    let asset = probe_asset(&dir, "clip", &path)?;
    let scheduler = cpu_scheduler(&dir);

    let scrub = scheduler.decode(MediaRequest::scrub(asset.clone(), 2_500_000))?;
    let scrub_pts = scrub.frames[0].meta.pts_us;
    assert!(
        scrub_pts <= 2_500_000 && 2_500_000 - scrub_pts <= 1_100_000,
        "scrub keyframe pts={scrub_pts}"
    );
    let after_scrub = scheduler.stats();
    assert!(after_scrub.packet_rings.misses >= 1);

    let exact = scheduler.decode(MediaRequest::new(asset, 2_500_000))?;
    let exact_pts = exact.frames[0].meta.pts_us;
    assert!(
        (exact_pts - 2_500_000).abs() <= 34_000 && exact_pts > scrub_pts,
        "cold scrub->exact returned scrub_pts={scrub_pts}, exact_pts={exact_pts}"
    );
    Ok(())
}

#[test]
fn sequential_playback_over_six_seconds_with_prefetch_stays_on_shared_ring() -> TestResult {
    let dir = TestDir::new("scheduler-long-playback")?;
    let path = make_video_with(&dir, "long.mp4", "7", "300", true)?;
    let asset = probe_asset(&dir, "long", &path)?;
    let scheduler = cpu_scheduler(&dir);
    let fps = Rational::new(30, 1);
    let mut last_pts = -1;
    for step in 0..=13_i64 {
        let base_frame = step * 15;
        let target = fps.frame_to_us_round(base_frame);
        let exact = scheduler.decode(
            MediaRequest::new(asset.clone(), target).with_priority(MediaPriority::PlaybackCurrent),
        )?;
        let pts = exact.frames[0].meta.pts_us;
        assert!(
            (pts - target).abs() <= 34_000 && pts > last_pts,
            "step {step} target={target} pts={pts} previous={last_pts}"
        );
        last_pts = pts;
        let mut prefetched = Vec::new();
        for ahead in 1..=2_i64 {
            let next = fps.frame_to_us_round(base_frame + ahead);
            prefetched.push(
                scheduler.submit(
                    MediaRequest::new(asset.clone(), next)
                        .with_priority(MediaPriority::PlaybackPrefetch),
                ),
            );
        }
        for handle in prefetched {
            let frames = handle.wait()?;
            assert_eq!(frames.frames.len(), 1);
        }
    }
    let stats = scheduler.stats();
    assert_eq!(
        stats.packet_rings.seeks, 0,
        "sequential playback re-seeked shared ring: {:?}",
        stats.packet_rings
    );
    assert_eq!(
        stats.decode_seeks, 0,
        "session re-seeked during playback: {stats:?}"
    );
    assert!(
        stats.frames_decoded < 240,
        "sequential decode repeated keyframe work or flushed the decoder: {stats:?}"
    );
    assert!(
        scheduler
            .shared_packet_rings()
            .reader_count_for_asset(&asset.id)
            <= 2
    );
    Ok(())
}

#[test]
fn long_gop_over_four_seconds_continues_window_and_scrub_exact() -> TestResult {
    let dir = TestDir::new("scheduler-long-gop")?;
    let path = make_video_with(&dir, "long-gop.mp4", "7", "300", true)?;
    let asset = probe_asset(&dir, "long-gop", &path)?;
    let scheduler = cpu_scheduler(&dir);

    for target in [4_500_000, 5_500_000, 6_500_000] {
        let exact = scheduler.decode(MediaRequest::new(asset.clone(), target))?;
        let pts = exact.frames[0].meta.pts_us;
        assert!(
            (pts - target).abs() <= 34_000,
            "long GOP exact target={target} got pts={pts}"
        );
    }
    let scrub = scheduler.decode(MediaRequest::scrub(asset.clone(), 5_000_000))?;
    let scrub_pts = scrub.frames[0].meta.pts_us;
    assert!(
        scrub_pts <= 5_000_000 && 5_000_000 - scrub_pts <= 5_100_000,
        "long GOP scrub pts={scrub_pts}"
    );
    let exact = scheduler.decode(MediaRequest::new(asset, 5_000_000))?;
    let exact_pts = exact.frames[0].meta.pts_us;
    assert!(
        (exact_pts - 5_000_000).abs() <= 34_000,
        "long GOP scrub->exact got pts={exact_pts}"
    );
    Ok(())
}

#[test]
fn sequential_audio_decode_over_five_seconds_uses_shared_ring_continuation() -> TestResult {
    let dir = TestDir::new("scheduler-long-audio")?;
    let path = dir.join("tone.m4a");
    run_ffmpeg(&strs(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=7",
        "-c:a",
        "aac",
        "-b:a",
        "64k",
        path_str(&path)?,
    ]))?;
    let asset = probe_asset(&dir, "tone", &path)?;
    let rings = Arc::new(kerframe_media::SharedPacketRingCache::new());
    let mut decoder =
        kerframe_media::MixerAudioDecoder::default().with_shared_packet_rings(Arc::clone(&rings));
    for start in (0..6_500_000).step_by(500_000) {
        let chunk = decoder.decode(&asset, Some(dir.path()), 0, start, 500_000)?;
        assert!(chunk.channel_stride > 0, "empty audio at {start}");
        assert!(
            chunk.samples.iter().any(|sample| sample.abs() > 0.05),
            "silent audio window at {start}"
        );
    }
    let decode_stats = decoder.decode_stats();
    assert_eq!(
        decode_stats.seeks, 0,
        "sequential audio decode re-seeked: {decode_stats:?}"
    );
    let ring_stats = rings.aggregate_stats();
    assert_eq!(
        ring_stats.seeks, 0,
        "shared audio ring re-seeked: {ring_stats:?}"
    );
    assert!(ring_stats.reads > 0);
    Ok(())
}

#[test]
fn shared_ring_joint_video_and_audio_survives_scrubs_and_long_playback() -> TestResult {
    let dir = TestDir::new("scheduler-joint-av")?;
    let path = make_av_video(&dir, "av.mp4", "7", "30", false)?;
    let asset = probe_asset(&dir, "av", &path)?;
    let audio_stream = asset
        .metadata
        .audio_streams
        .first()
        .ok_or("fixture missing audio stream")?
        .stream_index;
    let rings = Arc::new(kerframe_media::SharedPacketRingCache::new());
    let scheduler = cpu_scheduler_with_rings(&dir, Arc::clone(&rings));
    let mut decoder =
        kerframe_media::MixerAudioDecoder::default().with_shared_packet_rings(Arc::clone(&rings));

    for step in 0..=26_i64 {
        let target = step * 250_000;
        if step % 2 == 0 {
            let chunk = decoder.decode(&asset, Some(dir.path()), audio_stream, target, 500_000)?;
            assert!(chunk.channel_stride > 0, "empty audio at {target}");
            assert!(
                chunk.samples.iter().any(|sample| sample.abs() > 0.05),
                "silent audio window at {target}"
            );
        }
        if step > 0 && step % 10 == 0 {
            let scrub = scheduler.decode(MediaRequest::scrub(asset.clone(), target))?;
            let scrub_pts = scrub.frames[0].meta.pts_us;
            assert!(
                scrub_pts <= target && target - scrub_pts <= 5_100_000,
                "scrub target={target} pts={scrub_pts}"
            );
        }
        let video = scheduler.decode(MediaRequest::new(asset.clone(), target))?;
        let pts = video.frames[0].meta.pts_us;
        assert!(
            (pts - target).abs() <= 34_000,
            "video target={target} pts={pts}"
        );
    }
    Ok(())
}

#[test]
fn shared_ring_concurrent_video_audio_threads_do_not_break_each_other() -> TestResult {
    let dir = TestDir::new("scheduler-concurrent-av")?;
    let path = make_av_video(&dir, "av.mp4", "7", "30", false)?;
    let asset = probe_asset(&dir, "av", &path)?;
    let audio_stream = asset
        .metadata
        .audio_streams
        .first()
        .ok_or("fixture missing audio stream")?
        .stream_index;
    let rings = Arc::new(kerframe_media::SharedPacketRingCache::new());
    let scheduler = cpu_scheduler_with_rings(&dir, Arc::clone(&rings));
    let start = Arc::new(std::sync::Barrier::new(2));
    let dir_path = dir.path().to_path_buf();
    std::thread::scope(|scope| -> TestResult {
        let video_scheduler = scheduler.clone();
        let video_asset = asset.clone();
        let video_start = Arc::clone(&start);
        let video = scope.spawn(move || -> Result<(), String> {
            video_start.wait();
            for step in 0..=26_i64 {
                let target = step * 250_000;
                if step > 0 && step % 10 == 0 {
                    let scrub = video_scheduler
                        .decode(MediaRequest::scrub(video_asset.clone(), target))
                        .map_err(|error| error.to_string())?;
                    if scrub.frames[0].meta.pts_us > target {
                        return Err(format!("scrub overshot target {target}"));
                    }
                }
                let video = video_scheduler
                    .decode(MediaRequest::new(video_asset.clone(), target))
                    .map_err(|error| error.to_string())?;
                let pts = video.frames[0].meta.pts_us;
                if (pts - target).abs() > 34_000 {
                    return Err(format!("video target={target} pts={pts}"));
                }
            }
            Ok(())
        });
        let audio_asset = asset;
        let audio_start = Arc::clone(&start);
        let audio_rings = Arc::clone(&rings);
        let audio = scope.spawn(move || -> Result<(), String> {
            let mut decoder =
                kerframe_media::MixerAudioDecoder::default().with_shared_packet_rings(audio_rings);
            audio_start.wait();
            for start_us in (0..6_500_000).step_by(500_000) {
                let chunk = decoder
                    .decode(
                        &audio_asset,
                        Some(&dir_path),
                        audio_stream,
                        start_us,
                        500_000,
                    )
                    .map_err(|error| error.to_string())?;
                if chunk.channel_stride == 0
                    || !chunk.samples.iter().any(|sample| sample.abs() > 0.05)
                {
                    return Err(format!("empty or silent audio at {start_us}"));
                }
            }
            Ok(())
        });
        let video_result = video.join().map_err(|_| "video thread panicked")?;
        let audio_result = audio.join().map_err(|_| "audio thread panicked")?;
        video_result?;
        audio_result?;
        Ok(())
    })
}

#[test]
fn live_playback_foreground_exact_does_not_cancel_async_prefetch() -> TestResult {
    let dir = TestDir::new("scheduler-live-playback")?;
    let path = make_video_with(&dir, "playback.mp4", "7", "30", false)?;
    let asset = probe_asset(&dir, "playback", &path)?;
    let rings = Arc::new(kerframe_media::SharedPacketRingCache::new());
    let scheduler = cpu_scheduler_with_rings(&dir, Arc::clone(&rings));
    let fps = Rational::new(30, 1);
    let track_id = TrackId::from("v1");
    let mut project = Project::new(CanvasSettings {
        width: 160,
        height: 90,
        fps,
        ..CanvasSettings::default()
    });
    project.insert_asset(asset.clone());
    let mut track = Track::new(track_id.clone(), TrackKind::Video, "V1");
    track.push_clip(Clip::new_media(
        ClipId::from("clip-1"),
        asset.id.clone(),
        0,
        0,
        7_000_000,
    ));
    project.push_track(track);

    let mut prefetched = 0usize;
    for frame in 0..=180_i64 {
        if frame % 6 == 0 {
            prefetched += scheduler.prefetch_project(
                &project,
                fps.frame_to_us_round(frame),
                CUT_LOOKAHEAD_FRAMES,
            );
        }
        let target = fps.frame_to_us_round(frame);
        let request = FrameRequest::new(&asset, target).in_lane_slot(&track_id, 0);
        let set = scheduler.decode_frame(
            &request,
            MediaPriority::PlaybackCurrent,
            MediaDecodeMode::Exact,
        )?;
        let pts = set.frames[0].meta.pts_us;
        assert!(
            (pts - target).abs() <= 34_000,
            "live frame={frame} target={target} pts={pts}"
        );
    }
    assert!(prefetched > 0);
    let stats = scheduler.stats();
    assert_eq!(
        stats.decode_seeks, 0,
        "live playback thrashed decoder seeks: {stats:?}"
    );
    assert_eq!(
        stats.workers_spawned, 1,
        "live playback churned workers: {stats:?}"
    );
    assert!(
        stats.frames_decoded < 400,
        "live playback reopened decoder/keyframe work: {stats:?}"
    );
    assert!(
        stats.packet_rings.seeks <= 1,
        "live playback over-fetched seeks: {stats:?}"
    );
    Ok(())
}

#[test]
fn cold_scrub_without_pts_index_does_not_poison_exact_frame_cache() -> TestResult {
    let dir = TestDir::new("scheduler-cold-scrub-mkv")?;
    let path = dir.join("clip.mkv");
    let input = "testsrc2=size=160x90:rate=30:duration=3.2";
    let mut args = strs(&["-f", "lavfi", "-i", input]);
    args.extend(encoder_args());
    args.push(path_str(&path)?.to_owned());
    run_ffmpeg(&args)?;
    let asset = probe_asset(&dir, "clip", &path)?;
    let scheduler = cpu_scheduler(&dir);

    let scrub = scheduler.decode(MediaRequest::scrub(asset.clone(), 2_500_000))?;
    let scrub_pts = scrub.frames[0].meta.pts_us;
    assert!(
        scrub_pts <= 2_500_000 && 2_500_000 - scrub_pts <= 1_100_000,
        "scrub keyframe pts={scrub_pts}"
    );
    let exact = scheduler.decode(MediaRequest::new(asset, 2_500_000))?;
    let exact_pts = exact.frames[0].meta.pts_us;
    assert!(
        (exact_pts - 2_500_000).abs() <= 34_000 && exact_pts > scrub_pts,
        "exact after indexless scrub returned scrub_pts={scrub_pts}, exact_pts={exact_pts}"
    );
    Ok(())
}

#[test]
fn jump_cut_same_asset_playback_does_not_thrash_decoder_seeks() -> TestResult {
    let dir = TestDir::new("scheduler-jump-cut")?;
    let path = make_video_with(&dir, "source.mp4", "7", "30", false)?;
    let asset = probe_asset(&dir, "source", &path)?;
    let fps = Rational::new(30, 1);
    let track_id = TrackId::from("v1");
    let mut project = Project::new(CanvasSettings {
        width: 160,
        height: 90,
        fps,
        ..CanvasSettings::default()
    });
    project.insert_asset(asset.clone());
    let mut track = Track::new(track_id.clone(), TrackKind::Video, "V1");
    track.push_clip(Clip::new_media(
        ClipId::from("first"),
        asset.id.clone(),
        0,
        0,
        1_000_000,
    ));
    track.push_clip(Clip::new_media(
        ClipId::from("jump"),
        asset.id.clone(),
        1_000_000,
        5_000_000,
        1_000_000,
    ));
    project.push_track(track);
    let scheduler = cpu_scheduler(&dir);

    for frame in 9..=27_i64 {
        let playhead = fps.frame_to_us_round(frame);
        if frame == 9 || frame % 6 == 0 {
            scheduler.prefetch_project(&project, playhead, CUT_LOOKAHEAD_FRAMES);
        }
        let request = FrameRequest::new(&asset, playhead).in_lane_slot(&track_id, 0);
        let decoded = scheduler.decode_frame(
            &request,
            MediaPriority::PlaybackCurrent,
            MediaDecodeMode::Exact,
        )?;
        let pts = decoded.frames[0].meta.pts_us;
        assert!(
            (pts - playhead).abs() <= 34_000,
            "frame={frame} target={playhead} pts={pts}"
        );
    }
    // Drain pending PlaybackPrefetch requests before measuring queued stale-prefetch seeks.
    let barrier = MediaRequest::new(asset, fps.frame_to_us_round(29))
        .with_lane(Some(track_id), 0)
        .with_priority(MediaPriority::BackgroundProxyAndPeaks);
    let _ = scheduler.decode(barrier)?;
    let stats = scheduler.stats();
    assert_eq!(
        stats.cut_lookahead_scheduled, 0,
        "same-asset jump cut scheduled cut lookahead: {stats:?}"
    );
    assert_eq!(
        stats.decode_seeks, 0,
        "jump-cut playback thrashed decoder seeks: {stats:?}"
    );
    assert!(
        stats.frames_decoded < 80,
        "jump-cut playback inflated frame decodes: {stats:?}"
    );
    Ok(())
}

#[test]
fn audio_stale_mid_chunk_matches_reference_pcm_continuity() -> TestResult {
    let dir = TestDir::new("scheduler-audio-stale-pcm")?;
    let path = make_av_video(&dir, "av.mp4", "7", "30", false)?;
    let asset = probe_asset(&dir, "av", &path)?;
    let audio_stream = asset
        .metadata
        .audio_streams
        .first()
        .ok_or("fixture missing audio stream")?
        .stream_index;
    let rings = Arc::new(kerframe_media::SharedPacketRingCache::new());
    let scheduler = cpu_scheduler_with_rings(&dir, Arc::clone(&rings));
    let mut shared =
        kerframe_media::MixerAudioDecoder::default().with_shared_packet_rings(Arc::clone(&rings));
    let mut reference = kerframe_media::MixerAudioDecoder::default();

    for start_us in (0..4_000_000).step_by(500_000) {
        let shared_chunk =
            shared.decode(&asset, Some(dir.path()), audio_stream, start_us, 500_000)?;
        let reference_chunk =
            reference.decode(&asset, Some(dir.path()), audio_stream, start_us, 500_000)?;
        assert_eq!(shared_chunk.channel_stride, reference_chunk.channel_stride);
    }

    // Change the shared ring generation via a video scrub while the audio reader still holds
    // old-generation queued packets. The next 500 ms chunk hits PacketRingStale mid-window.
    let seeks_before = rings.aggregate_stats().seeks;
    let scrub = scheduler.decode(MediaRequest::scrub(asset.clone(), 5_500_000))?;
    assert!(scrub.frames[0].meta.pts_us <= 5_500_000);
    assert!(
        rings.aggregate_stats().seeks > seeks_before,
        "video scrub did not invalidate the shared ring"
    );

    let shared_chunk = shared.decode(&asset, Some(dir.path()), audio_stream, 4_000_000, 500_000)?;
    let reference_chunk =
        reference.decode(&asset, Some(dir.path()), audio_stream, 4_000_000, 500_000)?;
    assert_eq!(shared_chunk.sample_rate, reference_chunk.sample_rate);
    assert_eq!(shared_chunk.channels, reference_chunk.channels);
    assert_eq!(
        shared_chunk.channel_stride, reference_chunk.channel_stride,
        "stale audio chunk changed duration: shared={} reference={}",
        shared_chunk.channel_stride, reference_chunk.channel_stride
    );
    assert_eq!(shared_chunk.samples.len(), reference_chunk.samples.len());
    let max_diff = shared_chunk
        .samples
        .iter()
        .zip(reference_chunk.samples.iter())
        .map(|(left, right)| (left - right).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_diff < 1.0e-4,
        "stale audio chunk diverged from reference PCM: max_diff={max_diff}"
    );
    Ok(())
}

#[test]
fn stale_playback_prefetch_behind_foreground_is_pruned() -> TestResult {
    let dir = TestDir::new("scheduler-stale-prefetch")?;
    let path = make_video_with(&dir, "clip.mp4", "7", "30", false)?;
    let asset = probe_asset(&dir, "clip", &path)?;
    let scheduler = cpu_scheduler(&dir);

    // Queue prefetch targets 5..10 frames ahead, then advance foreground past them. When the
    // queued live requests drain, old prefetch targets must not seek backward from f30.
    let fps = Rational::new(30, 1);
    let track = TrackId::from("v1");
    let mut early = Vec::new();
    for frame in 5..=10_i64 {
        early.push(
            scheduler.submit(
                MediaRequest::new(asset.clone(), fps.frame_to_us_round(frame))
                    .with_lane(Some(track.clone()), 0)
                    .with_priority(MediaPriority::PlaybackPrefetch),
            ),
        );
    }
    let foreground = scheduler.decode(
        MediaRequest::new(asset, fps.frame_to_us_round(30))
            .with_lane(Some(track), 0)
            .with_priority(MediaPriority::PlaybackCurrent),
    )?;
    assert!((foreground.frames[0].meta.pts_us - fps.frame_to_us_round(30)).abs() <= 34_000);
    let stats = scheduler.stats();
    assert!(
        stats.superseded >= 1 || stats.cancelled >= 1,
        "stale prefetch behind foreground was not pruned: {stats:?}"
    );
    let decode_seeks_after_foreground = stats.decode_seeks;
    // Wait for every queued/stale handle to settle before comparing cumulative counters.
    for handle in early {
        let _ = handle.wait();
    }
    let stats = scheduler.stats();
    assert_eq!(
        stats.decode_seeks, decode_seeks_after_foreground,
        "stale prefetch caused an extra decoder seek: {stats:?}"
    );
    assert_eq!(
        stats.submitted,
        stats.completed + stats.cancelled,
        "scheduler request accounting mismatch: {stats:?}"
    );
    Ok(())
}

#[test]
fn delayed_audio_stream_requested_at_zero_hits_cache_without_reseek() -> TestResult {
    let dir = TestDir::new("scheduler-delayed-audio")?;
    let path = dir.join("delayed.mp4");
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=3.2",
        "-itsoffset",
        "1.0",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=2.0",
    ]);
    args.extend(encoder_args());
    args.extend(strs(&["-c:a", "aac", "-b:a", "64k", "-shortest"]));
    args.push(path_str(&path)?.to_owned());
    run_ffmpeg(&args)?;
    let asset = probe_asset(&dir, "delayed", &path)?;
    let audio_stream = asset
        .metadata
        .audio_streams
        .first()
        .ok_or("fixture missing audio stream")?
        .stream_index;
    let rings = Arc::new(kerframe_media::SharedPacketRingCache::new());
    let ring = rings.ring_for(&asset.id, &path, 0)?;
    let first = ring.window_with_span(audio_stream, 0, 4_200_000, false)?;
    assert!(!first.packets.is_empty());
    let before = ring.stats();
    let second = ring.window_with_span(audio_stream, 0, 4_200_000, false)?;
    assert!(!second.packets.is_empty());
    let after = ring.stats();
    assert_eq!(
        after.seeks, before.seeks,
        "delayed audio target 0 re-seeked shared ring: {after:?}"
    );
    assert!(
        after.hits > before.hits,
        "second delayed-audio read missed cache: {after:?}"
    );
    Ok(())
}

#[test]
fn shared_frame_hits_before_spawning_another_lane_and_invalidates() -> TestResult {
    let dir = TestDir::new("scheduler-lane-cache")?;
    let path = make_video(&dir, "clip.mp4")?;
    let asset = probe_asset(&dir, "clip", &path)?;
    let scheduler = cpu_scheduler(&dir);
    let first = scheduler.decode(MediaRequest::exact(asset.clone(), 100_000))?;
    let second =
        MediaRequest::exact(asset.clone(), 116_667).with_lane(Some(TrackId::from("overlay")), 1);
    let cached = scheduler
        .submit(second.clone())
        .try_recv()
        .ok_or("expected immediate cache hit")??;
    assert_eq!(first, cached);
    assert_eq!(scheduler.stats().workers_spawned, 1);
    assert_eq!(scheduler.stats().cache.frames, 1);
    scheduler.invalidate_asset(&asset.id);
    assert_eq!(scheduler.stats().cache.frames, 0);
    scheduler.decode(second)?;
    assert_eq!(scheduler.stats().workers_spawned, 2);
    Ok(())
}

#[test]
fn shared_packet_budget_counts_detached_readers_and_releases_on_drop() -> TestResult {
    let dir = TestDir::new("scheduler-ring-budget")?;
    let path = make_video_with(&dir, "clip.mp4", "6", "90", true)?;
    let id = AssetId::from("clip");
    let probe = kerframe_media::SharedPacketRingCache::new();
    let reader = probe.ring_for(&id, &path, 3_950_000)?;
    reader.window(0, 3_950_000, true)?;
    assert!(Arc::ptr_eq(
        &reader,
        &probe.ring_for(&id, &path, 4_050_000)?
    ));
    let bytes = probe.cached_bytes();
    assert!(bytes > 0);
    let cache = kerframe_media::SharedPacketRingCache::with_byte_limit(bytes);
    let first = cache.ring_for(&id, &path, 3_950_000)?;
    first.window(0, 3_950_000, true)?;
    cache.clear();
    assert_eq!(cache.cached_bytes(), bytes);
    let second = cache.ring_for(&id, &path, 3_950_000)?;
    assert!(matches!(
        second.window(0, 3_950_000, true),
        Err(kerframe_media::MediaError::PacketRingStale(_))
    ));
    assert_eq!(cache.cached_bytes(), bytes);
    drop(first);
    assert_eq!(cache.cached_bytes(), 0);
    second.window(0, 3_950_000, true)?;
    assert_eq!(cache.cached_bytes(), bytes);
    Ok(())
}

#[test]
fn budget_slides_local_window_and_evicts_idle_reader() -> TestResult {
    let dir = TestDir::new("ring-evict")?;
    let path = make_video(&dir, "clip.mp4")?;
    let id = AssetId::from("first");
    let probe = kerframe_media::SharedPacketRingCache::new();
    let reference = probe.ring_for(&id, &path, 0)?.window(0, 0, false)?;
    let limit = probe.cached_bytes() / 2;
    let cache = kerframe_media::SharedPacketRingCache::with_byte_limit(limit);
    let first = cache.ring_for(&id, &path, 0)?;
    let window = first.window(0, 0, false)?;
    assert_eq!(window.packets.len(), reference.packets.len());
    assert_eq!(window.packets[0].pts, reference.packets[0].pts);
    assert!(first.stats().packets_cached < window.packets.len());
    assert!(cache.cached_bytes() <= limit);
    drop(first);
    let second = cache.ring_for(&AssetId::from("second"), &path, 0)?;
    second.window(0, 0, false)?;
    assert_eq!(cache.reader_count_for_asset(&id), 0);
    assert_eq!(cache.cached_bytes(), second.stats().cached_bytes);
    drop(second);
    cache.clear();
    assert_eq!(cache.cached_bytes(), 0);
    Ok(())
}

#[test]
fn replacing_file_on_new_lane_retains_fast_path_and_fractional_tolerance() -> TestResult {
    let dir = TestDir::new("scheduler-replace")?;
    let path = make_video(&dir, "a.mp4")?;
    let mut asset = probe_asset(&dir, "a", &path)?;
    let scheduler = cpu_scheduler(&dir);
    scheduler.decode(MediaRequest::exact(asset.clone(), 0))?;
    let replacement = make_video_with(&dir, "b.mp4", "2", "30", true)?;
    std::fs::rename(replacement, &path)?;
    asset = probe_asset(&dir, "a", &path)?;
    let target =
        MediaRequest::exact(asset.clone(), 100_000).with_lane(Some(TrackId::from("new")), 0);
    scheduler.decode(target)?;
    assert_eq!(scheduler.stats().cache.frames, 1);
    let hit = scheduler
        .submit(MediaRequest::exact(asset, 99_998))
        .try_recv()
        .ok_or("miss after replacement")??;
    assert_eq!(hit.frames[0].meta.pts_us, 100_000);
    Ok(())
}

#[test]
fn batches_larger_than_worker_limit_return_every_layer() -> TestResult {
    let dir = TestDir::new("scheduler-large-batch")?;
    let path = make_video(&dir, "layers.mp4")?;
    let asset = probe_asset(&dir, "layers", &path)?;
    let mut scheduler = MediaScheduler::with_config(MediaSchedulerConfig {
        max_workers: 2,
        hardware_decode_enabled: false,
        project_dir: Some(dir.path().to_owned()),
        ..MediaSchedulerConfig::default()
    });
    let lane = TrackId::from("video");
    let requests: Vec<_> = (0..5)
        .map(|i| FrameRequest::new(&asset, i64::from(i) * 100_000).in_lane_slot(&lane, i))
        .collect();
    let frames = scheduler.frames_batch(&requests);
    assert_eq!(frames.len(), requests.len());
    for (frame, request) in frames.into_iter().zip(requests) {
        assert_eq!(frame?.frames[0].meta.pts_us, request.target_pts_us);
    }
    assert!(scheduler.stats().active_workers <= 2);
    Ok(())
}
