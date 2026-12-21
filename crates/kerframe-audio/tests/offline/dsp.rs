use super::support::*;

#[test]
fn clip_varispeed_preserves_absolute_phase_at_split_and_is_block_invariant() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let hz = 1000.0;
    let input_wave =
        |frame: usize| (std::f64::consts::TAU * hz * frame as f64 / 48_000.0).sin() as f32 * 0.375;
    let asset = register(
        &mut project,
        &mut sources,
        "speed",
        AssetKind::Audio,
        48_000,
        9600,
        1,
        |_, frame| input_wave(frame),
    )?;
    let mut clip = new_clip("speed", &asset, 10_000, 20_000, 75_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    clip.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 4080);
    for (i, &actual) in pcm[0][512..3800].iter().enumerate() {
        let timeline_frame = i + 512;
        assert!((actual - input_wave(timeline_frame * 2)).abs() < 3e-4);
    }
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(Transaction::new(
        "Split",
        EditSource::Human,
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("speed"),
            at_us: 45_000,
        }],
    ))?;
    assert_eq!(read_pcm(engine.project(), &sources, BLOCKS)?, pcm);
    Ok(())
}

#[test]
fn non_integer_clip_speed_has_exact_output_length_at_coprime_rates() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "coprime",
        AssetKind::Audio,
        44_099,
        4410,
        1,
        |_, _| 0.25,
    )?;
    let mut clip = new_clip("noninteger", &asset, 11_001, 15_002, 50_001);
    clip.time_remap = TimeRemap::Constant {
        speed: 1.234_567,
        reverse: false,
    };
    clip.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), usize::try_from(us_to_sample(61_002, 48_000))?);
    assert!(pcm[0][600..2700].iter().all(|&x| (x - 0.25).abs() < 0.0003));
    Ok(())
}

#[test]
fn unsupported_clip_speeds_fail_upfront_explicitly() -> TestResult {
    for (speed, frames, duration, expected) in [
        (0.000_000_4, 480, 20_000, "rate grid"),
        (200.0, 9_600, 1_000, "128x"),
    ] {
        let mut project = project_at(48_000);
        let mut sources = MemorySources::default();
        let asset = register(
            &mut project,
            &mut sources,
            "speed-error",
            AssetKind::Audio,
            48_000,
            frames,
            1,
            |_, _| 0.1,
        )?;
        let mut clip = new_clip("speed-error", &asset, 0, 0, duration);
        clip.time_remap = TimeRemap::Constant {
            speed,
            reverse: false,
        };
        project
            .timeline
            .tracks
            .push(Arc::new(track("audio", [clip])));
        assert!(matches!(
            OfflineMixer::new(&project, sources),
            Err(AudioError::Unsupported { feature, clip_id })
                if clip_id.as_str() == "speed-error" && feature.contains(expected)
        ));
    }
    Ok(())
}

#[test]
fn direct_lane_handles_matched_speed_and_rate_conversion() -> TestResult {
    for (source_rate, speed) in [(24_000_u32, 2.0_f64), (96_000, 0.5)] {
        let mut project = project_at(48_000);
        let mut sources = MemorySources::default();
        let input_wave = |frame: usize| {
            (std::f64::consts::TAU * 1_000.0 * frame as f64 / f64::from(source_rate)).sin() as f32
                * 0.375
        };
        let asset = register(
            &mut project,
            &mut sources,
            "direct",
            AssetKind::Audio,
            source_rate,
            4_800,
            1,
            |_, frame| input_wave(frame),
        )?;
        let mut clip = new_clip("direct", &asset, 0, 0, 50_000);
        clip.time_remap = TimeRemap::Constant {
            speed,
            reverse: false,
        };
        clip.audio.micro_fade_us = 0;
        project
            .timeline
            .tracks
            .push(Arc::new(track("audio", [clip])));
        let pcm = read_pcm(&project, &sources, BLOCKS)?;
        assert_eq!(pcm[0].len(), 2_400);
        for (frame, &actual) in pcm[0].iter().enumerate() {
            let expected = input_wave(frame);
            assert!(
                (actual - expected).abs() < 1e-6,
                "{source_rate} Hz @ {speed}x frame {frame}: {actual} vs {expected}"
            );
        }
        assert_eq!(pcm[1], pcm[0]);
    }
    Ok(())
}

