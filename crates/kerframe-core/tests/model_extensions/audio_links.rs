use super::support::*;

#[test]
fn crossfade_speed_curve_forward_and_reverse_validate() {
    let curve = || SpeedCurve {
        points: vec![
            SpeedPoint {
                time_us: 0,
                speed: 1.0,
            },
            SpeedPoint {
                time_us: 1_000_000,
                speed: 3.0,
            },
        ],
    };
    let mut forward_left = media_clip("left", "a1", 0, 0, 1_000_000);
    let mut forward_right = media_clip("right", "a1", 1_000_000, 700_000, 1_000_000);
    forward_right.time_remap = TimeRemap::SpeedCurve {
        curve: curve(),
        reverse: false,
    };
    forward_left.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("right"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let forward = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![track_with(
            "audio",
            TrackKind::Audio,
            vec![forward_left, forward_right],
        )],
        [],
    );
    assert!(forward.validate().is_ok());

    let mut reverse_left = media_clip("rleft", "a1", 0, 0, 1_000_000);
    let mut reverse_right = media_clip("rright", "a1", 1_000_000, 7_400_000, 1_000_000);
    reverse_right.time_remap = TimeRemap::SpeedCurve {
        curve: curve(),
        reverse: true,
    };
    reverse_left.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("rright"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let reverse = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![track_with(
            "audio",
            TrackKind::Audio,
            vec![reverse_left, reverse_right],
        )],
        [],
    );
    assert!(reverse.validate().is_ok());
}

#[test]
fn compound_audio_clips_keep_crossfade_across_trim() {
    let inner_timeline = Timeline {
        work_area: None,
        markers: Vec::new(),
        tracks: vec![Arc::new(track_with(
            "inner-audio",
            TrackKind::Audio,
            vec![media_clip("inner", "a1", 0, 0, 5_000_000)],
        ))],
    };
    let mut compound_left =
        Clip::new_compound(ClipId::from("ca"), CompoundId::from("c1"), 0, 0, 1_000_000);
    let compound_right = Clip::new_compound(
        ClipId::from("cb"),
        CompoundId::from("c1"),
        1_000_000,
        2_000_000,
        1_000_000,
    );
    compound_left.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("cb"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let compound_project = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![track_with(
            "audio",
            TrackKind::Audio,
            vec![compound_left, compound_right],
        )],
        [(CompoundId::from("c1"), inner_timeline)],
    );
    let mut compound_engine = ProjectEngine::new(compound_project).unwrap();
    compound_engine
        .apply(Transaction::new(
            "trim compound right",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("cb"),
                edge: TrimEdge::End,
                new_boundary: 1_500_000,
            }],
        ))
        .unwrap();
    let left = compound_engine
        .project()
        .find_clip(&ClipId::from("ca"))
        .unwrap()
        .2;
    assert_eq!(
        left.audio
            .crossfade_out
            .as_ref()
            .map(|fade| fade.duration_us),
        Some(1_000_000)
    );
}

#[test]
fn split_clip_keeps_link_group_on_left_only() {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 10_000_000));
    let mut clip = media_clip("linked", "v1", 0, 0, 2_000_000);
    clip.link_group = Some(LinkGroupId::from("group-1"));
    project.push_track(track_with("v", TrackKind::Video, vec![clip]));
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(Transaction::new(
            "split linked clip",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("linked"),
                at_us: 1_000_000,
            }],
        ))
        .unwrap();
    let left = engine
        .project()
        .find_clip(&ClipId::from("linked"))
        .unwrap()
        .2;
    let right = engine
        .project()
        .find_clip(&ClipId::from("linked_split_1000000"))
        .unwrap()
        .2;
    assert_eq!(left.link_group, Some(LinkGroupId::from("group-1")));
    assert_eq!(right.link_group, None);
    engine.undo().unwrap();
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("linked"))
            .unwrap()
            .2
            .link_group,
        Some(LinkGroupId::from("group-1"))
    );
}

