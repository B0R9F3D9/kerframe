//! Multi-track OBS-style imports auto-layout onto linked audio tracks.

use std::collections::BTreeSet;
use std::path::PathBuf;

use super::*;
use crate::panes::browser::Event as BrowserEvent;
use kerframe_core::settings::{MatchFirstClipPolicy, StartupBehavior};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, AudioStreamInfo, Clip, ClipId, TimeUs,
    TrackId, TrackKind, us_to_sample,
};
use kerframe_session::audio::{AudioChunk, AudioError, AudioSourceProvider, OfflineMixer};
use kerframe_session::importing::Destination;
use kerframe_session::importing::PreparedImport;

fn audio_stream(stream_index: u32, language: Option<&str>) -> AudioStreamInfo {
    AudioStreamInfo {
        stream_index,
        codec: "aac".to_owned(),
        sample_rate: 48_000,
        channels: 2,
        language: language.map(str::to_owned),
    }
}

fn obs_metadata(
    kind: AssetKind,
    stream_count: u32,
    first_stream_index: u32,
    duration_us: TimeUs,
) -> AssetMetadata {
    let audio_streams = (0..stream_count)
        .map(|offset| AudioStreamInfo {
            stream_index: first_stream_index + offset,
            codec: if offset % 2 == 0 { "aac" } else { "opus" }.to_owned(),
            sample_rate: match offset % 3 {
                0 => 48_000,
                1 => 44_100,
                _ => 96_000,
            },
            channels: if offset == 1 { 1 } else { 2 },
            language: Some(format!("stream-{offset}")),
        })
        .collect();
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

fn obs_prepared(
    path: &std::path::Path,
    kind: AssetKind,
    metadata: AssetMetadata,
) -> PreparedImport {
    PreparedImport::Media {
        path: path.to_path_buf(),
        kind,
        metadata,
        relative_path: String::new(),
        fallback_absolute_path: path.to_string_lossy().into_owned(),
    }
}

fn obs_app(project: Project, settings: Settings) -> Result<App, Box<dyn std::error::Error>> {
    App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        settings,
        ThemeRegistry::builtin(),
    )
    .map_err(Into::into)
}

fn import_media(app: &mut App, path: PathBuf, prepared: PreparedImport) {
    let generation = app.project_generation;
    let _ = app.update(Message::ImportFinished {
        generation,
        path,
        result: Ok(prepared),
    });
    assert!(
        app.action_error().is_none(),
        "import error: {:?}",
        app.action_error()
    );
}

fn all_clip_ids(app: &App) -> Vec<ClipId> {
    app.snapshot()
        .project()
        .timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .map(|clip| clip.id.clone())
        .collect()
}

fn displayed_audio_streams(project: &Project) -> Vec<u32> {
    crate::panes::timeline::display_order(project)
        .into_iter()
        .filter(|&index| project.timeline.tracks[index].kind == TrackKind::Audio)
        .flat_map(|index| {
            project.timeline.tracks[index]
                .clips
                .iter()
                .map(|clip| clip.audio.stream_index)
        })
        .collect()
}

