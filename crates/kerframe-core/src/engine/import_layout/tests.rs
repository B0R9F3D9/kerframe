//! Core unit tests for `plan_media_layout`.

use super::*;
use crate::Rational;
use crate::command::{EditSource, Transaction};
use crate::engine::ProjectEngine;
use crate::error::CoreError;
use crate::ids::{AssetId, ClipId, TrackId};
use crate::model::{
    Asset, AssetStatus, AudioStreamInfo, CanvasSettings, Project, Track, TrackKind,
};

fn audio_stream(stream_index: u32, language: Option<&str>) -> AudioStreamInfo {
    AudioStreamInfo {
        stream_index,
        codec: "aac".to_owned(),
        sample_rate: 48_000,
        channels: 2,
        language: language.map(str::to_owned),
    }
}

fn metadata(
    kind: AssetKind,
    audio_streams: Vec<AudioStreamInfo>,
    duration_us: TimeUs,
) -> AssetMetadata {
    let visual = kind.is_visual();
    AssetMetadata {
        duration_us,
        width: if visual { 1920 } else { 0 },
        height: if visual { 1080 } else { 0 },
        fps: visual.then(|| Rational::new(60, 1)),
        video_codec: visual.then(|| "h264".to_owned()),
        audio_streams,
        ..AssetMetadata::default()
    }
}

fn project_with_asset(kind: AssetKind, metadata: AssetMetadata) -> Project {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from("obs"),
        kind,
        relative_path: "obs.mkv".to_owned(),
        fallback_absolute_path: "/tmp/obs.mkv".to_owned(),
        status: AssetStatus::Online,
        metadata,
    });
    project
}

fn apply_plan(engine: &mut ProjectEngine, plan: MediaLayoutPlan) -> Result<(), CoreError> {
    engine.apply(Transaction::new(
        "Import media",
        EditSource::Human,
        plan.commands,
    ))?;
    Ok(())
}

fn request<'a>(
    asset_id: &'a AssetId,
    kind: AssetKind,
    metadata: &'a AssetMetadata,
    target_track: Option<&'a TrackId>,
) -> MediaLayoutRequest<'a> {
    MediaLayoutRequest {
        asset_id,
        kind,
        metadata,
        start_us: 0,
        duration_us: metadata.duration_us,
        target_track,
        asset_base: "obs",
        link_base: "import_obs",
        audio_default_micro_fade_us: 12_000,
    }
}

#[test]
fn multi_stream_layout_shares_link_group_and_uses_language_track_names()
-> Result<(), Box<dyn std::error::Error>> {
    for (count, expected_names) in [
        (
            3usize,
            vec!["Audio 1 | S1 (rus)", "Audio 2 | S2", "Audio 3 | S3 (eng)"],
        ),
        (
            4usize,
            vec![
                "Audio 1 | S1 (rus)",
                "Audio 2 | S2",
                "Audio 3 | S3 (eng)",
                "Audio 4 | S4",
            ],
        ),
    ] {
        let streams = (0..count)
            .map(|index| {
                let language = match index {
                    0 => Some("rus"),
                    1 => Some("und"),
                    2 => Some("eng"),
                    _ => None,
                };
                audio_stream(1 + index as u32, language)
            })
            .collect();
        let metadata = metadata(AssetKind::Video, streams, 5_000_000);
        let project = project_with_asset(AssetKind::Video, metadata.clone());
        let mut engine = ProjectEngine::new(project)?;
        let asset_id = AssetId::from("obs");
        let plan = engine.plan_media_layout(request(&asset_id, AssetKind::Video, &metadata, None));
        assert_eq!(plan.clip_count, count + 1);
        apply_plan(&mut engine, plan)?;

        let project = engine.project();
        assert_eq!(project.assets.len(), 1);
        let video_tracks: Vec<_> = project
            .timeline
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .collect();
        assert_eq!(video_tracks.len(), 1);
        let video_clip = &video_tracks[0].clips[0];
        assert_eq!(video_clip.asset_id(), Some(&asset_id));
        assert_eq!(video_clip.audio.stream_index, 1);
        let link_group = video_clip.link_group.clone().ok_or("missing link group")?;

        let audio_tracks: Vec<_> = project
            .timeline
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio)
            .collect();
        assert_eq!(audio_tracks.len(), count);
        for (index, track) in audio_tracks.iter().enumerate() {
            assert_eq!(track.name, expected_names[index]);
            assert_eq!(track.clips.len(), 1);
            let clip = &track.clips[0];
            assert_eq!(clip.audio.stream_index, 1 + index as u32);
            assert_eq!(clip.audio.micro_fade_us, 12_000);
            assert_eq!(clip.link_group.as_ref(), Some(&link_group));
        }
        let clip_ids: BTreeSet<_> = project
            .timeline
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(|clip| clip.id.clone())
            .collect();
        assert_eq!(clip_ids.len(), count + 1);
        let track_ids: BTreeSet<_> = project
            .timeline
            .tracks
            .iter()
            .map(|track| track.id.clone())
            .collect();
        assert_eq!(track_ids.len(), count + 1);

        engine.undo()?;
        assert!(engine.project().timeline.tracks.is_empty());
        assert_eq!(engine.project().assets.len(), 1);
    }
    Ok(())
}

