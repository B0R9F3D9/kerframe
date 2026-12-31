use super::support::*;

#[test]
fn passthrough_is_block_invariant_and_respects_source_offset() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "signal",
        AssetKind::Audio,
        48_000,
        4_800,
        2,
        |ch, frame| {
            let sign = if ch == 0 { 1.0 } else { -1.0 };
            sign * frame as f32 / 8_192.0
        },
    )?;
    let mut clip = new_clip("first", &asset, 4_000, 5_000, 50_000);
    clip.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));

    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 2_592);
    assert!(pcm[0][..192].iter().all(|&sample| sample == 0.0));
    for (index, (&left, &right)) in pcm[0][192..].iter().zip(&pcm[1][192..]).enumerate() {
        assert_eq!(left, (240 + index) as f32 / 8_192.0);
        assert_eq!(right, -left);
    }
    Ok(())
}

#[test]
fn overlapping_resampled_clips_apply_gain_at_each_timeline_sample() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let a = register(
        &mut project,
        &mut sources,
        "music",
        AssetKind::Audio,
        44_100,
        8_820,
        2,
        |ch, _| {
            if ch == 0 { 0.5 } else { -0.25 }
        },
    )?;
    let b = register(
        &mut project,
        &mut sources,
        "video",
        AssetKind::Video,
        44_100,
        8_820,
        1,
        |_, _| 0.125,
    )?;
    let mut music = new_clip("music-clip", &a, 0, 0, 140_000);
    music.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Interpolation::Linear),
        Keyframe::new(100_000, 1.0, Interpolation::Linear),
    ]);
    let video_audio = new_clip("video-clip-audio", &b, 25_000, 0, 130_000);
    project.timeline.tracks.push(Arc::new(track("a", [music])));
    project
        .timeline
        .tracks
        .push(Arc::new(track("b", [video_audio])));

    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 7_440);
    for frame in [2_400, 2_401, 3_600, 4_800] {
        let gain = frame as f32 / 4_800.0;
        assert!((pcm[0][frame] - (0.5 * gain + 0.125)).abs() < 1e-4);
        assert!((pcm[1][frame] - (-0.25 * gain + 0.125)).abs() < 1e-4);
    }
    assert!(pcm[0][2_401] > pcm[0][2_400]);
    Ok(())
}

#[test]
fn split_clip_has_adjacent_absolute_sample_ranges_with_and_without_resampling() -> TestResult {
    for target_rate in [44_100, 48_000] {
        let mut project = project_at(target_rate);
        let mut sources = MemorySources::default();
        let a = register(
            &mut project,
            &mut sources,
            "ramp",
            AssetKind::Audio,
            44_100,
            4_410,
            2,
            |ch, index| {
                let sign = if ch == 0 { 1.0 } else { -1.0 };
                sign * (1_000 + index) as f32 / 8_192.0
            },
        )?;
        let mut original = new_clip("original", &a, 0, 0, 100_000);
        original.audio.micro_fade_us = 0;
        project
            .timeline
            .tracks
            .push(Arc::new(track("a", [original])));
        let unsplit = read_pcm(&project, &sources, BLOCKS)?;
        let mut boundary = ProjectEngine::new(project.clone())?;
        boundary.apply(Transaction::new(
            "Split on FFT boundary",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("original"),
                at_us: 20_000,
            }],
        ))?;
        assert_eq!(read_pcm(boundary.project(), &sources, BLOCKS)?, unsplit);
        let mut engine = ProjectEngine::new(project)?;
        engine.apply(Transaction::new(
            "Split",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("original"),
                at_us: 25_000,
            }],
        ))?;
        let pcm = assert_block_invariant(engine.project(), &sources)?;
        let split = usize::try_from(us_to_sample(25_000, target_rate))?;
        let total = usize::try_from(us_to_sample(100_000, target_rate))?;
        assert_eq!(pcm[0].len(), total);
        // Compare every sample, not just presence at the seam. Fractional 44.1 kHz
        // split must keep the same FFT history and phase as the uncut source.
        assert_eq!(pcm, unsplit);
        let mut first_only = engine.project().clone();
        Arc::make_mut(&mut first_only.timeline.tracks[0])
            .clips
            .truncate(1);
        let mut second_only = engine.project().clone();
        Arc::make_mut(&mut second_only.timeline.tracks[0])
            .clips
            .remove(0);
        let first_pcm = read_pcm(&first_only, &sources, BLOCKS)?;
        let second_pcm = read_pcm(&second_only, &sources, BLOCKS)?;
        for (channel, plane) in pcm.iter().enumerate() {
            assert_eq!(&plane[..split], first_pcm[channel]);
            assert_eq!(&plane[split..], &second_pcm[channel][split..]);
        }
        if target_rate == 44_100 {
            assert_eq!(split, 1_102);
            for (sample, &actual) in pcm[0].iter().enumerate() {
                assert_eq!(actual, (1_000 + sample) as f32 / 8_192.0);
            }
        } else {
            assert_eq!((split, total), (1_200, 4_800));
        }
    }
    Ok(())
}