fn assert_obs_layout(
    app: &App,
    asset_id: &AssetId,
    stream_count: usize,
    first_stream_index: u32,
    duration_us: TimeUs,
) -> Result<kerframe_core::LinkGroupId, Box<dyn std::error::Error>> {
    let snapshot = app.snapshot();
    let project = snapshot.project();
    let video_tracks: Vec<_> = project
        .timeline
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .collect();
    let audio_tracks: Vec<_> = project
        .timeline
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .collect();
    assert_eq!(video_tracks.len(), 1);
    assert_eq!(audio_tracks.len(), stream_count);
    let clip_ids = all_clip_ids(app);
    let unique_clip_ids: BTreeSet<_> = clip_ids.iter().collect();
    assert_eq!(unique_clip_ids.len(), clip_ids.len(), "duplicate ClipId");
    let track_ids: BTreeSet<_> = project
        .timeline
        .tracks
        .iter()
        .map(|track| track.id.clone())
        .collect();
    assert_eq!(
        track_ids.len(),
        project.timeline.tracks.len(),
        "duplicate TrackId"
    );

    let video_track = video_tracks[0];
    assert_eq!(video_track.clips.len(), 1);
    let video_clip = &video_track.clips[0];
    assert_eq!(video_clip.asset_id(), Some(asset_id));
    assert_eq!(video_clip.timeline_start, 0);
    assert_eq!(video_clip.source_in, 0);
    assert_eq!(video_clip.duration, duration_us);
    assert_eq!(video_clip.audio.stream_index, first_stream_index);
    let link_group = video_clip
        .link_group
        .clone()
        .ok_or("video clip must belong to a link group")?;

    for track in &audio_tracks {
        assert_eq!(track.clips.len(), 1);
        let clip = &track.clips[0];
        assert_eq!(clip.asset_id(), Some(asset_id));
        assert_eq!(clip.timeline_start, 0);
        assert_eq!(clip.source_in, 0);
        assert_eq!(clip.duration, duration_us);
        assert_eq!(clip.link_group.as_ref(), Some(&link_group));
    }
    let expected: Vec<u32> = (0..stream_count as u32)
        .map(|offset| first_stream_index + offset)
        .collect();
    assert_eq!(
        displayed_audio_streams(project),
        expected,
        "audio streams must keep metadata order in displayed track order"
    );

    let order = crate::panes::timeline::display_order(project);
    assert_eq!(order.len(), stream_count + 1);
    assert_eq!(project.timeline.tracks[order[0]].kind, TrackKind::Video);
    assert!(
        order[1..]
            .iter()
            .all(|&index| project.timeline.tracks[index].kind == TrackKind::Audio),
        "audio tracks must stay grouped below video"
    );
    assert_eq!(project.assets.len(), 1);
    Ok(link_group)
}

fn group_members(
    project: &Project,
) -> std::collections::BTreeMap<kerframe_core::LinkGroupId, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for clip in project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
    {
        if let Some(group) = &clip.link_group {
            *counts.entry(group.clone()).or_default() += 1;
        }
    }
    counts
}

#[test]
fn obs_multitrack_mkv_and_mp4_layout_three_and_four_streams_in_one_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    for (file_name, stream_count) in [("obs-3.mp4", 3usize), ("obs-4.mkv", 4usize)] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(file_name);
        let duration_us = 12_000_000;
        let metadata = obs_metadata(AssetKind::Video, stream_count as u32, 1, duration_us);
        let prepared = obs_prepared(&path, AssetKind::Video, metadata);

        let mut settings = Settings::default();
        settings.general.startup = StartupBehavior::Welcome;
        settings.general.match_first_clip = MatchFirstClipPolicy::Never;
        settings.hardware.audio_default_micro_fade_us = 12_000;
        let mut app = obs_app(Project::new(CanvasSettings::default()), settings)?;
        let revision_before = app.snapshot().revision();
        import_media(&mut app, path, prepared);

        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.snapshot().revision(), revision_before + 1);
        let project = app.snapshot();
        let asset_id = project
            .project()
            .assets
            .keys()
            .next()
            .cloned()
            .ok_or("missing imported asset")?;
        assert_eq!(
            project.project().assets.get(&asset_id).map(|a| a.kind),
            Some(AssetKind::Video)
        );
        assert_obs_layout(&app, &asset_id, stream_count, 1, duration_us)?;
        let displayed_tracks: Vec<_> = crate::panes::timeline::display_order(project.project())
            .into_iter()
            .map(|index| &project.project().timeline.tracks[index])
            .collect();
        assert_eq!(displayed_tracks[0].id, TrackId::from("track_video"));
        for (offset, track) in displayed_tracks[1..].iter().enumerate() {
            let expected_id = if offset == 0 {
                "track_audio".to_owned()
            } else {
                format!("track_audio_{}", offset + 1)
            };
            assert_eq!(track.id.as_str(), expected_id);
            assert_eq!(
                track.name,
                format!("Audio {} | S{} (stream-{offset})", offset + 1, offset + 1)
            );
            assert_eq!(track.clips[0].audio.micro_fade_us, 12_000);
        }

        app.undo()?;
        let undone = app.snapshot();
        assert!(undone.project().timeline.tracks.is_empty());
        assert!(undone.project().assets.is_empty());
        assert_eq!(app.engine.undo_depth(), 0);
        app.redo()?;
        assert_eq!(all_clip_ids(&app).len(), stream_count + 1);
        assert_eq!(app.snapshot().project().assets.len(), 1);
    }
    Ok(())
}