#[test]
fn single_clip_has_no_link_group_and_audio_only_import_links_streams()
-> Result<(), Box<dyn std::error::Error>> {
    let video_metadata = metadata(AssetKind::Video, Vec::new(), 2_000_000);
    let project = project_with_asset(AssetKind::Video, video_metadata.clone());
    let mut engine = ProjectEngine::new(project)?;
    let asset_id = AssetId::from("obs");
    let plan =
        engine.plan_media_layout(request(&asset_id, AssetKind::Video, &video_metadata, None));
    assert_eq!(plan.clip_count, 1);
    apply_plan(&mut engine, plan)?;
    let video_clip = &engine.project().timeline.tracks[0].clips[0];
    assert_eq!(video_clip.link_group, None);

    let audio_metadata = metadata(
        AssetKind::Audio,
        vec![
            audio_stream(0, None),
            audio_stream(1, Some("rus")),
            audio_stream(2, None),
        ],
        3_000_000,
    );
    let project = project_with_asset(AssetKind::Audio, audio_metadata.clone());
    let mut engine = ProjectEngine::new(project)?;
    let plan =
        engine.plan_media_layout(request(&asset_id, AssetKind::Audio, &audio_metadata, None));
    assert_eq!(plan.clip_count, 3);
    apply_plan(&mut engine, plan)?;
    let tracks = &engine.project().timeline.tracks;
    assert_eq!(tracks.len(), 3);
    assert!(tracks.iter().all(|track| track.kind == TrackKind::Audio));
    let groups: BTreeSet<_> = tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .filter_map(|clip| clip.link_group.clone())
        .collect();
    assert_eq!(groups.len(), 1);
    assert_eq!(
        tracks
            .iter()
            .map(|track| track.clips[0].audio.stream_index)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );
    Ok(())
}

