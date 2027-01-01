//! Audio decode precision, planar layout, channel and range boundary tests.

use std::error::Error;
use std::fs;

use kerframe_core::AssetKind;
use kerframe_media::{
    MediaEngine, MediaError, compute_peaks, decode_audio_chunk, load_or_compute_peaks_in_cache_dir,
    probe_file,
};

use crate::common::{TestDir, path_str, run_ffmpeg};
use crate::media_sync_audit::support::{
    TestResult, probe_asset, write_pcm16_wav, write_silence_wav,
};

#[test]
fn stereo_sine_decodes_matching_channels_and_rejects_invalid_step() -> TestResult {
    let dir = TestDir::new("audio-precision")?;
    let stereo_sine = dir.join("stereo_sine.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-filter_complex",
        "[0:a]pan=stereo|c0=c0|c1=c0[a]",
        "-map",
        "[a]",
        "-c:a",
        "pcm_s16le",
        path_str(&stereo_sine)?,
    ])?;
    let sine_asset = probe_asset(&dir, "sine-precise", &stereo_sine)?;
    let chunk = decode_audio_chunk(&sine_asset, 0, 0, 1_000_000)?;
    assert_eq!(chunk.channels, 2);
    assert_eq!(chunk.sample_rate, 48_000);
    assert!((chunk.channel_stride as i64 - 48_000).abs() <= 8);
    let left = chunk.channel(0).ok_or("missing left channel")?;
    let right = chunk.channel(1).ok_or("missing right channel")?;
    for (index, (left, right)) in left.iter().zip(right).enumerate() {
        assert!(
            (left - right).abs() <= 1e-5,
            "stereo channels differ at sample {index}: {left} vs {right}"
        );
    }
    let block = 480usize;
    for (block_index, frames) in left.chunks_exact(block).enumerate() {
        let peak = frames
            .iter()
            .fold(0.0f32, |max, sample| max.max(sample.abs()));
        assert!(
            (peak - 0.124_987).abs() <= 0.002,
            "block {block_index} peak {peak} not ~0.124987"
        );
    }

    assert!(matches!(
        compute_peaks(&sine_asset, 0, 0),
        Err(MediaError::InvalidData(_))
    ));
    assert!(matches!(
        load_or_compute_peaks_in_cache_dir(&sine_asset, None, dir.path(), 0, 0),
        Err(MediaError::InvalidData(_))
    ));
    Ok(())
}

#[test]
fn silence_peaks_are_zero_and_multitone_crossings_scale() -> TestResult {
    let dir = TestDir::new("audio-silence-multitone")?;
    let silence_wav = dir.join("silence.wav");
    write_silence_wav(&silence_wav, "1")?;
    let silence_asset = probe_asset(&dir, "silence-exact", &silence_wav)?;
    let silence_peaks = compute_peaks(&silence_asset, 0, 10)?;
    assert!(!silence_peaks.peaks.is_empty());
    assert!(
        silence_peaks
            .peaks
            .iter()
            .all(|peak| peak.min == 0.0 && peak.max == 0.0),
        "silence peaks not exact zero"
    );

    let multi = dir.join("frequencies.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=48000:duration=1",
        "-filter_complex",
        "[0:a]pan=stereo|c0=c0|c1=c0[a0];[1:a]pan=stereo|c0=c0|c1=c0[a1]",
        "-map",
        "[a0]",
        "-map",
        "[a1]",
        "-c:a",
        "pcm_s16le",
        path_str(&multi)?,
    ])?;
    let multi_asset = probe_asset(&dir, "multi-tone", &multi)?;
    assert_eq!(multi_asset.metadata.audio_streams.len(), 2);
    let index_one = multi_asset.metadata.audio_streams[0].stream_index;
    let index_two = multi_asset.metadata.audio_streams[1].stream_index;
    let crossings = |stream_index: u32| -> Result<usize, Box<dyn Error>> {
        let decoded = decode_audio_chunk(&multi_asset, stream_index, 0, 1_000_000)?;
        let left = decoded.channel(0).ok_or("missing left channel")?;
        let mut count = 0usize;
        for window in left.windows(2) {
            let rising = window[0] < 0.0 && window[1] >= 0.0;
            let falling = window[0] > 0.0 && window[1] <= 0.0;
            if rising || falling {
                count += 1;
            }
        }
        Ok(count)
    };
    let crossings_one = crossings(index_one)?;
    let crossings_two = crossings(index_two)?;
    assert!(
        (700..=1_100).contains(&crossings_one),
        "440Hz crossings {crossings_one}"
    );
    assert!(
        (1_500..=2_100).contains(&crossings_two),
        "880Hz crossings {crossings_two}"
    );
    assert!(crossings_two > crossings_one * 3 / 2);
    Ok(())
}
#[test]
fn audio_chunk_rejects_midstream_channel_and_rate_change_typed() -> TestResult {
    let dir = TestDir::new("audio-change")?;
    let first = dir.join("first.aac");
    let second = dir.join("second.aac");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-ac",
        "2",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-f",
        "adts",
        path_str(&first)?,
    ])?;
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=44100:duration=1",
        "-ac",
        "1",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-f",
        "adts",
        path_str(&second)?,
    ])?;
    let changing = dir.join("changing.aac");
    let mut bytes = fs::read(&first)?;
    bytes.extend(fs::read(&second)?);
    fs::write(&changing, bytes)?;
    let probe = probe_file(&changing)?;
    assert_eq!(probe.kind, AssetKind::Audio);
    assert_eq!(probe.metadata.audio_streams[0].sample_rate, 48_000);
    assert_eq!(probe.metadata.audio_streams[0].channels, 2);
    let asset = probe_asset(&dir, "changing-aac", &changing)?;

    let initial = decode_audio_chunk(&asset, 0, 0, 200_000)?;
    assert_eq!(initial.start_us, 0);
    assert_eq!(initial.sample_rate, 48_000);
    assert_eq!(initial.channels, 2);
    assert!(!initial.samples.is_empty());

    let result = decode_audio_chunk(&asset, 0, 0, 1_500_000);
    assert!(
        matches!(
            result,
            Err(MediaError::Decode(_))
                | Err(MediaError::InvalidData(_))
                | Err(MediaError::Unsupported(_))
        ),
        "expected typed error for mid-stream channel/rate change, got {result:?}"
    );
    Ok(())
}
#[test]
fn planar_pcm_keeps_mono_and_surround_channels_separate() -> TestResult {
    let dir = TestDir::new("audio-planes")?;
    for channels in [1u16, 6, 10] {
        let wav = dir.join(format!("channels-{channels}.wav"));
        let sample = |channel| 1_000 + 500 * channel;
        let values = (0..4_410).flat_map(|_| (0..channels).map(|ch| sample(ch as i16)));
        write_pcm16_wav(&wav, channels, 44_100, values)?;
        let asset = probe_asset(&dir, "distinct-channels", &wav)?;
        let chunk = decode_audio_chunk(&asset, 0, 0, 100_000)?;
        assert_eq!(chunk.channels, channels);
        assert_eq!(chunk.channel_stride, 4_410);
        assert_eq!(chunk.samples.len(), 4_410 * usize::from(channels));
        for ch in 0..channels {
            let plane = chunk.channel(usize::from(ch)).ok_or("missing channel")?;
            let expected = f32::from(sample(ch as i16)) / 32_768.0;
            assert!(plane.iter().all(|&value| value == expected), "channel {ch}");
        }
    }
    Ok(())
}

