//! Task 3.5 contracts: ripple delete/trim, linked A/V groups and synchronized split.

use std::sync::Arc;

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, CanvasSettings, Clip, ClipId,
    ColorSpace, EditCommand, EditSource, LinkGroupId, Project, ProjectEngine, Rational,
    RippleScope, TextClipData, TimeUs, Track, TrackId, TrackKind, Transaction, TrimEdge,
};

fn canvas() -> CanvasSettings {
    CanvasSettings {
        width: 640,
        height: 360,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    }
}

fn text_clip(id: &str, start: TimeUs, duration: TimeUs) -> Clip {
    Clip::new_text(ClipId::from(id), TextClipData::plain(id), start, duration)
}

fn tx(label: &str, commands: Vec<EditCommand>) -> Transaction {
    Transaction::new(label, EditSource::Human, commands)
}

fn add_text_track(project: &mut Project, id: &str, clips: Vec<Clip>) {
    let mut track = Track::new(TrackId::from(id), TrackKind::OverlayText, id);
    for clip in clips {
        track.push_clip(clip);
    }
    project.push_track(track);
}

fn linked_project() -> Project {
    let mut project = Project::new(canvas());
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    t1.push_clip(text_clip("a", 0, 1_000_000));
    let mut b = text_clip("b", 3_000_000, 1_000_000);
    b.link_group = Some("g".into());
    t1.push_clip(b);
    t1.push_clip(text_clip("c", 5_000_000, 1_000_000));
    project.push_track(t1);

    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    let mut x = text_clip("x", 0, 1_000_000);
    x.link_group = Some("g".into());
    t2.push_clip(x);
    let mut y = text_clip("y", 3_000_000, 1_000_000);
    y.link_group = Some("g".into());
    t2.push_clip(y);
    project.push_track(t2);

    let mut t3 = Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3");
    t3.push_clip(text_clip("z", 3_000_000, 1_000_000));
    project.push_track(t3);
    project
}

fn starts(project: &Project, track_id: &str) -> Vec<TimeUs> {
    project
        .timeline
        .tracks
        .iter()
        .find(|track| track.id == TrackId::from(track_id))
        .map(|track| track.clips.iter().map(|clip| clip.timeline_start).collect())
        .unwrap_or_default()
}
#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn linkable_engine() -> ProjectEngine {
    let mut project = Project::new(canvas());
    add_text_track(
        &mut project,
        "t1",
        vec![
            text_clip("a", 0, 1_000_000),
            text_clip("b", 2_000_000, 1_000_000),
        ],
    );
    add_text_track(&mut project, "t2", vec![text_clip("x", 0, 1_000_000)]);
    ProjectEngine::new(project).unwrap()
}

#[test]
fn link_and_unlink_commands_assign_and_cleanup_groups() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = linkable_engine();

    let outcome = engine.apply(tx(
        "Link",
        vec![EditCommand::LinkClips {
            clip_ids: vec![ClipId::from("a"), ClipId::from("x")],
            link_group: None,
        }],
    ))?;
    let a = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    let x = engine.project().find_clip(&ClipId::from("x")).unwrap().2;
    assert!(a.link_group.is_some());
    assert_eq!(a.link_group, x.link_group);
    assert_ne!(a.link_group.as_ref().map(LinkGroupId::as_str), Some(""));
    assert_eq!(outcome.revision, 1);

    engine.apply(tx(
        "Link explicit",
        vec![EditCommand::LinkClips {
            clip_ids: vec![ClipId::from("b"), ClipId::from("x")],
            link_group: Some(LinkGroupId::from("custom")),
        }],
    ))?;
    let b = engine.project().find_clip(&ClipId::from("b")).unwrap().2;
    let x = engine.project().find_clip(&ClipId::from("x")).unwrap().2;
    assert_eq!(b.link_group, Some(LinkGroupId::from("custom")));
    assert_eq!(x.link_group, Some(LinkGroupId::from("custom")));
    let a = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!(
        a.link_group, None,
        "old group with one remaining member is cleared"
    );

    // Unlink clears the requested clips and drops the orphaned remaining member.
    engine.apply(tx(
        "Unlink one",
        vec![EditCommand::UnlinkClips {
            clip_ids: vec![ClipId::from("b")],
        }],
    ))?;
    let b = engine.project().find_clip(&ClipId::from("b")).unwrap().2;
    let x = engine.project().find_clip(&ClipId::from("x")).unwrap().2;
    assert_eq!(b.link_group, None);
    assert_eq!(x.link_group, None);

    // Undo restores the group in one step.
    engine.undo()?;
    let b = engine.project().find_clip(&ClipId::from("b")).unwrap().2;
    let x = engine.project().find_clip(&ClipId::from("x")).unwrap().2;
    assert_eq!(b.link_group, Some(LinkGroupId::from("custom")));
    assert_eq!(x.link_group, Some(LinkGroupId::from("custom")));

    // Command serde round-trip.
    let commands = vec![
        EditCommand::LinkClips {
            clip_ids: vec![ClipId::from("a"), ClipId::from("b")],
            link_group: None,
        },
        EditCommand::UnlinkClips {
            clip_ids: vec![ClipId::from("a")],
        },
    ];
    let json = serde_json::to_string(&commands)?;
    let decoded: Vec<EditCommand> = serde_json::from_str(&json)?;
    assert_eq!(decoded, commands);
    Ok(())
}

