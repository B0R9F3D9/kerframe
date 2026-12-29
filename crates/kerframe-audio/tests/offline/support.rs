pub(crate) use std::collections::BTreeMap;
pub(crate) use std::sync::{Arc, Mutex};

pub(crate) use kerframe_audio::{
    AudioChunk, AudioError, AudioSourceProvider, LiveAudioOverride, LoudnessMeter,
    NormalizationOptions, NormalizedAudio, OfflineMixer, PlaybackSource, ProjectPcmSource,
    ProjectUpdate,
};
pub(crate) use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, AudioChannelMode,
    AudioCrossfade, AudioEffect, AudioStreamInfo, AudioTimeStretch, CanvasSettings, Clip, ClipId,
    CrossfadeCurve, Ducking, EditCommand, EditSource, Interpolation, Keyframe, Project,
    ProjectEngine, PropertyChange, TimeRemap, TimeUs, Track, TrackId, TrackKind, Transaction,
    TrimEdge, online_asset, round_i128, us_to_sample,
};

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

pub(crate) const STREAM: u32 = 7;

pub(crate) const BLOCKS: &[usize] = &[1, 17, 128, 513, 1_024, 137, 512];

#[derive(Clone, Default)]
pub(crate) struct MemorySources {
    pub assets: BTreeMap<(AssetId, u32), AudioChunk>,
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

pub(crate) fn project_at(rate: u32) -> Project {
    Project::new(CanvasSettings {
        sample_rate: rate,
        ..CanvasSettings::default()
    })
}

pub(crate) fn register(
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

pub(crate) fn new_clip(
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

pub(crate) fn track(id: &str, clips: impl IntoIterator<Item = Clip>) -> Track {
    let mut track = Track::new(TrackId::from(id), TrackKind::Audio, id);
    for clip in clips {
        track.push_clip(clip);
    }
    track
}

pub(crate) fn read_pcm(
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

pub(crate) fn assert_block_invariant(
    project: &Project,
    sources: &MemorySources,
) -> TestResult<[Vec<f32>; 2]> {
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

#[derive(Clone, Default)]
pub(crate) struct GeneratedSources {
    pub requests: Arc<Mutex<Vec<(TimeUs, TimeUs)>>>,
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

fn seek_voice_sample(_channel: u16, frame: usize) -> f32 {
    let t = frame as f64 / 48_000.0;
    let tone = (std::f64::consts::TAU * 180.0 * t).sin() * 0.22
        + (std::f64::consts::TAU * 720.0 * t).sin() * 0.08;
    let envelope = if (frame / 7_000).is_multiple_of(3) {
        0.35
    } else {
        1.0
    };
    (tone * envelope) as f32
}

fn seek_music_sample(channel: u16, frame: usize) -> f32 {
    let t = frame as f64 / 48_000.0;
    let hz = if channel == 0 { 330.0 } else { 440.0 };
    let tone = (std::f64::consts::TAU * hz * t).sin() * 0.20;
    let pulse = 0.08 * ((std::f64::consts::TAU * 2.5 * t).sin() > 0.0) as u8 as f64;
    (tone + pulse) as f32
}

fn seek_voice_effects() -> Vec<AudioEffect> {
    vec![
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
    ]
}

fn seek_music_effects() -> Vec<AudioEffect> {
    vec![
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
    ]
}

pub(crate) fn seek_parity_project(pitch_preserved: bool) -> TestResult<(Project, MemorySources)> {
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
        seek_voice_sample,
    )?;
    let music = register(
        &mut project,
        &mut sources,
        "seek-music",
        AssetKind::Audio,
        48_000,
        300_000,
        2,
        seek_music_sample,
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
    voice_track.audio_effects = seek_voice_effects();

    let mut music_clip = new_clip("seek-music-clip", &music, 0, 50_000, 3_200_000);
    music_clip.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.35, Interpolation::Linear),
        Keyframe::new(1_200_000, 0.85, Interpolation::EaseInOut),
        Keyframe::new(3_200_000, 0.55, Interpolation::Linear),
    ]);
    let mut music_track = track("seek-music-track", [music_clip]);
    music_track.audio_effects = seek_music_effects();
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

pub(crate) const SEEK_RANGES: [(usize, usize); 3] =
    [(29_771, 12_000), (67_123, 15_000), (120_007, 9_000)];

pub(crate) fn read_seek_range(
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

pub(crate) fn tone_magnitude(project: &Project, channel: &[f32], hz: f64) -> f64 {
    let w = std::f64::consts::TAU * hz / f64::from(project.canvas.sample_rate);
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &sample) in channel.iter().enumerate() {
        let phase = w * i as f64;
        re += f64::from(sample) * phase.cos();
        im -= f64::from(sample) * phase.sin();
    }
    (re * re + im * im).sqrt() / channel.len() as f64
}

pub(crate) const PASS1_RATE: u32 = 48_000;

pub(crate) const PASS1_TEN_MINUTES_FRAMES: usize = 600 * PASS1_RATE as usize;

#[derive(Default)]
pub(crate) struct ToneSource;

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
