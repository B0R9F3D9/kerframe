//! `.peaks` cache lifecycle and block boundary tests.

use std::fs;
use std::time::{Duration, SystemTime};

use kerframe_core::{AssetId, AssetKind, AssetStatus};
use kerframe_media::{
    MediaError, block_samples, compute_peaks, decode_audio_chunk,
    load_or_compute_peaks_in_cache_dir, load_peaks_cache, peaks_cache_path_for,
    peaks_cache_path_in_cache_dir, save_peaks_cache, spawn_peaks_generation_in_cache_dir,
};

use crate::common::{TestDir, path_str, run_ffmpeg};
use crate::common_extra::recv_peaks;
use crate::media_sync_audit::support::{
    TestResult, probe_asset, write_pcm16_wav, write_silence_wav, write_sine_wav,
};

#[test]
fn peaks_cache_roundtrip_shares_source_across_assets_and_rejects_offline() -> TestResult {
    let dir = TestDir::new("peaks")?;
    let sine = dir.join("sine.wav");
    write_sine_wav(&sine, 440, "1")?;
    let cache_dir = TestDir::new("peaks-sync-cache")?;
    let asset_a = probe_asset(&dir, "peaks-a", &sine)?;
    let cache_path = peaks_cache_path_in_cache_dir(cache_dir.path(), &sine, 0);
    let computed = load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 10)?;
    assert!(cache_path.is_file());
    let loaded = load_peaks_cache(&cache_path)?;
    assert_eq!(loaded.step_ms, computed.step_ms);
    assert_eq!(loaded.duration_us, computed.duration_us);
    assert_eq!(loaded.peaks, computed.peaks);
    assert!(computed.peaks.iter().any(|peak| peak.max > 0.05));

    // Same source with another asset id shares cache safely and reports its own id.
    let asset_b = {
        let mut cloned = asset_a.clone();
        cloned.id = AssetId::from("peaks-b");
        cloned
    };
    let shared = load_or_compute_peaks_in_cache_dir(&asset_b, None, cache_dir.path(), 0, 10)?;
    assert_eq!(shared.asset_id, AssetId::from("peaks-b"));
    assert_eq!(shared.peaks, computed.peaks);
    let back_to_a = load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 10)?;
    assert_eq!(back_to_a.asset_id, AssetId::from("peaks-a"));
    assert_eq!(back_to_a.peaks, computed.peaks);

    // MissingMedia with an existing cache must error, not return cached data.
    let mut offline = asset_a.clone();
    offline.status = AssetStatus::MissingMedia;
    assert!(matches!(
        load_or_compute_peaks_in_cache_dir(&offline, None, cache_dir.path(), 0, 10),
        Err(MediaError::AssetOffline(id)) if id == asset_a.id
    ));
    Ok(())
}

#[test]
fn peaks_cache_invalidates_on_overwritten_source_and_mtime() -> TestResult {
    let dir = TestDir::new("peaks-invalidate")?;
    let sine = dir.join("sine.wav");
    let silence_src = dir.join("silence_src.wav");
    write_sine_wav(&sine, 440, "1")?;
    write_silence_wav(&silence_src, "0.5")?;
    let cache_dir = TestDir::new("peaks-invalidate-cache")?;
    let asset_a = probe_asset(&dir, "peaks-a", &sine)?;
    let computed = load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 10)?;
    assert!(computed.peaks.iter().any(|peak| peak.max > 0.05));

    // Overwrite source in place with shorter silence and a deterministic mtime change.
    let silence_bytes = fs::read(&silence_src)?;
    fs::write(&sine, silence_bytes)?;
    let sine_file = fs::OpenOptions::new().write(true).open(&sine)?;
    sine_file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))?;
    drop(sine_file);
    let recomputed = load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 10)?;
    assert!(
        recomputed
            .peaks
            .iter()
            .all(|peak| peak.min == 0.0 && peak.max == 0.0),
        "silence peaks must be exact 0.0: {:?}",
        recomputed.peaks.first()
    );
    assert_ne!(recomputed, computed);
    Ok(())
}