#[test]
fn stereo_channel_modes_pan_and_mono_fallback() -> TestResult {
    for (mode, pan, channels, expected) in [
        (AudioChannelMode::Stereo, 0.0, 2, [0.25, 0.5]),
        (AudioChannelMode::MonoMix, 0.0, 2, [0.375, 0.375]),
        (AudioChannelMode::LeftOnly, 0.0, 2, [0.25, 0.25]),
        (AudioChannelMode::RightOnly, 0.0, 2, [0.5, 0.5]),
        (AudioChannelMode::Stereo, 0.0, 1, [0.25, 0.25]),
        (AudioChannelMode::RightOnly, 0.0, 1, [0.25, 0.25]),
        (AudioChannelMode::Stereo, -1.0, 2, [0.25, 0.0]),
        (AudioChannelMode::Stereo, 0.5, 2, [0.125, 0.5]),
    ] {
        let mut project = project_at(48_000);
        let mut sources = MemorySources::default();
        let asset = register(
            &mut project,
            &mut sources,
            "tone",
            AssetKind::Audio,
            48_000,
            480,
            channels,
            |ch, _| {
                if ch == 0 { 0.25 } else { 0.5 }
            },
        )?;
        let mut clip = new_clip("clip", &asset, 0, 0, 10_000);
        clip.audio.channel_mode = mode;
        clip.audio.pan = pan;
        project.timeline.tracks.push(Arc::new(track("a", [clip])));
        let pcm = read_pcm(&project, &sources, BLOCKS)?;
        for (ch, samples) in pcm.iter().enumerate() {
            assert_eq!(samples.len(), 480);
            assert!(
                samples.iter().all(|&sample| sample == expected[ch]),
                "{mode:?} pan {pan}, channel {ch}"
            );
        }
    }
    Ok(())
}

#[test]
fn mute_solo_and_disabled_clips_do_not_contribute_audio() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "still",
        AssetKind::Video,
        48_000,
        4_800,
        2,
        |_, _| 0.25,
    )?;
    let mut disabled = new_clip("off", &asset, 20_000, 0, 10_000);
    disabled.enabled = false;
    disabled.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    let mut on = new_clip("on", &asset, 0, 0, 10_000);
    on.audio.micro_fade_us = 0;
    let mut silent = new_clip("audio-off", &asset, 10_000, 0, 10_000);
    silent.audio.enabled = false;
    let mut audible = track("solo", [on, silent, disabled]);
    audible.solo = true;
    audible.hidden = true;
    audible.gain_db = -20.;
    let mut muted = track("muted", [new_clip("muted-clip", &asset, 0, 0, 10_000)]);
    muted.solo = true;
    muted.mute = true;
    let ordinary = track(
        "ordinary",
        [new_clip("ordinary-clip", &asset, 0, 0, 30_000)],
    );
    let mut video = track("video", [new_clip("video-clip", &asset, 0, 0, 30_000)]);
    video.kind = TrackKind::Video;
    project.timeline.tracks = [audible, muted, ordinary, video]
        .into_iter()
        .map(Arc::new)
        .collect();

    let pcm = read_pcm(&project, &sources, BLOCKS)?;
    for plane in pcm {
        assert_eq!(plane.len(), 1_440);
        assert!(
            plane[..480]
                .iter()
                .all(|&sample| (sample - 0.025).abs() < 1e-6)
        );
        assert!(plane[480..].iter().all(|&sample| sample == 0.0));
    }
    Ok(())
}

#[test]
fn explicit_fades_are_sample_exact_across_blocks() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "tone",
        AssetKind::Audio,
        48_000,
        4_800,
        1,
        |_, _| 0.5,
    )?;
    let mut clip = new_clip("faded", &asset, 0, 0, 40_000);
    clip.audio.fade_in_us = 10_000;
    clip.audio.fade_out_us = 5_000;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0][0], 0.0);
    assert_eq!(pcm[0][240], 0.25);
    assert_eq!(pcm[0][480], 0.5);
    assert_eq!(pcm[0][1800], 0.25);
    assert!((pcm[0][1919] - 0.5 / 240.0).abs() < 1e-6);
    Ok(())
}

#[test]
fn auto_micro_fade_caps_short_clips_and_overlong_manual_fades_clamp() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "tone",
        AssetKind::Audio,
        48_000,
        4_800,
        1,
        |_, _| 0.5,
    )?;
    let mut short = new_clip("short", &asset, 0, 10_000, 10_000);
    short.audio.micro_fade_us = 20_000;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [short])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 480);
    assert_eq!(pcm[0][0], 0.0);
    assert_eq!(pcm[0][120], 0.25);
    assert_eq!(pcm[0][240], 0.5);
    assert_eq!(pcm[0][360], 0.25);

    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "tone",
        AssetKind::Audio,
        48_000,
        4_800,
        1,
        |_, _| 0.5,
    )?;
    let mut manual = new_clip("manual", &asset, 0, 0, 20_000);
    manual.audio.micro_fade_us = 0;
    manual.audio.fade_in_us = 30_000;
    manual.audio.fade_out_us = 30_000;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [manual])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 960);
    assert_eq!(pcm[0][0], 0.0);
    assert_eq!(pcm[0][240], 0.25);
    assert_eq!(pcm[0][480], 0.5);
    assert_eq!(pcm[0][720], 0.25);

    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "tone",
        AssetKind::Audio,
        48_000,
        4_800,
        1,
        |_, _| 0.5,
    )?;
    let mut tail = new_clip("tail", &asset, 0, 0, 20_000);
    tail.audio.micro_fade_us = 0;
    tail.audio.fade_out_us = 30_000;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [tail])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0][0], 0.5);
    assert_eq!(pcm[0][480], 0.25);
    assert!((pcm[0][959] - 0.5 / 960.0).abs() < 1e-6);
    Ok(())
}