#[test]
fn duplicate_clips_refreshes_ids_groups_and_resets_crossfades() {
    let mut a = media_clip("a", "a1", 0, 0, 1_000_000);
    a.link_group = Some("pair".into());
    a.effects.push(Effect::new(
        EffectId::from("fx_a"),
        EffectKind::color_grade(),
    ));
    a.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("b"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let mut b = media_clip("b", "a1", 1_000_000, 700_000, 1_000_000);
    b.link_group = Some("pair".into());
    let mut source = track_with("src", TrackKind::Audio, vec![a, b]);
    source.locked = true;
    let target = track_with("dst", TrackKind::Audio, vec![]);
    let project = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![source, target],
        [],
    );
    project.validate().unwrap();
    let original = project.clone();
    let mut engine = ProjectEngine::new(project).unwrap();
    let dup = |delta_us| {
        Transaction::new(
            "duplicate",
            EditSource::Human,
            vec![EditCommand::DuplicateClips {
                clip_ids: vec!["a".into(), "b".into()],
                delta_us,
                target_track_offset: 1,
            }],
        )
    };
    engine.apply(dup(3_000_000)).unwrap();
    let source_track = &engine.project().timeline.tracks[0];
    let target_track = &engine.project().timeline.tracks[1];
    assert!(source_track.locked);
    assert_eq!(source_track.clips.len(), 2);
    assert_eq!(
        source_track.clips[0]
            .audio
            .crossfade_out
            .as_ref()
            .unwrap()
            .next_clip_id,
        ClipId::from("b")
    );
    assert_eq!(source_track.clips[0].id, ClipId::from("a"));
    assert_eq!(source_track.clips[0].effects[0].id, EffectId::from("fx_a"));
    assert_eq!(target_track.clips.len(), 2);
    assert_eq!(target_track.clips[0].timeline_start, 3_000_000);
    assert_eq!(target_track.clips[1].timeline_start, 4_000_000);
    assert_ne!(target_track.clips[0].id, ClipId::from("a"));
    assert_ne!(target_track.clips[1].id, ClipId::from("b"));
    assert_ne!(target_track.clips[0].effects[0].id, EffectId::from("fx_a"));
    assert!(
        target_track
            .clips
            .iter()
            .all(|clip| clip.audio.crossfade_out.is_none())
    );
    let copy_group = target_track.clips[0].link_group.clone().unwrap();
    assert_eq!(target_track.clips[1].link_group, Some(copy_group.clone()));
    assert_ne!(copy_group, LinkGroupId::from("pair"));

    engine
        .apply(Transaction::new(
            "lock target",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TrackLocked {
                    track_id: "dst".into(),
                    locked: true,
                },
            }],
        ))
        .unwrap();
    let locked_revision = engine.project().clone();
    assert!(engine.apply(dup(6_000_000)).is_err());
    assert_eq!(engine.project(), &locked_revision);
    engine.undo().unwrap();
    assert!(
        engine
            .apply(Transaction::new(
                "duplicate overlap",
                EditSource::Human,
                vec![EditCommand::DuplicateClips {
                    clip_ids: vec!["a".into()],
                    delta_us: 3_000_000,
                    target_track_offset: 1,
                }],
            ))
            .is_err()
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    engine.redo().unwrap();
    assert_eq!(engine.project().timeline.tracks[1].clips.len(), 2);
}

#[test]
fn duplicate_clips_rejects_incompatible_and_out_of_range_tracks() {
    let source = track_with(
        "audio",
        TrackKind::Audio,
        vec![media_clip("a", "a1", 0, 0, 1_000_000)],
    );
    let video = track_with("video", TrackKind::Video, vec![]);
    let project = project_with_tracks(vec![audio_asset("a1", 10_000_000)], vec![source, video], []);
    let mut engine = ProjectEngine::new(project.clone()).unwrap();
    for offset in [1, 2, -1, i32::MIN, i32::MAX] {
        assert!(
            engine
                .apply(Transaction::new(
                    "duplicate invalid target",
                    EditSource::Human,
                    vec![EditCommand::DuplicateClips {
                        clip_ids: vec!["a".into()],
                        delta_us: 2_000_000,
                        target_track_offset: offset,
                    }],
                ))
                .is_err(),
            "offset {offset} must be rejected"
        );
    }
    assert_eq!(engine.project(), &project);
}

