//! Multi-track Source Preview `Insert`/`Overwrite` placement on non-empty timelines.

use crate::app::tests::test_app_with_project;
use crate::commands::Action;
use crate::panes::browser::Event;
use crate::panes::timeline::display_order;
use crate::protocol::Message;
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, CanvasSettings, Clip, ClipId,
    LinkGroupId, Project, Rational, TimeUs, Track, TrackId, TrackKind, online_asset,
};

fn audio_stream(stream_index: u32) -> AudioStreamInfo {
    AudioStreamInfo {
        stream_index,
        codec: "aac".to_owned(),
        sample_rate: 48_000,
        channels: 2,
        language: None,
    }
}

fn old_clip(id: &str, start: TimeUs, duration: TimeUs, link_group: Option<&str>) -> Clip {
    let mut clip = Clip::new_media(ClipId::from(id), AssetId::from("old"), start, 0, duration);
    clip.audio.stream_index = 1;
    clip.link_group = link_group.map(LinkGroupId::from);
    clip
}

fn existing_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        width: 1920,
        height: 1080,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(online_asset(Asset::new(
        AssetId::from("old"),
        AssetKind::Video,
        "old.mkv",
        "/tmp/old.mkv",
        AssetMetadata {
            duration_us: 6_000_000,
            width: 1920,
            height: 1080,
            fps: Some(Rational::new(30, 1)),
            video_codec: Some("h264".to_owned()),
            audio_streams: vec![audio_stream(1)],
            ..AssetMetadata::default()
        },
    )));
    for (track_id, kind, has_body) in [
        ("v1", TrackKind::Video, true),
        ("a1", TrackKind::Audio, true),
        ("a2", TrackKind::Audio, true),
    ] {
        let mut track = Track::new(TrackId::from(track_id), kind, track_id.to_uppercase());
        if has_body {
            track.push_clip(old_clip(
                &format!("{track_id}-body"),
                0,
                3_000_000,
                Some("old-link"),
            ));
        }
        track.push_clip(old_clip(
            &format!("{track_id}-tail"),
            4_000_000,
            1_000_000,
            Some("old-link"),
        ));
        project.push_track(track);
    }
    // Linked visual track without a placed source clip: distinguishes LinkedTracks/AllUnlocked.
    let mut linked_extra = Track::new(TrackId::from("v3"), TrackKind::Video, "V3");
    linked_extra.push_clip(old_clip("v3-tail", 4_000_000, 1_000_000, Some("old-link")));
    project.push_track(linked_extra);
    // Unlinked visual track: moves only under AllUnlockedTracks.
    let mut unlinked_extra = Track::new(TrackId::from("v2"), TrackKind::Video, "V2");
    unlinked_extra.push_clip(old_clip("v2-tail", 4_000_000, 1_000_000, None));
    project.push_track(unlinked_extra);
    project
}

fn source_asset() -> Asset {
    Asset::new(
        AssetId::from("obs-source"),
        AssetKind::Video,
        "obs.mkv",
        "/tmp/obs-source-preview.mkv",
        AssetMetadata {
            duration_us: 4_000_000,
            width: 1920,
            height: 1080,
            fps: Some(Rational::new(60, 1)),
            video_codec: Some("h264".to_owned()),
            audio_streams: (1..=4).map(audio_stream).collect(),
            ..AssetMetadata::default()
        },
    )
}

fn old_clip_layout(project: &Project, track_id: &str) -> Vec<(TimeUs, TimeUs, TimeUs)> {
    let track = project
        .find_track(&TrackId::from(track_id))
        .map(|(_, track)| track)
        .expect("track");
    let mut old: Vec<_> = track
        .clips
        .iter()
        .filter(|clip| clip.asset_id() == Some(&AssetId::from("old")))
        .map(|clip| (clip.timeline_start, clip.duration, clip.source_in))
        .collect();
    old.sort_unstable_by_key(|&(start, _, _)| start);
    old
}

#[test]
fn source_preview_changed_kind_creates_new_asset_instead_of_relinking()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(online_asset(Asset::new(
        AssetId::from("existing-video"),
        AssetKind::Video,
        "obs-source.mkv",
        "/tmp/obs-source-preview.mkv",
        AssetMetadata {
            duration_us: 4_000_000,
            width: 1920,
            height: 1080,
            fps: Some(Rational::new(60, 1)),
            video_codec: Some("h264".to_owned()),
            audio_streams: vec![audio_stream(1)],
            ..AssetMetadata::default()
        },
    )));
    let mut app = test_app_with_project(project)?;
    app.open_source(Asset::new(
        AssetId::from("audio-source"),
        AssetKind::Audio,
        "",
        "/tmp/obs-source-preview.mkv",
        AssetMetadata {
            duration_us: 4_000_000,
            audio_streams: (1..=4).map(audio_stream).collect(),
            ..AssetMetadata::default()
        },
    ));
    let _ = app.browser_event(Event::Seek(1_000_000));
    let _ = app.update(Message::Action(Action::Out));
    let _ = app.browser_event(Event::Place(false));
    assert!(
        app.action_error().is_none(),
        "source kind mismatch error: {:?}",
        app.action_error()
    );
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.assets.len(), 2);
    let original = project
        .assets
        .get(&AssetId::from("existing-video"))
        .ok_or("original video asset")?;
    assert_eq!(original.kind, AssetKind::Video);
    let imported = project
        .assets
        .values()
        .find(|asset| asset.id != AssetId::from("existing-video"))
        .ok_or("imported audio asset")?;
    assert_eq!(imported.kind, AssetKind::Audio);
    assert_eq!(project.timeline.tracks.len(), 4);
    assert!(
        project
            .timeline
            .tracks
            .iter()
            .all(|track| track.kind == TrackKind::Audio)
    );
    let imported_clips: Vec<_> = project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .filter(|clip| clip.asset_id() == Some(&imported.id))
        .collect();
    assert_eq!(imported_clips.len(), 4);
    let groups: std::collections::BTreeSet<_> = imported_clips
        .iter()
        .filter_map(|clip| clip.link_group.clone())
        .collect();
    assert_eq!(groups.len(), 1);
    assert_eq!(
        imported_clips
            .iter()
            .map(|clip| clip.audio.stream_index)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    Ok(())
}