#[test]
fn obs_audio_only_multitrack_import_creates_separate_linked_audio_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("obs-audio.mkv");
    let duration_us = 4_000_000;
    let metadata = obs_metadata(AssetKind::Audio, 4, 0, duration_us);
    let prepared = obs_prepared(&path, AssetKind::Audio, metadata);
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(Project::new(CanvasSettings::default()), settings)?;
    import_media(&mut app, path.clone(), prepared.clone());

    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.timeline.tracks.len(), 4);
    assert!(
        project
            .timeline
            .tracks
            .iter()
            .all(|track| track.kind == TrackKind::Audio)
    );
    let asset_id = project.assets.keys().next().cloned().ok_or("asset")?;
    let groups = group_members(project);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups.values().copied().collect::<Vec<_>>(), [4]);
    assert_eq!(displayed_audio_streams(project), [0, 1, 2, 3]);
    for track in &project.timeline.tracks {
        assert_eq!(track.clips.len(), 1);
        assert_eq!(track.clips[0].asset_id(), Some(&asset_id));
        assert_eq!(track.clips[0].duration, duration_us);
    }

    // Reimporting the same multi-track file reuses the asset and appends a fresh linked set.
    import_media(&mut app, path, prepared);
    assert_eq!(app.snapshot().project().assets.len(), 1);
    assert_eq!(app.engine.undo_depth(), 2);
    assert_eq!(all_clip_ids(&app).len(), 8);
    let clip_ids: BTreeSet<_> = all_clip_ids(&app).into_iter().collect();
    assert_eq!(clip_ids.len(), 8);
    let project = app.snapshot();
    let project = project.project();
    assert_eq!(project.timeline.tracks.len(), 8);
    let groups = group_members(project);
    assert_eq!(groups.len(), 2);
    assert_eq!(
        groups.values().copied().collect::<Vec<_>>(),
        [4, 4],
        "each import must keep its own four-clip link group"
    );
    assert_eq!(displayed_audio_streams(project), [0, 1, 2, 3, 0, 1, 2, 3]);
    app.undo()?;
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 4);
    assert_eq!(app.snapshot().project().assets.len(), 1);
    Ok(())
}

#[test]
fn reimport_reuses_obs_asset_and_allocates_unique_tracks_and_clips()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("obs-reimport.mkv");
    let metadata = obs_metadata(AssetKind::Video, 4, 1, 6_000_000);
    let prepared = obs_prepared(&path, AssetKind::Video, metadata);
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(Project::new(CanvasSettings::default()), settings)?;
    import_media(&mut app, path.clone(), prepared.clone());

    let first_asset_id = app
        .snapshot()
        .project()
        .assets
        .keys()
        .next()
        .cloned()
        .ok_or("asset")?;
    let first_group = assert_obs_layout(&app, &first_asset_id, 4, 1, 6_000_000)?;

    import_media(&mut app, path, prepared);
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.assets.len(), 1, "reimport duplicated the asset");
    assert_eq!(project.timeline.tracks.len(), 10);
    assert_eq!(app.engine.undo_depth(), 2);
    let clip_ids = all_clip_ids(&app);
    assert_eq!(clip_ids.len(), 10);
    let unique: BTreeSet<_> = clip_ids.iter().cloned().collect();
    assert_eq!(unique.len(), 10, "duplicate clip ids across imports");
    let groups = group_members(project);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups.get(&first_group), Some(&5));
    assert_eq!(displayed_audio_streams(project), [1, 2, 3, 4, 1, 2, 3, 4]);
    let audio_names: Vec<_> = crate::panes::timeline::display_order(project)
        .into_iter()
        .map(|index| &project.timeline.tracks[index])
        .filter(|track| track.kind == TrackKind::Audio)
        .map(|track| track.name.clone())
        .collect();
    let expected_names: Vec<_> = (0..8)
        .map(|index| {
            let stream = index % 4 + 1;
            format!("Audio {} | S{stream} (stream-{})", index + 1, index % 4)
        })
        .collect();
    assert_eq!(audio_names, expected_names);

    app.undo()?;
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 5);
    assert_eq!(app.snapshot().project().assets.len(), 1);
    Ok(())
}

