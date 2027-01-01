use super::*;
use kerframe_core::{CanvasSettings, Clip, ClipId, Project, Track, TrackKind};
use kerframe_media::CUT_LOOKAHEAD_FRAMES;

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
fn uhd_hevc_av1_cut_resumes_exact_decoding_after_scrubbing() -> TestResult {
    let dir = TestDir::new("uhd-scrub")?;
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/integration/scheduler/fixtures");
    let hevc = probe_asset(&dir, "hevc", &fixtures.join("hevc.mp4"))?;
    let av1 = probe_asset(&dir, "av1", &fixtures.join("av1.mp4"))?;
    let mut project = Project::new(CanvasSettings {
        width: 3840,
        height: 2160,
        fps: Rational::new(10, 1),
        ..CanvasSettings::default()
    });
    let mut track = Track::new("video".into(), TrackKind::Video, "UHD");
    for (asset, start) in [(&hevc, 0), (&av1, 1_000_000)] {
        project.insert_asset(asset.clone());
        track.push_clip(Clip::new_media(
            asset.id.as_str().into(),
            asset.id.clone(),
            start,
            0,
            1_000_000,
        ));
    }
    project.push_track(track);
    project.validate()?;
    let scheduler = cpu_scheduler(&dir);

    let scheduled = scheduler.prefetch_project(&project, 400_000, CUT_LOOKAHEAD_FRAMES);
    assert!(scheduled > 0);
    assert!(scheduler.stats().cut_lookahead_scheduled > 0);

    for (asset, time) in [
        (&hevc, 900_000),
        (&av1, 0),
        (&av1, 900_000),
        (&hevc, 400_000),
        (&av1, 400_000),
    ] {
        let scrub = scheduler.decode(MediaRequest::scrub(asset.clone(), time))?;
        let exact = scheduler.decode(MediaRequest::new(asset.clone(), time))?;
        let frame = &exact.frames[0];

        assert!(
            scrub.frames[0].meta.pts_us <= time,
            "scrub {} at {time}",
            asset.id
        );
        assert_eq!(frame.meta.pts_us, time, "exact {}", asset.id);
        assert_eq!((frame.meta.width, frame.meta.height), (3840, 2160));
        // Both backgrounds have the same luma. Cr identifies the source across the cut,
        // while the white patch is visible only on frames 3 through 7.
        let cr = frame.plane(2).ok_or("missing chroma")?;
        assert_eq!(cr.data[0] > 128, asset.id == hevc.id, "source at {time}");
        let y = frame.plane(0).ok_or("missing luma")?;
        let sample = y.data[300 * y.stride + 300];
        assert_eq!(
            sample > 200,
            time == 400_000,
            "{} at {time}, Y={sample}",
            asset.id
        );
    }

    Ok(())
}