#[test]
fn link_commands_reject_invalid_and_locked() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = linkable_engine();
    let before = engine.project().clone();
    for command in [
        EditCommand::LinkClips {
            clip_ids: vec![ClipId::from("a")],
            link_group: None,
        },
        EditCommand::LinkClips {
            clip_ids: vec![ClipId::from("a"), ClipId::from("a")],
            link_group: None,
        },
        EditCommand::LinkClips {
            clip_ids: vec![ClipId::from("a"), ClipId::from("missing")],
            link_group: None,
        },
        EditCommand::LinkClips {
            clip_ids: vec![ClipId::from("a"), ClipId::from("b")],
            link_group: Some(LinkGroupId::from("")),
        },
        EditCommand::LinkClips {
            clip_ids: vec![ClipId::from("a"), ClipId::from("b")],
            link_group: Some(LinkGroupId::from("   ")),
        },
        EditCommand::UnlinkClips { clip_ids: vec![] },
        EditCommand::UnlinkClips {
            clip_ids: vec![ClipId::from("missing")],
        },
    ] {
        assert!(
            engine.apply(tx("bad link", vec![command.clone()])).is_err(),
            "expected rejection for {command:?}"
        );
        assert_eq!(engine.project(), &before);
    }

    // Locked tracks reject link edits.
    let mut locked = Project::new(canvas());
    add_text_track(&mut locked, "t1", vec![text_clip("a", 0, 1_000_000)]);
    add_text_track(&mut locked, "t2", vec![text_clip("x", 0, 1_000_000)]);
    Arc::make_mut(&mut locked.timeline.tracks[0]).locked = true;
    let mut engine = ProjectEngine::new(locked)?;
    assert!(
        engine
            .apply(tx(
                "locked link",
                vec![EditCommand::LinkClips {
                    clip_ids: vec![ClipId::from("a"), ClipId::from("x")],
                    link_group: None,
                }],
            ))
            .is_err()
    );
    Ok(())
}

#[test]
fn ripple_delete_scopes_cover_track_all_and_linked() -> Result<(), Box<dyn std::error::Error>> {
    // TrackOnly removes the clip and closes the gap only on its track.
    let mut engine = ProjectEngine::new(linked_project())?;
    let outcome = engine.apply(tx(
        "ripple delete track",
        vec![EditCommand::RippleDelete {
            clip_id: ClipId::from("a"),
            ripple_scope: RippleScope::TrackOnly,
        }],
    ))?;
    assert!(engine.project().find_clip(&ClipId::from("a")).is_none());
    assert_eq!(starts(engine.project(), "t1"), vec![2_000_000, 4_000_000]);
    assert_eq!(starts(engine.project(), "t2"), vec![0, 3_000_000]);
    assert_eq!(starts(engine.project(), "t3"), vec![3_000_000]);
    assert_eq!(outcome.revision, 1);
    engine.undo()?;
    assert_eq!(
        starts(engine.project(), "t1"),
        vec![0, 3_000_000, 5_000_000]
    );

    // AllUnlockedTracks shifts all unlocked tracks after the deleted clip end.
    let mut project = linked_project();
    Arc::make_mut(&mut project.timeline.tracks[2]).locked = true;
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "ripple delete all",
        vec![EditCommand::RippleDelete {
            clip_id: ClipId::from("a"),
            ripple_scope: RippleScope::AllUnlockedTracks,
        }],
    ))?;
    assert_eq!(starts(engine.project(), "t1"), vec![2_000_000, 4_000_000]);
    assert_eq!(starts(engine.project(), "t2"), vec![0, 2_000_000]);
    assert_eq!(
        starts(engine.project(), "t3"),
        vec![3_000_000],
        "locked track is excluded"
    );

    // LinkedTracks shifts linked participants on other tracks only.
    let mut project = linked_project();
    Arc::make_mut(&mut project.timeline.tracks[2]).locked = true;
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "ripple delete linked",
        vec![EditCommand::RippleDelete {
            clip_id: ClipId::from("a"),
            ripple_scope: RippleScope::LinkedTracks,
        }],
    ))?;
    assert_eq!(starts(engine.project(), "t1"), vec![2_000_000, 4_000_000]);
    assert_eq!(
        starts(engine.project(), "t2"),
        vec![0, 2_000_000],
        "y shares the suffix group with b"
    );
    assert_eq!(starts(engine.project(), "t3"), vec![3_000_000]);
    Ok(())
}