#[test]
fn timeline_snapshot_diff_and_overwrite_retirement() {
    use kerframe_core::ProjectEvent;
    let project = project_with_tracks(
        vec![],
        vec![
            track_with("t", TrackKind::OverlayText, vec![text_clip("old", 0, 10)]),
            track_with("audio", TrackKind::Audio, vec![]),
        ],
        [],
    );
    let mut engine = ProjectEngine::new(project).unwrap();
    let tx = |command| Transaction::new("edit", EditSource::Human, vec![command]);
    let changes = |event| match event {
        ProjectEvent::TransactionApplied {
            changed_entities, ..
        }
        | ProjectEvent::Undone {
            changed_entities, ..
        }
        | ProjectEvent::Redone {
            changed_entities, ..
        } => changed_entities,
        _ => panic!("expected edit event"),
    };
    let overwrite = |id| {
        tx(EditCommand::OverwriteClip {
            track_id: "t".into(),
            clip: Box::new(text_clip(id, 0, 10)),
        })
    };
    let diff = changes(engine.apply(overwrite("new")).unwrap().event);
    assert_eq!(diff.clips, [ClipId::from("new"), ClipId::from("old")]);
    assert_eq!(diff.tracks, [TrackId::from("t")]);
    for round in 0..2 {
        if round == 1 {
            engine.undo().unwrap();
            engine.redo().unwrap();
        }
        assert!(
            matches!(engine.apply(overwrite("old")),Err(CoreError::DuplicateId{kind:"clip",id}) if id=="old")
        );
    }
    let diff = changes(
        engine
            .apply(tx(EditCommand::DuplicateClips {
                clip_ids: vec!["new".into()],
                delta_us: 10,
                target_track_offset: 0,
            }))
            .unwrap()
            .event,
    );
    assert_eq!(diff.tracks, [TrackId::from("t")]);
    assert_eq!(
        diff.clips,
        [engine.project().timeline.tracks[0].clips[1].id.clone()]
    );
    let area = tx(EditCommand::SetWorkArea {
        range: Some((0, 10)),
    });
    assert!(changes(engine.apply(area).unwrap().event).work_area_changed);
    assert!(changes(engine.undo().unwrap().event).work_area_changed);
    assert!(changes(engine.redo().unwrap().event).work_area_changed);
}

#[test]
fn track_property_edits_report_track_diff_only() {
    use kerframe_core::ProjectEvent;
    let project = project_with_tracks(
        vec![],
        vec![
            track_with("t", TrackKind::OverlayText, vec![text_clip("old", 0, 10)]),
            track_with("audio", TrackKind::Audio, vec![]),
        ],
        [],
    );
    let mut engine = ProjectEngine::new(project).unwrap();
    let changes = |event| match event {
        ProjectEvent::TransactionApplied {
            changed_entities, ..
        }
        | ProjectEvent::Undone {
            changed_entities, ..
        }
        | ProjectEvent::Redone {
            changed_entities, ..
        } => changed_entities,
        _ => panic!("expected edit event"),
    };
    let tx = |change| {
        Transaction::new(
            "edit",
            EditSource::Human,
            vec![EditCommand::SetProperty { change }],
        )
    };
    for (id, change) in [
        (
            "audio",
            PropertyChange::TrackGain {
                track_id: "audio".into(),
                gain_db: -3.0,
            },
        ),
        (
            "t",
            PropertyChange::TrackColor {
                track_id: "t".into(),
                color: Some(TrackColor::Teal),
            },
        ),
        (
            "t",
            PropertyChange::TrackHidden {
                track_id: "t".into(),
                hidden: true,
            },
        ),
        (
            "t",
            PropertyChange::TrackLocked {
                track_id: "t".into(),
                locked: true,
            },
        ),
    ] {
        let diff = changes(engine.apply(tx(change)).unwrap().event);
        assert_eq!(diff.tracks, [TrackId::from(id)]);
        assert!(!diff.work_area_changed);
    }
}