#[test]
fn disabled_crossfade_neighbor_falls_back_to_micro_fade() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let a = register(
        &mut project,
        &mut sources,
        "a",
        AssetKind::Audio,
        48_000,
        2_880,
        1,
        |_, _| 0.5,
    )?;
    let b = register(
        &mut project,
        &mut sources,
        "b",
        AssetKind::Audio,
        48_000,
        4_800,
        1,
        |_, _| -0.5,
    )?;
    let mut right = new_clip("right", &b, 20_000, 5_000, 20_000);
    right.enabled = false;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("left", &a, 0, 0, 20_000), right],
    )));
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(Transaction::new(
        "Crossfade",
        EditSource::Human,
        vec![EditCommand::SetProperty {
            change: PropertyChange::AudioCrossfade {
                clip_id: ClipId::from("left"),
                value: Some(AudioCrossfade {
                    next_clip_id: ClipId::from("right"),
                    duration_us: 4_000,
                    curve: CrossfadeCurve::Linear,
                }),
            },
        }],
    ))?;
    let pcm = assert_block_invariant(engine.project(), &sources)?;
    assert_eq!(pcm[0][0], 0.5);
    assert_eq!(pcm[0][720], 0.5);
    assert_eq!(pcm[0][840], 0.25);
    assert!((pcm[0][959] - 0.5 / 240.0).abs() < 1e-6);
    assert!(pcm[0][960..].iter().all(|&sample| sample == 0.0));
    Ok(())
}

#[test]
fn sanitizes_pcm_before_routing() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "nonfinite",
        AssetKind::Audio,
        48_000,
        480,
        2,
        |ch, _| {
            if ch == 0 { f32::NAN } else { f32::INFINITY }
        },
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("clip", &asset, 0, 0, 10_000)],
    )));
    let pcm = read_pcm(&project, &sources, BLOCKS)?;
    assert!(pcm.iter().flatten().all(|&sample| sample == 0.0));
    Ok(())
}

#[test]
fn nearest_sample_phase_and_bounded_sinc_for_coprime_rates() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "odd-rate",
        AssetKind::Audio,
        44_099,
        4_410,
        1,
        |_, frame| if frame == 147 { 1.0 } else { 0.0 },
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("clip", &asset, 0, 0, 95_000)],
    )));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0], pcm[1]);
    let (index, value) = pcm[0]
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
        .ok_or("missing sinc output")?;
    assert_eq!(index, 160);
    assert!(*value > 0.8);
    Ok(())
}

#[test]
fn in_out_reads_the_same_resampled_envelope_as_rendering_from_zero() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "source",
        AssetKind::Audio,
        44_100,
        132_300,
        1,
        |_, frame| ((frame as f64 * 0.0181).sin() * 0.25) as f32,
    )?;
    let mut clip = new_clip("clip", &asset, 333, 1_003, 2_300_000);
    clip.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(100, 0.4, Interpolation::Linear),
        Keyframe::new(200_000, 0.7, Interpolation::EaseInOut),
        Keyframe::new(1_900_000, 0.9, Interpolation::Linear),
    ]);
    project.timeline.tracks.push(Arc::new(track("a", [clip])));
    let full = read_pcm(&project, &sources, BLOCKS)?;
    let (start, end) = (999_987, 1_013_341);
    let range =
        usize::try_from(us_to_sample(start, 48_000))?..usize::try_from(us_to_sample(end, 48_000))?;
    let mut mixer = OfflineMixer::with_range(&project, sources.clone(), Some((start, end)))?;
    assert_eq!(mixer.total_frames(), i64::try_from(range.len())?);
    let mut left = vec![7.0; range.len() + 2];
    let mut right = left.clone();
    assert!(matches!(
        mixer.mix_into(&mut left, &mut right[..5]),
        Err(AudioError::UnequalOutputPlanes)
    ));
    let count = mixer.mix_into(&mut left, &mut right)?;
    assert_eq!(count, range.len());
    assert_eq!(left[..count], full[0][range.clone()]);
    assert_eq!(right[..count], full[1][range]);
    assert_eq!(&left[count..], &[7.0, 7.0]);
    assert_eq!(&right[count..], &[7.0, 7.0]);
    assert_eq!(mixer.mix_into(&mut left, &mut right)?, 0);
    assert!(matches!(
        OfflineMixer::with_range(&project, sources, Some((10, 5))),
        Err(AudioError::InvalidRange)
    ));
    Ok(())
}

#[test]
fn hour_long_source_is_read_in_bounded_windows_without_walking_to_in_point() -> TestResult {
    let mut project = project_at(48_000);
    let asset = register(
        &mut project,
        &mut MemorySources::default(),
        "long",
        AssetKind::Audio,
        44_100,
        1,
        1,
        |_, _| 0.25,
    )?;
    let asset_record = project
        .assets
        .get_mut(&asset)
        .ok_or("missing generated asset")?;
    Arc::make_mut(asset_record).metadata.duration_us = 3_600_000_000;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("clip", &asset, 0, 0, 3_600_000_000)],
    )));
    let provider = GeneratedSources::default();
    let mut full = OfflineMixer::new(&project, provider.clone())?;
    assert_eq!(full.next_block(16)?.channel_stride, 16);
    assert_eq!(
        *provider.requests.lock().map_err(|_| "request recorder")?,
        [(0, 1_000_000)]
    );
    let start = 3_500_000_010;
    let provider = GeneratedSources::default();
    let mut range =
        OfflineMixer::with_range(&project, provider.clone(), Some((start, start + 10_000)))?;
    let block = range.next_block(1000)?;
    assert_eq!(block.channel_stride, 480);
    assert!(block.samples.iter().all(|&x| (0.25 - x).abs() < 1e-5));
    let requests = provider.requests.lock().map_err(|_| "request recorder")?;
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].0, requests[1].0);
    assert!(
        requests
            .iter()
            .all(|&(at, length)| at >= start - 2_000_000 && length == 1_000_000)
    );
    Ok(())
}