#[test]
fn ripple_delete_rejects_locked_and_collisions_and_serializes_scope()
-> Result<(), Box<dyn std::error::Error>> {
    // Deleting a clip on a locked track fails without mutation.
    let mut project = linked_project();
    Arc::make_mut(&mut project.timeline.tracks[0]).locked = true;
    let mut engine = ProjectEngine::new(project)?;
    let before = engine.project().clone();
    assert!(
        engine
            .apply(tx(
                "locked delete",
                vec![EditCommand::RippleDelete {
                    clip_id: ClipId::from("a"),
                    ripple_scope: RippleScope::TrackOnly,
                }],
            ))
            .is_err()
    );
    assert_eq!(engine.project(), &before);
    assert_eq!(engine.revision(), 0);

    // A collision on another track rejects atomically.
    let mut project = linked_project();
    let mut t3 = Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3");
    t3.push_clip(text_clip("blocker", 500_000, 2_000_000));
    t3.push_clip(text_clip("later", 3_000_000, 1_000_000));
    project.timeline.tracks[2] = Arc::new(t3);
    let mut engine = ProjectEngine::new(project)?;
    let before = engine.project().clone();
    assert!(
        engine
            .apply(tx(
                "blocked ripple",
                vec![EditCommand::RippleDelete {
                    clip_id: ClipId::from("a"),
                    ripple_scope: RippleScope::AllUnlockedTracks,
                }],
            ))
            .is_err()
    );
    assert_eq!(engine.project(), &before);

    // Serialized default scope is all_unlocked_tracks.
    let json = serde_json::to_value(EditCommand::RippleDelete {
        clip_id: ClipId::from("a"),
        ripple_scope: RippleScope::default(),
    })?;
    assert_eq!(json["command"], "ripple_delete");
    let decoded: EditCommand = serde_json::from_str(&serde_json::to_string(&json)?)?;
    assert!(matches!(
        decoded,
        EditCommand::RippleDelete {
            ripple_scope: RippleScope::AllUnlockedTracks,
            ..
        }
    ));
    Ok(())
}

#[test]
fn ripple_trim_end_shifts_or_pulls_suffix() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = ProjectEngine::new(linked_project())?;

    // Trim end shorter by 0.4s: b starts at 3s, c at 5s; b duration 0.6s; c shifts left 0.4s.
    let outcome = engine.apply(tx(
        "ripple trim end",
        vec![EditCommand::RippleTrimClip {
            clip_id: ClipId::from("b"),
            edge: TrimEdge::End,
            new_boundary: 3_600_000,
            ripple_scope: RippleScope::TrackOnly,
        }],
    ))?;
    let b = engine.project().find_clip(&ClipId::from("b")).unwrap().2;
    assert_eq!(b.timeline_start, 3_000_000);
    assert_eq!(b.duration, 600_000);
    assert_eq!(
        starts(engine.project(), "t1"),
        vec![0, 3_000_000, 4_600_000]
    );
    assert_eq!(starts(engine.project(), "t2"), vec![0, 3_000_000]);
    assert_eq!(outcome.revision, 1);
    engine.undo()?;
    assert_eq!(
        starts(engine.project(), "t1"),
        vec![0, 3_000_000, 5_000_000]
    );

    // Extending b end pushes c right.
    engine.apply(tx(
        "ripple trim extend",
        vec![EditCommand::RippleTrimClip {
            clip_id: ClipId::from("b"),
            edge: TrimEdge::End,
            new_boundary: 4_500_000,
            ripple_scope: RippleScope::TrackOnly,
        }],
    ))?;
    let b = engine.project().find_clip(&ClipId::from("b")).unwrap().2;
    assert_eq!(b.duration, 1_500_000);
    assert_eq!(
        starts(engine.project(), "t1"),
        vec![0, 3_000_000, 5_500_000]
    );
    Ok(())
}