#[test]
fn slow_motion_sinc_resampling_preserves_sine_phase() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let input_wave = |frame: usize| {
        (std::f64::consts::TAU * 1_000.0 * frame as f64 / 48_000.0).sin() as f32 * 0.375
    };
    let asset = register(
        &mut project,
        &mut sources,
        "slow",
        AssetKind::Audio,
        48_000,
        12_000,
        1,
        |_, frame| input_wave(frame),
    )?;
    let mut clip = new_clip("slow", &asset, 0, 0, 800_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 0.250_001,
        reverse: false,
    };
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));
    let pcm = read_pcm(&project, &sources, BLOCKS)?;
    assert_eq!(pcm[0].len(), 38_400);
    for frame in [512, 1_024, 8_000, 20_000, 36_000] {
        let source_position = frame as f64 * 250_001.0 / 1_000_000.0;
        let expected =
            (std::f64::consts::TAU * 1_000.0 * source_position / 48_000.0).sin() as f32 * 0.375;
        let actual = pcm[0][frame];
        assert!(
            (actual - expected).abs() < 0.005,
            "frame {frame}: {actual} vs {expected}"
        );
    }
    Ok(())
}

#[test]
fn long_timeline_varispeed_sinc_does_not_overflow() -> TestResult {
    let start = 3_600_000_000;
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "late",
        AssetKind::Audio,
        44_099,
        4_800,
        1,
        |_, frame| (std::f64::consts::TAU * 1_000.0 * frame as f64 / 44_099.0).sin() as f32 * 0.375,
    )?;
    let mut clip = new_clip("late", &asset, start, 0, 50_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 1.234_567,
        reverse: false,
    };
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));
    let mut mixer = OfflineMixer::with_range(&project, sources, Some((start, start + 50_000)))?;
    let block = mixer.next_block(usize::MAX)?;
    assert_eq!(block.channel_stride, 2_400);
    assert!(block.samples.iter().all(|sample| sample.is_finite()));
    Ok(())
}

#[test]
fn crossfade_handles_follow_keyframed_volume_and_clip_speed() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let ramp = |_, frame: usize| frame as f32 * 0.001;
    let a = register(
        &mut project,
        &mut sources,
        "a",
        AssetKind::Audio,
        24_000,
        2_400,
        1,
        ramp,
    )?;
    let b = register(
        &mut project,
        &mut sources,
        "b",
        AssetKind::Audio,
        24_000,
        2_400,
        1,
        ramp,
    )?;
    let mut left = new_clip("left", &a, 0, 5_000, 20_000);
    left.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    left.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.4, Interpolation::Linear),
        Keyframe::new(20_000, 0.8, Interpolation::Linear),
    ]);
    let mut right = new_clip("right", &b, 20_000, 10_000, 20_000);
    right.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    right.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.2, Interpolation::Linear),
        Keyframe::new(20_000, 0.6, Interpolation::Linear),
    ]);
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [left, right])));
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
                    curve: CrossfadeCurve::Linear,
                }),
            },
        }],
    ))?;
    let pcm = assert_block_invariant(engine.project(), &sources)?;
    let sample = |source_frame: i64| source_frame as f32 * 0.001;
    // With 24 kHz source, 48 kHz output and 2x speed, left reads
    // media frame 120 + timeline_frame, right reads timeline_frame - 720.
    let expected_720 = sample(840) * 0.7;
    assert!(
        (pcm[0][720] - expected_720).abs() < 1e-5,
        "frame 720: {} vs {expected_720}",
        pcm[0][720]
    );
    let expected_840 = sample(960) * 0.75 * 0.75 + sample(120) * 0.2 * 0.25;
    assert!(
        (pcm[0][840] - expected_840).abs() < 1e-5,
        "frame 840: {} vs {expected_840}",
        pcm[0][840]
    );
    let expected_960 = sample(1_080) * 0.8 * 0.5 + sample(240) * 0.2 * 0.5;
    assert!(
        (pcm[0][960] - expected_960).abs() < 1e-5,
        "frame 960: {} vs {expected_960}",
        pcm[0][960]
    );
    let expected_1080 = sample(1_200) * 0.8 * 0.25 + sample(360) * 0.25 * 0.75;
    assert!(
        (pcm[0][1_080] - expected_1080).abs() < 1e-5,
        "frame 1080: {} vs {expected_1080}",
        pcm[0][1_080]
    );
    let expected_1200 = sample(480) * 0.3;
    assert!(
        (pcm[0][1_200] - expected_1200).abs() < 1e-5,
        "frame 1200: {} vs {expected_1200}",
        pcm[0][1_200]
    );
    Ok(())
}