#[test]
fn missing_media_is_silence_and_mono_pan_does_not_amplify() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let missing = register(
        &mut project,
        &mut sources,
        "offline",
        AssetKind::Audio,
        48_000,
        960,
        1,
        |_, _| 0.75,
    )?;
    Arc::make_mut(project.assets.get_mut(&missing).ok_or("missing asset")?).status =
        AssetStatus::MissingMedia;
    sources.assets.remove(&(missing.clone(), STREAM));
    let online = register(
        &mut project,
        &mut sources,
        "online",
        AssetKind::Audio,
        48_000,
        480,
        1,
        |_, _| 0.25,
    )?;
    let mut audible = new_clip("online", &online, 0, 0, 10_000);
    audible.audio.pan = -1.0;
    project.timeline.tracks = [
        track("offline", [new_clip("missing", &missing, 0, 0, 20_000)]),
        track("online", [audible]),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 960);
    assert!(pcm[0][..480].iter().all(|&x| x == 0.25));
    assert!(pcm[0][480..].iter().chain(&pcm[1]).all(|&x| x == 0.0));
    Ok(())
}

#[test]
fn malformed_unlabelled_surround_is_never_truncated() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "unlabelled",
        AssetKind::Audio,
        48_000,
        960,
        6,
        |ch, _| if ch == 2 { 0.75 } else { 0.0 },
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "a",
        [new_clip("clip", &asset, 0, 0, 10_000)],
    )));
    let mut mixer = OfflineMixer::new(&project, sources)?;
    assert!(matches!(
        mixer.next_block(1),
        Err(AudioError::UnsupportedChannelLayout { channels: 6 })
    ));
    Ok(())
}

#[test]
fn overflowing_eased_gain_saturates_without_silencing_other_tracks() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let bad = register(
        &mut project,
        &mut sources,
        "bad",
        AssetKind::Audio,
        48_000,
        960,
        1,
        |_, _| 0.5,
    )?;
    let regular = register(
        &mut project,
        &mut sources,
        "valid",
        AssetKind::Audio,
        48_000,
        960,
        1,
        |_, _| 0.125,
    )?;
    let mut loud = new_clip("eased", &bad, 0, 0, 20_000);
    loud.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(
            0,
            0.0,
            Interpolation::CubicBezier {
                x1: 0.3,
                y1: f32::MAX,
                x2: 0.7,
                y2: f32::MAX,
            },
        ),
        Keyframe::new(20_000, 16.0, Interpolation::Linear),
    ]);
    assert!(!loud.audio.volume.sample(10_000).is_finite());
    project.timeline.tracks = [
        track("regular", [new_clip("regular", &regular, 0, 0, 20_000)]),
        track("eased", [loud]),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0][480], 8.125);
    assert_eq!(pcm[1][480], 8.125);
    Ok(())
}

#[test]
fn range_can_include_a_tail_beyond_last_clip_and_start_in_empty_timeline() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "tail",
        AssetKind::Audio,
        48_000,
        480,
        1,
        |_, _| 0.5,
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("clip", &asset, 0, 0, 10_000)],
    )));
    let mut mixer = OfflineMixer::with_range(&project, sources.clone(), Some((5_000, 15_000)))?;
    let block = mixer.next_block(1000)?;
    let plane = block.channel(0).ok_or("missing plane")?;
    assert_eq!(mixer.total_frames(), 480);
    assert!(plane[..240].iter().all(|&value| value == 0.5));
    assert!(plane[240..].iter().all(|&value| value == 0.0));
    let silent = OfflineMixer::with_range(&project, sources, Some((25_000, 30_000)))?
        .next_block(usize::MAX)?;
    assert_eq!(silent.channel_stride, 240);
    assert!(silent.samples.iter().all(|&value| value == 0.0));
    Ok(())
}

#[test]
fn coprime_downsampling_range_matches_full_pcm_at_a_late_fractional_phase() -> TestResult {
    let mut project = project_at(44_099);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "sinc",
        AssetKind::Audio,
        192_000,
        215_040,
        1,
        |_, index| (index as f64 * 0.015).sin() as f32 * 0.5,
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("clip", &asset, 0, 0, 1_100_000)],
    )));
    let whole = read_pcm(&project, &sources, BLOCKS)?;
    let (start, end) = (999_101, 1_004_321);
    let mut mixer = OfflineMixer::with_range(&project, sources, Some((start, end)))?;
    let block = mixer.next_block(usize::MAX)?;
    let bounds =
        usize::try_from(us_to_sample(start, 44_099))?..usize::try_from(us_to_sample(end, 44_099))?;
    assert_eq!(block.channel(0).ok_or("missing plane")?, &whole[0][bounds]);
    assert!(block.samples.iter().any(|&value| value.abs() > 0.4));
    Ok(())
}