#[test]
fn ripple_trim_start_advances_source_and_preview_matches() -> Result<(), Box<dyn std::error::Error>>
{
    let mut project = linked_project();
    project.insert_asset(Asset::new(
        AssetId::from("v"),
        AssetKind::Video,
        "v.mp4",
        "",
        AssetMetadata {
            duration_us: 20_000_000,
            width: 640,
            height: 360,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    track.push_clip(Clip::new_media(
        ClipId::from("clip"),
        AssetId::from("v"),
        1_000_000,
        2_000_000,
        3_000_000,
    ));
    track.push_clip(Clip::new_media(
        ClipId::from("next"),
        AssetId::from("v"),
        5_000_000,
        0,
        1_000_000,
    ));
    project.push_track(track);
    let mut engine = ProjectEngine::new(project)?;

    // Trim start shorter by 0.2s keeps the anchor and pulls next left; source_in advances.
    engine.apply(tx(
        "ripple trim start",
        vec![EditCommand::RippleTrimClip {
            clip_id: ClipId::from("clip"),
            edge: TrimEdge::Start,
            new_boundary: 1_500_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        }],
    ))?;
    let clip = engine.project().find_clip(&ClipId::from("clip")).unwrap().2;
    assert_eq!(clip.timeline_start, 1_000_000);
    assert_eq!(clip.source_in, 2_500_000);
    assert_eq!(clip.duration, 2_500_000);
    let next = engine.project().find_clip(&ClipId::from("next")).unwrap().2;
    assert_eq!(next.timeline_start, 4_500_000);

    // Preview helper agrees with the committed ripple placement on the pre-edit project.
    engine.undo()?;
    let (preview, delta) =
        engine
            .project()
            .ripple_trim_preview(&ClipId::from("clip"), TrimEdge::Start, 1_500_000)?;
    assert_eq!(preview.timeline_start, 1_000_000);
    assert_eq!(preview.source_in, 2_500_000);
    assert_eq!(delta, -500_000);
    let (clamped, _, _) = engine.project().clamp_ripple_trim_boundary(
        &[ClipId::from("clip")],
        TrimEdge::Start,
        -100,
        RippleScope::AllUnlockedTracks,
    )?;
    assert_eq!(clamped, 0);
    Ok(())
}

#[test]
fn ripple_trim_linked_scope_and_errors_are_atomic() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = ProjectEngine::new(linked_project())?;
    // Trim a [0,1s] to 0.5s; t2 y shares suffix group g with b and shifts left on LinkedTracks.
    engine.apply(tx(
        "linked trim",
        vec![EditCommand::RippleTrimClip {
            clip_id: ClipId::from("a"),
            edge: TrimEdge::End,
            new_boundary: 500_000,
            ripple_scope: RippleScope::LinkedTracks,
        }],
    ))?;
    assert_eq!(
        starts(engine.project(), "t1"),
        vec![0, 2_500_000, 4_500_000]
    );
    assert_eq!(starts(engine.project(), "t2"), vec![0, 2_500_000]);
    assert_eq!(starts(engine.project(), "t3"), vec![3_000_000]);

    let mut engine = ProjectEngine::new(linked_project())?;
    let before = engine.project().clone();
    for command in [
        EditCommand::RippleTrimClip {
            clip_id: ClipId::from("missing"),
            edge: TrimEdge::End,
            new_boundary: 500_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        },
        EditCommand::RippleTrimClip {
            clip_id: ClipId::from("a"),
            edge: TrimEdge::End,
            new_boundary: 0,
            ripple_scope: RippleScope::AllUnlockedTracks,
        },
        EditCommand::RippleTrimClip {
            clip_id: ClipId::from("a"),
            edge: TrimEdge::Start,
            new_boundary: 2_000_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        },
    ] {
        assert!(
            engine.apply(tx("bad trim", vec![command.clone()])).is_err(),
            "expected rejection for {command:?}"
        );
        assert_eq!(engine.project(), &before);
    }
    // Locked target rejects.
    let mut project = linked_project();
    Arc::make_mut(&mut project.timeline.tracks[0]).locked = true;
    let mut engine = ProjectEngine::new(project)?;
    assert!(
        engine
            .apply(tx(
                "locked trim",
                vec![EditCommand::RippleTrimClip {
                    clip_id: ClipId::from("a"),
                    edge: TrimEdge::End,
                    new_boundary: 500_000,
                    ripple_scope: RippleScope::TrackOnly,
                }],
            ))
            .is_err()
    );
    Ok(())
}

#[test]
fn synchronized_split_assigns_one_fresh_group_to_right_halves()
-> Result<(), Box<dyn std::error::Error>> {
    // Single split keeps the original group on the left and leaves the right half unlinked.
    let mut engine = ProjectEngine::new(linked_project())?;
    engine.apply(tx(
        "single split",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("b"),
            at_us: 3_500_000,
        }],
    ))?;
    let left = engine.project().find_clip(&ClipId::from("b")).unwrap().2;
    assert_eq!(left.link_group, Some(LinkGroupId::from("g")));
    let right = engine
        .project()
        .timeline
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.id != ClipId::from("b") && clip.timeline_start == 3_500_000)
        .ok_or("right half")?;
    assert_eq!(right.link_group, None);

    // Synchronous split of every group participant gives right halves one new shared group.
    let mut engine = ProjectEngine::new(linked_project())?;
    let outcome = engine.apply(tx(
        "sync split",
        vec![
            EditCommand::SplitClip {
                clip_id: ClipId::from("x"),
                at_us: 500_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("b"),
                at_us: 3_500_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("y"),
                at_us: 3_500_000,
            },
        ],
    ))?;
    let tracks = &outcome.snapshot.project().timeline.tracks;
    let find = |id: &str| {
        tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id.as_str() == id)
            .cloned()
    };
    let left_b = find("b").ok_or("left b")?;
    let left_y = find("y").ok_or("left y")?;
    assert_eq!(left_b.link_group, Some(LinkGroupId::from("g")));
    assert_eq!(left_y.link_group, Some(LinkGroupId::from("g")));
    let right_x = tracks[1]
        .clips
        .iter()
        .find(|clip| clip.timeline_start == 500_000)
        .cloned()
        .ok_or("right x")?;
    let right_b = tracks[0]
        .clips
        .iter()
        .find(|clip| clip.timeline_start == 3_500_000 && clip.id != ClipId::from("y"))
        .cloned()
        .ok_or("right b")?;
    let right_y = tracks[1]
        .clips
        .iter()
        .find(|clip| clip.timeline_start == 3_500_000)
        .cloned()
        .ok_or("right y")?;
    assert!(right_b.link_group.is_some());
    assert_eq!(right_b.link_group, right_y.link_group);
    assert_eq!(right_b.link_group, right_x.link_group);
    assert_ne!(right_b.link_group, Some(LinkGroupId::from("g")));
    assert_eq!(engine.undo_depth(), 1);
    engine.undo()?;
    assert_eq!(engine.project().timeline.tracks[0].clips.len(), 3);
    Ok(())
}

