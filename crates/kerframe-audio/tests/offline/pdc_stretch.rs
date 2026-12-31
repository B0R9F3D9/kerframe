use super::support::*;

#[test]
fn branch_and_master_lookahead_compensate_impulses() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let source = register(
        &mut project,
        &mut sources,
        "impulse",
        AssetKind::Audio,
        48_000,
        4_800,
        1,
        |_, i| {
            if i == 1_201 || i == 4_799 { 0.125 } else { 0.0 }
        },
    )?;
    let mut delayed = track(
        "delayed",
        [new_clip("delayed-clip", &source, 0, 0, 100_000)],
    );
    delayed.audio_effects.push(AudioEffect::PeakLimiter {
        ceiling_dbfs: -1.0,
        release_ms: 80.0,
        lookahead_ms: 10,
    });
    let direct = track("dry", [new_clip("dry-clip", &source, 0, 0, 100_000)]);
    project
        .timeline
        .tracks
        .extend([Arc::new(delayed), Arc::new(direct)]);
    project.audio_master.true_peak_dbtp = Some(-1.0);
    let pcm = read_pcm(&project, &sources, &[257, 99, 1024])?;
    assert_eq!(pcm, read_pcm(&project, &sources, &[1024])?);
    let expected = (0..4_800)
        .map(|i| if i == 1_201 || i == 4_799 { 0.25 } else { 0.0 })
        .collect::<Vec<_>>();
    assert_eq!(pcm[0], expected);
    assert_eq!(pcm[1], expected);
    let mut middle = OfflineMixer::with_frame_range(&project, sources, 1_201, 2_000)?;
    assert_eq!(middle.next_block(1)?.samples, vec![0.25, 0.25]);
    Ok(())
}

#[test]
fn sidechain_follows_post_fx_and_mute_and_is_block_invariant() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let voice = register(
        &mut project,
        &mut sources,
        "voice",
        AssetKind::Audio,
        48_000,
        12_000,
        1,
        |_, _| 0.25,
    )?;
    let music = register(
        &mut project,
        &mut sources,
        "music",
        AssetKind::Audio,
        48_000,
        12_000,
        1,
        |_, _| 0.125,
    )?;
    let mut voice_clip = new_clip("vc", &voice, 0, 0, 250_000);
    voice_clip.audio.pan = -1.0;
    let mut music_clip = new_clip("mc", &music, 0, 0, 250_000);
    music_clip.audio.pan = 1.0;
    let vocal = track("vocal", [voice_clip]);
    let mut background = track("music-track", [music_clip]);
    background.ducking = Some(Ducking {
        source_track_id: vocal.id.clone(),
        threshold_db: -30.0,
        ratio: 8.0,
        attack_ms: 1.0,
        release_ms: 50.0,
    });
    project
        .timeline
        .tracks
        .extend([Arc::new(background), Arc::new(vocal)]);
    let ducks = read_pcm(&project, &sources, &[257, 1024])?;
    assert_eq!(ducks, read_pcm(&project, &sources, &[8192])?);
    assert!(ducks[1][10_000] < 0.035);
    let cv = Arc::make_mut(&mut project.timeline.tracks[1]);
    cv.audio_effects.push(AudioEffect::NoiseGate {
        threshold_db: -4.0,
        reduction_db: 100.0,
        attack_ms: 1.0,
        release_ms: 50.0,
    });
    let gated = read_pcm(&project, &sources, &[1024])?;
    assert!((gated[1][10_000] - 0.125).abs() < 1e-5);
    Arc::make_mut(&mut project.timeline.tracks[1]).mute = true;
    let muted = read_pcm(&project, &sources, &[1024])?;
    assert!(muted[0].iter().all(|&x| x == 0.0));
    assert!(muted[1].iter().all(|&x| x == 0.125));
    Ok(())
}

#[test]
fn clip_effects_run_before_fade_so_gate_does_not_choke_tail() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let asset = register(
        &mut project,
        &mut sources,
        "dc-gate",
        AssetKind::Audio,
        48_000,
        9_600,
        1,
        |_, _| 0.5,
    )?;
    let mut clip = new_clip("gated", &asset, 0, 0, 100_000);
    clip.audio.micro_fade_us = 0;
    clip.audio.fade_out_us = 50_000;
    clip.audio.effects.push(AudioEffect::NoiseGate {
        threshold_db: -14.0,
        reduction_db: 100.0,
        attack_ms: 1.0,
        release_ms: 20.0,
    });
    project
        .timeline
        .tracks
        .push(Arc::new(track("audio", [clip])));
    let pcm = assert_block_invariant(&project, &sources)?;
    assert_eq!(pcm[0].len(), 4_800);
    assert!((pcm[0][4_320] - 0.1).abs() < 1e-3, "tail {}", pcm[0][4_320]);
    assert!((pcm[0][4_799] - 0.5 / 2_400.0).abs() < 1e-4);
    Ok(())
}