#[test]
fn reimport_with_updated_metadata_relinks_asset_before_layout()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("obs-updated.mkv");
    let old_metadata = obs_metadata(AssetKind::Video, 4, 1, 4_000_000);
    let prepared = obs_prepared(&path, AssetKind::Video, old_metadata);
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(Project::new(CanvasSettings::default()), settings)?;
    import_media(&mut app, path.clone(), prepared);
    let asset_id = app
        .snapshot()
        .project()
        .assets
        .keys()
        .next()
        .cloned()
        .ok_or("asset")?;

    // The file was replaced by a longer recording with an additional fifth audio stream.
    let mut new_metadata = obs_metadata(AssetKind::Video, 5, 1, 6_000_000);
    new_metadata.audio_streams[4].language = Some("fra".to_owned());
    let generation = app.project_generation;
    let _ = app.update(Message::ImportFinished {
        generation,
        path: path.clone(),
        result: Ok(obs_prepared(&path, AssetKind::Video, new_metadata)),
    });
    assert!(
        app.action_error().is_none(),
        "relinking import error: {:?}",
        app.action_error()
    );
    assert_eq!(app.engine.undo_depth(), 2);
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.assets.len(), 1);
    let asset = project.assets.get(&asset_id).ok_or("relinked asset")?;
    assert_eq!(asset.metadata.duration_us, 6_000_000);
    assert_eq!(asset.metadata.audio_streams.len(), 5);
    assert_eq!(
        asset.metadata.audio_streams[4].language.as_deref(),
        Some("fra")
    );
    assert_eq!(project.timeline.tracks.len(), 11);
    let groups: Vec<_> = group_members(project).into_values().collect();
    assert_eq!(
        {
            let mut sorted = groups;
            sorted.sort_unstable();
            sorted
        },
        [5, 6]
    );
    let new_group = group_members(project)
        .into_iter()
        .find(|(_, members)| *members == 6)
        .map(|(group, _)| group)
        .ok_or("new group")?;
    let new_streams: Vec<u32> = crate::panes::timeline::display_order(project)
        .into_iter()
        .map(|index| &project.timeline.tracks[index])
        .filter(|track| track.kind == TrackKind::Audio)
        .flat_map(|track| track.clips.iter())
        .filter(|clip| clip.link_group.as_ref() == Some(&new_group))
        .filter(|clip| clip.asset_id() == Some(&asset_id))
        .map(|clip| clip.audio.stream_index)
        .collect();
    assert_eq!(
        new_streams,
        vec![1, 2, 3, 4, 5],
        "relinked metadata must expose the new stream in layout"
    );

    app.undo()?;
    let undone = app.snapshot();
    let asset = undone
        .project()
        .assets
        .get(&asset_id)
        .ok_or("original asset")?;
    assert_eq!(asset.metadata.duration_us, 4_000_000);
    assert_eq!(asset.metadata.audio_streams.len(), 4);
    assert_eq!(undone.project().timeline.tracks.len(), 5);
    Ok(())
}

#[test]
fn pool_reimport_updates_changed_asset_metadata_in_one_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("obs-pool.mkv");
    let mut old_metadata = obs_metadata(AssetKind::Video, 3, 1, 3_000_000);
    old_metadata.duration_us = 2_000_000;
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from("media_obs-pool"),
        kind: AssetKind::Video,
        relative_path: String::new(),
        fallback_absolute_path: path.to_string_lossy().into_owned(),
        status: AssetStatus::Online,
        metadata: old_metadata,
    });
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(project, settings)?;
    let generation = app.project_generation;
    let updated = obs_metadata(AssetKind::Video, 4, 1, 5_000_000);
    let revision = app.snapshot().revision();
    let _ = app.handle_import_finished(
        generation,
        &path,
        Ok(obs_prepared(&path, AssetKind::Video, updated)),
        &Destination::Pool,
    );
    assert!(
        app.action_error().is_none(),
        "pool relink error: {:?}",
        app.action_error()
    );
    assert_eq!(app.snapshot().revision(), revision + 1);
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let asset = snapshot
        .project()
        .assets
        .get(&AssetId::from("media_obs-pool"))
        .ok_or("pool asset")?;
    assert_eq!(asset.metadata.duration_us, 5_000_000);
    assert_eq!(asset.metadata.audio_streams.len(), 4);
    assert!(snapshot.project().timeline.tracks.is_empty());
    app.undo()?;
    assert_eq!(
        app.snapshot()
            .project()
            .assets
            .get(&AssetId::from("media_obs-pool"))
            .map(|asset| asset.metadata.duration_us),
        Some(2_000_000)
    );
    Ok(())
}