#[test]
fn j_l_cut_is_a_single_transaction_on_the_linked_audio_clip()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(canvas());
    project.insert_asset(Asset::new(
        AssetId::from("av"),
        AssetKind::Video,
        "av.mp4",
        "",
        AssetMetadata {
            duration_us: 20_000_000,
            width: 640,
            height: 360,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut video = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    let mut video_clip = Clip::new_media(
        ClipId::from("video"),
        AssetId::from("av"),
        1_000_000,
        2_000_000,
        4_000_000,
    );
    video_clip.link_group = Some(LinkGroupId::from("av"));
    video.push_clip(video_clip);
    project.push_track(video);
    let mut audio = Track::new(TrackId::from("a1"), TrackKind::Audio, "A1");
    let mut audio_clip = Clip::new_media(
        ClipId::from("audio"),
        AssetId::from("av"),
        1_000_000,
        2_000_000,
        4_000_000,
    );
    audio_clip.link_group = Some(LinkGroupId::from("av"));
    audio.push_clip(audio_clip);
    project.push_track(audio);
    let mut engine = ProjectEngine::new(project)?;
    // J-cut: trim audio start while video keeps its original start; one atomic step.
    engine.apply(tx(
        "J-cut",
        vec![EditCommand::TrimClip {
            clip_id: ClipId::from("audio"),
            edge: TrimEdge::Start,
            new_boundary: 1_500_000,
        }],
    ))?;
    let video = engine
        .project()
        .find_clip(&ClipId::from("video"))
        .unwrap()
        .2;
    let audio = engine
        .project()
        .find_clip(&ClipId::from("audio"))
        .unwrap()
        .2;
    assert_eq!(video.timeline_start, 1_000_000);
    assert_eq!(video.duration, 4_000_000);
    assert_eq!(audio.timeline_start, 1_500_000);
    assert_eq!(audio.duration, 3_500_000);
    assert_eq!(engine.undo_depth(), 1);
    engine.undo()?;
    let audio = engine
        .project()
        .find_clip(&ClipId::from("audio"))
        .unwrap()
        .2;
    assert_eq!(audio.timeline_start, 1_000_000);
    Ok(())
}

#[test]
fn unlink_and_remove_handle_locked_partner_and_locked_track_rejection()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(canvas());
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    let mut a = text_clip("a", 0, 1_000_000);
    a.link_group = Some("pair".into());
    t1.push_clip(a);
    project.push_track(t1);
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    t2.locked = true;
    let mut partner = text_clip("partner", 0, 1_000_000);
    partner.link_group = Some("pair".into());
    t2.push_clip(partner);
    project.push_track(t2);
    let mut engine = ProjectEngine::new(project)?;

    // UnlinkClips on a locked track rejects without mutation.
    let before = engine.project().clone();
    assert!(
        engine
            .apply(tx(
                "locked unlink",
                vec![EditCommand::UnlinkClips {
                    clip_ids: vec![ClipId::from("partner")],
                }],
            ))
            .is_err()
    );
    assert_eq!(engine.project(), &before);

    // Unlinking the unlocked member clears the orphaned group on the locked partner.
    engine.apply(tx(
        "unlink unlocked",
        vec![EditCommand::UnlinkClips {
            clip_ids: vec![ClipId::from("a")],
        }],
    ))?;
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("a"))
            .unwrap()
            .2
            .link_group,
        None
    );
    assert_eq!(
        engine.project().timeline.tracks[1].clips[0].link_group,
        None
    );
    engine.undo()?;
    assert_eq!(
        engine.project().timeline.tracks[1].clips[0].link_group,
        Some(LinkGroupId::from("pair"))
    );

    // Removing the unlocked member also normalizes the locked partner.
    engine.apply(tx(
        "remove unlocked",
        vec![EditCommand::RemoveClip {
            clip_id: ClipId::from("a"),
        }],
    ))?;
    assert_eq!(
        engine.project().timeline.tracks[1].clips[0].link_group,
        None
    );
    Ok(())
}

#[test]
fn double_synchronous_split_assigns_fresh_group_per_cut_time()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(canvas());
    for (track_id, clip_id) in [("t1", "v"), ("t2", "a")] {
        let mut track = Track::new(TrackId::from(track_id), TrackKind::OverlayText, track_id);
        let mut clip = text_clip(clip_id, 0, 4_000_000);
        clip.link_group = Some("pair".into());
        track.push_clip(clip);
        project.push_track(track);
    }
    let mut engine = ProjectEngine::new(project)?;
    // Two synchronous cuts at 3s and 2s, applied in descending order so both hit the
    // original clip ids; each cut must get its own fresh LinkGroupId.
    engine.apply(tx(
        "two sync cuts",
        vec![
            EditCommand::SplitClip {
                clip_id: ClipId::from("v"),
                at_us: 3_000_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("a"),
                at_us: 3_000_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("v"),
                at_us: 2_000_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("a"),
                at_us: 2_000_000,
            },
        ],
    ))?;
    let project = engine.project();
    let find = |track: &str, start: TimeUs| {
        project
            .timeline
            .tracks
            .iter()
            .find(|t| t.id == TrackId::from(track))
            .unwrap()
            .clips
            .iter()
            .find(|c| c.timeline_start == start)
            .cloned()
            .unwrap()
    };
    let v_left = find("t1", 0);
    let a_left = find("t2", 0);
    let v_2 = find("t1", 2_000_000);
    let a_2 = find("t2", 2_000_000);
    let v_3 = find("t1", 3_000_000);
    let a_3 = find("t2", 3_000_000);
    assert_eq!(v_left.link_group, Some(LinkGroupId::from("pair")));
    assert_eq!(a_left.link_group, Some(LinkGroupId::from("pair")));
    assert!(v_2.link_group.is_some());
    assert_eq!(v_2.link_group, a_2.link_group);
    assert!(v_3.link_group.is_some());
    assert_eq!(v_3.link_group, a_3.link_group);
    assert_ne!(v_2.link_group, v_3.link_group);
    assert_ne!(v_2.link_group, Some(LinkGroupId::from("pair")));
    assert_ne!(v_3.link_group, Some(LinkGroupId::from("pair")));
    Ok(())
}

