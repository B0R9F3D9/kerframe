use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use kerframe_audio::{
    AudioChunk, AudioError, AudioSourceProvider, LiveAudioOverride, LoudnessMeter,
    NormalizationOptions, NormalizedAudio, OfflineMixer, PlaybackSource, ProjectPcmSource,
    ProjectUpdate,
};
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, AudioChannelMode,
    AudioCrossfade, AudioEffect, AudioStreamInfo, AudioTimeStretch, CanvasSettings, Clip, ClipId,
    CrossfadeCurve, Ducking, EditCommand, EditSource, Interpolation, Keyframe, Project,
    ProjectEngine, PropertyChange, TimeRemap, TimeUs, Track, TrackId, TrackKind, Transaction,
    TrimEdge, online_asset, round_i128, us_to_sample,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const STREAM: u32 = 7;
const BLOCKS: &[usize] = &[1, 17, 128, 513, 1_024, 137, 512];

#[derive(Clone, Default)]
struct MemorySources {
    assets: BTreeMap<(AssetId, u32), AudioChunk>,
}

impl AudioSourceProvider for MemorySources {
    fn decode(
        &mut self,
        _lane: &TrackId,
        asset: &Asset,
        stream_index: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        let source =
            self.assets
                .get(&(asset.id.clone(), stream_index))
                .ok_or(AudioError::InvalidPcm(
                    "fake source or selected stream not found",
                ))?;
        let frame = |us| {
            usize::try_from(us_to_sample(us, source.sample_rate))
                .map(|frame| frame.min(source.channel_stride))
                .map_err(|_| AudioError::SizeOverflow)
        };
        let start = frame(start_us)?;
        let end = frame(start_us + duration_us)?;
        let mut samples = Vec::new();
        for channel in 0..source.channels {
            let plane = source
                .channel(usize::from(channel))
                .ok_or(AudioError::InvalidPcm("missing fake source plane"))?;
            samples.extend_from_slice(&plane[start..end]);
        }
        Ok(AudioChunk {
            sample_rate: source.sample_rate,
            channels: source.channels,
            samples: samples.into(),
            channel_stride: end - start,
            start_us,
        })
    }
}

fn project_at(rate: u32) -> Project {
    Project::new(CanvasSettings {
        sample_rate: rate,
        ..CanvasSettings::default()
    })
}