#[test]
fn target_audio_track_fills_downward_and_preserves_stream_order()
-> Result<(), Box<dyn std::error::Error>> {
    let streams = (0..4).map(|index| audio_stream(1 + index, None)).collect();
    let metadata = metadata(AssetKind::Video, streams, 5_000_000);
    let mut project = project_with_asset(AssetKind::Video, metadata.clone());
    project.push_track(Track::new(TrackId::from("v1"), TrackKind::Video, "V1"));
    project.push_track(Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"));
    project.push_track(Track::new(TrackId::from("a2"), TrackKind::Audio, "A2"));
    let mut a3 = Track::new(TrackId::from("a3"), TrackKind::Audio, "A3");
    let mut occupied = Clip::new_media(
        ClipId::from("existing-a3"),
        AssetId::from("obs"),
        0,
        0,
        2_000_000,
    );
    occupied.audio.stream_index = 1;
    a3.push_clip(occupied);
    project.push_track(a3);
    project.push_track(Track::new(TrackId::from("a4"), TrackKind::Audio, "A4"));

    let mut engine = ProjectEngine::new(project)?;
    let asset_id = AssetId::from("obs");
    let target = TrackId::from("a2");
    let plan = engine.plan_media_layout(request(
        &asset_id,
        AssetKind::Video,
        &metadata,
        Some(&target),
    ));
    apply_plan(&mut engine, plan)?;

    let project = engine.project();
    let track = |id: &str| {
        project
            .find_track(&TrackId::from(id))
            .map(|(_, track)| track)
            .ok_or("missing track")
    };
    assert_eq!(track("v1")?.clips.len(), 1);
    assert!(track("a1")?.clips.is_empty());
    assert_eq!(track("a2")?.clips[0].audio.stream_index, 1);
    assert_eq!(track("a3")?.clips.len(), 1);
    assert_eq!(track("a3")?.clips[0].id, ClipId::from("existing-a3"));
    assert_eq!(track("a4")?.clips[0].audio.stream_index, 2);
    let new_audio: Vec<_> = project
        .timeline
        .tracks
        .iter()
        .filter(|track| {
            track.kind == TrackKind::Audio
                && track.clips.iter().any(|clip| {
                    clip.id != ClipId::from("existing-a3") && clip.audio.stream_index >= 3
                })
        })
        .collect();
    assert_eq!(new_audio.len(), 2);
    assert_eq!(new_audio[0].clips[0].audio.stream_index, 3);
    assert_eq!(new_audio[0].name, "Audio 5 | S3");
    assert_eq!(new_audio[1].clips[0].audio.stream_index, 4);
    assert_eq!(new_audio[1].name, "Audio 6 | S4");
    Ok(())
}

#[test]
fn non_contiguous_indices_and_pending_ids_avoid_existing_suffixes()
-> Result<(), Box<dyn std::error::Error>> {
    let streams = vec![
        audio_stream(1, Some("rus")),
        audio_stream(3, None),
        audio_stream(4, Some("jpn")),
    ];
    let metadata = metadata(AssetKind::Video, streams, 5_000_000);
    let mut project = project_with_asset(AssetKind::Video, metadata.clone());
    for (id, kind) in [
        ("track_video", TrackKind::Video),
        ("track_audio", TrackKind::Audio),
        ("track_audio_2", TrackKind::Audio),
    ] {
        let mut track = Track::new(TrackId::from(id), kind, id);
        track.locked = true;
        project.push_track(track);
    }
    let mut engine = ProjectEngine::new(project)?;
    let asset_id = AssetId::from("obs");
    let plan = engine.plan_media_layout(request(&asset_id, AssetKind::Video, &metadata, None));
    apply_plan(&mut engine, plan)?;
    let project = engine.project();
    let new_tracks: Vec<_> = project
        .timeline
        .tracks
        .iter()
        .filter(|track| !track.locked)
        .collect();
    assert_eq!(new_tracks.len(), 4);
    assert_eq!(new_tracks[0].id, TrackId::from("track_video_2"));
    assert_eq!(
        new_tracks[1..]
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        ["track_audio_3", "track_audio_4", "track_audio_5"]
    );
    assert_eq!(
        new_tracks[1..]
            .iter()
            .map(|track| track.name.as_str())
            .collect::<Vec<_>>(),
        ["Audio 3 | S1 (rus)", "Audio 4 | S3", "Audio 5 | S4 (jpn)"]
    );
    assert_eq!(
        new_tracks[1..]
            .iter()
            .map(|track| track.clips[0].audio.stream_index)
            .collect::<Vec<_>>(),
        [1, 3, 4]
    );
    assert_eq!(new_tracks[0].clips[0].audio.stream_index, 1);
    Ok(())
}