#[test]
fn ripple_trim_clamp_respects_collisions_on_other_tracks() -> Result<(), Box<dyn std::error::Error>>
{
    let mut project = Project::new(canvas());
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    t1.push_clip(text_clip("a", 0, 2_000_000));
    t1.push_clip(text_clip("b", 2_000_000, 1_000_000));
    project.push_track(t1);
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    t2.push_clip(text_clip("c", 0, 1_500_000));
    t2.push_clip(text_clip("d", 2_000_000, 1_000_000));
    project.push_track(t2);
    let mut engine = ProjectEngine::new(project)?;
    // Shrinking a below 1.5s would shift d into c on t2.
    let (clamped, trimmed, delta) = engine.project().clamp_ripple_trim_boundary(
        &[ClipId::from("a")],
        TrimEdge::End,
        1_000_000,
        RippleScope::AllUnlockedTracks,
    )?;
    assert_eq!(clamped, 1_500_000);
    assert_eq!(trimmed.duration, 1_500_000);
    assert_eq!(delta, -500_000);
    // Applying the clamped boundary commits cleanly.
    engine.apply(tx(
        "ripple trim clamped",
        vec![EditCommand::RippleTrimClip {
            clip_id: ClipId::from("a"),
            edge: TrimEdge::End,
            new_boundary: clamped,
            ripple_scope: RippleScope::AllUnlockedTracks,
        }],
    ))?;
    assert_eq!(starts(engine.project(), "t2"), vec![0, 1_500_000]);
    Ok(())
}

#[test]
fn ripple_delete_clips_removes_linked_pair_and_shifts_all_tracks_atomically()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(canvas());
    let mut v1 = Track::new(TrackId::from("v1"), TrackKind::OverlayText, "V1");
    let mut video = text_clip("v1", 0, 2_000_000);
    video.link_group = Some("av".into());
    v1.push_clip(video);
    v1.push_clip(text_clip("v2", 2_000_000, 2_000_000));
    project.push_track(v1);
    let mut a1 = Track::new(TrackId::from("a1"), TrackKind::OverlayText, "A1");
    let mut audio = text_clip("a1", 0, 2_000_000);
    audio.link_group = Some("av".into());
    a1.push_clip(audio);
    a1.push_clip(text_clip("a2", 2_000_000, 2_000_000));
    project.push_track(a1);
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    t1.push_clip(text_clip("sub", 2_000_000, 1_000_000));
    project.push_track(t1);
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "ripple delete pair",
        vec![EditCommand::RippleDeleteClips {
            clip_ids: vec![ClipId::from("v1"), ClipId::from("a1")],
            ripple_scope: RippleScope::AllUnlockedTracks,
        }],
    ))?;
    let project = engine.project();
    assert!(project.find_clip(&ClipId::from("v1")).is_none());
    assert!(project.find_clip(&ClipId::from("a1")).is_none());
    assert_eq!(starts(project, "v1"), vec![0]);
    assert_eq!(starts(project, "a1"), vec![0]);
    assert_eq!(starts(project, "t1"), vec![0]);
    // Different intervals are rejected atomically.
    let before = project.clone();
    assert!(
        engine
            .apply(tx(
                "bad batch",
                vec![EditCommand::RippleDeleteClips {
                    clip_ids: vec![ClipId::from("v2"), ClipId::from("sub")],
                    ripple_scope: RippleScope::AllUnlockedTracks,
                }],
            ))
            .is_err()
    );
    assert_eq!(engine.project(), &before);
    Ok(())
}

#[test]
fn linked_tracks_shifts_whole_suffix_on_participating_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(canvas());
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    let mut a = text_clip("a", 0, 1_000_000);
    a.link_group = Some("g".into());
    t1.push_clip(a);
    let mut b = text_clip("b", 2_000_000, 1_000_000);
    b.link_group = Some("g".into());
    t1.push_clip(b);
    t1.push_clip(text_clip("c", 4_000_000, 1_000_000));
    project.push_track(t1);
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    let mut x = text_clip("x", 0, 1_000_000);
    x.link_group = Some("g".into());
    t2.push_clip(x);
    t2.push_clip(text_clip("sfx", 1_500_000, 500_000));
    let mut y = text_clip("y", 2_000_000, 1_000_000);
    y.link_group = Some("g".into());
    t2.push_clip(y);
    project.push_track(t2);
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "linked trim whole suffix",
        vec![EditCommand::RippleTrimClip {
            clip_id: ClipId::from("a"),
            edge: TrimEdge::End,
            new_boundary: 500_000,
            ripple_scope: RippleScope::LinkedTracks,
        }],
    ))?;
    assert_eq!(
        starts(engine.project(), "t1"),
        vec![0, 1_500_000, 3_500_000]
    );
    assert_eq!(
        starts(engine.project(), "t2"),
        vec![0, 1_000_000, 1_500_000],
        "unrelated SFX on a participating linked track shifts with the whole suffix"
    );
    Ok(())
}