#[test]
fn existing_multitrack_asset_drop_autolayouts_unique_linked_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let metadata = obs_metadata(AssetKind::Video, 4, 1, 7_000_000);
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from("obs-asset"),
        kind: AssetKind::Video,
        relative_path: "obs.mkv".to_owned(),
        fallback_absolute_path: "/tmp/obs.mkv".to_owned(),
        status: AssetStatus::Online,
        metadata,
    });
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(project, settings)?;

    let _ = app.drop_existing_asset(AssetId::from("obs-asset"), Destination::Timeline(0, None));
    assert!(
        app.action_error().is_none(),
        "drop error: {:?}",
        app.action_error()
    );
    assert_eq!(app.engine.undo_depth(), 1);
    assert_obs_layout(&app, &AssetId::from("obs-asset"), 4, 1, 7_000_000)?;
    app.undo()?;
    assert!(app.snapshot().project().timeline.tracks.is_empty());
    assert_eq!(app.snapshot().project().assets.len(), 1);
    Ok(())
}

#[test]
fn drop_existing_obs_asset_anchors_audio_streams_to_target_audio_track()
-> Result<(), Box<dyn std::error::Error>> {
    let metadata = obs_metadata(AssetKind::Video, 4, 1, 5_000_000);
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from("obs-asset"),
        kind: AssetKind::Video,
        relative_path: "obs.mkv".to_owned(),
        fallback_absolute_path: "/tmp/obs.mkv".to_owned(),
        status: AssetStatus::Online,
        metadata,
    });
    project.push_track(Track::new(TrackId::from("v1"), TrackKind::Video, "V1"));
    project.push_track(Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"));
    project.push_track(Track::new(TrackId::from("a2"), TrackKind::Audio, "A2"));
    project.push_track(Track::new(TrackId::from("a3"), TrackKind::Audio, "A3"));
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(project, settings)?;

    let _ = app.drop_existing_asset(
        AssetId::from("obs-asset"),
        Destination::Timeline(0, Some(TrackId::from("a2"))),
    );
    assert!(
        app.action_error().is_none(),
        "drop error: {:?}",
        app.action_error()
    );
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.timeline.tracks.len(), 6);
    assert_eq!(displayed_audio_streams(project), [1, 2, 3, 4]);
    let track = |id: &str| {
        project
            .find_track(&TrackId::from(id))
            .map(|(_, track)| track)
            .ok_or("missing track")
    };
    assert!(track("a1")?.clips.is_empty());
    assert_eq!(track("a2")?.clips[0].audio.stream_index, 1);
    assert_eq!(track("a3")?.clips[0].audio.stream_index, 2);
    let a2 = project.find_track(&TrackId::from("a2")).ok_or("a2")?.0;
    let a3 = project.find_track(&TrackId::from("a3")).ok_or("a3")?.0;
    assert!(a3 > a2);
    Ok(())
}

fn occupied_obs_fixture() -> Result<(App, tempfile::TempDir), Box<dyn std::error::Error>> {
    let existing_metadata = obs_metadata(AssetKind::Video, 1, 1, 3_000_000);
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from("existing"),
        kind: AssetKind::Video,
        relative_path: "existing.mp4".to_owned(),
        fallback_absolute_path: "/tmp/existing.mp4".to_owned(),
        status: AssetStatus::Online,
        metadata: existing_metadata,
    });
    let mut video = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    video.push_clip(Clip::new_media(
        ClipId::from("existing-video"),
        AssetId::from("existing"),
        0,
        0,
        2_000_000,
    ));
    let mut audio = Track::new(TrackId::from("a1"), TrackKind::Audio, "A1");
    let mut existing_audio = Clip::new_media(
        ClipId::from("existing-audio"),
        AssetId::from("existing"),
        0,
        0,
        2_000_000,
    );
    existing_audio.audio.stream_index = 1;
    audio.push_clip(existing_audio);
    let mut locked_audio = Track::new(TrackId::from("a-locked"), TrackKind::Audio, "Locked Audio");
    locked_audio.locked = true;
    let free_audio = Track::new(TrackId::from("a2"), TrackKind::Audio, "A2");
    let mut locked_video = Track::new(TrackId::from("v-locked"), TrackKind::Video, "Locked");
    locked_video.locked = true;
    project.push_track(video);
    project.push_track(locked_audio);
    project.push_track(audio);
    project.push_track(free_audio);
    project.push_track(locked_video);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("obs-occupied.mkv");
    let metadata = obs_metadata(AssetKind::Video, 3, 1, 4_000_000);
    let prepared = obs_prepared(&path, AssetKind::Video, metadata);
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(project, settings)?;
    import_media(&mut app, path, prepared);
    Ok((app, dir))
}