#[test]
fn strong_fft_downsampling_rejects_the_out_of_band_tone() -> TestResult {
    let mut project = project_at(3_000);
    let mut sources = MemorySources::default();
    let wave = |frame: usize, rate: u32, hz: f64| {
        (std::f64::consts::TAU * frame as f64 * hz / f64::from(rate)).sin() as f32
    };
    let asset = register(
        &mut project,
        &mut sources,
        "fft",
        AssetKind::Audio,
        384_000,
        153_600,
        1,
        |_, frame| 0.2 * wave(frame, 384_000, 300.0) + 0.65 * wave(frame, 384_000, 10_000.0),
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("clip", &asset, 0, 0, 400_000)],
    )));
    let pcm = assert_block_invariant(&project, &sources)?;
    for (offset, &value) in pcm[0][240..960].iter().enumerate() {
        let expected = 0.2 * wave(offset + 240, 3_000, 300.0);
        assert!(
            (value - expected).abs() < 0.018,
            "frame {offset}: {value} vs {expected}"
        );
    }
    Ok(())
}

#[test]
fn project_pcm_source_reads_across_windows_and_zero_fills_beyond_tail() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "ramp",
        AssetKind::Audio,
        48_000,
        30_000,
        2,
        |ch, index| {
            let sign = if ch == 0 { 1.0 } else { -1.0 };
            sign * (index % 1_000) as f32 / 1_000.0
        },
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("clip", &asset, 0, 0, 600_000)],
    )));
    let whole = read_pcm(&project, &sources, BLOCKS)?;
    let mut source = ProjectPcmSource::new(&project, sources)?;
    let total = source.total_frames();
    assert_eq!(total, 28_800);

    let mut read = [Vec::new(), Vec::new()];
    let mut position = 0;
    let mut block = 0;
    while position < total {
        let size = [17usize, 1_024, 2_500][block % 3];
        block += 1;
        let mut left = vec![0.0; size];
        let mut right = vec![0.0; size];
        let count = source.read_frames(position, &mut left, &mut right)?;
        assert!(count > 0);
        read[0].extend_from_slice(&left[..count]);
        read[1].extend_from_slice(&right[..count]);
        position += i64::try_from(count)?;
    }
    assert_eq!(read[0], whole[0]);
    assert_eq!(read[1], whole[1]);

    let mut left = vec![0.0; 32];
    let mut right = vec![0.0; 32];
    let start = 11_990;
    assert_eq!(source.read_frames(start, &mut left, &mut right)?, 32);
    let start_index = usize::try_from(start)?;
    assert_eq!(left, whole[0][start_index..start_index + 32]);
    assert_eq!(right, whole[1][start_index..start_index + 32]);

    let mut left = [7.0; 4];
    let mut right = [7.0; 4];
    assert_eq!(source.read_frames(total + 10, &mut left, &mut right)?, 0);
    assert_eq!(left, [0.0; 4]);
    assert_eq!(right, [0.0; 4]);
    Ok(())
}

#[test]
fn short_or_empty_window_keeps_later_source_audio_audible() -> TestResult {
    struct GappedSource;
    impl AudioSourceProvider for GappedSource {
        fn decode(
            &mut self,
            _lane: &TrackId,
            _asset: &Asset,
            _stream: u32,
            start_us: TimeUs,
            _duration_us: TimeUs,
        ) -> Result<AudioChunk, AudioError> {
            let (channel_stride, value) = match start_us {
                0 => (0, 0.0),
                1_000_000 => (400, 0.25),
                2_000_000 => (3000, 0.5),
                _ => return Err(AudioError::InvalidPcm("unexpected synthetic window")),
            };
            Ok(AudioChunk {
                sample_rate: 3000,
                channels: 1,
                start_us,
                channel_stride,
                samples: vec![value; channel_stride].into(),
            })
        }
    }

    let mut project = project_at(3000);
    let asset = register(
        &mut project,
        &mut MemorySources::default(),
        "gaps",
        AssetKind::Audio,
        3000,
        9000,
        1,
        |_, _| 0.0,
    )?;
    let mut clip = new_clip("clip", &asset, 0, 0, 2_200_000);
    clip.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));
    let mut mixer = OfflineMixer::new(&project, GappedSource)?;
    let pcm = mixer.next_block(6600)?;
    let left = pcm.channel(0).ok_or("missing gapped plane")?;
    assert_eq!(left.len(), 6600);
    assert!(left[..3000].iter().all(|&x| x == 0.0));
    assert!(left[3000..3400].iter().all(|&x| x == 0.25));
    assert!(left[3400..6000].iter().all(|&x| x == 0.0));
    assert!(left[6000..].iter().all(|&x| x == 0.5));
    assert_eq!(pcm.channel(1), Some(left));
    Ok(())
}

#[test]
fn discontinuous_cut_uses_automatic_micro_fades_and_trim_creates_a_fade() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let a = register(
        &mut project,
        &mut sources,
        "a",
        AssetKind::Audio,
        48_000,
        2400,
        1,
        |_, _| 0.5,
    )?;
    let b = register(
        &mut project,
        &mut sources,
        "b",
        AssetKind::Audio,
        48_000,
        2400,
        1,
        |_, _| -0.5,
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [
            new_clip("left", &a, 0, 0, 20_000),
            new_clip("right", &b, 20_000, 0, 20_000),
        ],
    )));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0][840], 0.25);
    assert!((pcm[0][959] - 0.5 / 240.0).abs() < 1e-6);
    assert_eq!(pcm[0][960], 0.0);
    assert_eq!(pcm[0][1080], -0.25);
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(Transaction::new(
        "Trim",
        EditSource::Human,
        vec![EditCommand::TrimClip {
            clip_id: ClipId::from("left"),
            edge: TrimEdge::Start,
            new_boundary: 5_000,
        }],
    ))?;
    let trimmed = assert_block_invariant(engine.project(), &sources)?;
    assert_eq!(trimmed[0][240], 0.0);
    assert_eq!(trimmed[0][360], 0.25);
    Ok(())
}

