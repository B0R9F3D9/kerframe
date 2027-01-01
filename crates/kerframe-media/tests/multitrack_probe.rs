//! Multi-track OBS-style container probe, decode and import-layout coverage:
//! MKV with 4 audio streams and MP4 with 3 (stereo + mono).

#[expect(dead_code, reason = "shared fixture helpers are not all needed here")]
mod common;

use std::path::PathBuf;

use common::{TestDir, path_str, run_ffmpeg, strs};
use kerframe_core::{
    Asset, AssetId, AssetKind, CanvasSettings, EditSource, MediaLayoutRequest, Project,
    ProjectEngine, Rational, TrackKind, Transaction,
};
use kerframe_media::{ProbeResult, asset_from_probe, decode_audio_chunk, probe_file};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy)]
struct StreamSpec {
    frequency: u32,
    sample_rate: u32,
    channels: u32,
    language: &'static str,
}

const FOUR_STREAMS: &[StreamSpec] = &[
    StreamSpec {
        frequency: 330,
        sample_rate: 48_000,
        channels: 2,
        language: "eng",
    },
    StreamSpec {
        frequency: 500,
        sample_rate: 44_100,
        channels: 1,
        language: "rus",
    },
    StreamSpec {
        frequency: 670,
        sample_rate: 48_000,
        channels: 2,
        language: "deu",
    },
    StreamSpec {
        frequency: 840,
        sample_rate: 44_100,
        channels: 1,
        language: "jpn",
    },
];

const THREE_STREAMS: &[StreamSpec] = &[
    StreamSpec {
        frequency: 330,
        sample_rate: 48_000,
        channels: 2,
        language: "eng",
    },
    StreamSpec {
        frequency: 500,
        sample_rate: 44_100,
        channels: 1,
        language: "rus",
    },
    StreamSpec {
        frequency: 670,
        sample_rate: 48_000,
        channels: 2,
        language: "jpn",
    },
];

fn build_multitrack_container(
    dir: &TestDir,
    name: &str,
    specs: &[StreamSpec],
) -> TestResult<PathBuf> {
    let path = dir.join(name);
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=0.6",
    ]);
    for spec in specs {
        let input = if spec.channels == 2 {
            format!(
                "sine=frequency={}:sample_rate={}:duration=0.6,aformat=channel_layouts=stereo",
                spec.frequency, spec.sample_rate
            )
        } else {
            format!(
                "sine=frequency={}:sample_rate={}:duration=0.6",
                spec.frequency, spec.sample_rate
            )
        };
        args.extend(strs(&["-f", "lavfi", "-i", &input]));
    }
    args.push("-map".to_owned());
    args.push("0:v".to_owned());
    for (index, spec) in specs.iter().enumerate() {
        args.push("-map".to_owned());
        args.push(format!("{}:a", index + 1));
        args.push(format!("-metadata:s:a:{index}"));
        args.push(format!("language={}", spec.language));
    }
    args.extend(strs(&[
        "-c:v",
        "mpeg4",
        "-q:v",
        "8",
        "-c:a",
        "aac",
        "-b:a",
        "64k",
        "-shortest",
    ]));
    args.push(path_str(&path)?.to_owned());
    run_ffmpeg(&args)?;
    Ok(path)
}

fn zero_crossings(samples: &[f32]) -> usize {
    samples
        .windows(2)
        .filter(|window| {
            (window[0] < 0.0 && window[1] >= 0.0) || (window[0] > 0.0 && window[1] <= 0.0)
        })
        .count()
}

fn assert_multitrack_probe(probe: &ProbeResult, specs: &[StreamSpec]) {
    assert_eq!(probe.kind, AssetKind::Video);
    assert_eq!((probe.metadata.width, probe.metadata.height), (160, 90));
    assert_eq!(probe.metadata.fps, Some(Rational::new(30, 1)));
    assert!(
        probe.metadata.duration_us >= 500_000,
        "duration {}",
        probe.metadata.duration_us
    );
    let streams = &probe.metadata.audio_streams;
    assert_eq!(streams.len(), specs.len(), "streams: {streams:?}");
    for (offset, (stream, spec)) in streams.iter().zip(specs).enumerate() {
        assert_eq!(stream.stream_index, 1 + offset as u32);
        assert_eq!(stream.codec, "aac");
        assert_eq!(stream.sample_rate, spec.sample_rate);
        assert_eq!(stream.channels, spec.channels);
        assert_eq!(stream.language.as_deref(), Some(spec.language));
        assert!(probe.metadata.has_audio_stream(stream.stream_index));
    }
}