#[test]
fn random_seek_with_stateful_dsp_pdc_and_varispeed_matches_continuous_render() -> TestResult {
    let (project, sources) = seek_parity_project(false)?;
    let full = read_pcm(&project, &sources, BLOCKS)?;
    assert_eq!(full[0].len(), 153_600);
    for (start_frame, length) in SEEK_RANGES {
        let (left, right) = read_seek_range(&project, &sources, start_frame, length)?;
        let mut max_error = 0.0f32;
        let mut sum_sq = 0.0f64;
        let mut tail_max = 0.0f32;
        for (frame, ((l, r), (full_l, full_r))) in left
            .iter()
            .zip(&right)
            .zip(
                full[0][start_frame..start_frame + length]
                    .iter()
                    .zip(&full[1][start_frame..start_frame + length]),
            )
            .enumerate()
        {
            let error = (l - full_l).abs().max((r - full_r).abs());
            max_error = max_error.max(error);
            sum_sq += f64::from(error).powi(2);
            if frame >= length - 2_000 {
                tail_max = tail_max.max(error);
            }
        }
        let rms = (sum_sq / length as f64).sqrt() as f32;
        assert!(
            max_error <= 1.5e-2,
            "warmup seek error {max_error} at start {start_frame}"
        );
        assert!(rms <= 6e-3, "warmup seek RMS {rms} at start {start_frame}");
        assert!(
            tail_max <= 2e-4,
            "settled seek error {tail_max} at start {start_frame}"
        );
    }
    Ok(())
}

#[test]
fn random_seek_pitch_preserved_preserves_envelope_and_pitch_with_stateful_dsp() -> TestResult {
    let (project, sources) = seek_parity_project(true)?;
    let full = read_pcm(&project, &sources, BLOCKS)?;
    assert_eq!(full[0].len(), 153_600);
    for (start_frame, length) in SEEK_RANGES {
        let (left, right) = read_seek_range(&project, &sources, start_frame, length)?;
        assert!(left.iter().chain(&right).all(|sample| sample.is_finite()));
        let window = 2_400usize;
        let mut offset = 0usize;
        while offset + window <= length {
            let rms = |samples: &[f32]| {
                (samples
                    .iter()
                    .map(|sample| f64::from(*sample).powi(2))
                    .sum::<f64>()
                    / samples.len() as f64)
                    .sqrt() as f32
            };
            let seek_left = rms(&left[offset..offset + window]);
            let seek_right = rms(&right[offset..offset + window]);
            let full_left = rms(&full[0][start_frame + offset..start_frame + offset + window]);
            let full_right = rms(&full[1][start_frame + offset..start_frame + offset + window]);
            let difference = (seek_left - full_left)
                .abs()
                .max((seek_right - full_right).abs());
            assert!(
                difference <= 2.5e-2,
                "pitch-preserved window {offset} at start {start_frame}: {} vs {} / {} vs {}",
                seek_left,
                full_left,
                seek_right,
                full_right
            );
            offset += window;
        }
        let left_slice = &left[..length];
        let full_left = &full[0][start_frame..start_frame + length];
        for hz in [180.0, 720.0] {
            let seek_tone = tone_magnitude(&project, left_slice, hz);
            let full_tone = tone_magnitude(&project, full_left, hz);
            assert!(
                (seek_tone - full_tone).abs() <= 0.01,
                "tone {hz} Hz parity at start {start_frame}: {seek_tone} vs {full_tone}"
            );
        }
        let preserved = tone_magnitude(&project, left_slice, 180.0)
            + tone_magnitude(&project, left_slice, 720.0);
        let shifted = tone_magnitude(&project, left_slice, 225.0)
            + tone_magnitude(&project, left_slice, 900.0);
        assert!(
            preserved > shifted * 4.0,
            "pitch was not preserved at start {start_frame}: {preserved} vs {shifted}"
        );
    }
    Ok(())
}

#[test]
fn forward_unity_pitch_preservation_keeps_exact_impulses_across_blocks() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let impulse = |frame| {
        if matches!(frame, 0 | 511 | 512 | 4799) {
            0.125
        } else {
            0.0
        }
    };
    let source = register(
        &mut project,
        &mut sources,
        "impulse",
        AssetKind::Audio,
        48_000,
        4800,
        1,
        |_, frame| impulse(frame),
    )?;
    let mut voice = new_clip("voice", &source, 0, 0, 100_000);
    voice.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    voice.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("voice", [voice])));

    let pcm = read_pcm(&project, &sources, &[257, 99, 1024])?;

    let expected = (0..4800).map(impulse).collect::<Vec<_>>();
    assert_eq!(pcm[0], expected);
    assert_eq!(pcm[1], expected);
    Ok(())
}
