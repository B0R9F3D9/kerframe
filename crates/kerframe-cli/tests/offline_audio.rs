use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kerframe_audio::OfflineMixer;
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, CanvasSettings, Clip, ClipId,
    Project, Track, TrackId, TrackKind, online_asset,
};
use kerframe_session::MediaAudioSource;

static NEXT_WAV: AtomicU64 = AtomicU64::new(0);

fn temp_wav_path(prefix: &str) -> PathBuf {
    let token = NEXT_WAV.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "kerframe-{prefix}-{}-{token}.wav",
        std::process::id()
    ))
}

struct TestWav(PathBuf);

impl Drop for TestWav {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn real_44khz_wav_is_decoded_and_resampled_to_planar_48khz()
-> Result<(), Box<dyn std::error::Error>> {
    let path = temp_wav_path("test-mix");
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("wav file name")?
        .to_owned();
    let directory = std::env::temp_dir();
    let mut file = fs::File::create_new(&path)?;
    let _fixture = TestWav(path);
    let frames = 441u32;
    let data_size = frames * 4;
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data_size).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&44_100u32.to_le_bytes())?;
    file.write_all(&176_400u32.to_le_bytes())?;
    file.write_all(&4u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_size.to_le_bytes())?;
    for i in 0..frames {
        let sample = if i == 147 { 27_000i16 } else { 0 };
        file.write_all(&sample.to_le_bytes())?;
        file.write_all(&(-sample / 2).to_le_bytes())?;
    }
    drop(file);

    let asset_id = AssetId::from("impulse");
    let asset = online_asset(Asset::new(
        asset_id.clone(),
        AssetKind::Audio,
        name,
        "",
        AssetMetadata {
            duration_us: 10_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm_s16le".to_owned(),
                sample_rate: 44_100,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    // Reusing the same decoder after forward and reverse seeks must not
    // change sample boundaries, channel data or codec priming.
    let mut decoder = kerframe_media::MixerAudioDecoder::default();
    for (start, duration) in [(0, 5_000), (2_500, 4_500), (1_000, 3_000)] {
        let cold =
            kerframe_media::decode_audio_chunk_in(&asset, Some(&directory), 0, start, duration)?;
        let reused = decoder.decode(&asset, Some(&directory), 0, start, duration)?;
        assert_eq!(reused, cold);
    }
    let mut project = Project::new(CanvasSettings::default());
    project.assets.insert(asset_id.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    track.push_clip(Clip::new_media(
        ClipId::from("clip"),
        asset_id,
        0,
        0,
        10_000,
    ));
    project.timeline.tracks.push(Arc::new(track));
    let mut mixer = OfflineMixer::new(&project, MediaAudioSource::new(Some(directory)))?;
    let block = mixer.next_block(1_024)?;
    assert_eq!(block.sample_rate, 48_000);
    assert_eq!(block.channel_stride, 480);
    assert_eq!(block.samples.len(), 960);
    assert_eq!(mixer.next_block(1)?.channel_stride, 0);
    let left = block.channel(0).ok_or("missing left channel")?;
    let right = block.channel(1).ok_or("missing right channel")?;
    let (peak_frame, peak) = left
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
        .ok_or("empty resampled left channel")?;
    assert_eq!(peak_frame, 160);
    assert!(*peak > 0.65, "the compensated impulse was lost: {peak}");
    for (&l, &r) in left.iter().zip(right) {
        assert!((r + l * 0.5).abs() < 1e-6);
    }
    Ok(())
}

#[test]
fn surround_wav_keeps_center_dialogue_in_both_stereo_planes()
-> Result<(), Box<dyn std::error::Error>> {
    let path = temp_wav_path("surround");
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("wav file name")?
        .to_owned();
    let directory = std::env::temp_dir();
    let mut file = fs::File::create_new(&path)?;
    let _fixture = TestWav(path);
    let frames = 480u32;
    let data_size = frames * 12;
    file.write_all(b"RIFF")?;
    file.write_all(&(60 + data_size).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&40u32.to_le_bytes())?;
    file.write_all(&0xfffeu16.to_le_bytes())?; // WAVE_FORMAT_EXTENSIBLE
    file.write_all(&6u16.to_le_bytes())?;
    file.write_all(&48_000u32.to_le_bytes())?;
    file.write_all(&576_000u32.to_le_bytes())?;
    file.write_all(&12u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(&22u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(&0x3fu32.to_le_bytes())?; // FL FR FC LFE BL BR
    file.write_all(&[1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113])?;
    file.write_all(b"data")?;
    file.write_all(&data_size.to_le_bytes())?;
    for _ in 0..frames {
        for sample in [0i16, 0, 24_000, 0, 0, 0] {
            file.write_all(&sample.to_le_bytes())?;
        }
    }
    drop(file);
    let asset_id = AssetId::from("dialogue");
    let asset = online_asset(Asset::new(
        asset_id.clone(),
        AssetKind::Audio,
        name,
        "",
        AssetMetadata {
            duration_us: 10_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm_s16le".to_owned(),
                sample_rate: 48_000,
                channels: 6,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let dry = kerframe_media::decode_audio_chunk_in(&asset, Some(&directory), 0, 0, 10_000)?;
    assert_eq!(dry.channels, 6);
    assert!(
        dry.channel(0)
            .ok_or("missing FL")?
            .iter()
            .all(|&x| x == 0.0)
    );
    assert!(dry.channel(2).ok_or("missing FC")?.iter().all(|&x| x > 0.7));
    let mut project = Project::new(CanvasSettings::default());
    project.assets.insert(asset_id.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    track.push_clip(Clip::new_media(
        ClipId::from("dialogue"),
        asset_id,
        0,
        0,
        10_000,
    ));
    project.timeline.tracks.push(Arc::new(track));
    let mut mixer = OfflineMixer::new(&project, MediaAudioSource::new(Some(directory)))?;
    let pcm = mixer.next_block(1000)?;
    let left = pcm.channel(0).ok_or("missing FL")?;
    let right = pcm.channel(1).ok_or("missing FR")?;
    assert_eq!(left.len(), 480);
    assert_eq!(left, right);
    assert!(left.iter().all(|&sample| sample > 0.15 && sample < 0.75));
    Ok(())
}

#[test]
fn adjacent_aac_windows_retain_codec_history_and_do_not_seek()
-> Result<(), Box<dyn std::error::Error>> {
    let (directory, asset) = aac_fixture();
    let id = asset.id.clone();
    let reference =
        kerframe_media::decode_audio_chunk_in(&asset, Some(&directory), 0, 0, 3_400_000)?;
    let expected = reference.channel(0).ok_or("missing continuous AAC plane")?;
    assert!(expected.len() > 144_000);
    let mut source = kerframe_media::MixerAudioDecoder::default();
    let mut actual = Vec::new();
    for at in [0, 1_000_000, 2_000_000, 3_000_000] {
        let pcm = source.decode(
            &asset,
            Some(&directory),
            0,
            at,
            1_000_000.min(3_400_000 - at),
        )?;
        actual.extend_from_slice(pcm.channel(0).ok_or("missing windowed AAC plane")?);
    }
    assert_eq!(source.decode_stats().seeks, 0);
    assert_eq!(
        actual, expected,
        "no padding, repeated frame, or cold priming at 1/2/3 s"
    );

    let mut project = Project::new(CanvasSettings::default());
    project.assets.insert(id.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "AAC");
    let mut clip = Clip::new_media(ClipId::from("tone"), id, 0, 0, 3_400_000);
    clip.audio.micro_fade_us = 0;
    track.push_clip(clip);
    project.timeline.tracks.push(Arc::new(track));
    let mut mixer = OfflineMixer::new(&project, MediaAudioSource::new(Some(directory)))?;
    let mixed = mixer.next_block(200_000)?;
    assert_eq!(
        mixed.channel(0).ok_or("missing mixed AAC channel")?,
        expected
    );
    assert_eq!(mixed.channel(1), mixed.channel(0));
    Ok(())
}

fn aac_fixture() -> (PathBuf, Asset) {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let audio_streams = (0..2)
        .map(|stream_index| AudioStreamInfo {
            stream_index,
            codec: "aac".to_owned(),
            sample_rate: 48_000,
            channels: 1,
            language: None,
        })
        .collect();
    let asset = online_asset(Asset::new(
        AssetId::from("aac-tones"),
        AssetKind::Audio,
        "offline-tones.mp4",
        "",
        AssetMetadata {
            duration_us: 5_100_000,
            audio_streams,
            ..AssetMetadata::default()
        },
    ));
    (directory, asset)
}

#[test]
fn staggered_lanes_keep_separate_readers_for_the_same_aac_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let (directory, asset) = aac_fixture();
    let (a, b) = (TrackId::from("a"), TrackId::from("b"));
    let mut shared = kerframe_media::MixerAudioDecoder::default();
    let mut a_only = kerframe_media::MixerAudioDecoder::default();
    let mut b_only = kerframe_media::MixerAudioDecoder::default();
    let mut mixed = Vec::new();
    let mut initial_seeks = 0;
    for second in 0..3 {
        let start = second * 1_000_000;
        let left = shared.decode_for_lane(&a, &asset, Some(&directory), 0, start, 1_000_000)?;
        let right = shared.decode_for_lane(
            &b,
            &asset,
            Some(&directory),
            0,
            start + 1_000_000,
            1_000_000,
        )?;
        assert_eq!(
            left,
            a_only.decode(&asset, Some(&directory), 0, start, 1_000_000)?
        );
        assert_eq!(
            right,
            b_only.decode(&asset, Some(&directory), 0, start + 1_000_000, 1_000_000)?
        );
        mixed.extend(
            left.samples
                .iter()
                .zip(right.samples.iter())
                .map(|(&left, &right)| left + right),
        );
        let seeks = shared.decode_stats().seeks;
        if second == 0 {
            initial_seeks = seeks;
        } else {
            assert_eq!(
                seeks, initial_seeks,
                "advancing one lane forced the other lane to seek"
            );
        }
    }

    let asset_id = asset.id.clone();
    let mut project = Project::new(CanvasSettings::default());
    project.assets.insert(asset_id.clone(), Arc::new(asset));
    for (name, source_in) in [("a", 0), ("b", 1_000_000)] {
        let mut track = Track::new(TrackId::from(name), TrackKind::Audio, name);
        let mut clip = Clip::new_media(
            ClipId::from(name),
            asset_id.clone(),
            0,
            source_in,
            3_000_000,
        );
        clip.audio.micro_fade_us = 0;
        track.push_clip(clip);
        project.timeline.tracks.push(Arc::new(track));
    }
    let pcm =
        OfflineMixer::new(&project, MediaAudioSource::new(Some(directory)))?.next_block(200_000)?;
    assert_eq!(pcm.channel(0), Some(mixed.as_slice()));
    assert_eq!(pcm.channel(1), Some(mixed.as_slice()));
    Ok(())
}

#[test]
fn delayed_aac_has_a_full_silent_first_window_and_plays_after_its_start()
-> Result<(), Box<dyn std::error::Error>> {
    let (directory, asset) = aac_fixture();
    let mut decoder = kerframe_media::MixerAudioDecoder::default();
    let before = decoder.decode(&asset, Some(&directory), 1, 0, 1_000_000)?;
    let silent = before.channel(0).ok_or("missing silent plane")?;
    assert_eq!(silent.len(), 48_000);
    assert!(silent.iter().all(|&value| value == 0.0));
    let after = decoder.decode(&asset, Some(&directory), 1, 1_000_000, 1_000_000)?;
    let plane = after.channel(0).ok_or("missing delayed plane")?;
    assert!(plane[..9_600].iter().all(|&value| value == 0.0));
    assert!(plane[16_000..].iter().any(|&value| value.abs() > 0.05));
    assert_eq!(decoder.decode_stats().seeks, 0);

    let source = asset.id.clone();
    let mut project = Project::new(CanvasSettings::default());
    project.assets.insert(source.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("delayed"), TrackKind::Audio, "Delayed audio");
    let mut clip = Clip::new_media(ClipId::from("delayed"), source, 0, 0, 2_000_000);
    clip.audio.stream_index = 1;
    clip.audio.micro_fade_us = 0;
    track.push_clip(clip);
    project.timeline.tracks.push(Arc::new(track));
    let pcm =
        OfflineMixer::new(&project, MediaAudioSource::new(Some(directory)))?.next_block(96_000)?;
    let left = pcm.channel(0).ok_or("missing delayed mix")?;
    assert_eq!(&left[..48_000], silent);
    assert_eq!(&left[48_000..], plane);
    assert_eq!(pcm.channel(1), Some(left));
    Ok(())
}