#[test]
fn peaks_stream_cache_paths_and_peaks_are_distinct() -> TestResult {
    let dir = TestDir::new("peaks-streams")?;
    let cache_dir = TestDir::new("peaks-streams-cache")?;
    let two_streams = dir.join("two_streams.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=48000:duration=0.5",
        "-filter_complex",
        "[0:a]volume=1.0[a0];[1:a]volume=0.25[a1]",
        "-map",
        "[a0]",
        "-map",
        "[a1]",
        "-c:a",
        "pcm_s16le",
        path_str(&two_streams)?,
    ])?;
    let stream_asset = probe_asset(&dir, "two-streams", &two_streams)?;
    assert_eq!(stream_asset.metadata.audio_streams.len(), 2);
    let stream_a = stream_asset.metadata.audio_streams[0].stream_index;
    let stream_b = stream_asset.metadata.audio_streams[1].stream_index;
    let path_a = peaks_cache_path_in_cache_dir(cache_dir.path(), &two_streams, stream_a);
    let path_b = peaks_cache_path_in_cache_dir(cache_dir.path(), &two_streams, stream_b);
    assert_ne!(path_a, path_b);
    let peaks_a =
        load_or_compute_peaks_in_cache_dir(&stream_asset, None, cache_dir.path(), stream_a, 20)?;
    let peaks_b =
        load_or_compute_peaks_in_cache_dir(&stream_asset, None, cache_dir.path(), stream_b, 20)?;
    assert_ne!(peaks_a.peaks.len(), peaks_b.peaks.len());
    let max_a = peaks_a
        .peaks
        .iter()
        .fold(0.0f32, |max, peak| max.max(peak.max));
    let max_b = peaks_b
        .peaks
        .iter()
        .fold(0.0f32, |max, peak| max.max(peak.max));
    assert!(
        max_a > max_b * 2.0,
        "stream cache collision: {max_a} vs {max_b}"
    );
    assert_eq!(
        load_or_compute_peaks_in_cache_dir(&stream_asset, None, cache_dir.path(), stream_a, 20)?
            .peaks,
        peaks_a.peaks
    );
    Ok(())
}

#[test]
fn peaks_cache_write_failure_and_invalid_step_are_clean() -> TestResult {
    let dir = TestDir::new("peaks-cleanup")?;
    let sine = dir.join("sine.wav");
    write_sine_wav(&sine, 440, "1")?;
    let cache_dir = TestDir::new("peaks-cleanup-cache")?;
    let asset_a = probe_asset(&dir, "peaks-a", &sine)?;
    let computed = load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 10)?;

    // Forced write failure leaves no temp file behind.
    let blocked_dir = dir.join("blocked");
    fs::create_dir_all(&blocked_dir)?;
    let blocked_cache = blocked_dir.join("clip.peaks");
    fs::create_dir_all(&blocked_cache)?;
    assert!(save_peaks_cache(&blocked_cache, &computed).is_err());
    for entry in fs::read_dir(&blocked_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp-"), "leftover peaks temp file: {name}");
    }

    // Invalid step and worker panic paths.
    assert!(matches!(
        compute_peaks(&asset_a, 0, 0),
        Err(MediaError::InvalidData(_))
    ));
    assert!(matches!(
        load_or_compute_peaks_in_cache_dir(&asset_a, None, cache_dir.path(), 0, 0),
        Err(MediaError::InvalidData(_))
    ));
    let receiver =
        spawn_peaks_generation_in_cache_dir(asset_a, None, cache_dir.path().to_path_buf(), 0, 0);
    assert!(matches!(
        recv_peaks(&receiver),
        Err(MediaError::InvalidData(_))
    ));
    Ok(())
}
#[test]
fn peaks_below_one_sample_per_ms_contain_only_real_extrema() -> TestResult {
    let dir = TestDir::new("peaks-low-rate")?;
    let wav = dir.join("peaks-500hz.wav");
    let frames: [[i16; 2]; 4] = [
        [1_000, -4_000],
        [-1_200, 600],
        [2_000, -3_000],
        [4_500, -5_000],
    ];
    write_pcm16_wav(&wav, 2, 500, frames.into_iter().flatten())?;
    let asset = probe_asset(&dir, "500hz", &wav)?;
    let peaks = compute_peaks(&asset, 0, 1)?;
    assert_eq!(peaks.step_ms, 1);
    assert_eq!(block_samples(500, 1), 1);
    assert_eq!(peaks.duration_us, 8_000);
    assert_eq!(peaks.peaks.len(), frames.len());
    for (peak, [left, right]) in peaks.peaks.iter().zip(frames) {
        assert_eq!(peak.min, f32::from(left.min(right)) / 32_768.0);
        assert_eq!(peak.max, f32::from(left.max(right)) / 32_768.0);
    }
    Ok(())
}

