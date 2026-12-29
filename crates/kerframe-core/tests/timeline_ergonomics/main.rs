//! Timeline fades, ripple edits, transitions and undo coalescing.

mod undo_coalescing;

use std::sync::Arc;
use std::time::Duration;

use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioCrossfade, AudioStreamInfo,
    CanvasSettings, Clip, ClipId, ColorSpace, CrossfadeCurve, EditCommand, EditSource, Keyframe,
    Project, ProjectEngine, ProjectEvent, PropertyChange, Rational, RippleScope, TextClipData,
    TimeUs, Track, TrackId, TrackKind, Transaction, Transition, TransitionAlignment, TransitionId,
    TransitionKind, TransitionParams, TrimEdge, UNDO_COALESCE_IDLE_WINDOW,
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

fn media_asset(id: &str) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mp4"),
        format!("/media/{id}.mp4"),
        AssetMetadata {
            duration_us: 20_000_000,
            width: 640,
            height: 360,
            ..AssetMetadata::default()
        },
    )
}

fn text_clip(id: &str, start: TimeUs, duration: TimeUs) -> Clip {
    Clip::new_text(ClipId::from(id), TextClipData::plain(id), start, duration)
}

fn fx_project() -> Project {
    let mut project = Project::new(canvas());
    project.insert_asset(media_asset("v"));
    let mut track = Track::new(TrackId::from("v1"), TrackKind::OverlayText, "V1");
    let mut clip = Clip::new_text(ClipId::from("a"), TextClipData::plain("a"), 0, 4_000_000);
    clip.transform.opacity = Animated::Keyframed(vec![
        Keyframe::new(0, 1.0, Default::default()),
        Keyframe::new(1_000_000, 0.5, Default::default()),
    ]);
    track.push_clip(clip);
    project.push_track(track);
    project
}

fn tx(label: &str, source: EditSource, commands: Vec<EditCommand>) -> Transaction {
    Transaction::new(label, source, commands)
}

fn set(change: PropertyChange) -> EditCommand {
    EditCommand::SetProperty { change }
}

fn opacity(clip: &str, value: f32) -> EditCommand {
    set(PropertyChange::Opacity {
        clip_id: ClipId::from(clip),
        value,
    })
}

#[test]
fn video_fades_default_validate_serialize_and_reject_negative() {
    let project = fx_project();
    let clip = project.find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!(clip.video_fade_in_us, 0);
    assert_eq!(clip.video_fade_out_us, 0);
    let json = serde_json::to_string(clip).unwrap();
    assert!(json.contains("\"video_fade_in_us\":0"));
    let decoded: Clip = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, *clip);

    let mut invalid = project.clone();
    Arc::make_mut(&mut invalid.timeline.tracks[0]).clips[0] = Arc::new(Clip::new_text(
        ClipId::from("bad"),
        TextClipData::plain("bad"),
        0,
        1_000_000,
    ));
    Arc::make_mut(&mut invalid.timeline.tracks[0]).clips[0] = Arc::new(Clip {
        video_fade_in_us: -1,
        ..(*invalid.timeline.tracks[0].clips[0]).clone()
    });
    assert!(invalid.validate().is_err());
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn faded_fx_engine() -> ProjectEngine {
    let mut engine = ProjectEngine::new(fx_project()).unwrap();
    engine
        .apply(tx(
            "fade in",
            EditSource::Human,
            vec![set(PropertyChange::VideoFade {
                clip_id: ClipId::from("a"),
                edge: TrimEdge::Start,
                duration_us: 750_000,
            })],
        ))
        .unwrap();
    engine
        .apply(tx(
            "fade out",
            EditSource::Human,
            vec![set(PropertyChange::VideoFade {
                clip_id: ClipId::from("a"),
                edge: TrimEdge::End,
                duration_us: 1_250_000,
            })],
        ))
        .unwrap();
    engine
}