#[test]
fn trimming_clip_end_creates_an_automatic_micro_fade() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "tone",
        AssetKind::Audio,
        48_000,
        4_800,
        1,
        |_, _| 0.5,
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [new_clip("clip", &asset, 0, 0, 20_000)],
    )));
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(Transaction::new(
        "Trim end",
        EditSource::Human,
        vec![EditCommand::TrimClip {
            clip_id: ClipId::from("clip"),
            edge: TrimEdge::End,
            new_boundary: 15_000,
        }],
    ))?;
    let trimmed = assert_block_invariant(engine.project(), &sources)?;
    assert_eq!(trimmed[0].len(), 720);
    assert_eq!(trimmed[0][0], 0.5);
    assert_eq!(trimmed[0][480], 0.5);
    assert_eq!(trimmed[0][600], 0.25);
    assert!((trimmed[0][719] - 0.5 / 240.0).abs() < 1e-6);
    Ok(())
}

struct CrossfadeCase {
    curve: CrossfadeCurve,
    in_q1: f32,
    out_q1: f32,
    in_mid: f32,
    out_mid: f32,
    in_q3: f32,
    out_q3: f32,
}

fn assert_crossfade_case(case: &CrossfadeCase) -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let ramp = |_, frame: usize| frame as f32 * 0.0005;
    let a = register(
        &mut project,
        &mut sources,
        "a",
        AssetKind::Audio,
        48_000,
        4800,
        1,
        ramp,
    )?;
    let b = register(
        &mut project,
        &mut sources,
        "b",
        AssetKind::Audio,
        48_000,
        4800,
        1,
        ramp,
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [
            new_clip("left", &a, 0, 5_000, 20_000),
            new_clip("right", &b, 20_000, 10_000, 20_000),
        ],
    )));
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(Transaction::new(
        "Crossfade",
        EditSource::Human,
        vec![EditCommand::SetProperty {
            change: PropertyChange::AudioCrossfade {
                clip_id: ClipId::from("left"),
                value: Some(AudioCrossfade {
                    next_clip_id: ClipId::from("right"),
                    duration_us: 10_000,
                    curve: case.curve,
                }),
            },
        }],
    ))?;
    let pcm = assert_block_invariant(engine.project(), &sources)?;
    let sample = |media_frame: i64| media_frame as f32 * 0.0005;
    // Left reads media frame 240 + timeline_frame; right reads
    // timeline_frame - 480 (head handle 0..480 before its source_in).
    assert!(
        (pcm[0][720] - sample(960)).abs() < 1e-5,
        "{:?} start",
        case.curve
    );
    let expected_q1 = sample(1_080) * case.out_q1 + sample(360) * case.in_q1;
    assert!(
        (pcm[0][840] - expected_q1).abs() < 1e-5,
        "{:?} q1: {} vs {expected_q1}",
        case.curve,
        pcm[0][840]
    );
    let expected_mid = sample(1_200) * case.out_mid + sample(480) * case.in_mid;
    assert!(
        (pcm[0][960] - expected_mid).abs() < 1e-5,
        "{:?} mid: {} vs {expected_mid}",
        case.curve,
        pcm[0][960]
    );
    let expected_q3 = sample(1_320) * case.out_q3 + sample(600) * case.in_q3;
    assert!(
        (pcm[0][1_080] - expected_q3).abs() < 1e-5,
        "{:?} q3: {} vs {expected_q3}",
        case.curve,
        pcm[0][1_080]
    );
    assert!(
        (pcm[0][1_200] - sample(720)).abs() < 1e-5,
        "{:?} end",
        case.curve
    );
    engine.undo()?;
    let undone = assert_block_invariant(engine.project(), &sources)?;
    assert_eq!(undone[0][960], 0.0);
    engine.redo()?;
    assert_eq!(read_pcm(engine.project(), &sources, BLOCKS)?, pcm);
    Ok(())
}

#[test]
fn explicit_crossfade_renders_both_handles_and_undoes_cleanly() -> TestResult {
    let cases = [
        CrossfadeCase {
            curve: CrossfadeCurve::Linear,
            in_q1: 0.25,
            out_q1: 0.75,
            in_mid: 0.5,
            out_mid: 0.5,
            in_q3: 0.75,
            out_q3: 0.25,
        },
        CrossfadeCase {
            curve: CrossfadeCurve::EqualPower,
            in_q1: 0.382_683_43,
            out_q1: 0.923_879_5,
            in_mid: std::f32::consts::FRAC_1_SQRT_2,
            out_mid: std::f32::consts::FRAC_1_SQRT_2,
            in_q3: 0.923_879_5,
            out_q3: 0.382_683_43,
        },
        CrossfadeCase {
            curve: CrossfadeCurve::Exponential,
            in_q1: 8.0 / 15.0,
            out_q1: 7.0 / 15.0,
            in_mid: 0.8,
            out_mid: 0.2,
            in_q3: 14.0 / 15.0,
            out_q3: 1.0 / 15.0,
        },
    ];
    for case in &cases {
        assert_crossfade_case(case)?;
    }
    Ok(())
}

