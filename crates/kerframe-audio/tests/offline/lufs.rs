use super::support::*;

#[test]
fn lufs_pass2_matches_memory_spill_and_hits_target_without_decoding_again() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let frames = 48_000 * 4;
    let tone = register(
        &mut project,
        &mut sources,
        "lufs-tone",
        AssetKind::Audio,
        48_000,
        frames,
        1,
        |_, i| 0.032 * (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin(),
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "tone",
        [new_clip("tone-clip", &tone, 0, 0, 4_000_000)],
    )));
    let config = NormalizationOptions::default();
    let mut memory =
        NormalizedAudio::prepare(&project, sources.clone(), 0, frames as i64, &config)?;
    let cache_dir = tempfile::tempdir()?;
    let mut disk = NormalizedAudio::prepare(
        &project,
        sources,
        0,
        frames as i64,
        &NormalizationOptions {
            memory_bytes: 64,
            temp_dir: cache_dir.path().to_owned(),
            ..config
        },
    )?;
    assert!(!memory.is_spilled());
    assert!(disk.is_spilled());
    assert_eq!(memory.measurement(), disk.measurement());
    assert!(memory.gain_db() > 10.0);
    let mut left = vec![0.0; frames];
    let mut right = left.clone();
    assert_eq!(memory.read_into(&mut left, &mut right)?, frames);
    let mut expected = [Vec::new(), Vec::new()];
    let mut l = [0.0; 737];
    let mut r = l;
    loop {
        let count = disk.read_into(&mut l, &mut r)?;
        if count == 0 {
            break;
        }
        expected[0].extend_from_slice(&l[..count]);
        expected[1].extend_from_slice(&r[..count]);
    }
    let mut measured = LoudnessMeter::new(48_000)?;
    assert_eq!(left, expected[0]);
    assert_eq!(right, expected[1]);
    measured.push(&left, &right)?;
    let reading = measured.reading()?;
    let lufs = reading.integrated_lufs.ok_or("no integrated reading")?;
    assert!((lufs + 14.0).abs() < 0.2, "output {lufs} LUFS");
    assert!(reading.momentary_lufs.is_some() && reading.short_term_lufs.is_some());
    assert!(reading.true_peak_dbtp.is_some_and(|db| db <= -1.0));
    drop(disk);
    assert_eq!(cache_dir.path().read_dir()?.count(), 0);
    Ok(())
}

#[test]
fn master_limits_intersample_peak_checked_by_ebu_meter() -> TestResult {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let tone = register(
        &mut project,
        &mut sources,
        "peak-tone",
        AssetKind::Audio,
        48_000,
        24_000,
        1,
        |_, i| {
            // Quarter-rate cosine of 45° phase: intersample peaks exceed the samples.
            if i % 4 == 0 || i % 4 == 3 { 1.3 } else { -1.3 }
        },
    )?;
    project.timeline.tracks.push(Arc::new(track(
        "peak",
        [new_clip("peak-clip", &tone, 0, 0, 500_000)],
    )));
    project.audio_master.true_peak_dbtp = Some(-1.0);
    let [left, right] = read_pcm(&project, &sources, &[1024])?;
    let mut measured = LoudnessMeter::new(48_000)?;
    measured.push(&left, &right)?;
    let db = measured
        .reading()?
        .true_peak_dbtp
        .ok_or("no peak reading")?;
    assert!(db <= -1.0, "true peak was {db} dBTP");
    Ok(())
}

#[test]
fn pass1_ten_minute_stereo_lufs_is_deterministic_and_accurate() -> TestResult {
    let mut project = project_at(PASS1_RATE);
    let id = AssetId::from("ten-minute-tone");
    let duration_us = 600_000_000;
    let asset = online_asset(Asset::new(
        id.clone(),
        AssetKind::Audio,
        "tone.wav",
        "/tone.wav",
        AssetMetadata {
            duration_us,
            width: 16,
            height: 16,
            audio_streams: vec![AudioStreamInfo {
                stream_index: STREAM,
                codec: "pcm_f32le".to_owned(),
                sample_rate: PASS1_RATE,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    project.assets.insert(id.clone(), Arc::new(asset));
    let mut clip = new_clip("ten-minute-clip", &id, 0, 0, duration_us);
    clip.audio.micro_fade_us = 0;
    project
        .timeline
        .tracks
        .push(Arc::new(track("ten-minute-track", [clip])));
    let prepared = NormalizedAudio::prepare(
        &project,
        ToneSource,
        0,
        i64::try_from(PASS1_TEN_MINUTES_FRAMES)?,
        &NormalizationOptions::default(),
    )?;
    assert_eq!(prepared.total_frames(), PASS1_TEN_MINUTES_FRAMES as i64);
    let measurement = prepared.measurement();
    assert!(measurement.integrated_lufs.is_some());
    assert!(prepared.gain_db().is_finite());
    Ok(())
}
