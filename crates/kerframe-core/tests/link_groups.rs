use std::sync::Arc;

use kerframe_core::{
    CanvasSettings, Clip, ClipId, EditCommand, EditSource, LinkGroupId, Project, ProjectEngine,
    TextClipData, Track, TrackId, TrackKind, Transaction,
};

fn linked_pair_project() -> Project {
    let mut project = Project::new(CanvasSettings::default());
    for (track_id, clip_id) in [("t1", "video-link"), ("t2", "audio-link")] {
        let mut track = Track::new(TrackId::from(track_id), TrackKind::OverlayText, track_id);
        let mut clip = Clip::new_text(
            ClipId::from(clip_id),
            TextClipData::plain(clip_id),
            0,
            1_000_000,
        );
        clip.link_group = Some(LinkGroupId::from("pair"));
        track.push_clip(clip);
        project.push_track(track);
    }
    project
}

#[test]
fn duplicate_and_overwrite_never_create_singleton_link_groups()
-> Result<(), Box<dyn std::error::Error>> {
    let mut engine = ProjectEngine::new(linked_pair_project())?;

    // Duplicating one member of a pair leaves the copy unlinked.
    engine.apply(Transaction::new(
        "duplicate single",
        EditSource::Human,
        vec![EditCommand::DuplicateClips {
            clip_ids: vec![ClipId::from("video-link")],
            delta_us: 2_000_000,
            target_track_offset: 0,
        }],
    ))?;
    let single_copy_group = engine.project().timeline.tracks[0]
        .clips
        .iter()
        .find(|clip| clip.id != ClipId::from("video-link"))
        .ok_or("single copy")?
        .link_group
        .clone();
    assert_eq!(single_copy_group, None);
    engine.undo()?;

    // Duplicating both members gives the copies one fresh shared group.
    engine.apply(Transaction::new(
        "duplicate pair",
        EditSource::Human,
        vec![EditCommand::DuplicateClips {
            clip_ids: vec![ClipId::from("video-link"), ClipId::from("audio-link")],
            delta_us: 2_000_000,
            target_track_offset: 0,
        }],
    ))?;
    let video_group = engine.project().timeline.tracks[0]
        .clips
        .iter()
        .find(|clip| clip.id != ClipId::from("video-link"))
        .ok_or("video copy")?
        .link_group
        .clone();
    let audio_group = engine.project().timeline.tracks[1]
        .clips
        .iter()
        .find(|clip| clip.id != ClipId::from("audio-link"))
        .ok_or("audio copy")?
        .link_group
        .clone();
    assert!(video_group.is_some());
    assert_eq!(video_group, audio_group);
    assert_ne!(video_group, Some(LinkGroupId::from("pair")));
    engine.undo()?;

    // Overwriting with a single clip carrying a source group clears the singleton.
    let mut target = Project::new(CanvasSettings::default());
    target.push_track(Track::new(
        TrackId::from("t1"),
        TrackKind::OverlayText,
        "t1",
    ));
    let mut overwrite_engine = ProjectEngine::new(target)?;
    let mut clip = Clip::new_text(
        ClipId::from("solo"),
        TextClipData::plain("solo"),
        0,
        500_000,
    );
    clip.link_group = Some(LinkGroupId::from("orphan"));
    overwrite_engine.apply(Transaction::new(
        "overwrite solo",
        EditSource::Human,
        vec![EditCommand::OverwriteClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(clip),
        }],
    ))?;
    assert_eq!(
        overwrite_engine.project().timeline.tracks[0].clips[0].link_group,
        None
    );
    Ok(())
}

#[test]
fn removing_one_linked_member_clears_orphaned_group_in_same_transaction() {
    let mut engine = match ProjectEngine::new(linked_pair_project()) {
        Ok(engine) => engine,
        Err(error) => panic!("engine: {error}"),
    };
    let outcome = engine.apply(Transaction::new(
        "remove one",
        EditSource::Human,
        vec![EditCommand::RemoveClip {
            clip_id: ClipId::from("video-link"),
        }],
    ));
    assert!(outcome.is_ok(), "remove failed: {outcome:?}");
    let remaining = Arc::clone(&engine.project().timeline.tracks[1].clips[0]);
    assert_eq!(remaining.link_group, None);
    assert!(engine.undo().is_ok());
    assert_eq!(
        engine.project().timeline.tracks[0].clips[0].link_group,
        Some(LinkGroupId::from("pair"))
    );
    assert_eq!(
        engine.project().timeline.tracks[1].clips[0].link_group,
        Some(LinkGroupId::from("pair"))
    );

    let removed_track = engine.apply(Transaction::new(
        "remove track",
        EditSource::Human,
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("t2"),
        }],
    ));
    assert!(
        removed_track.is_ok(),
        "remove track failed: {removed_track:?}"
    );
    assert_eq!(
        engine.project().timeline.tracks[0].clips[0].link_group,
        None
    );
}
