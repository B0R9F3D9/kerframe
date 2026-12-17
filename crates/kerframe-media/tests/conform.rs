use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, online_asset};
use kerframe_media::{
    AudioConformCache, AudioStreamHub, ConformEncoding, MediaError, MixerAudioDecoder,
    prepare_audio, spawn_audio_prepare,
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("kerframe-conform-{}-{id}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn media(&self, depth: u16, duration_us: i64) -> Result<Asset, Box<dyn std::error::Error>> {
        write_wav(&self.0.join("tone.wav"), depth)?;
        Ok(online_asset(Asset::new(
            AssetId::from("tone"),
            AssetKind::Audio,
            "tone.wav",
            "",
            AssetMetadata {
                duration_us,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: format!("pcm_s{depth}le"),
                    sample_rate: 8000,
                    channels: 1,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        )))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_wav(path: &Path, depth: u16) -> Result<(), Box<dyn std::error::Error>> {
    let mut file = fs::File::create(path)?;
    let bytes = depth / 8;
    let data_len = u32::from(bytes) * 8000;
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data_len).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&8000u32.to_le_bytes())?;
    file.write_all(&(8000u32 * u32::from(bytes)).to_le_bytes())?;
    file.write_all(&bytes.to_le_bytes())?;
    file.write_all(&depth.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_len.to_le_bytes())?;
    if depth == 24 {
        for _ in 0..8000 {
            file.write_all(&[1, 0, 0x20])?;
        }
    } else {
        for _ in 0..8000 {
            file.write_all(&8192i16.to_le_bytes())?;
        }
    }
    Ok(())
}

#[test]
fn short_prepare_keeps_peaks_and_positional_pcm_and_invalidates_changed_source()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let asset = fixture.media(24, 1_000_000)?;
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    let task = spawn_audio_prepare(cache.clone(), asset.clone(), Some(fixture.0.clone()), 0, 10);
    let output = task.recv()??;
    assert!(output.conform_path.is_some());
    assert_eq!(output.peaks.peaks.len(), 100);
    let pcm = cache
        .open(&asset, Some(&fixture.0), 0)?
        .ok_or("missing Conform")?;
    assert_eq!(pcm.encoding(), ConformEncoding::F32);
    let block = pcm.read_range(123_456, 25_001)?.ok_or("missing samples")?;
    let raw = kerframe_media::decode_audio_chunk_in(&asset, Some(&fixture.0), 0, 123_456, 25_001)?;
    assert_eq!(block, raw);
    fs::OpenOptions::new()
        .append(true)
        .open(fixture.0.join("tone.wav"))?
        .write_all(&[0])?;
    assert!(cache.open(&asset, Some(&fixture.0), 0)?.is_none());
    Ok(())
}

#[test]
fn long_cache_only_marks_requested_chunks_and_preserves_a_missing_range()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let asset = fixture.media(16, 16 * 60 * 1_000_000)?;
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    let prepared = prepare_audio(&cache, &asset, Some(&fixture.0), 0, 10)?;
    assert!(prepared.conform_path.is_none());
    assert!(cache.open(&asset, Some(&fixture.0), 0)?.is_none());
    let sparse = cache.ensure_range(&asset, Some(&fixture.0), 0, 20_999_999, 300_000)?;
    assert_eq!(sparse.encoding(), ConformEncoding::I16);
    assert!(sparse.read_range(0, 50_000)?.is_none());
    let silent = sparse
        .read_range(20_999_999, 300_000)?
        .ok_or("missing marked chunk")?;
    assert!(silent.samples.iter().all(|&sample| sample == 0.0));
    let ready = cache.ensure_range(&asset, Some(&fixture.0), 0, 0, 30_000)?;
    let pcm = ready.read_range(0, 30_000)?.ok_or("missing first chunk")?;
    assert_eq!(pcm.channel_stride, 240);
    assert!(
        pcm.samples
            .iter()
            .all(|&sample| (sample - 0.25).abs() < 0.00005)
    );
    assert!(ready.read_range(10_000_000, 30_000)?.is_none());
    Ok(())
}