#[test]
fn obs_layout_reuses_free_tracks_and_never_overwrites_locked_or_occupied_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, _dir) = occupied_obs_fixture()?;
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.timeline.tracks.len(), 8);
    let find_track = |id: &str| -> Result<&Track, Box<dyn std::error::Error>> {
        project
            .find_track(&TrackId::from(id))
            .map(|(_, track)| track)
            .ok_or_else(|| "missing track".into())
    };
    let original_video = find_track("v1")?;
    assert_eq!(original_video.clips.len(), 1);
    assert_eq!(original_video.clips[0].id, ClipId::from("existing-video"));
    let original_audio = find_track("a1")?;
    assert_eq!(original_audio.clips.len(), 1);
    assert_eq!(original_audio.clips[0].id, ClipId::from("existing-audio"));
    let locked_video = find_track("v-locked")?;
    assert!(locked_video.clips.is_empty());
    let locked_audio = find_track("a-locked")?;
    assert!(locked_audio.clips.is_empty());
    let reused_audio = find_track("a2")?;
    assert_eq!(reused_audio.clips.len(), 1);
    assert_eq!(reused_audio.clips[0].audio.stream_index, 1);
    let asset_id = AssetId::from("media_obs-occupied");
    let groups = group_members(project);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups.values().copied().collect::<Vec<_>>(), [4]);
    let imported_audio_tracks: Vec<_> = project
        .timeline
        .tracks
        .iter()
        .filter(|track| {
            track.kind == TrackKind::Audio
                && track
                    .clips
                    .iter()
                    .any(|clip| clip.asset_id() == Some(&asset_id))
        })
        .collect();
    assert_eq!(imported_audio_tracks.len(), 3);
    assert_eq!(
        imported_audio_tracks
            .iter()
            .map(|track| track.clips[0].audio.stream_index)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    for track in project.timeline.tracks.iter().filter(|track| {
        track
            .clips
            .iter()
            .any(|clip| clip.asset_id() == Some(&asset_id))
    }) {
        assert_eq!(track.clips.len(), 1);
        let clip = &track.clips[0];
        assert_eq!(clip.timeline_start, 0);
        assert_eq!(clip.duration, 4_000_000);
        assert!(clip.link_group.is_some());
    }
    app.undo()?;
    let undone = app.snapshot();
    assert_eq!(undone.project().timeline.tracks.len(), 5);
    let a2 = undone
        .project()
        .find_track(&TrackId::from("a2"))
        .map(|(_, track)| track)
        .ok_or("a2")?;
    assert!(a2.clips.is_empty());
    Ok(())
}

#[test]
fn obs_import_with_non_contiguous_stream_indices_keeps_order_and_names()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("obs-sparse.mkv");
    let mut metadata = obs_metadata(AssetKind::Video, 3, 1, 5_000_000);
    metadata.audio_streams = vec![
        audio_stream(1, Some("und")),
        audio_stream(3, None),
        audio_stream(4, Some("jpn")),
    ];
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(Project::new(CanvasSettings::default()), settings)?;
    let prepared = obs_prepared(&path, AssetKind::Video, metadata);
    import_media(&mut app, path, prepared);

    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(displayed_audio_streams(project), [1, 3, 4]);
    let audio_tracks: Vec<_> = crate::panes::timeline::display_order(project)
        .into_iter()
        .map(|index| &project.timeline.tracks[index])
        .filter(|track| track.kind == TrackKind::Audio)
        .collect();
    assert_eq!(
        audio_tracks
            .iter()
            .map(|track| track.name.as_str())
            .collect::<Vec<_>>(),
        ["Audio 1 | S1", "Audio 2 | S3", "Audio 3 | S4 (jpn)"]
    );
    let video_track = project
        .timeline
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .ok_or("video track")?;
    assert_eq!(video_track.clips[0].audio.stream_index, 1);
    Ok(())
}