#[test]
fn ripple_delete_clips_track_only_and_linked_tracks_shift_all_target_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(canvas());
    for (track_id, first, second) in [
        ("t1", "c1", "c1_next"),
        ("t2", "c2", "c2_next"),
        ("t3", "c3", "c3_next"),
    ] {
        let mut track = Track::new(TrackId::from(track_id), TrackKind::OverlayText, track_id);
        track.push_clip(text_clip(first, 0, 2_000_000));
        track.push_clip(text_clip(second, 2_000_000, 2_000_000));
        project.push_track(track);
    }
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "batch track only",
        vec![EditCommand::RippleDeleteClips {
            clip_ids: vec![ClipId::from("c1"), ClipId::from("c2")],
            ripple_scope: RippleScope::TrackOnly,
        }],
    ))?;
    assert_eq!(starts(engine.project(), "t1"), vec![0]);
    assert_eq!(starts(engine.project(), "t2"), vec![0]);
    assert_eq!(
        starts(engine.project(), "t3"),
        vec![0, 2_000_000],
        "non-target track stays untouched for TrackOnly"
    );
    engine.undo()?;

    // Two unlinked targets on different tracks: LinkedTracks still includes both target tracks.
    let mut project = engine.project().clone();
    for track in &mut project.timeline.tracks {
        for slot in &mut Arc::make_mut(track).clips {
            Arc::make_mut(slot).link_group = None;
        }
    }
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "batch linked tracks",
        vec![EditCommand::RippleDeleteClips {
            clip_ids: vec![ClipId::from("c1"), ClipId::from("c2")],
            ripple_scope: RippleScope::LinkedTracks,
        }],
    ))?;
    assert_eq!(starts(engine.project(), "t1"), vec![0]);
    assert_eq!(starts(engine.project(), "t2"), vec![0]);
    assert_eq!(
        starts(engine.project(), "t3"),
        vec![0, 2_000_000],
        "unrelated track stays untouched for LinkedTracks"
    );
    Ok(())
}

fn linked_pair_project() -> Project {
    let mut project = Project::new(canvas());
    let mut v1 = Track::new(TrackId::from("v1"), TrackKind::OverlayText, "V1");
    let mut video = text_clip("video", 0, 2_000_000);
    video.link_group = Some("av".into());
    v1.push_clip(video);
    v1.push_clip(text_clip("v2", 2_000_000, 2_000_000));
    project.push_track(v1);
    let mut a1 = Track::new(TrackId::from("a1"), TrackKind::OverlayText, "A1");
    let mut audio = text_clip("audio", 0, 2_000_000);
    audio.link_group = Some("av".into());
    a1.push_clip(audio);
    a1.push_clip(text_clip("a2", 2_000_000, 2_000_000));
    project.push_track(a1);
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    t1.push_clip(text_clip("sub", 2_000_000, 1_000_000));
    project.push_track(t1);
    project
}

#[test]
fn ripple_trim_clips_shrink_and_extend_pair() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = ProjectEngine::new(linked_pair_project())?;
    let pair = [ClipId::from("video"), ClipId::from("audio")];

    // Shrink end of both linked clips together.
    engine.apply(tx(
        "ripple trim pair shrink",
        vec![EditCommand::RippleTrimClips {
            clip_ids: pair.to_vec(),
            edge: TrimEdge::End,
            new_boundary: 1_500_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        }],
    ))?;
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("video"))
            .unwrap()
            .2
            .duration,
        1_500_000
    );
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("audio"))
            .unwrap()
            .2
            .duration,
        1_500_000
    );
    assert_eq!(starts(engine.project(), "v1"), vec![0, 1_500_000]);
    assert_eq!(starts(engine.project(), "a1"), vec![0, 1_500_000]);
    assert_eq!(starts(engine.project(), "t1"), vec![1_500_000]);
    assert_eq!(engine.undo_depth(), 1);
    engine.undo()?;

    // Extend end of both linked clips together.
    engine.apply(tx(
        "ripple trim pair extend",
        vec![EditCommand::RippleTrimClips {
            clip_ids: pair.to_vec(),
            edge: TrimEdge::End,
            new_boundary: 2_500_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        }],
    ))?;
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("video"))
            .unwrap()
            .2
            .duration,
        2_500_000
    );
    assert_eq!(starts(engine.project(), "v1"), vec![0, 2_500_000]);
    assert_eq!(starts(engine.project(), "a1"), vec![0, 2_500_000]);
    assert_eq!(starts(engine.project(), "t1"), vec![2_500_000]);
    engine.undo()?;
    Ok(())
}