fn write_pcm16_wav(
    path: &Path,
    rate: u32,
    channels: u16,
    frames: usize,
    sample: impl Fn(u16, usize) -> f32,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut file = fs::File::create(path)?;
    let block_align = u32::from(channels) * 2;
    let data_len = u32::try_from(frames)?
        .checked_mul(block_align)
        .ok_or("test WAV too large")?;
    let extensible = channels > 2;
    let fmt_len: u32 = if extensible { 40 } else { 16 };
    file.write_all(b"RIFF")?;
    file.write_all(&(4u32 + (8 + fmt_len) + (8 + data_len)).to_le_bytes())?;
    file.write_all(b"WAVE")?;
    file.write_all(b"fmt ")?;
    file.write_all(&fmt_len.to_le_bytes())?;
    file.write_all(&if extensible { 0xFFFEu16 } else { 1u16 }.to_le_bytes())?;
    file.write_all(&channels.to_le_bytes())?;
    file.write_all(&rate.to_le_bytes())?;
    file.write_all(&(rate * block_align).to_le_bytes())?;
    file.write_all(&u16::try_from(block_align)?.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    if extensible {
        file.write_all(&22u16.to_le_bytes())?;
        file.write_all(&16u16.to_le_bytes())?;
        let mask: u32 = if channels == 6 {
            0x3F
        } else {
            (1u32 << channels) - 1
        };
        file.write_all(&mask.to_le_bytes())?;
        file.write_all(&[
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38,
            0x9B, 0x71,
        ])?;
    }
    file.write_all(b"data")?;
    file.write_all(&data_len.to_le_bytes())?;
    for frame in 0..frames {
        for channel in 0..channels {
            let value = (sample(channel, frame).clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            file.write_all(&value.to_le_bytes())?;
        }
    }
    Ok(())
}

fn test_asset(
    id: &str,
    file: &str,
    rate: u32,
    channels: u16,
    duration_us: i64,
) -> Result<Asset, Box<dyn std::error::Error>> {
    Ok(online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Audio,
        file,
        "",
        AssetMetadata {
            duration_us,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm_s16le".to_owned(),
                sample_rate: rate,
                channels: u32::from(channels),
                language: None,
            }],
            ..AssetMetadata::default()
        },
    )))
}

#[test]
fn stereo_conform_reads_across_chunk_boundary_and_handles_empty_ranges()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    write_pcm16_wav(
        &fixture.0.join("stereo.wav"),
        8_000,
        2,
        8_000 * 11,
        |channel, _| {
            if channel == 0 { 0.25 } else { -0.5 }
        },
    )?;
    let asset = test_asset("stereo", "stereo.wav", 8_000, 2, 11_000_000)?;
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    let prepared = prepare_audio(&cache, &asset, Some(&fixture.0), 0, 10)?;
    assert!(prepared.conform_path.is_some());
    let pcm = cache
        .open(&asset, Some(&fixture.0), 0)?
        .ok_or("missing stereo conform")?;
    assert_eq!((pcm.channels(), pcm.encoding()), (2, ConformEncoding::I16));
    assert_eq!(pcm.total_frames(), 88_000);
    let across = pcm
        .read_range(9_950_000, 150_000)?
        .ok_or("missing cross-chunk range")?;
    assert_eq!(across.channel_stride, 1_200);
    assert!(
        across
            .channel(0)
            .ok_or("missing left plane")?
            .iter()
            .all(|&sample| (sample - 0.25).abs() < 0.0001)
    );
    assert!(
        across
            .channel(1)
            .ok_or("missing right plane")?
            .iter()
            .all(|&sample| (sample + 0.5).abs() < 0.0001)
    );
    let empty = pcm.read_range(1_000_000, 0)?.ok_or("missing empty range")?;
    assert_eq!((empty.channel_stride, empty.channels), (0, 2));
    let beyond = pcm
        .read_range(12_000_000, 50_000)?
        .ok_or("missing beyond range")?;
    assert_eq!(beyond.channel_stride, 0);
    Ok(())
}

#[test]
fn multichannel_source_skips_conform_and_decodes_via_stereo_fold()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    write_pcm16_wav(
        &fixture.0.join("surround.wav"),
        8_000,
        6,
        8_000,
        |channel, _| {
            if channel < 2 { 0.25 } else { 0.0 }
        },
    )?;
    let asset = test_asset("surround", "surround.wav", 8_000, 6, 1_000_000)?;
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    let prepared = prepare_audio(&cache, &asset, Some(&fixture.0), 0, 10)?;
    assert!(prepared.conform_path.is_none());
    assert!(cache.open(&asset, Some(&fixture.0), 0)?.is_none());
    let mut decoder = MixerAudioDecoder::default();
    let folded = decoder.decode(&asset, Some(&fixture.0), 0, 0, 100_000)?;
    assert_eq!(folded.channels, 2);
    assert!(folded.channel_stride > 0);
    assert!(folded.samples.iter().all(|sample| sample.is_finite()));
    assert!(folded.samples.iter().any(|&sample| sample.abs() > 0.05));
    Ok(())
}