#[test]
fn pitch_preserved_retains_tone_and_continuous_preview_matches_offline() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "stretch-tone",
        AssetKind::Audio,
        48_000,
        96_000,
        1,
        |_, i| 0.25 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin(),
    )?;
    let mut clip = new_clip("stretch", &tone, 0, 150_000, 700_000);
    clip.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    project
        .timeline
        .tracks
        .push(Arc::new(track("pitch", [clip])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 33_600);
    let middle = &pcm[0][12_000..28_000];
    let upcrossings = middle
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    let hz = upcrossings as f32 * 48_000.0 / middle.len() as f32;
    assert!((hz - 440.0).abs() < 10.0, "fundamental: {hz} Hz");
    assert!(middle.iter().any(|&v| v.abs() > 0.15));
    let mut preview = ProjectPcmSource::new(Arc::new(project), sources)?;
    let mut left = vec![0.0; 33_600];
    let mut right = left.clone();
    for start in (0..left.len()).step_by(733) {
        let end = (start + 733).min(left.len());
        assert_eq!(
            preview.read_frames(start as i64, &mut left[start..end], &mut right[start..end])?,
            end - start
        );
    }
    assert_eq!(left, pcm[0]);
    assert_eq!(right, pcm[1]);
    Ok(())
}

#[test]
fn pitch_preserved_resampled_source_retains_tone() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "stretch-441",
        AssetKind::Audio,
        44_100,
        88_200,
        2,
        |ch, i| {
            let s = 0.25 * (std::f32::consts::TAU * 440.0 * i as f32 / 44_100.0).sin();
            if ch == 0 { s } else { -s }
        },
    )?;
    let mut clip = new_clip("stretch-441", &tone, 10_000, 150_000, 700_000);
    clip.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    clip.audio.micro_fade_us = 0;
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    project
        .timeline
        .tracks
        .push(Arc::new(track("pitch", [clip])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 34_080);
    let middle = &pcm[0][12_000..28_000];
    let upcrossings = middle
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    let hz = upcrossings as f32 * 48_000.0 / middle.len() as f32;
    assert!((hz - 440.0).abs() < 10.0, "fundamental: {hz} Hz");
    assert!(middle.iter().all(|v| v.is_finite()));
    assert!(middle.iter().any(|&v| v.abs() > 0.15));
    for (&left, &right) in pcm[0].iter().zip(&pcm[1]) {
        assert!((left + right).abs() < 1e-4, "{left} vs {right}");
    }
    Ok(())
}

#[test]
fn pitch_preserved_zero_source_in_starts_without_gap() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "zero-in",
        AssetKind::Audio,
        48_000,
        48_000,
        1,
        |_, i| 0.25 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin(),
    )?;
    let mut clip = new_clip("zero-in", &tone, 10_000, 0, 100_000);
    clip.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    clip.audio.micro_fade_us = 0;
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    project
        .timeline
        .tracks
        .push(Arc::new(track("pitch", [clip])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 5_280);
    assert!(pcm[0][..480].iter().all(|&sample| sample == 0.0));
    let startup = &pcm[0][480..2_880];
    let rms =
        (startup.iter().map(|sample| sample * sample).sum::<f32>() / startup.len() as f32).sqrt();
    assert!(rms > 0.08, "startup gap: rms {rms}");
    Ok(())
}

#[test]
fn pitch_preserved_slowdown_resampled_source_retains_tone() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "slow-pitch",
        AssetKind::Audio,
        44_100,
        88_200,
        1,
        |_, i| 0.25 * (std::f32::consts::TAU * 440.0 * i as f32 / 44_100.0).sin(),
    )?;
    let mut clip = new_clip("slow-pitch", &tone, 10_000, 0, 500_000);
    clip.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    clip.audio.micro_fade_us = 0;
    clip.time_remap = TimeRemap::Constant {
        speed: 0.5,
        reverse: false,
    };
    project
        .timeline
        .tracks
        .push(Arc::new(track("pitch", [clip])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 24_480);
    let middle = &pcm[0][8_000..16_000];
    let upcrossings = middle
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    let hz = upcrossings as f32 * 48_000.0 / middle.len() as f32;
    assert!((hz - 440.0).abs() < 10.0, "fundamental: {hz} Hz");
    assert!(middle.iter().any(|&sample| sample.abs() > 0.15));
    Ok(())
}

#[test]
fn touching_pitch_preserved_clips_have_no_gap_at_seam() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "seam-pitch",
        AssetKind::Audio,
        48_000,
        96_000,
        1,
        |_, i| 0.25 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin(),
    )?;
    let mut left = new_clip("left", &tone, 0, 0, 200_000);
    left.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    left.audio.micro_fade_us = 0;
    left.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    let mut right = new_clip("right", &tone, 200_000, 400_000, 200_000);
    right.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    right.audio.micro_fade_us = 0;
    right.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    project
        .timeline
        .tracks
        .push(Arc::new(track("pitch", [left, right])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 19_200);
    let seam = 9_600usize;
    for start in [seam - 1_000, seam - 512, seam, seam + 512] {
        let window = &pcm[0][start..start + 1_024];
        let rms =
            (window.iter().map(|sample| sample * sample).sum::<f32>() / window.len() as f32).sqrt();
        assert!(rms > 0.08, "gap at {start}: rms {rms}");
    }
    Ok(())
}