#[test]
fn source_preview_multitrack_insert_and_overwrite_place_linked_streams()
-> Result<(), Box<dyn std::error::Error>> {
    for insert in [false, true] {
        let mut settings = Settings::default();
        settings.general.match_first_clip = MatchFirstClipPolicy::Never;
        let mut app = obs_app(Project::new(CanvasSettings::default()), settings)?;
        let metadata = obs_metadata(AssetKind::Video, 4, 1, 4_000_000);
        let asset = Asset::new(
            AssetId::from("obs-source"),
            AssetKind::Video,
            "obs.mkv",
            "/tmp/obs.mkv",
            metadata,
        );
        app.open_source(asset);
        let _ = app.browser_event(BrowserEvent::Seek(500_000));
        let _ = app.update(Message::Action(Action::In));
        let _ = app.browser_event(BrowserEvent::Seek(1_500_000));
        let _ = app.update(Message::Action(Action::Out));
        let _ = app.browser_event(BrowserEvent::Place(insert));
        assert!(
            app.action_error().is_none(),
            "insert={insert}: {:?}",
            app.action_error()
        );
        assert_eq!(app.engine.undo_depth(), 1);
        let snapshot = app.snapshot();
        let project = snapshot.project();
        assert_eq!(project.assets.len(), 1);
        assert_eq!(project.timeline.tracks.len(), 5);
        let asset_id = project.assets.keys().next().cloned().ok_or("asset")?;
        let clip_ids: BTreeSet<_> = all_clip_ids(&app).into_iter().collect();
        assert_eq!(clip_ids.len(), 5);
        let groups = group_members(project);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups.values().copied().collect::<Vec<_>>(), [5]);
        assert_eq!(displayed_audio_streams(project), [1, 2, 3, 4]);
        for clip in project
            .timeline
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter())
        {
            assert_eq!(clip.asset_id(), Some(&asset_id));
            assert_eq!(clip.timeline_start, 0);
            assert_eq!(clip.source_in, 500_000);
            assert_eq!(clip.duration, 1_000_000);
        }
        app.undo()?;
        assert!(app.snapshot().project().timeline.tracks.is_empty());
        assert!(app.snapshot().project().assets.is_empty());
    }
    Ok(())
}

#[test]
fn source_preview_relinks_changed_existing_asset_metadata() -> Result<(), Box<dyn std::error::Error>>
{
    let mut old_metadata = obs_metadata(AssetKind::Video, 3, 1, 4_000_000);
    old_metadata.duration_us = 4_000_000;
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from("obs-existing"),
        kind: AssetKind::Video,
        relative_path: String::new(),
        fallback_absolute_path: "/tmp/obs-source.mkv".to_owned(),
        status: AssetStatus::Online,
        metadata: old_metadata,
    });
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(project, settings)?;
    let fresh_metadata = obs_metadata(AssetKind::Video, 4, 1, 6_000_000);
    app.open_source(Asset::new(
        AssetId::from("source-fresh"),
        AssetKind::Video,
        "",
        "/tmp/obs-source.mkv",
        fresh_metadata,
    ));
    let _ = app.browser_event(BrowserEvent::Seek(5_000_000));
    let _ = app.update(Message::Action(Action::Out));
    let _ = app.browser_event(BrowserEvent::Place(false));
    assert!(
        app.action_error().is_none(),
        "source relink error: {:?}",
        app.action_error()
    );
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.assets.len(), 1);
    let asset = project
        .assets
        .get(&AssetId::from("obs-existing"))
        .ok_or("asset")?;
    assert_eq!(asset.metadata.duration_us, 6_000_000);
    assert_eq!(asset.metadata.audio_streams.len(), 4);
    assert_eq!(project.timeline.tracks.len(), 5);
    assert_eq!(displayed_audio_streams(project), [1, 2, 3, 4]);
    for clip in project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
    {
        assert_eq!(clip.duration, 5_000_000);
    }
    assert_eq!(
        group_members(project).values().copied().collect::<Vec<_>>(),
        [5]
    );
    app.undo()?;
    let undone = app.snapshot();
    let asset = undone
        .project()
        .assets
        .get(&AssetId::from("obs-existing"))
        .ok_or("asset")?;
    assert_eq!(asset.metadata.audio_streams.len(), 3);
    assert!(undone.project().timeline.tracks.is_empty());
    Ok(())
}

struct ObsStreamProvider;