#[test]
fn short_prepare_records_actual_frames_for_zero_or_short_metadata()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    write_pcm16_wav(&fixture.0.join("actual.wav"), 8_000, 1, 8_000, |_, _| 0.25)?;
    let asset = test_asset("actual", "actual.wav", 8_000, 1, 0)?;
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    assert!(matches!(
        cache.ensure_range(&asset, Some(&fixture.0), 0, 0, 100_000),
        Err(MediaError::InvalidData(_))
    ));
    let prepared = prepare_audio(&cache, &asset, Some(&fixture.0), 0, 10)?;
    assert!(prepared.conform_path.is_some());
    let pcm = cache
        .open(&asset, Some(&fixture.0), 0)?
        .ok_or("missing conform with zero metadata duration")?;
    assert_eq!(pcm.total_frames(), 8_000);
    let block = pcm.read_range(0, 1_000_000)?.ok_or("missing PCM")?;
    assert_eq!(block.channel_stride, 8_000);
    assert!(
        block
            .samples
            .iter()
            .all(|&sample| (sample - 0.25).abs() < 0.0001)
    );

    let shorter = test_asset("actual", "actual.wav", 8_000, 1, 100_000)?;
    let cache = AudioConformCache::new(fixture.0.join("cache-short"));
    prepare_audio(&cache, &shorter, Some(&fixture.0), 0, 10)?;
    let pcm = cache
        .open(&shorter, Some(&fixture.0), 0)?
        .ok_or("missing conform with short metadata duration")?;
    assert_eq!(pcm.total_frames(), 8_000);
    Ok(())
}

#[test]
fn corrupt_truncated_and_foreign_conform_files_are_cache_misses()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    write_pcm16_wav(&fixture.0.join("tone.wav"), 8_000, 1, 8_000, |_, _| 0.25)?;
    let asset = test_asset("tone", "tone.wav", 8_000, 1, 1_000_000)?;
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    let prepared = prepare_audio(&cache, &asset, Some(&fixture.0), 0, 10)?;
    let path = prepared.conform_path.ok_or("missing conform path")?;

    fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(12)?;
    assert!(cache.open(&asset, Some(&fixture.0), 0)?.is_none());
    let rebuilt = cache.ensure_range(&asset, Some(&fixture.0), 0, 0, 100_000)?;
    assert!(rebuilt.read_range(0, 100_000)?.is_some());

    let mut file = fs::OpenOptions::new().write(true).open(&path)?;
    file.write_all(b"BAD!")?;
    assert!(cache.open(&asset, Some(&fixture.0), 0)?.is_none());
    prepare_audio(&cache, &asset, Some(&fixture.0), 0, 10)?;
    assert!(cache.open(&asset, Some(&fixture.0), 0)?.is_some());

    let source = fixture.0.join("tone.wav");
    let foreign = cache.cache_path(&source, 1);
    fs::copy(&path, &foreign)?;
    assert!(cache.open(&asset, Some(&fixture.0), 1)?.is_none());
    Ok(())
}