fn register(
    project: &mut Project,
    sources: &mut MemorySources,
    id: &str,
    kind: AssetKind,
    rate: u32,
    frames: usize,
    channels: u16,
    sample: impl Fn(u16, usize) -> f32,
) -> TestResult<AssetId> {
    let id = AssetId::from(id);
    let duration = round_i128(frames as i128 * 1_000_000, i128::from(rate));
    let asset = online_asset(Asset::new(
        id.clone(),
        kind,
        "fake.wav",
        "/fake.wav",
        AssetMetadata {
            duration_us: TimeUs::try_from(duration)?,
            width: 16,
            height: 16,
            audio_streams: vec![AudioStreamInfo {
                stream_index: STREAM,
                codec: "pcm_f32le".to_owned(),
                sample_rate: rate,
                channels: u32::from(channels),
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut data = Vec::new();
    for ch in 0..channels {
        data.extend((0..frames).map(|index| sample(ch, index)));
    }
    project.assets.insert(id.clone(), Arc::new(asset));
    sources.assets.insert(
        (id.clone(), STREAM),
        AudioChunk {
            sample_rate: rate,
            channels,
            samples: data.into(),
            channel_stride: frames,
            start_us: 0,
        },
    );
    Ok(id)
}

fn new_clip(
    id: &str,
    asset_id: &AssetId,
    start: TimeUs,
    source_in: TimeUs,
    duration: TimeUs,
) -> Clip {
    let mut clip = Clip::new_media(
        ClipId::from(id),
        asset_id.clone(),
        start,
        source_in,
        duration,
    );
    clip.audio.stream_index = STREAM;
    clip
}

fn track(id: &str, clips: impl IntoIterator<Item = Clip>) -> Track {
    let mut track = Track::new(TrackId::from(id), TrackKind::Audio, id);
    for clip in clips {
        track.push_clip(clip);
    }
    track
}

fn read_pcm(
    project: &Project,
    sources: &MemorySources,
    block_sizes: &[usize],
) -> TestResult<[Vec<f32>; 2]> {
    let mut mixer = OfflineMixer::new(project, sources.clone())?;
    let mut planes = [Vec::new(), Vec::new()];
    assert_eq!(mixer.next_block(0)?.channel_stride, 0);
    for &size in block_sizes.iter().cycle() {
        let block = mixer.next_block(size)?;
        assert_eq!(block.sample_rate, project.canvas.sample_rate);
        assert_eq!(block.samples.len(), block.channel_stride * 2);
        if block.channel_stride == 0 {
            break;
        }
        for (ch, out) in planes.iter_mut().enumerate() {
            out.extend_from_slice(block.channel(ch).ok_or("missing stereo plane")?);
        }
    }
    assert_eq!(i64::try_from(planes[0].len())?, mixer.total_frames());
    assert_eq!(planes[0].len(), planes[1].len());
    Ok(planes)
}

fn assert_block_invariant(project: &Project, sources: &MemorySources) -> TestResult<[Vec<f32>; 2]> {
    let whole = read_pcm(project, sources, &[usize::MAX])?;
    let parts = read_pcm(project, sources, BLOCKS)?;
    for (ch, (one, many)) in whole.iter().zip(&parts).enumerate() {
        assert_eq!(one.len(), many.len());
        for (n, (&one, &many)) in one.iter().zip(many).enumerate() {
            assert_eq!(one.to_bits(), many.to_bits(), "channel {ch}, frame {n}");
        }
    }
    Ok(whole)
}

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
    let mut audible = track("solo", [on, disabled]);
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

#[derive(Clone, Default)]
struct GeneratedSources {
    requests: Arc<Mutex<Vec<(TimeUs, TimeUs)>>>,
}

impl AudioSourceProvider for GeneratedSources {
    fn decode(
        &mut self,
        _lane: &TrackId,
        _asset: &Asset,
        _stream: u32,
        start: TimeUs,
        duration: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        self.requests
            .lock()
            .map_err(|_| AudioError::InvalidPcm("test recorder is poisoned"))?
            .push((start, duration));
        if duration > 1_000_000 {
            return Err(AudioError::InvalidPcm(
                "test provider forbids whole-clip reads",
            ));
        }
        let count =
            usize::try_from(us_to_sample(start + duration, 44_100) - us_to_sample(start, 44_100))
                .map_err(|_| AudioError::SizeOverflow)?;
        Ok(AudioChunk {
            sample_rate: 44_100,
            channels: 1,
            samples: vec![0.25; count].into(),
            channel_stride: count,
            start_us: start,
        })
    }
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
    let mut source = ProjectPcmSource::new(Arc::new(project), sources)?;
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

#[test]
fn explicit_crossfade_renders_both_handles_and_undoes_cleanly() -> TestResult {
    let cases = [
        (
            CrossfadeCurve::Linear,
            0.25_f32,
            0.75_f32,
            0.5_f32,
            0.5_f32,
            0.75_f32,
            0.25_f32,
        ),
        (
            CrossfadeCurve::EqualPower,
            0.382_683_43,
            0.923_879_5,
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
            0.923_879_5,
            0.382_683_43,
        ),
        (
            CrossfadeCurve::Exponential,
            8.0 / 15.0,
            7.0 / 15.0,
            0.8,
            0.2,
            14.0 / 15.0,
            1.0 / 15.0,
        ),
    ];
    for (curve, in_q1, out_q1, in_mid, out_mid, in_q3, out_q3) in cases {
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
                        curve,
                    }),
                },
            }],
        ))?;
        let pcm = assert_block_invariant(engine.project(), &sources)?;
        let sample = |media_frame: i64| media_frame as f32 * 0.0005;
        // Left reads media frame 240 + timeline_frame; right reads
        // timeline_frame - 480 (head handle 0..480 before its source_in).
        assert!((pcm[0][720] - sample(960)).abs() < 1e-5, "{curve:?} start");
        let expected_q1 = sample(1_080) * out_q1 + sample(360) * in_q1;
        assert!(
            (pcm[0][840] - expected_q1).abs() < 1e-5,
            "{curve:?} q1: {} vs {expected_q1}",
            pcm[0][840]
        );
        let expected_mid = sample(1_200) * out_mid + sample(480) * in_mid;
        assert!(
            (pcm[0][960] - expected_mid).abs() < 1e-5,
            "{curve:?} mid: {} vs {expected_mid}",
            pcm[0][960]
        );
        let expected_q3 = sample(1_320) * out_q3 + sample(600) * in_q3;
        assert!(
            (pcm[0][1_080] - expected_q3).abs() < 1e-5,
            "{curve:?} q3: {} vs {expected_q3}",
            pcm[0][1_080]
        );
        assert!((pcm[0][1_200] - sample(720)).abs() < 1e-5, "{curve:?} end");
        engine.undo()?;
        let undone = assert_block_invariant(engine.project(), &sources)?;
        assert_eq!(undone[0][960], 0.0);
        engine.redo()?;
        assert_eq!(read_pcm(engine.project(), &sources, BLOCKS)?, pcm);
    }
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