#[test]
fn crossfade_with_missing_source_handle_is_rejected_atomically() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "audio",
        AssetKind::Audio,
        48_000,
        4800,
        1,
        |_, _| 0.5,
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "audio",
        [
            new_clip("left", &asset, 0, 0, 20_000),
            new_clip("right", &asset, 20_000, 0, 20_000),
        ],
    )));
    let mut engine = ProjectEngine::new(project)?;
    let transaction = Transaction::new(
        "Bad crossfade",
        EditSource::Human,
        vec![EditCommand::SetProperty {
            change: PropertyChange::AudioCrossfade {
                clip_id: ClipId::from("left"),
                value: Some(AudioCrossfade {
                    next_clip_id: ClipId::from("right"),
                    duration_us: 10_000,
                    curve: CrossfadeCurve::Linear,
                }),
            },
        }],
    );
    assert!(engine.apply(transaction).is_err());
    assert_eq!(engine.revision(), 0);
    Ok(())
}

#[test]
fn project_playback_source_applies_live_snapshot_without_recreation() -> TestResult {
    let mut first = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut first,
        &mut sources,
        "live-tone",
        AssetKind::Audio,
        48_000,
        48_000,
        1,
        |_, frame| if frame < 24_000 { 0.25 } else { -0.5 },
    )?;
    let mut clip = new_clip("live", &tone, 0, 0, 200_000);
    clip.audio.micro_fade_us = 0;
    first
        .timeline
        .tracks
        .push(Arc::new(track("live-track", [clip])));
    let expected_first = read_pcm(&first, &sources, &[512])?;

    let mut second = first.clone();
    let mut second_clip = new_clip("live", &tone, 50_000, 0, 400_000);
    second_clip.audio.micro_fade_us = 0;
    second_clip.audio.volume = Animated::Static(0.5);
    second.timeline.tracks.clear();
    second
        .timeline
        .tracks
        .push(Arc::new(track("live-track", [second_clip])));
    let expected_second = read_pcm(&second, &sources, &[512])?;

    let mut source = ProjectPcmSource::new(&first, sources)?;
    let mut left = vec![0.0; 4_096];
    let mut right = vec![0.0; 4_096];
    let read = source.read_frames(0, &mut left, &mut right)?;
    assert_eq!(read, 4_096);
    assert_eq!(&left[..read], &expected_first[0][..read]);

    let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, second));
    source.update_project(snapshot)?;
    assert_eq!(source.total_frames(), 21_600);
    let read = source.read_frames(0, &mut left, &mut right)?;
    assert_eq!(read, 4_096);
    assert_eq!(&left[..read], &expected_second[0][..read]);
    assert_eq!(&right[..read], &expected_second[1][..read]);
    // The updated project clips only start at 50 ms; earlier frames are silent.
    assert!(left[..2_400].iter().all(|&sample| sample == 0.0));
    Ok(())
}

#[test]
fn live_audio_override_smooths_gain_and_audio_only_update_keeps_playback_stream() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "smooth-tone",
        AssetKind::Audio,
        48_000,
        96_000,
        1,
        |_, _| 0.25,
    )?;
    let mut clip = new_clip("smooth", &tone, 0, 0, 1_000_000);
    clip.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("live-track", [clip])));

    let mut source = ProjectPcmSource::new(&project, sources)?;
    let live = LiveAudioOverride::new();
    source.install_live_audio_override(live.clone());
    let mut left = vec![0.0; 512];
    let mut right = vec![0.0; 512];
    assert_eq!(source.read_frames(0, &mut left, &mut right)?, 512);
    assert!(left.iter().all(|&sample| (sample - 0.25).abs() < 1e-5));
    let last_before = left[511];
    let gain = 10_f32.powf(6.0 / 20.0);

    // +6 dB target ramps over 8 ms instead of stepping at a block boundary.
    live.set_track_gain_db(&TrackId::from("live-track"), 6.0, 0);
    let mut tail = vec![0.0; 1_024];
    let mut tail_right = vec![0.0; 1_024];
    assert_eq!(source.read_frames(512, &mut tail, &mut tail_right)?, 1_024);
    assert!(
        tail.windows(2)
            .all(|pair| (pair[1] - pair[0]).abs() < 0.002)
    );
    assert!(
        (tail[0] - last_before).abs() < 0.002,
        "first sample jumped {} -> {}",
        last_before,
        tail[0]
    );
    assert!((tail[1_023] - 0.25 * gain).abs() < 0.005);

    // Clip-volume live override uses the same per-sample smoother.
    let previous = tail[1_023];
    live.set_clip_volume(&ClipId::from("smooth"), 0.5, 0);
    assert_eq!(
        source.read_frames(1_536, &mut tail, &mut tail_right)?,
        1_024
    );
    assert!((tail[0] - previous).abs() < 0.002);
    assert!(
        tail.windows(2)
            .all(|pair| (pair[1] - pair[0]).abs() < 0.002)
    );
    assert!((tail[1_023] - 0.25 * gain * 0.5).abs() < 0.005);

    // Committing both values as an audio-only transaction must not reset the source stream.
    let mut committed = project.clone();
    Arc::make_mut(&mut committed.timeline.tracks[0]).gain_db = 6.0;
    Arc::make_mut(&mut committed.timeline.tracks[0])
        .clip_mut(0)
        .ok_or("clip")?
        .audio
        .volume = Animated::Static(0.5);
    let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, committed));
    assert_eq!(
        source.project_update_kind(&snapshot),
        ProjectUpdate::AudioParamsOnly
    );
    assert_eq!(
        source.update_project_live(snapshot)?,
        ProjectUpdate::AudioParamsOnly
    );
    let steady = tail[1_023];
    assert_eq!(source.read_frames(2_560, &mut left, &mut right)?, 512);
    assert!(left.iter().all(|&sample| (sample - steady).abs() < 1e-4));
    live.clear_all();

    // Structural edits still require re-anchoring.
    let mut moved = project.clone();
    Arc::make_mut(&mut moved.timeline.tracks[0])
        .clip_mut(0)
        .ok_or("clip")?
        .timeline_start = 48_000;
    let moved_snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(2, moved));
    assert_eq!(
        source.project_update_kind(&moved_snapshot),
        ProjectUpdate::StructuralAudio
    );
    Ok(())
}