#[test]
fn video_fades_apply_without_touching_opacity_keyframes() {
    let project = fx_project();
    let mut engine = faded_fx_engine();
    assert!(
        engine
            .apply(tx(
                "bad fade",
                EditSource::Human,
                vec![set(PropertyChange::VideoFade {
                    clip_id: ClipId::from("a"),
                    edge: TrimEdge::Start,
                    duration_us: -5,
                })],
            ))
            .is_err()
    );
    let stored = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!(stored.video_fade_in_us, 750_000);
    assert_eq!(stored.video_fade_out_us, 1_250_000);
    assert_eq!(
        stored.transform.opacity,
        project
            .find_clip(&ClipId::from("a"))
            .unwrap()
            .2
            .transform
            .opacity
    );
    assert_eq!(
        stored.transform.opacity,
        Animated::Keyframed(vec![
            Keyframe::new(0, 1.0, Default::default()),
            Keyframe::new(1_000_000, 0.5, Default::default()),
        ])
    );
}

#[test]
fn video_fades_survive_trim_and_split() {
    let mut engine = faded_fx_engine();

    // Trim and split preserve both fade fields and the opacity keyframes.
    engine
        .apply(tx(
            "trim",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("a"),
                edge: TrimEdge::Start,
                new_boundary: 500_000,
            }],
        ))
        .unwrap();
    let trimmed = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!(
        (trimmed.video_fade_in_us, trimmed.video_fade_out_us),
        (750_000, 1_250_000)
    );
    assert!(trimmed.transform.opacity.is_keyframed());

    engine
        .apply(tx(
            "split",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("a"),
                at_us: 1_500_000,
            }],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    assert_eq!(track.clips.len(), 2);
    for clip in &track.clips {
        assert_eq!(
            (clip.video_fade_in_us, clip.video_fade_out_us),
            (750_000, 1_250_000)
        );
    }
    let right = &track.clips[1];
    assert_eq!(right.transform.opacity.sample(0), 0.5);
}