fn seek_parity_project(pitch_preserved: bool) -> TestResult<(Project, MemorySources)> {
    let mut project = project_at(48_000);
    let mut sources = MemorySources::default();
    let voice = register(
        &mut project,
        &mut sources,
        "seek-voice",
        AssetKind::Audio,
        48_000,
        300_000,
        1,
        |_, frame| {
            let t = frame as f64 / 48_000.0;
            let tone = (std::f64::consts::TAU * 180.0 * t).sin() * 0.22
                + (std::f64::consts::TAU * 720.0 * t).sin() * 0.08;
            let envelope = if ((frame / 7_000) % 3) == 0 {
                0.35
            } else {
                1.0
            };
            (tone * envelope) as f32
        },
    )?;
    let music = register(
        &mut project,
        &mut sources,
        "seek-music",
        AssetKind::Audio,
        48_000,
        300_000,
        2,
        |channel, frame| {
            let t = frame as f64 / 48_000.0;
            let hz = if channel == 0 { 330.0 } else { 440.0 };
            let tone = (std::f64::consts::TAU * hz * t).sin() * 0.20;
            let pulse = 0.08 * ((std::f64::consts::TAU * 2.5 * t).sin() > 0.0) as u8 as f64;
            (tone + pulse) as f32
        },
    )?;
    let mut voice_clip = new_clip("seek-voice-clip", &voice, 100_000, 150_000, 3_000_000);
    voice_clip.audio.time_stretch = if pitch_preserved {
        AudioTimeStretch::PitchPreserved
    } else {
        AudioTimeStretch::Varispeed
    };
    voice_clip.time_remap = TimeRemap::Constant {
        speed: 1.25,
        reverse: false,
    };
    let mut voice_track = track("seek-voice-track", [voice_clip]);
    voice_track.audio_effects = vec![
        AudioEffect::Eq3Band {
            low_db: 2.5,
            mid_db: -1.5,
            high_db: 1.0,
        },
        AudioEffect::Compressor {
            threshold_db: -24.0,
            ratio: 4.0,
            attack_ms: 5.0,
            release_ms: 80.0,
        },
        AudioEffect::NoiseGate {
            threshold_db: -46.0,
            reduction_db: 36.0,
            attack_ms: 2.0,
            release_ms: 60.0,
        },
        AudioEffect::PeakLimiter {
            ceiling_dbfs: -2.0,
            release_ms: 100.0,
            lookahead_ms: 5,
        },
    ];
    let mut music_clip = new_clip("seek-music-clip", &music, 0, 50_000, 3_200_000);
    music_clip.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.35, Interpolation::Linear),
        Keyframe::new(1_200_000, 0.85, Interpolation::EaseInOut),
        Keyframe::new(3_200_000, 0.55, Interpolation::Linear),
    ]);
    let mut music_track = track("seek-music-track", [music_clip]);
    music_track.audio_effects = vec![
        AudioEffect::Eq3Band {
            low_db: -1.0,
            mid_db: 1.5,
            high_db: -1.0,
        },
        AudioEffect::Compressor {
            threshold_db: -18.0,
            ratio: 3.0,
            attack_ms: 8.0,
            release_ms: 90.0,
        },
    ];
    music_track.ducking = Some(Ducking {
        source_track_id: TrackId::from("seek-voice-track"),
        threshold_db: -26.0,
        ratio: 6.0,
        attack_ms: 10.0,
        release_ms: 120.0,
    });
    project
        .timeline
        .tracks
        .extend([Arc::new(music_track), Arc::new(voice_track)]);
    project.audio_master = kerframe_core::AudioMaster {
        gain_db: 1.5,
        true_peak_dbtp: Some(-1.5),
    };
    Ok((project, sources))
}

const SEEK_RANGES: [(usize, usize); 3] = [(29_771, 12_000), (67_123, 15_000), (120_007, 9_000)];