#[test]
fn adjacent_44khz_pcm_ranges_cover_each_sample_once() -> TestResult {
    let dir = TestDir::new("audio-adjacent-44k")?;
    let wav = dir.join("ramps.wav");
    write_pcm16_wav(
        &wav,
        2,
        44_100,
        (0..8_820i16).flat_map(|n| [1_000 + n, -2_000 - n]),
    )?;

    let asset = probe_asset(&dir, "ramps", &wav)?;
    let whole = decode_audio_chunk(&asset, 0, 0, 50_000)?;
    let first = decode_audio_chunk(&asset, 0, 0, 25_000)?;
    let second = decode_audio_chunk(&asset, 0, 25_000, 25_000)?;
    assert_eq!(whole.sample_rate, 44_100);
    assert_eq!(whole.channels, 2);
    assert_eq!(whole.channel_stride, 2_205);
    assert_eq!(whole.samples.len(), 2_205 * 2);
    assert_eq!(first.channel_stride, 1_102);
    assert_eq!(second.channel_stride, 1_103);
    assert_eq!(second.start_us, 25_000);
    assert!(whole.channel(2).is_none());
    let ramps = [(1_000i16, 1i16), (-2_000, -1)];
    for (channel, (initial, direction)) in ramps.into_iter().enumerate() {
        let plane = whole.channel(channel).ok_or("missing whole channel")?;
        assert_eq!(
            first.channel(channel).ok_or("missing first channel")?,
            &plane[..1_102]
        );
        assert_eq!(
            second.channel(channel).ok_or("missing second channel")?,
            &plane[1_102..]
        );
        for (frame, &sample) in (0..2_205i16).zip(plane) {
            assert_eq!(sample, f32::from(initial + direction * frame) / 32_768.0);
        }
    }
    Ok(())
}

#[test]
fn adjacent_44khz_seeked_ranges_and_peaks_boundaries() -> TestResult {
    let dir = TestDir::new("audio-adjacent-44k-seek")?;
    let wav = dir.join("ramps.wav");
    write_pcm16_wav(
        &wav,
        2,
        44_100,
        (0..8_820i16).flat_map(|n| [1_000 + n, -2_000 - n]),
    )?;
    let asset = probe_asset(&dir, "ramps", &wav)?;

    let engine = MediaEngine::new();
    let tiny = engine.decode_audio_chunk(&asset, 0, 150_000, 1)?;
    assert_eq!(tiny.sample_rate, 44_100);
    assert_eq!(tiny.channels, 2);
    assert_eq!(tiny.channel_stride, 0);
    assert_eq!(tiny.channel(0), Some([].as_slice()));
    assert_eq!(engine.decode_stats().seeks, 0, "empty PCM interval sought");

    let sought = engine.decode_audio_chunk(&asset, 0, 125_000, 25_000)?;
    assert!(
        engine.decode_stats().seeks > 0,
        "did not exercise a real seek"
    );
    let contiguous = decode_audio_chunk(&asset, 0, 0, 200_000)?;
    for channel in 0..2 {
        let plane = contiguous.channel(channel).ok_or("missing full channel")?;
        assert_eq!(sought.channel(channel), Some(&plane[5_512..6_615]));
    }
    let tail = decode_audio_chunk(&asset, 0, 175_000, 50_000)?;
    assert_eq!(tail.channel_stride, 1_102);

    let peaks = compute_peaks(&asset, 0, 25)?;
    assert_eq!(peaks.peaks.len(), 8);
    // .peaks retains its own v1 bin boundaries, including half-up rounding at 25 ms.
    assert_eq!(peaks.peaks[0].min, -3_102.0 / 32_768.0);
    assert_eq!(peaks.peaks[0].max, 2_102.0 / 32_768.0);
    Ok(())
}