fn ripple_project() -> Project {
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

#[test]
fn ripple_delete_gap_track_only_scopes_and_undoes() {
    let mut engine = ProjectEngine::new(ripple_project()).unwrap();
    // TrackOnly shifts only the target track.
    let outcome = engine
        .apply(tx(
            "gap",
            EditSource::Human,
            vec![EditCommand::RippleDeleteGap {
                track_id: TrackId::from("t1"),
                start_us: 2_000_000,
                ripple_scope: RippleScope::TrackOnly,
            }],
        ))
        .unwrap();
    assert_eq!(
        engine
            .project()
            .timeline
            .tracks
            .iter()
            .map(|t| t.clips.iter().map(|c| c.timeline_start).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        vec![
            vec![0, 1_000_000, 3_000_000],
            vec![0, 3_000_000],
            vec![3_000_000]
        ]
    );
    let ProjectEvent::TransactionApplied {
        changed_entities, ..
    } = outcome.event
    else {
        panic!("expected applied event");
    };
    assert!(changed_entities.tracks.is_empty());
    assert_eq!(
        changed_entities.clips,
        vec![ClipId::from("b"), ClipId::from("c")]
    );
    engine.undo().unwrap();
    assert_eq!(
        engine.project().timeline.tracks[0]
            .clips
            .iter()
            .map(|c| c.timeline_start)
            .collect::<Vec<_>>(),
        vec![0, 3_000_000, 5_000_000]
    );
}

#[test]
fn ripple_delete_gap_all_unlocked_and_linked_scopes() {
    // AllUnlockedTracks shifts aligned unlocked tracks and excludes locked tracks.
    let mut locked_project = ripple_project();
    Arc::make_mut(&mut locked_project.timeline.tracks[2]).locked = true;
    let mut engine = ProjectEngine::new(locked_project).unwrap();
    let outcome = engine
        .apply(tx(
            "all gap",
            EditSource::Human,
            vec![EditCommand::RippleDeleteGap {
                track_id: TrackId::from("t1"),
                start_us: 1_500_000,
                ripple_scope: RippleScope::AllUnlockedTracks,
            }],
        ))
        .unwrap();
    let starts = |id: &str| {
        engine
            .project()
            .timeline
            .tracks
            .iter()
            .find(|t| t.id == TrackId::from(id))
            .unwrap()
            .clips
            .iter()
            .map(|c| c.timeline_start)
            .collect::<Vec<_>>()
    };
    assert_eq!(starts("t1"), vec![0, 1_000_000, 3_000_000]);
    assert_eq!(starts("t2"), vec![0, 1_000_000]);
    assert_eq!(
        starts("t3"),
        vec![3_000_000],
        "locked track stays untouched"
    );
    assert_eq!(outcome.revision, 1);
    assert_eq!(engine.undo_depth(), 1);

    // LinkedTracks shifts only linked participants on other tracks.
    let mut project = ripple_project();
    Arc::make_mut(&mut project.timeline.tracks[2]).locked = true;
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(tx(
            "linked gap",
            EditSource::Human,
            vec![EditCommand::RippleDeleteGap {
                track_id: TrackId::from("t1"),
                start_us: 2_000_000,
                ripple_scope: RippleScope::LinkedTracks,
            }],
        ))
        .unwrap();
    let starts = |id: &str| {
        engine
            .project()
            .timeline
            .tracks
            .iter()
            .find(|t| t.id == TrackId::from(id))
            .unwrap()
            .clips
            .iter()
            .map(|c| c.timeline_start)
            .collect::<Vec<_>>()
    };
    assert_eq!(starts("t1"), vec![0, 1_000_000, 3_000_000]);
    assert_eq!(starts("t2"), vec![0, 1_000_000]);
    assert_eq!(starts("t3"), vec![3_000_000]);
}

#[test]
fn ripple_delete_gap_errors_leave_state_and_history_untouched() {
    let mut engine = ProjectEngine::new(ripple_project()).unwrap();
    let before = engine.project().clone();
    for command in [
        EditCommand::RippleDeleteGap {
            track_id: TrackId::from("t1"),
            start_us: 500_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        },
        EditCommand::RippleDeleteGap {
            track_id: TrackId::from("t1"),
            start_us: 6_500_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        },
        EditCommand::RippleDeleteGap {
            track_id: TrackId::from("t1"),
            start_us: 3_000_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        },
        EditCommand::RippleDeleteGap {
            track_id: TrackId::from("t1"),
            start_us: -1,
            ripple_scope: RippleScope::AllUnlockedTracks,
        },
        EditCommand::RippleDeleteGap {
            track_id: TrackId::from("missing"),
            start_us: 2_000_000,
            ripple_scope: RippleScope::AllUnlockedTracks,
        },
    ] {
        assert!(
            engine
                .apply(tx("bad gap", EditSource::Human, vec![command]))
                .is_err()
        );
        assert_eq!(engine.project(), &before);
        assert_eq!(engine.revision(), 0);
        assert_eq!(engine.undo_depth(), 0);
    }
}

#[test]
fn ripple_delete_gap_rejects_locked_target() {
    let mut locked = ripple_project();
    Arc::make_mut(&mut locked.timeline.tracks[0]).locked = true;
    let mut engine = ProjectEngine::new(locked).unwrap();
    assert!(
        engine
            .apply(tx(
                "locked gap",
                EditSource::Human,
                vec![EditCommand::RippleDeleteGap {
                    track_id: TrackId::from("t1"),
                    start_us: 2_000_000,
                    ripple_scope: RippleScope::TrackOnly,
                }],
            ))
            .is_err()
    );
    assert_eq!(engine.revision(), 0);
}

fn visual_transition_project() -> Project {
    let mut project = Project::new(canvas());
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    track.push_clip(text_clip("a", 0, 1_000_000));
    track.push_clip(text_clip("b", 1_000_000, 1_000_000));
    track.transitions.push(Transition {
        id: TransitionId::from("tr"),
        left_clip_id: ClipId::from("a"),
        right_clip_id: ClipId::from("b"),
        kind: TransitionKind::CrossDissolve,
        duration_us: 100_000,
        alignment: TransitionAlignment::Center,
        params: TransitionParams::CrossDissolve,
    });
    project.push_track(track);
    let mut other = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    other.push_clip(text_clip("c", 0, 1_000_000));
    project.push_track(other);
    project
}

fn audio_crossfade_project() -> Project {
    let mut project = Project::new(canvas());
    project.insert_asset(Asset::new(
        AssetId::from("sound"),
        AssetKind::Audio,
        "sound.wav",
        "/media/sound.wav",
        AssetMetadata {
            duration_us: 10_000_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    let mut left = Clip::new_media(
        ClipId::from("a"),
        AssetId::from("sound"),
        1_000_000,
        1_000_000,
        1_000_000,
    );
    left.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("b"),
        duration_us: 100_000,
        curve: CrossfadeCurve::Linear,
    });
    track.push_clip(left);
    track.push_clip(Clip::new_media(
        ClipId::from("b"),
        AssetId::from("sound"),
        2_000_000,
        1_000_000,
        1_000_000,
    ));
    project.push_track(track);
    let mut other = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    other.push_clip(text_clip("c", 0, 1_000_000));
    project.push_track(other);
    project
}

#[test]
fn group_move_preserves_internal_transition_and_removes_broken_one() {
    let mut engine = ProjectEngine::new(visual_transition_project()).unwrap();
    engine
        .apply(tx(
            "move touching pair",
            EditSource::Human,
            vec![
                EditCommand::MoveClip {
                    clip_id: ClipId::from("a"),
                    target_track_id: TrackId::from("t1"),
                    timeline_start: 2_000_000,
                },
                EditCommand::MoveClip {
                    clip_id: ClipId::from("b"),
                    target_track_id: TrackId::from("t1"),
                    timeline_start: 3_000_000,
                },
            ],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    assert_eq!(
        track
            .clips
            .iter()
            .map(|clip| clip.timeline_start)
            .collect::<Vec<_>>(),
        vec![2_000_000, 3_000_000]
    );
    assert_eq!(track.transitions.len(), 1);
    assert_eq!(track.transitions[0].id, TransitionId::from("tr"));
    engine.undo().unwrap();
    let track = &engine.project().timeline.tracks[0];
    assert_eq!(
        track
            .clips
            .iter()
            .map(|clip| clip.timeline_start)
            .collect::<Vec<_>>(),
        vec![0, 1_000_000]
    );
    assert_eq!(track.transitions.len(), 1);
    engine.redo().unwrap();
    assert_eq!(engine.project().timeline.tracks[0].transitions.len(), 1);

    // Moving one clip of the pair away in a multi-MoveClip transaction breaks the adjacency and
    // the transition must be removed on the final state instead of failing validation.
    let mut engine = ProjectEngine::new(visual_transition_project()).unwrap();
    engine
        .apply(tx(
            "break transition",
            EditSource::Human,
            vec![
                EditCommand::MoveClip {
                    clip_id: ClipId::from("a"),
                    target_track_id: TrackId::from("t1"),
                    timeline_start: 2_000_000,
                },
                EditCommand::MoveClip {
                    clip_id: ClipId::from("c"),
                    target_track_id: TrackId::from("t2"),
                    timeline_start: 2_000_000,
                },
            ],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    assert_eq!(
        track
            .clips
            .iter()
            .map(|clip| clip.id.clone())
            .collect::<Vec<_>>(),
        vec![ClipId::from("b"), ClipId::from("a")]
    );
    assert!(track.transitions.is_empty());
    engine.undo().unwrap();
    let track = &engine.project().timeline.tracks[0];
    assert_eq!(track.transitions.len(), 1);
    assert_eq!(
        track
            .clips
            .iter()
            .map(|clip| clip.timeline_start)
            .collect::<Vec<_>>(),
        vec![0, 1_000_000]
    );
}

#[test]
fn group_move_preserves_internal_audio_crossfade_and_removes_broken_one() {
    let mut engine = ProjectEngine::new(audio_crossfade_project()).unwrap();
    engine
        .apply(tx(
            "move crossfaded pair",
            EditSource::Human,
            vec![
                EditCommand::MoveClip {
                    clip_id: ClipId::from("a"),
                    target_track_id: TrackId::from("audio"),
                    timeline_start: 2_000_000,
                },
                EditCommand::MoveClip {
                    clip_id: ClipId::from("b"),
                    target_track_id: TrackId::from("audio"),
                    timeline_start: 3_000_000,
                },
            ],
        ))
        .unwrap();
    let clip = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!(clip.timeline_start, 2_000_000);
    let fade = clip
        .audio
        .crossfade_out
        .as_ref()
        .expect("internal crossfade kept");
    assert_eq!(fade.next_clip_id, ClipId::from("b"));
    assert_eq!(fade.duration_us, 100_000);
    engine.undo().unwrap();
    let clip = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!(clip.timeline_start, 1_000_000);
    assert!(clip.audio.crossfade_out.is_some());
    engine.redo().unwrap();
    assert!(
        engine
            .project()
            .find_clip(&ClipId::from("a"))
            .unwrap()
            .2
            .audio
            .crossfade_out
            .is_some()
    );

    let mut engine = ProjectEngine::new(audio_crossfade_project()).unwrap();
    engine
        .apply(tx(
            "break crossfade",
            EditSource::Human,
            vec![
                EditCommand::MoveClip {
                    clip_id: ClipId::from("a"),
                    target_track_id: TrackId::from("audio"),
                    timeline_start: 3_000_000,
                },
                EditCommand::MoveClip {
                    clip_id: ClipId::from("c"),
                    target_track_id: TrackId::from("t2"),
                    timeline_start: 2_000_000,
                },
            ],
        ))
        .unwrap();
    let clip = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert!(clip.audio.crossfade_out.is_none());
    engine.undo().unwrap();
    let clip = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert!(clip.audio.crossfade_out.is_some());
}

#[test]
fn group_move_migrates_internal_transition_to_another_track_and_undoes() {
    let mut project = visual_transition_project();
    let mut target = Track::new(TrackId::from("t3"), TrackKind::OverlayText, "T3");
    target.push_clip(text_clip("far", 0, 1_000_000));
    project.push_track(target);
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(tx(
            "move pair to another track",
            EditSource::Human,
            vec![
                EditCommand::MoveClip {
                    clip_id: ClipId::from("a"),
                    target_track_id: TrackId::from("t3"),
                    timeline_start: 2_000_000,
                },
                EditCommand::MoveClip {
                    clip_id: ClipId::from("b"),
                    target_track_id: TrackId::from("t3"),
                    timeline_start: 3_000_000,
                },
            ],
        ))
        .unwrap();
    let tracks = &engine.project().timeline.tracks;
    assert!(tracks[0].clips.is_empty());
    assert!(tracks[0].transitions.is_empty());
    let target = tracks.iter().find(|t| t.id == TrackId::from("t3")).unwrap();
    assert_eq!(
        target
            .clips
            .iter()
            .map(|c| (c.id.clone(), c.timeline_start))
            .collect::<Vec<_>>(),
        vec![
            (ClipId::from("far"), 0),
            (ClipId::from("a"), 2_000_000),
            (ClipId::from("b"), 3_000_000),
        ]
    );
    assert_eq!(target.transitions.len(), 1);
    assert_eq!(target.transitions[0].id, TransitionId::from("tr"));
    engine.undo().unwrap();
    let tracks = &engine.project().timeline.tracks;
    assert_eq!(tracks[0].transitions.len(), 1);
    let target = tracks.iter().find(|t| t.id == TrackId::from("t3")).unwrap();
    assert!(target.transitions.is_empty());
    assert_eq!(
        target
            .clips
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>(),
        vec![ClipId::from("far")]
    );
}

fn gap_collision_project(other_clips: Vec<Clip>) -> Project {
    let mut project = Project::new(canvas());
    let mut target = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    target.push_clip(text_clip("a", 0, 1_000_000));
    target.push_clip(text_clip("b", 3_000_000, 1_000_000));
    project.push_track(target);
    let mut other = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    for clip in other_clips {
        other.push_clip(clip);
    }
    project.push_track(other);
    project
}

#[test]
fn ripple_delete_gap_prechecks_all_unlocked_track_collisions_atomically() {
    let cases = vec![
        // Different gap on another track: previous clip extends past the shifted start.
        vec![
            text_clip("x", 0, 2_000_000),
            text_clip("y", 3_000_000, 1_000_000),
        ],
        // Short clip inside the target gap: shifting the following clip would reorder/overlap.
        vec![
            text_clip("x", 0, 500_000),
            text_clip("s", 2_000_000, 500_000),
            text_clip("y", 3_000_000, 1_000_000),
        ],
        // Music crossing the gap boundary extends past 3s; shifting y left collides with it.
        vec![
            text_clip("x", 0, 500_000),
            text_clip("m", 2_500_000, 1_000_000),
            text_clip("y", 4_000_000, 1_000_000),
        ],
    ];
    for clips in cases {
        let project = gap_collision_project(clips.clone());
        let mut engine = ProjectEngine::new(project).unwrap();
        let before = engine.project().clone();
        let result = engine.apply(tx(
            "colliding gap",
            EditSource::Human,
            vec![EditCommand::RippleDeleteGap {
                track_id: TrackId::from("t1"),
                start_us: 2_000_000,
                ripple_scope: RippleScope::AllUnlockedTracks,
            }],
        ));
        assert!(result.is_err(), "clips={clips:?}");
        assert_eq!(engine.revision(), 0);
        assert_eq!(engine.undo_depth(), 0);
        assert_eq!(engine.project(), &before);
    }
}

#[test]
fn ripple_delete_gap_allows_non_uniform_gaps_and_track_only_ignores_other_tracks() {
    // A non-uniform but non-overlapping gap on another track succeeds atomically.
    let project = gap_collision_project(vec![
        text_clip("x", 0, 500_000),
        text_clip("y", 5_000_000, 1_000_000),
    ]);
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(tx(
            "non-uniform gaps",
            EditSource::Human,
            vec![EditCommand::RippleDeleteGap {
                track_id: TrackId::from("t1"),
                start_us: 2_000_000,
                ripple_scope: RippleScope::AllUnlockedTracks,
            }],
        ))
        .unwrap();
    let starts = |track: &str| {
        engine
            .project()
            .timeline
            .tracks
            .iter()
            .find(|t| t.id == TrackId::from(track))
            .unwrap()
            .clips
            .iter()
            .map(|c| (c.id.as_str().to_owned(), c.timeline_start))
            .collect::<Vec<_>>()
    };
    assert_eq!(starts("t1"), vec![("a".into(), 0), ("b".into(), 1_000_000)]);
    assert_eq!(starts("t2"), vec![("x".into(), 0), ("y".into(), 3_000_000)]);

    // TrackOnly leaves the other track alone even when its gaps differ.
    let project = gap_collision_project(vec![
        text_clip("x", 0, 2_000_000),
        text_clip("y", 3_000_000, 1_000_000),
    ]);
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(tx(
            "track only",
            EditSource::Human,
            vec![EditCommand::RippleDeleteGap {
                track_id: TrackId::from("t1"),
                start_us: 2_000_000,
                ripple_scope: RippleScope::TrackOnly,
            }],
        ))
        .unwrap();
    assert_eq!(
        engine.project().timeline.tracks[1]
            .clips
            .iter()
            .map(|c| c.timeline_start)
            .collect::<Vec<_>>(),
        vec![0, 3_000_000]
    );
}

#[test]
fn audio_fade_clamp_noop_stays_inside_active_series_without_empty_undo() {
    let mut engine = ProjectEngine::new(fx_project()).unwrap();
    let t0 = Duration::ZERO;
    let subscriber = engine.subscribe();
    engine
        .apply_at_elapsed(
            tx(
                "fade in",
                EditSource::Human,
                vec![set(PropertyChange::AudioFade {
                    clip_id: ClipId::from("a"),
                    fade_in_us: 100_000,
                    fade_out_us: 0,
                })],
            ),
            t0,
        )
        .unwrap();
    engine
        .apply_at_elapsed(
            tx(
                "fade clamp",
                EditSource::Human,
                vec![set(PropertyChange::AudioFade {
                    clip_id: ClipId::from("a"),
                    fade_in_us: 0,
                    fade_out_us: 0,
                })],
            ),
            t0 + Duration::from_millis(10),
        )
        .unwrap();
    // Repeated clamp step at zero is a state no-op but must not break the fade series or add
    // an empty undo step; apply still increments revision and publishes its own event.
    let clamped = engine
        .apply_at_elapsed(
            tx(
                "fade clamp repeat",
                EditSource::Human,
                vec![set(PropertyChange::AudioFade {
                    clip_id: ClipId::from("a"),
                    fade_in_us: 0,
                    fade_out_us: 0,
                })],
            ),
            t0 + Duration::from_millis(20),
        )
        .unwrap();
    assert_eq!(clamped.revision, 3);
    assert_eq!(engine.undo_depth(), 1);
    engine
        .apply_at_elapsed(
            tx(
                "fade up",
                EditSource::Human,
                vec![set(PropertyChange::AudioFade {
                    clip_id: ClipId::from("a"),
                    fade_in_us: 50_000,
                    fade_out_us: 0,
                })],
            ),
            t0 + Duration::from_millis(30),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.revision(), 4);
    for expected in 1..=4 {
        let notice = subscriber.try_recv().unwrap();
        assert_eq!(notice.event.revision(), expected);
    }
    let clip = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!((clip.audio.fade_in_us, clip.audio.fade_out_us), (50_000, 0));
    engine.undo().unwrap();
    let clip = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!((clip.audio.fade_in_us, clip.audio.fade_out_us), (0, 0));
    assert!(!engine.can_undo());
}