fn read_seek_range(
    project: &Project,
    sources: &MemorySources,
    start_frame: usize,
    length: usize,
) -> TestResult<(Vec<f32>, Vec<f32>)> {
    let end_frame = start_frame + length;
    let mut mixer = OfflineMixer::with_frame_range(
        project,
        sources.clone(),
        i64::try_from(start_frame)?,
        i64::try_from(end_frame)?,
    )?;
    let mut left = vec![0.0; length];
    let mut right = left.clone();
    let mut offset = 0usize;
    for &block in [1usize, 17, 128, 513, 1024, 137, 512].iter().cycle() {
        if offset == left.len() {
            break;
        }
        let count = block.min(left.len() - offset);
        let read = mixer.mix_into(
            &mut left[offset..offset + count],
            &mut right[offset..offset + count],
        )?;
        assert_eq!(read, count);
        offset += count;
    }
    assert_eq!(offset, length);
    Ok((left, right))
}

fn tone_magnitude(project: &Project, channel: &[f32], hz: f64) -> f64 {
    let w = std::f64::consts::TAU * hz / f64::from(project.canvas.sample_rate);
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &sample) in channel.iter().enumerate() {
        let phase = w * i as f64;
        re += f64::from(sample) * phase.cos();
        im -= f64::from(sample) * phase.sin();
    }
    (re * re + im * im).sqrt() / channel.len() as f64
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

const PASS1_RATE: u32 = 48_000;
const PASS1_TEN_MINUTES_FRAMES: usize = 600 * PASS1_RATE as usize;

#[derive(Default)]
struct ToneSource;

impl AudioSourceProvider for ToneSource {
    fn decode(
        &mut self,
        _lane: &TrackId,
        _asset: &Asset,
        _stream_index: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        let start = usize::try_from(us_to_sample(start_us, PASS1_RATE))
            .map_err(|_| AudioError::SizeOverflow)?;
        let frames = usize::try_from(us_to_sample(duration_us, PASS1_RATE))
            .map_err(|_| AudioError::SizeOverflow)?;
        let mut samples = Vec::with_capacity(frames * 2);
        for channel in 0..2usize {
            for frame in start..start + frames {
                let phase = frame % 48;
                let sample = if phase < 24 { 0.2 } else { -0.2 };
                samples.push(if channel == 0 { sample } else { sample * 0.75 });
            }
        }
        Ok(AudioChunk {
            sample_rate: PASS1_RATE,
            channels: 2,
            samples: samples.into(),
            channel_stride: frames,
            start_us,
        })
    }
}

#[test]
fn pass1_ten_minute_stereo_lufs_meets_budget() -> TestResult {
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
    let started = std::time::Instant::now();
    let prepared = NormalizedAudio::prepare(
        &project,
        ToneSource,
        0,
        i64::try_from(PASS1_TEN_MINUTES_FRAMES)?,
        &NormalizationOptions::default(),
    )?;
    let elapsed = started.elapsed();
    assert_eq!(prepared.total_frames(), PASS1_TEN_MINUTES_FRAMES as i64);
    let measurement = prepared.measurement();
    assert!(measurement.integrated_lufs.is_some());
    assert!(prepared.gain_db().is_finite());
    eprintln!(
        "10-minute stereo Pass 1: {elapsed:?}, integrated {:?} LUFS, gain {} dB",
        measurement.integrated_lufs,
        prepared.gain_db()
    );
    if !cfg!(debug_assertions) {
        assert!(
            elapsed < std::time::Duration::from_millis(300),
            "Pass 1 missed 0.3 s budget: {elapsed:?}"
        );
    }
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

    let mut source = ProjectPcmSource::new(Arc::new(first), sources)?;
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

    let mut source = ProjectPcmSource::new(Arc::new(project.clone()), sources)?;
    let live = LiveAudioOverride::new();
    source.install_live_audio_override(live.clone());
    let mut left = vec![0.0; 512];
    let mut right = vec![0.0; 512];
    assert_eq!(source.read_frames(0, &mut left, &mut right)?, 512);
    assert!(left.iter().all(|&sample| (sample - 0.25).abs() < 1e-5));
    let last_before = left[511];
    let gain = 10_f32.powf(6.0 / 20.0);

    // +6 dB target ramps over 8 ms instead of stepping at a block boundary.
    live.set_track_gain_db(TrackId::from("live-track"), 6.0, 0);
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
    live.set_clip_volume(ClipId::from("smooth"), 0.5, 0);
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

    let mut source = ProjectPcmSource::new(Arc::new(project.clone()), sources)?;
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

    let mut source = ProjectPcmSource::new(Arc::new(project.clone()), sources)?;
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