#[test]
fn peaks_44khz_25ms_blocks_match_decoded_pcm_without_drift() -> TestResult {
    let dir = TestDir::new("peaks-44k")?;
    let wav = dir.join("tone44.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=44100:duration=1",
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        path_str(&wav)?,
    ])?;
    let asset = probe_asset(&dir, "tone44", &wav)?;
    let peaks = compute_peaks(&asset, 0, 25)?;
    assert_eq!(peaks.step_ms, 25);
    assert_eq!(block_samples(44_100, 25), 1_103);
    let chunk = decode_audio_chunk(&asset, 0, 0, 1_000_000)?;
    assert_eq!(chunk.start_us, 0);
    assert_eq!(chunk.sample_rate, 44_100);
    assert_eq!(chunk.channels, 2);
    let frames = chunk.channel_stride;
    assert_eq!(frames, 44_100, "44.1k sample count drift");
    let expected_blocks = 40;
    assert_eq!(
        peaks.peaks.len(),
        expected_blocks,
        "unexpected 25ms block count {}",
        peaks.peaks.len()
    );
    assert_eq!(peaks.duration_us, 1_000_000);
    let planes = [
        chunk.channel(0).ok_or("missing left channel")?,
        chunk.channel(1).ok_or("missing right channel")?,
    ];
    let boundary = |index: usize| (index * 44_100 * 25 + 500) / 1_000;
    for (index, peak) in peaks.peaks.iter().enumerate() {
        let start = boundary(index);
        let end = boundary(index + 1).min(frames);
        let mut expected_min = f32::INFINITY;
        let mut expected_max = f32::NEG_INFINITY;
        for plane in planes {
            for &sample in &plane[start..end] {
                expected_min = expected_min.min(sample);
                expected_max = expected_max.max(sample);
            }
        }
        assert!(
            (peak.min - expected_min).abs() <= 1e-6 && (peak.max - expected_max).abs() <= 1e-6,
            "block {index} drift: peak=({},{}) reference=({expected_min},{expected_max})",
            peak.min,
            peak.max
        );
        assert!(
            peak.max > 0.05 && peak.min < -0.05,
            "block {index} amplitude"
        );
    }
    Ok(())
}

#[test]
fn peaks_source_path_handles_extensionless_and_s_dot_stream_names() -> TestResult {
    let dir = TestDir::new("peaks-names")?;
    let noext = dir.join("noext");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        "-f",
        "wav",
        path_str(&noext)?,
    ])?;
    let silence = dir.join("silence.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:cl=stereo",
        "-t",
        "0.5",
        "-c:a",
        "pcm_s16le",
        path_str(&silence)?,
    ])?;
    let silence_bytes = fs::read(&silence)?;

    let asset = probe_asset(&dir, "noext-audio", &noext)?;
    assert_eq!(asset.kind, AssetKind::Audio);
    assert_eq!(asset.relative_path, "noext");
    let path0 = peaks_cache_path_for(&asset, 0)
        .ok_or_else(|| std::io::Error::other("missing noext cache path"))?;
    let path2 = peaks_cache_path_for(&asset, 2)
        .ok_or_else(|| std::io::Error::other("missing noext stream cache path"))?;
    assert!(!path0.starts_with(dir.path()));
    assert!(!path2.starts_with(dir.path()));
    assert_ne!(path0, path2);
    assert!(path0.to_string_lossy().ends_with("-s0.peaks"));
    assert!(path2.to_string_lossy().ends_with("-s2.peaks"));
    let _ = fs::remove_file(&path0);
    let _ = fs::remove_file(&path2);

    let cache_dir = dir.join("cache");
    let peaks0 = load_or_compute_peaks_in_cache_dir(&asset, Some(dir.path()), &cache_dir, 0, 10)?;
    assert!(peaks0.peaks.iter().any(|p| p.max > 0.05));
    assert!(!dir.join("noext.peaks").exists());
    let local_cache0 = peaks_cache_path_in_cache_dir(&cache_dir, &noext, 0);
    assert!(local_cache0.is_file());
    let header0 = kerframe_media::load_peaks_header(&local_cache0)?;
    assert_eq!(header0.path_hash, kerframe_media::peaks_path_hash(&noext));

    // Same cache entry handles overwriting stream cache with corrupt binary header safely.
    fs::write(&local_cache0, b"bad_binary_peaks")?;
    let recomputed0 =
        load_or_compute_peaks_in_cache_dir(&asset, Some(dir.path()), &cache_dir, 0, 10)?;
    assert_eq!(recomputed0.peaks, peaks0.peaks);

    let clip = dir.join("clip.s2");
    fs::copy(&noext, &clip)?;
    let clip_asset = probe_asset(&dir, "clip-s2", &clip)?;
    let clip_cache = peaks_cache_path_for(&clip_asset, 0)
        .ok_or_else(|| std::io::Error::other("missing clip.s2 cache path"))?;
    assert_ne!(clip_cache, path0);
    assert_ne!(
        kerframe_media::peaks_path_hash(&clip),
        kerframe_media::peaks_path_hash(&noext)
    );
    let loaded =
        load_or_compute_peaks_in_cache_dir(&clip_asset, Some(dir.path()), &cache_dir, 0, 10)?;
    assert!(loaded.peaks.iter().any(|p| p.max > 0.05));
    assert!(!dir.join("clip.s2.peaks").exists());

    fs::write(&clip, &silence_bytes)?;
    let clip_file = fs::OpenOptions::new().write(true).open(&clip)?;
    clip_file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))?;
    drop(clip_file);
    let refreshed =
        load_or_compute_peaks_in_cache_dir(&clip_asset, Some(dir.path()), &cache_dir, 0, 10)?;
    assert!(
        refreshed
            .peaks
            .iter()
            .all(|peak| peak.min == 0.0 && peak.max == 0.0),
        "stale clip.s2 cache was not invalidated"
    );
    for entry in fs::read_dir(&cache_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp-"), "leftover peaks temp file: {name}");
    }
    Ok(())
}