#[test]
fn source_preview_multitrack_insert_and_overwrite_ripple_non_empty_timeline_once()
-> Result<(), Box<dyn std::error::Error>> {
    for insert in [false, true] {
        let scopes: &[usize] = if insert { &[0, 1, 2] } else { &[0] };
        for &scope_clicks in scopes {
            let mut app = test_app_with_project(existing_project())?;
            app.transport.seek(2_000_000);
            app.open_source(source_asset());
            let _ = app.browser_event(Event::Seek(500_000));
            let _ = app.update(Message::Action(Action::In));
            let _ = app.browser_event(Event::Seek(1_500_000));
            let _ = app.update(Message::Action(Action::Out));
            for _ in 0..scope_clicks {
                let _ = app.browser_event(Event::Scope);
            }
            let _ = app.browser_event(Event::Place(insert));
            assert!(
                app.action_error().is_none(),
                "insert={insert} scope={scope_clicks}: {:?}",
                app.action_error()
            );
            assert_eq!(app.engine.undo_depth(), 1);
            let snapshot = app.snapshot();
            let project = snapshot.project();
            assert_eq!(project.timeline.tracks.len(), 7);
            let new_asset_id = project
                .assets
                .keys()
                .find(|id| *id != &AssetId::from("old"))
                .cloned()
                .ok_or("new asset")?;

            for track_id in ["v1", "a1", "a2"] {
                let expected = if insert {
                    vec![
                        (0, 2_000_000, 0),
                        (3_000_000, 1_000_000, 2_000_000),
                        (5_000_000, 1_000_000, 0),
                    ]
                } else {
                    vec![(0, 2_000_000, 0), (4_000_000, 1_000_000, 0)]
                };
                assert_eq!(
                    old_clip_layout(project, track_id),
                    expected,
                    "insert={insert} scope={scope_clicks} track={track_id}"
                );
            }
            let (linked_extra_start, unlinked_extra_start) = match (insert, scope_clicks) {
                (false, _) | (true, 0) => (4_000_000, 4_000_000),
                (true, 1) => (5_000_000, 4_000_000),
                (true, _) => (5_000_000, 5_000_000),
            };
            assert_eq!(
                old_clip_layout(project, "v3"),
                vec![(linked_extra_start, 1_000_000, 0)],
                "insert={insert} scope={scope_clicks} linked extra track"
            );
            assert_eq!(
                old_clip_layout(project, "v2"),
                vec![(unlinked_extra_start, 1_000_000, 0)],
                "insert={insert} scope={scope_clicks} unlinked extra track"
            );

            let new_clips: Vec<_> = project
                .timeline
                .tracks
                .iter()
                .flat_map(|track| track.clips.iter())
                .filter(|clip| clip.asset_id() == Some(&new_asset_id))
                .collect();
            assert_eq!(new_clips.len(), 5);
            let group = new_clips[0].link_group.clone().ok_or("new link group")?;
            for clip in &new_clips {
                assert_eq!(clip.timeline_start, 2_000_000);
                assert_eq!(clip.source_in, 500_000);
                assert_eq!(clip.duration, 1_000_000);
                assert_eq!(clip.link_group.as_ref(), Some(&group));
            }
            let new_video_clip = project
                .timeline
                .tracks
                .iter()
                .filter(|track| track.kind == TrackKind::Video)
                .flat_map(|track| track.clips.iter())
                .find(|clip| clip.asset_id() == Some(&new_asset_id))
                .ok_or("missing video clip")?;
            assert_eq!(new_video_clip.timeline_start, 2_000_000);
            assert_eq!(new_video_clip.audio.stream_index, 1);
            let audio_streams: Vec<_> = display_order(project)
                .into_iter()
                .map(|index| &project.timeline.tracks[index])
                .filter(|track| track.kind == TrackKind::Audio)
                .flat_map(|track| track.clips.iter())
                .filter(|clip| clip.asset_id() == Some(&new_asset_id))
                .map(|clip| clip.audio.stream_index)
                .collect();
            assert_eq!(audio_streams, [1, 2, 3, 4]);
        }
    }
    Ok(())
}