#[test]
fn lossy_aac_conform_uses_i16_and_matches_decode_within_quantization()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let media_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../kerframe-cli/tests/fixtures");
    let asset = online_asset(Asset::new(
        AssetId::from("aac"),
        AssetKind::Audio,
        "offline-tones.mp4",
        "",
        AssetMetadata {
            duration_us: 5_100_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 1,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    let prepared = prepare_audio(&cache, &asset, Some(&media_dir), 0, 10)?;
    assert!(prepared.conform_path.is_some());
    let pcm = cache
        .open(&asset, Some(&media_dir), 0)?
        .ok_or("missing AAC conform")?;
    assert_eq!(pcm.encoding(), ConformEncoding::I16);
    let block = pcm
        .read_range(123_456, 250_001)?
        .ok_or("missing AAC conform block")?;
    let raw = kerframe_media::decode_audio_chunk_in(&asset, Some(&media_dir), 0, 123_456, 250_001)?;
    assert_eq!(
        (block.sample_rate, block.channels, block.channel_stride),
        (raw.sample_rate, raw.channels, raw.channel_stride)
    );
    assert!(
        block
            .samples
            .iter()
            .zip(raw.samples.iter())
            .all(|(a, b)| (a - b).abs() < 0.0002)
    );
    Ok(())
}

#[test]
fn concurrent_prepare_ensure_and_reads_stay_consistent() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    write_pcm16_wav(&fixture.0.join("tone.wav"), 8_000, 1, 8_000, |_, _| 0.25)?;
    let asset = test_asset("tone", "tone.wav", 8_000, 1, 1_000_000)?;
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    std::thread::scope(|scope| -> Result<(), String> {
        let writer_cache = cache.clone();
        let writer_asset = asset.clone();
        let writer_dir = fixture.0.clone();
        let prepare = scope.spawn(move || -> Result<(), String> {
            for _ in 0..3 {
                prepare_audio(&writer_cache, &writer_asset, Some(&writer_dir), 0, 10)
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        });
        let ensure_cache = cache.clone();
        let ensure_asset = asset.clone();
        let ensure_dir = fixture.0.clone();
        let ensure = scope.spawn(move || -> Result<(), String> {
            for _ in 0..3 {
                ensure_cache
                    .ensure_range(&ensure_asset, Some(&ensure_dir), 0, 0, 1_000_000)
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        });
        let read_cache = cache.clone();
        let read_asset = asset.clone();
        let read_dir = fixture.0.clone();
        let reader = scope.spawn(move || -> Result<(), String> {
            for _ in 0..100 {
                if let Some(file) = read_cache
                    .open(&read_asset, Some(&read_dir), 0)
                    .map_err(|error| error.to_string())?
                    && let Some(block) = file
                        .read_range(123_456, 25_001)
                        .map_err(|error| error.to_string())?
                    && !block
                        .samples
                        .iter()
                        .all(|&sample| (sample - 0.25).abs() < 0.0001)
                {
                    return Err("concurrent read observed wrong PCM".to_owned());
                }
            }
            Ok(())
        });
        prepare.join().map_err(|_| "prepare thread panicked")??;
        ensure.join().map_err(|_| "ensure thread panicked")??;
        reader.join().map_err(|_| "reader thread panicked")??;
        Ok(())
    })?;
    let pcm = cache
        .open(&asset, Some(&fixture.0), 0)?
        .ok_or("missing final conform")?;
    assert_eq!(pcm.total_frames(), 8_000);
    Ok(())
}

#[test]
fn hub_evicts_lru_sessions_and_keeps_live_ones_usable() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    write_pcm16_wav(&fixture.0.join("tone.wav"), 8_000, 1, 8_000, |_, _| 0.25)?;
    let asset = std::sync::Arc::new(test_asset("tone", "tone.wav", 8_000, 1, 1_000_000)?);
    let hub = AudioStreamHub::new(None, Some(fixture.0.clone()))?;
    let mut sessions = Vec::new();
    for index in 0..17 {
        sessions.push(hub.session(
            std::sync::Arc::clone(&asset),
            kerframe_core::TrackId::from(format!("lane-{index}").as_str()),
            0,
        )?);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while sessions
        .iter()
        .all(kerframe_media::AudioStreamSession::is_active)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(sessions.iter().any(|session| !session.is_active()));
    let live = sessions
        .iter()
        .position(kerframe_media::AudioStreamSession::is_active)
        .ok_or("no live session")?;
    let serial = sessions[live]
        .try_request(400_000)
        .ok_or("live session rejected request")?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(ready) = sessions[live].try_ready() {
            assert_eq!(ready.serial, serial);
            let window = ready.window?;
            assert_eq!((window.start_us, window.end_us), (0, 3_400_000));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "worker timed out");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    Ok(())
}

#[test]
fn sessions_prefetch_conformed_and_raw_pcm_on_the_worker() -> Result<(), Box<dyn std::error::Error>>
{
    use kerframe_core::TrackId;
    use kerframe_media::AudioStreamHub;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let fixture = Fixture::new()?;
    let asset = Arc::new(fixture.media(24, 1_000_000)?);
    let cache = AudioConformCache::new(fixture.0.join("cache"));
    let prep = prepare_audio(&cache, &asset, Some(&fixture.0), 0, 10)?;
    assert!(prep.conform_path.is_some());
    let reference =
        kerframe_media::decode_audio_chunk_in(&asset, Some(&fixture.0), 0, 100_000, 150_000)?;
    for (cache, conformed) in [(Some(cache), true), (None, false)] {
        let hub = AudioStreamHub::new(cache, Some(fixture.0.clone()))?;
        let mut session = hub.session(Arc::clone(&asset), TrackId::from("playback"), 0)?;
        let serial = session.try_request(400_000).ok_or("rejected PCM request")?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let prepared = loop {
            if let Some(result) = session.try_ready() {
                assert_eq!(result.serial, serial);
                break result.window?;
            }
            if Instant::now() >= deadline {
                return Err("PCM worker exceeded deadline".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!((prepared.start_us, prepared.end_us), (0, 3_400_000));
        assert_eq!(prepared.conformed, conformed);
        assert_eq!(prepared.slice(100_000, 150_000), Some(reference.clone()));
    }
    Ok(())
}