#[test]
fn ripple_trim_clips_start_keeps_anchor_and_shifts_suffix() -> Result<(), Box<dyn std::error::Error>>
{
    let mut engine = ProjectEngine::new(linked_pair_project())?;
    let pair = [ClipId::from("video"), ClipId::from("audio")];

    // Start trim keeps both starts at 0 and shifts the suffix left.
    engine.apply(tx(
        "ripple trim pair start",
        vec![EditCommand::RippleTrimClips {
            clip_ids: pair.to_vec(),
            edge: TrimEdge::Start,
            new_boundary: 500_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        }],
    ))?;
    let video = engine
        .project()
        .find_clip(&ClipId::from("video"))
        .unwrap()
        .2;
    let audio = engine
        .project()
        .find_clip(&ClipId::from("audio"))
        .unwrap()
        .2;
    assert_eq!(video.timeline_start, 0);
    assert_eq!(audio.timeline_start, 0);
    assert_eq!(video.duration, 1_500_000);
    assert_eq!(audio.duration, 1_500_000);
    assert_eq!(starts(engine.project(), "v1"), vec![0, 1_500_000]);
    engine.undo()?;
    Ok(())
}

#[test]
fn ripple_trim_clips_clamps_pair_against_other_track_collision()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = linked_pair_project();
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    t2.push_clip(text_clip("c", 0, 1_500_000));
    t2.push_clip(text_clip("d", 2_000_000, 1_000_000));
    project.push_track(t2);
    let mut engine = ProjectEngine::new(project)?;
    let pair = [ClipId::from("video"), ClipId::from("audio")];

    // Clamp against a collision on another track for the whole target slice.
    let (clamped, trimmed, delta) = engine.project().clamp_ripple_trim_boundary(
        &pair,
        TrimEdge::End,
        1_000_000,
        RippleScope::AllUnlockedTracks,
    )?;
    assert_eq!(clamped, 1_500_000);
    assert_eq!(trimmed.duration, 1_500_000);
    assert_eq!(delta, -500_000);
    engine.apply(tx(
        "ripple trim pair clamped",
        vec![EditCommand::RippleTrimClips {
            clip_ids: pair.to_vec(),
            edge: TrimEdge::End,
            new_boundary: clamped,
            ripple_scope: RippleScope::AllUnlockedTracks,
        }],
    ))?;
    assert_eq!(starts(engine.project(), "t2"), vec![0, 1_500_000]);
    Ok(())
}

#[test]
fn prepare_split_links_j_cut_and_partial_group_splits() -> Result<(), Box<dyn std::error::Error>> {
    // J-cut: video splits at 1s and 2s, linked audio only at 2s. Only the 2s pair shares a group.
    let mut project = Project::new(canvas());
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    let mut video = text_clip("video", 0, 4_000_000);
    video.link_group = Some("pair".into());
    t1.push_clip(video);
    project.push_track(t1);
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    let mut audio = text_clip("audio", 1_500_000, 2_500_000);
    audio.link_group = Some("pair".into());
    t2.push_clip(audio);
    project.push_track(t2);
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "j-cut split",
        vec![
            EditCommand::SplitClip {
                clip_id: ClipId::from("video"),
                at_us: 2_000_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("audio"),
                at_us: 2_000_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("video"),
                at_us: 1_000_000,
            },
        ],
    ))?;
    let project = engine.project();
    let find = |track: &str, start: TimeUs| {
        project
            .timeline
            .tracks
            .iter()
            .find(|t| t.id == TrackId::from(track))
            .unwrap()
            .clips
            .iter()
            .find(|c| c.timeline_start == start)
            .cloned()
            .unwrap()
    };
    let v2 = find("t1", 2_000_000);
    let a2 = find("t2", 2_000_000);
    let v1 = find("t1", 1_000_000);
    assert!(v2.link_group.is_some());
    assert_eq!(v2.link_group, a2.link_group);
    assert_eq!(v1.link_group, None, "unsynchronised 1s cut stays unlinked");
    assert_eq!(find("t1", 0).link_group, Some(LinkGroupId::from("pair")));
    assert_eq!(
        find("t2", 1_500_000).link_group,
        Some(LinkGroupId::from("pair"))
    );

    // Partial group split (third member on a locked track is not split) gives right halves None.
    let mut project = Project::new(canvas());
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    let mut v = text_clip("v", 0, 2_000_000);
    v.link_group = Some("grp".into());
    t1.push_clip(v);
    project.push_track(t1);
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    let mut a = text_clip("a", 0, 2_000_000);
    a.link_group = Some("grp".into());
    t2.push_clip(a);
    project.push_track(t2);
    let mut t3 = Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3");
    t3.locked = true;
    let mut third = text_clip("third", 0, 2_000_000);
    third.link_group = Some("grp".into());
    t3.push_clip(third);
    project.push_track(t3);
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "partial split",
        vec![
            EditCommand::SplitClip {
                clip_id: ClipId::from("v"),
                at_us: 1_000_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("a"),
                at_us: 1_000_000,
            },
        ],
    ))?;
    let project = engine.project();
    let right_v = project
        .timeline
        .tracks
        .iter()
        .flat_map(|t| &t.clips)
        .find(|c| c.timeline_start == 1_000_000 && c.id != ClipId::from("third"))
        .cloned()
        .unwrap();
    assert_eq!(right_v.link_group, None);
    Ok(())
}
