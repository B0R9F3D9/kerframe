use std::path::Path;

use kerframe_core::{AssetId, frames::SilenceMode};
use kerframe_media::{AudioConformCache, asset_from_probe, probe_file};
use kerframe_session::control::audio::AudioAnalysis;

#[test]
fn cold_waveform_prepares_conform_and_selects_range_mipmaps()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../kerframe-cli/tests/fixtures/offline-tones.mp4");
    let asset = asset_from_probe(
        AssetId::from("tones"),
        &path,
        dir.path(),
        &probe_file(&path)?,
    );
    let audio = AudioAnalysis {
        asset: &asset,
        project_dir: None,
        cache: AudioConformCache::new(dir.path()),
    };

    assert!(audio.cache.open(&asset, None, 0)?.is_none());
    let full = audio.peaks(None, None, None, None)?;
    let range = audio.peaks(Some(15_000), Some(215_000), Some(30), Some(4))?;
    let single = audio.peaks(None, None, None, Some(1))?;

    assert!(audio.cache.open(&asset, None, 0)?.is_some());
    assert!(full.duration_us >= 5_000_000);
    assert!((500..=1000).contains(&full.peaks.len()));
    assert_eq!(full.step_ms, 10);
    assert_eq!(range.duration_us, 200_000);
    assert_eq!(range.step_ms, 80);
    assert_eq!(range.peaks.len(), 3);
    assert_eq!(single.peaks.len(), 1);
    assert_eq!(
        single.peaks[0].max,
        full.peaks.iter().map(|p| p.max).fold(0., f32::max)
    );
    assert!(
        audio
            .peaks(Some(100), Some(100), None, None)?
            .peaks
            .is_empty()
    );
    assert!(audio.peaks(None, None, Some(0), None).is_err());
    assert!(audio.peaks(None, None, None, Some(0)).is_err());
    assert!(audio.peaks(None, None, None, Some(10_001)).is_err());
    assert!(audio.peaks(Some(200), Some(100), None, None).is_err());
    assert!(audio.detect_silences(Some(10), None, None, None).is_err());

    let quiet = audio.detect_silences(Some(1), Some(0.), None, None)?;
    assert!(audio.cache.open(&asset, None, 1)?.is_some());
    assert_eq!(quiet.len(), 1);
    assert_eq!(quiet[0].0, 100_000);
    assert!(quiet[0].1 > 2_500_000);
    Ok(())
}

fn silent_wav(path: &Path, seconds: u32, channels: u16) -> std::io::Result<()> {
    let stride = channels * 2;
    let rate = 8000_u32;
    let bytes = rate * u32::from(stride);
    let len = seconds * bytes;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + len).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    wav.extend(1_u16.to_le_bytes());
    wav.extend(channels.to_le_bytes());
    wav.extend(rate.to_le_bytes());
    wav.extend(bytes.to_le_bytes());
    wav.extend(stride.to_le_bytes());
    wav.extend(16_u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(len.to_le_bytes());
    wav.resize(44 + len as usize, 0);

    std::fs::write(path, wav)
}

#[test]
fn cold_long_and_multichannel_streams_have_peaks_without_eager_conform()
-> Result<(), Box<dyn std::error::Error>> {
    for (seconds, channels) in [(901, 1), (101, 6)] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("silence.wav");
        silent_wav(&path, seconds, channels)?;
        let asset = asset_from_probe("silence".into(), &path, dir.path(), &probe_file(&path)?);
        let audio = AudioAnalysis {
            asset: &asset,
            project_dir: Some(dir.path()),
            cache: AudioConformCache::new(dir.path()),
        };

        let one = audio.peaks(Some(15_000), Some(25_000), None, Some(1))?;
        let many = audio.peaks(Some(5_000), Some(100_005_000), None, Some(10_000))?;
        let default = audio.peaks(None, None, None, None)?;

        assert_eq!(one.peaks.len(), 1);
        assert_eq!(one.step_ms, 40);
        assert_eq!(many.step_ms, 20);
        assert_eq!(many.peaks.len(), 5001);
        assert!((1..=1000).contains(&default.peaks.len()));
        assert!(audio.cache.open(&asset, Some(dir.path()), 0)?.is_none());
        assert_eq!(
            audio.detect_silences(None, None, None, None)?,
            [(100_000, i64::from(seconds) * 1_000_000 - 100_000)]
        );
    }

    Ok(())
}

#[test]
fn impulse_splits_peak_pause_but_rms_recovers_from_a_corrupt_sidecar()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("impulse.wav");
    silent_wav(&path, 1, 1)?;
    let mut wav = std::fs::read(&path)?;
    wav[8044..8046].copy_from_slice(&1638_i16.to_le_bytes());
    std::fs::write(&path, wav)?;
    let asset = asset_from_probe("impulse".into(), &path, dir.path(), &probe_file(&path)?);
    let audio = AudioAnalysis {
        asset: &asset,
        project_dir: Some(dir.path()),
        cache: AudioConformCache::new(dir.path()),
    };
    let rms = || audio.detect_silences_with_mode(SilenceMode::Rms, None, None, None, None);

    let peaks = audio.detect_silences(None, None, None, None)?;
    let sidecar =
        kerframe_media::peaks_cache_path_in_cache_dir(&dir.path().join("peaks"), &path, 0)
            .with_extension("rms");
    let bytes = std::fs::read(&sidecar)?;
    let quiet = rms()?;

    assert_eq!(peaks, [(100_000, 400_000), (610_000, 900_000)]);
    assert_eq!(quiet, [(100_000, 900_000)]);
    assert_eq!(bytes.len(), 80 + 200);
    for offset in [0, 4, 8, 12, 16, 20, 24, 32, 40, 48, 56, 64, 72] {
        let mut corrupt = bytes.clone();
        corrupt[offset] ^= 0x80;
        std::fs::write(&sidecar, corrupt)?;

        assert!(
            audio
                .cache
                .cached_rms(&asset, Some(dir.path()), 0)?
                .is_none()
        );
    }
    std::fs::write(&sidecar, &bytes[..90])?;

    assert_eq!(rms()?, quiet);
    assert_eq!(std::fs::read(&sidecar)?, bytes);
    Ok(())
}

#[test]
fn clip_peak_excludes_louder_neighbors_in_the_same_bucket() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cuts.wav");
    silent_wav(&path, 1, 1)?;
    let mut wav = std::fs::read(&path)?;
    for (frame, sample) in [
        (39, 32000_i16),
        (40, -16384),
        (90, 8192),
        (203, 4096),
        (204, -32000),
    ] {
        let offset = 44 + frame * 2;
        wav[offset..offset + 2].copy_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(&path, wav)?;
    let asset = asset_from_probe(
        AssetId::from("cuts"),
        &path,
        dir.path(),
        &probe_file(&path)?,
    );
    let audio = AudioAnalysis {
        asset: &asset,
        project_dir: None,
        cache: AudioConformCache::new(dir.path()),
    };

    let peak = audio.clip_peak(0, 5_000, 25_500)?;
    let inner = audio.clip_peak(0, 5_125, 25_500)?;
    let tail = audio.clip_peak(0, 25_000, 25_500)?;

    assert!((peak - 0.5).abs() < 1e-4, "{peak}");
    assert!((inner - 0.25).abs() < 1e-4, "{inner}");
    assert!((tail - 0.125).abs() < 1e-4, "{tail}");
    assert_eq!(audio.clip_peak(0, 30_000, 90_000)?, 0.0);
    Ok(())
}