fn assert_multitrack_stream_decode(asset: &Asset, specs: &[StreamSpec]) -> TestResult {
    // Every selected stream_index decodes its own distinct tone and channel layout.
    let mut previous_crossings = 0usize;
    for (stream, spec) in asset.metadata.audio_streams.iter().zip(specs) {
        let chunk = decode_audio_chunk(asset, stream.stream_index, 0, 500_000)?;
        assert_eq!(chunk.sample_rate, spec.sample_rate);
        assert_eq!(chunk.channels, spec.channels as u16);
        assert_eq!(
            chunk.samples.len(),
            usize::from(chunk.channels) * chunk.channel_stride
        );
        assert!(chunk.channel_stride > 4_000);
        let left = chunk.channel(0).ok_or("missing left channel")?;
        let expected = 2.0
            * f32::from(u16::try_from(spec.frequency).map_err(|_| "frequency fits u16")?)
            * chunk.channel_stride as f32
            / spec.sample_rate as f32;
        let left_crossings = zero_crossings(left);
        let relative_error = (left_crossings as f32 - expected).abs() / expected;
        assert!(
            relative_error < 0.12,
            "stream {} expected ~{expected} crossings, got {left_crossings}",
            stream.stream_index
        );
        if spec.channels == 2 {
            let right = chunk.channel(1).ok_or("missing right channel")?;
            let right_crossings = zero_crossings(right);
            assert!(
                right_crossings > 0,
                "stereo right channel must carry signal"
            );
            assert!(
                (right_crossings as f32 - expected).abs() / expected < 0.12,
                "stream {} right channel expected ~{expected} crossings, got {right_crossings}",
                stream.stream_index
            );
            assert!(
                left_crossings.abs_diff(right_crossings) <= 4,
                "stream {} stereo channels differ: left {left_crossings}, right {right_crossings}",
                stream.stream_index
            );
        } else {
            assert!(chunk.channel(1).is_none());
        }
        assert!(
            left_crossings > previous_crossings,
            "stream {} frequency must be distinct from previous stream",
            stream.stream_index
        );
        previous_crossings = left_crossings;
    }
    Ok(())
}

fn assert_multitrack_layout(
    dir: &TestDir,
    path: &std::path::Path,
    probe: &ProbeResult,
    specs: &[StreamSpec],
) -> TestResult {
    // Real probe metadata feeds the core layout planner and applies as one transaction.
    let asset_id = AssetId::from("obs");
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(asset_from_probe(asset_id.clone(), path, dir.path(), probe));
    let mut engine = ProjectEngine::new(project)?;
    let plan = engine.plan_media_layout(MediaLayoutRequest {
        asset_id: &asset_id,
        kind: probe.kind,
        metadata: &probe.metadata,
        start_us: 0,
        duration_us: probe.metadata.duration_us,
        target_track: None,
        asset_base: "obs",
        link_base: "import_obs",
        audio_default_micro_fade_us: 5_000,
    });
    assert_eq!(plan.clip_count, specs.len() + 1);
    engine.apply(Transaction::new(
        "Import media",
        EditSource::Human,
        plan.commands,
    ))?;
    let project = engine.project();
    project.validate()?;
    assert_eq!(project.timeline.tracks.len(), specs.len() + 1);
    assert_eq!(
        project
            .timeline
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .count(),
        1
    );
    let audio_tracks: Vec<_> = project
        .timeline
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .collect();
    assert_eq!(audio_tracks.len(), specs.len());
    let streams_on_tracks: Vec<u32> = audio_tracks
        .iter()
        .map(|track| track.clips[0].audio.stream_index)
        .collect();
    assert_eq!(
        streams_on_tracks,
        (0..specs.len() as u32)
            .map(|offset| 1 + offset)
            .collect::<Vec<_>>()
    );
    let groups: std::collections::BTreeSet<_> = project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .map(|clip| clip.link_group.clone().ok_or("missing link group"))
        .collect::<Result<_, _>>()?;
    assert_eq!(groups.len(), 1);
    let video_clip = project
        .timeline
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .and_then(|track| track.clips.first())
        .ok_or("missing video clip")?;
    assert_eq!(video_clip.audio.stream_index, 1);
    Ok(())
}

fn assert_multitrack_container(dir: &TestDir, name: &str, specs: &[StreamSpec]) -> TestResult {
    let path = build_multitrack_container(dir, name, specs)?;
    let probe = probe_file(&path)?;
    assert_multitrack_probe(&probe, specs);

    let asset = asset_from_probe(AssetId::from("obs"), &path, dir.path(), &probe);
    asset.validate()?;
    assert_multitrack_stream_decode(&asset, specs)?;
    assert_multitrack_layout(dir, &path, &probe, specs)
}

#[test]
fn probe_decodes_and_layouts_three_and_four_obs_streams() -> TestResult {
    let dir = TestDir::new("multitrack-probe")?;
    assert_multitrack_container(&dir, "obs4.mkv", FOUR_STREAMS)?;
    assert_multitrack_container(&dir, "obs3.mp4", THREE_STREAMS)?;
    Ok(())
}