#[test]
fn visual_only_and_out_of_window_audio_updates_skip_reanchor_and_lufs_reset() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "smooth-struct",
        AssetKind::Audio,
        48_000,
        96_000,
        1,
        |_, _| 0.25,
    )?;
    let mut early = new_clip("early", &tone, 0, 0, 200_000);
    early.audio.micro_fade_us = 0;
    let mut late = new_clip("late", &tone, 1_500_000, 0, 300_000);
    late.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [early, late])));

    let mut source = ProjectPcmSource::new(&project, sources)?;
    let mut left = vec![0.0; 512];
    let mut right = vec![0.0; 512];
    assert_eq!(source.read_frames(0, &mut left, &mut right)?, 512);
    assert!(left.iter().all(|&sample| (sample - 0.25).abs() < 1e-5));

    // A visual-only edit must not touch the audio source stream at all.
    let mut visual = project.clone();
    let mut text_track = Track::new(TrackId::from("title"), TrackKind::OverlayText, "Title");
    text_track.push_clip(Clip::new_text(
        ClipId::from("caption"),
        kerframe_core::TextClipData::plain("caption"),
        0,
        1_000_000,
    ));
    visual.push_track(text_track);
    let visual_snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, visual));
    assert_eq!(
        source.project_update_kind(&visual_snapshot),
        ProjectUpdate::VisualOnly
    );
    assert_eq!(
        source.update_project_live(visual_snapshot)?,
        ProjectUpdate::VisualOnly
    );
    assert_eq!(source.read_frames(512, &mut left, &mut right)?, 512);
    assert!(left.iter().all(|&sample| (sample - 0.25).abs() < 1e-5));

    // Moving an audio clip outside [playhead - 100 ms, playhead + 250 ms] swaps the snapshot in
    // place without requesting a renderer/clock re-anchor or dropping meter history.
    let mut moved_late = project.clone();
    Arc::make_mut(&mut moved_late.timeline.tracks[0])
        .clip_mut(1)
        .ok_or("late clip")?
        .timeline_start = 2_000_000;
    let moved_snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(2, moved_late));
    assert_eq!(
        source.project_update_kind(&moved_snapshot),
        ProjectUpdate::StructuralAudio
    );
    let playhead_us = 100_000;
    assert!(source.update_project_smooth(moved_snapshot, playhead_us)?);
    assert_eq!(source.read_frames(1_024, &mut left, &mut right)?, 512);
    assert!(
        left.windows(2)
            .all(|pair| (pair[1] - pair[0]).abs() < 0.002),
        "snapshot swap outside the playhead window must stay click-free"
    );
    assert!(left.iter().all(|&sample| (sample - 0.25).abs() < 1e-5));
    Ok(())
}

#[test]
fn in_window_structural_audio_update_crossfades_at_window_boundary() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "crossfade-tone",
        AssetKind::Audio,
        48_000,
        96_000,
        1,
        |_, _| 0.25,
    )?;
    let mut clip = new_clip("under-playhead", &tone, 0, 0, 1_000_000);
    clip.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));

    let mut source = ProjectPcmSource::new(&project, sources)?;
    let mut left = vec![0.0; 512];
    let mut right = vec![0.0; 512];
    assert_eq!(source.read_frames(0, &mut left, &mut right)?, 512);
    assert!(left.iter().all(|&sample| (sample - 0.25).abs() < 1e-5));

    let mut moved_away = project.clone();
    Arc::make_mut(&mut moved_away.timeline.tracks[0])
        .clip_mut(0)
        .ok_or("clip")?
        .timeline_start = 500_000;
    let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(1, moved_away));
    assert_eq!(
        source.project_update_kind(&snapshot),
        ProjectUpdate::StructuralAudio
    );
    // Playhead 100 ms is inside the moved clip's old interval, so the source must crossfade.
    assert!(source.update_project_smooth(snapshot, 100_000)?);
    let mut long_left = vec![0.0; 2_048];
    let mut long_right = vec![0.0; 2_048];
    assert_eq!(
        source.read_frames(512, &mut long_left, &mut long_right)?,
        2_048
    );
    assert!(
        long_left
            .windows(2)
            .all(|pair| (pair[1] - pair[0]).abs() < 0.003),
        "in-window edit must crossfade, not step at a block boundary"
    );
    assert!((long_left[0] - 0.25).abs() < 0.01);
    assert!(long_left.last().is_some_and(|sample| sample.abs() < 1e-5));
    Ok(())
}
