//! Container time-base, priming and PCM timestamp integrity tests.

use kerframe_media::{MediaEngine, decode_audio_chunk};

use crate::common::{TestDir, path_str, run_ffmpeg};
use crate::media_sync_audit::support::{
    TestResult, encode_offset_mpegts, encode_priming_mp4, first_audio_packet_pts,
    offset_mpegts_delay, probe_asset, run_ffmpeg_stdout, run_ffprobe_json, write_pcm16_wav,
};

#[test]
fn mpegts_video_pts_normalizes_to_shared_container_time_base() -> TestResult {
    let dir = TestDir::new("mpegts-offset-video")?;
    let ts = encode_offset_mpegts(&dir)?;
    let _delay_s = offset_mpegts_delay(&ts)?;
    let asset = probe_asset(&dir, "ts-offset", &ts)?;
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
    Ok(())
}

#[test]
fn mpegts_audio_chunks_follow_shared_container_time_base() -> TestResult {
    let dir = TestDir::new("mpegts-offset-audio")?;
    let ts = encode_offset_mpegts(&dir)?;
    let delay_s = offset_mpegts_delay(&ts)?;
    let asset = probe_asset(&dir, "ts-offset", &ts)?;
    let audio_index = asset.metadata.audio_streams[0].stream_index;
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
    let mp4 = encode_priming_mp4(&dir)?;
    let first_pts = first_audio_packet_pts(&mp4)?;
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