impl AudioSourceProvider for ObsStreamProvider {
    fn decode(
        &mut self,
        _lane: &TrackId,
        asset: &Asset,
        stream_index: u32,
        source_in_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        let stream = asset
            .metadata
            .audio_streams
            .iter()
            .find(|stream| stream.stream_index == stream_index)
            .ok_or(AudioError::InvalidPcm("unknown stream index"))?;
        let frames = usize::try_from(us_to_sample(duration_us, stream.sample_rate))
            .map_err(|_| AudioError::SizeOverflow)?;
        let channels = usize::try_from(stream.channels).map_err(|_| AudioError::SizeOverflow)?;
        let sample = 0.05 * stream_index as f32;
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(frames.saturating_mul(channels))
            .map_err(|_| AudioError::SizeOverflow)?;
        samples.resize(frames.saturating_mul(channels), sample);
        Ok(AudioChunk {
            sample_rate: stream.sample_rate,
            channels: stream.channels as u16,
            samples: samples.into(),
            channel_stride: frames,
            start_us: source_in_us,
        })
    }
}

#[test]
fn obs_layout_mix_routes_each_stream_and_mutes_video_track()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("obs-mix.mkv");
    let metadata = AssetMetadata {
        duration_us: 100_000,
        width: 1920,
        height: 1080,
        fps: Some(Rational::new(60, 1)),
        video_codec: Some("h264".to_owned()),
        audio_streams: (1..=4).map(|index| audio_stream(index, None)).collect(),
        ..AssetMetadata::default()
    };
    let prepared = obs_prepared(&path, AssetKind::Video, metadata);
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    settings.hardware.audio_default_micro_fade_us = 0;
    let mut app = obs_app(Project::new(CanvasSettings::default()), settings)?;
    import_media(&mut app, path, prepared);

    let snapshot = app.snapshot();
    let project = snapshot.project();
    let expected_sum: f32 = (1..=4).map(|index| 0.05 * index as f32).sum();
    let mut mixer = OfflineMixer::new(project, ObsStreamProvider)?;
    assert_eq!(mixer.total_frames(), 4_800);
    let block = mixer.next_block(480)?;
    assert_eq!(block.channel_stride, 480);
    for channel in 0..2 {
        let plane = block.channel(channel).ok_or("missing stereo plane")?;
        for sample in plane {
            assert!(
                (sample - expected_sum).abs() < 1e-5,
                "channel {channel} sample {sample} expected {expected_sum}"
            );
        }
    }
    Ok(())
}

#[test]
fn obs_linked_and_single_cuts_publish_atomic_export_snapshots()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("obs.mkv");
    let metadata = obs_metadata(AssetKind::Video, 3, 1, 12_000_000);
    let prepared = obs_prepared(&path, AssetKind::Video, metadata);
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut app = obs_app(Project::new(CanvasSettings::default()), settings)?;
    let service = kerframe_session::ExportService::new();
    let bridge = service.bridge();
    app.attach_export_bridge_for_test(bridge.clone());

    import_media(&mut app, path, prepared);
    let imported = &bridge.current_snapshot()?.project;
    let ids = all_clip_ids(&app);
    let video = imported
        .project()
        .find_track(&TrackId::from("track_video"))
        .ok_or("missing video track")?
        .1;
    let clip_id = video.clips[0].id.clone();
    let _ = app.update(Message::SelectMany(ids, false));
    let _ = app.update(Message::SetTrackHeight {
        track_id: video.id.clone(),
        height: 110.0,
    });

    assert_eq!(app.selected_clips.len(), 4);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.snapshot().revision(), imported.revision());

    let _ = app.update(Message::SplitClip {
        clip_id: clip_id.clone(),
        at_us: 4_000_000,
    });
    let linked = &bridge.current_snapshot()?.project;

    assert_eq!(app.engine.undo_depth(), 2);
    assert_eq!(linked.revision(), imported.revision() + 1);
    for track in &linked.project().timeline.tracks {
        assert_eq!(track.clips.len(), 2);
        assert_eq!(track.clips[1].timeline_start, 4_000_000);
    }

    let _ = app.update(Message::SplitClipSingle {
        clip_id,
        at_us: 2_000_000,
    });
    let single = &bridge.current_snapshot()?.project;

    for track in &single.project().timeline.tracks {
        assert_eq!(
            track.clips.len(),
            if track.kind == TrackKind::Video { 3 } else { 2 }
        );
    }

    app.undo()?;
    assert_eq!(
        bridge.current_snapshot()?.project.project(),
        linked.project()
    );

    app.undo()?;
    assert_eq!(
        bridge.current_snapshot()?.project.project(),
        imported.project()
    );

    Ok(())
}
