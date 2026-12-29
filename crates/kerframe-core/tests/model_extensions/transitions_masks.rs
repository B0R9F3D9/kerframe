use super::support::*;

fn dissolve_transition(id: &str, duration_us: i64) -> Transition {
    transition(
        id,
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        duration_us,
        TransitionAlignment::Center,
    )
}

fn video_clips() -> Vec<Clip> {
    vec![
        media_clip("a", "v1", 0, 0, 2_000_000),
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
    ]
}

fn video_assets() -> Vec<Asset> {
    vec![video_asset("v1", 10_000_000)]
}

#[test]
fn transitions_validate_overlaps_and_alignments() {
    assert!(
        transition_project(
            video_clips(),
            vec![dissolve_transition("t1", 1_000_000)],
            video_assets()
        )
        .validate()
        .is_ok()
    );

    let center = transition(
        "odd",
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        1_000_001,
        TransitionAlignment::Center,
    );
    assert_eq!(center.overlap_after_end(), 500_000);
    assert_eq!(center.overlap_before_start(), 500_001);
    let start = transition(
        "start",
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        1_000_001,
        TransitionAlignment::StartAtCut,
    );
    assert_eq!(start.overlap_after_end(), 1_000_001);
    assert_eq!(start.overlap_before_start(), 0);
    let end = transition(
        "end",
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        1_000_001,
        TransitionAlignment::EndAtCut,
    );
    assert_eq!(end.overlap_after_end(), 0);
    assert_eq!(end.overlap_before_start(), 1_000_001);
}

#[test]
fn transitions_validate_kind_params_and_ranges() {
    let clips = video_clips;
    let assets = video_assets;
    let mismatched = transition(
        "bad",
        "a",
        "b",
        TransitionKind::DipToBlack,
        TransitionParams::CrossDissolve,
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![mismatched], assets())
            .validate()
            .is_err()
    );
    let wipe_angle = transition(
        "wipe",
        "a",
        "b",
        TransitionKind::Wipe,
        TransitionParams::Wipe {
            angle_deg: 360.0,
            feather: 0.0,
        },
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![wipe_angle], assets())
            .validate()
            .is_err()
    );
    let wipe_feather = transition(
        "wipe",
        "a",
        "b",
        TransitionKind::Wipe,
        TransitionParams::Wipe {
            angle_deg: 90.0,
            feather: 1.1,
        },
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![wipe_feather], assets())
            .validate()
            .is_err()
    );
    let bad_dip = transition(
        "dip",
        "a",
        "b",
        TransitionKind::DipToBlack,
        TransitionParams::DipToBlack {
            dip_color: [0.0, f32::NAN, 0.0],
        },
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![bad_dip], assets())
            .validate()
            .is_err()
    );
    let slide = transition(
        "slide",
        "a",
        "b",
        TransitionKind::Slide,
        TransitionParams::Slide {
            direction: SlideDirection::Up,
        },
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![slide], assets())
            .validate()
            .is_ok()
    );
}

#[test]
fn transitions_reject_bad_topology_order_pairs_and_ids() {
    let clips = video_clips;
    let assets = video_assets;
    let mut unknown = dissolve_transition("t1", 500_000);
    unknown.right_clip_id = ClipId::from("missing");
    assert!(
        transition_project(clips(), vec![unknown], assets())
            .validate()
            .is_err()
    );
    let not_touching = vec![
        media_clip("a", "v1", 0, 0, 2_000_000),
        media_clip("b", "v1", 2_100_000, 5_000_000, 1_900_000),
    ];
    assert!(
        transition_project(
            not_touching,
            vec![dissolve_transition("t1", 500_000)],
            assets()
        )
        .validate()
        .is_err()
    );
    let duplicate_pair = vec![
        dissolve_transition("t1", 500_000),
        dissolve_transition("t2", 400_000),
    ];
    assert!(
        transition_project(clips(), duplicate_pair, assets())
            .validate()
            .is_err()
    );
    let mut second = dissolve_transition("t1", 400_000);
    second.left_clip_id = ClipId::from("b");
    second.right_clip_id = ClipId::from("c");
    let three = vec![
        media_clip("a", "v1", 0, 0, 2_000_000),
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
        media_clip("c", "v1", 4_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(
            three.clone(),
            vec![dissolve_transition("t1", 500_000), second],
            assets()
        )
        .validate()
        .is_err()
    );
    let reversed_order = vec![
        transition(
            "t2",
            "b",
            "c",
            TransitionKind::CrossDissolve,
            TransitionParams::CrossDissolve,
            500_000,
            TransitionAlignment::Center,
        ),
        dissolve_transition("t1", 500_000),
    ];
    assert!(
        transition_project(three, reversed_order, assets())
            .validate()
            .is_err()
    );
}

#[test]
fn transitions_validate_source_handles_and_reverse_clips() {
    let assets = video_assets;
    let short_head = vec![
        media_clip("a", "v1", 0, 0, 2_000_000),
        media_clip("b", "v1", 2_000_000, 400_000, 2_000_000),
    ];
    assert!(
        transition_project(
            short_head,
            vec![dissolve_transition("t1", 1_000_000)],
            assets()
        )
        .validate()
        .is_err()
    );
    let no_tail = vec![
        media_clip("a", "v1", 0, 8_000_000, 2_000_000),
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(
            no_tail.clone(),
            vec![dissolve_transition("t1", 1_000_000)],
            assets()
        )
        .validate()
        .is_err()
    );
    let end_at_cut = transition(
        "end",
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        1_000_000,
        TransitionAlignment::EndAtCut,
    );
    assert!(
        transition_project(no_tail, vec![end_at_cut], assets())
            .validate()
            .is_ok()
    );

    let mut reversed = media_clip("a", "v1", 0, 0, 2_000_000);
    reversed.time_remap = TimeRemap::Constant {
        speed: 1.0,
        reverse: true,
    };
    let reversed_clips = vec![
        reversed,
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(
            reversed_clips,
            vec![dissolve_transition("t1", 1_000_000)],
            assets()
        )
        .validate()
        .is_err()
    );
    let mut reversed_with_head = media_clip("a", "v1", 0, 1_000_000, 2_000_000);
    reversed_with_head.time_remap = TimeRemap::Constant {
        speed: 1.0,
        reverse: true,
    };
    let reversed_clips = vec![
        reversed_with_head,
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(
            reversed_clips,
            vec![dissolve_transition("t1", 1_000_000)],
            assets()
        )
        .validate()
        .is_ok()
    );
}

#[test]
fn transitions_validate_static_clips_and_middle_overlap_limits() {
    let stills = vec![
        media_clip("a", "img", 0, 0, 500_000),
        media_clip("b", "img", 500_000, 0, 500_000),
    ];
    assert!(
        transition_project(
            stills.clone(),
            vec![dissolve_transition("t1", 1_000_000)],
            vec![image_asset("img")]
        )
        .validate()
        .is_ok()
    );
    assert!(
        transition_project(
            stills,
            vec![dissolve_transition("t1", 1_000_001)],
            vec![image_asset("img")]
        )
        .validate()
        .is_err()
    );

    let make_middle = |duration_us| {
        vec![
            media_clip("a", "v1", 0, 0, 1_000_000),
            media_clip("b", "v1", 1_000_000, 5_000_000, duration_us),
            media_clip("c", "v1", 1_000_000 + duration_us, 5_000_000, 1_000_000),
        ]
    };
    let transitions = |duration_us| {
        vec![
            transition(
                "t1",
                "a",
                "b",
                TransitionKind::CrossDissolve,
                TransitionParams::CrossDissolve,
                duration_us,
                TransitionAlignment::Center,
            ),
            transition(
                "t2",
                "b",
                "c",
                TransitionKind::CrossDissolve,
                TransitionParams::CrossDissolve,
                duration_us,
                TransitionAlignment::Center,
            ),
        ]
    };
    assert!(
        transition_project(make_middle(800_000), transitions(700_000), video_assets())
            .validate()
            .is_ok()
    );
    assert!(
        transition_project(make_middle(800_000), transitions(900_000), video_assets())
            .validate()
            .is_err()
    );
}

#[test]
fn transitions_reject_invalid_ids_audio_tracks_and_duplicate_global_ids() {
    assert!(
        transition_project(
            video_clips(),
            vec![dissolve_transition("t1", 0)],
            video_assets()
        )
        .validate()
        .is_err()
    );
    let mut empty_id = dissolve_transition("t1", 500_000);
    empty_id.id = kerframe_core::TransitionId::from("");
    assert!(
        transition_project(video_clips(), vec![empty_id], video_assets())
            .validate()
            .is_err()
    );

    let audio_clips = vec![
        media_clip("aa", "a1", 0, 0, 1_000_000),
        media_clip("ab", "a1", 1_000_000, 5_000_000, 1_000_000),
    ];
    let audio_transition = vec![transition(
        "audio-t",
        "aa",
        "ab",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        500_000,
        TransitionAlignment::Center,
    )];
    let audio_project = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![{
            let mut track = track_with("audio", TrackKind::Audio, audio_clips);
            track.transitions = audio_transition;
            track
        }],
        [],
    );
    assert!(audio_project.validate().is_err());

    let mut first_track = track_with(
        "v1",
        TrackKind::Video,
        vec![
            media_clip("a1", "v1", 0, 0, 2_000_000),
            media_clip("b1", "v1", 2_000_000, 5_000_000, 2_000_000),
        ],
    );
    first_track.transitions = vec![transition(
        "dup-transition",
        "a1",
        "b1",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        500_000,
        TransitionAlignment::Center,
    )];
    let mut second_track = track_with(
        "v2",
        TrackKind::Video,
        vec![
            media_clip("a2", "v1", 0, 0, 2_000_000),
            media_clip("b2", "v1", 2_000_000, 5_000_000, 2_000_000),
        ],
    );
    second_track.transitions = vec![transition(
        "dup-transition",
        "a2",
        "b2",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        500_000,
        TransitionAlignment::Center,
    )];
    let duplicate_transition_project =
        project_with_tracks(video_assets(), vec![first_track, second_track], []);
    assert!(matches!(
        duplicate_transition_project.validate().unwrap_err(),
        CoreError::DuplicateId {
            kind: "transition",
            ..
        }
    ));
}

#[test]
fn masks_validate_serde_and_attach_to_clips_and_effects() {
    let default_mask: Mask = serde_json::from_str("{}").unwrap();
    assert_eq!(default_mask, Mask::default());
    assert_eq!(default_mask.kind, MaskKind::Rect);
    assert_eq!(default_mask.center, Animated::Static(Vec2::ZERO));
    assert_eq!(default_mask.size, Animated::Static(Vec2::new(1.0, 1.0)));
    assert_eq!(default_mask.rotation_deg, Animated::Static(0.0));
    assert_eq!(default_mask.feather, Animated::Static(0.0));
    assert!(!default_mask.invert);

    let assets = || vec![video_asset("v1", 10_000_000)];
    let mask_project = |mask: Mask| {
        let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
        clip.mask = Some(mask);
        simple_project(clip, TrackKind::Video, assets())
    };
    let mut valid = Mask {
        kind: MaskKind::Ellipse,
        invert: true,
        ..Mask::default()
    };
    assert!(mask_project(valid.clone()).validate().is_ok());
    let json = serde_json::to_string(&valid).unwrap();
    assert_eq!(serde_json::from_str::<Mask>(&json).unwrap(), valid);

    valid.size = Animated::Static(Vec2::new(0.0, 0.5));
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.size = Animated::Static(Vec2::new(0.5, 1.001));
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.size = Animated::Static(Vec2::new(f32::NAN, 0.5));
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.size = Animated::Static(Vec2::new(0.5, 0.5));
    valid.feather = Animated::Static(-0.1);
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.feather = Animated::Static(1.1);
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.feather = Animated::Static(0.5);
    valid.rotation_deg = Animated::Static(f32::INFINITY);
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.rotation_deg = Animated::Static(0.0);
    valid.center = Animated::Static(Vec2::new(f32::NAN, 0.0));
    assert!(mask_project(valid).validate().is_err());

    let keyframed_mask = Mask {
        center: Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::new(0.0, 0.0), Interpolation::Linear),
            Keyframe::new(1_000_000, Vec2::new(0.2, 0.1), Interpolation::Linear),
        ]),
        size: Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::new(0.5, 0.5), Interpolation::Linear),
            Keyframe::new(1_000_000, Vec2::new(1.0, 1.0), Interpolation::Linear),
        ]),
        feather: Animated::Keyframed(vec![
            Keyframe::new(0, 0.0, Interpolation::Linear),
            Keyframe::new(1_000_000, 0.25, Interpolation::Linear),
        ]),
        ..Mask::default()
    };
    assert!(mask_project(keyframed_mask.clone()).validate().is_ok());
    let mut late_key = keyframed_mask;
    late_key.rotation_deg =
        Animated::Keyframed(vec![Keyframe::new(1_000_001, 45.0, Interpolation::Linear)]);
    assert!(mask_project(late_key).validate().is_err());
}

#[test]
fn effect_masks_serialize_and_validate_size() {
    let assets = || vec![video_asset("v1", 10_000_000)];
    let mut effect = Effect::new(EffectId::from("fx"), EffectKind::color_grade());
    assert!(effect.mask.is_none());
    effect.mask = Some(Mask::default());
    let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
    clip.effects.push(effect.clone());
    assert!(
        simple_project(clip, TrackKind::Video, assets())
            .validate()
            .is_ok()
    );
    let json = serde_json::to_value(&effect).unwrap();
    assert_eq!(json["mask"]["kind"], "rect");
    let bad_mask = Mask {
        size: Animated::Static(Vec2::new(0.0, 1.0)),
        ..Mask::default()
    };
    effect.mask = Some(bad_mask);
    let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
    clip.effects.push(effect);
    assert!(
        simple_project(clip, TrackKind::Video, assets())
            .validate()
            .is_err()
    );
}

#[test]
fn trimming_preserves_sub_epsilon_mask_size() {
    let mut tiny_clip = media_clip("tiny", "v1", 0, 0, 2_000_000);
    tiny_clip.mask = Some(Mask {
        size: Animated::Static(Vec2::new(1.0e-8, 5.0e-8)),
        ..Mask::default()
    });
    let mut tiny_project = Project::new(CanvasSettings::default());
    tiny_project.insert_asset(video_asset("v1", 10_000_000));
    tiny_project.push_track(track_with("v", TrackKind::Video, vec![tiny_clip]));
    let mut tiny_engine = ProjectEngine::new(tiny_project).unwrap();
    tiny_engine
        .apply(Transaction::new(
            "trim mask clip",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("tiny"),
                edge: TrimEdge::End,
                new_boundary: 1_000_000,
            }],
        ))
        .unwrap();
    let tiny_mask = tiny_engine
        .project()
        .find_clip(&ClipId::from("tiny"))
        .unwrap()
        .2
        .mask
        .clone()
        .unwrap();
    assert_eq!(tiny_mask.size, Animated::Static(Vec2::new(1.0e-8, 5.0e-8)));
}

#[test]
fn overwrite_clip_clears_transitions_and_crossfades() {
    let a = media_clip("a", "v1", 0, 2_000_000, 2_000_000);
    let b = media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000);
    let mut track = track_with("v", TrackKind::Video, vec![a, b]);
    track.transitions.push(Transition {
        id: kerframe_core::TransitionId::from("tr"),
        left_clip_id: ClipId::from("a"),
        right_clip_id: ClipId::from("b"),
        kind: TransitionKind::CrossDissolve,
        duration_us: 1_000_000,
        alignment: TransitionAlignment::Center,
        params: TransitionParams::CrossDissolve,
    });
    let project = project_with_tracks(vec![video_asset("v1", 10_000_000)], vec![track], []);
    project.validate().unwrap();
    let original = project.clone();
    let mut engine = ProjectEngine::new(project).unwrap();
    let mut inserted = media_clip("new", "v1", 1_500_000, 1_000_000, 1_000_000);
    inserted.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("x"),
        duration_us: 100_000,
        curve: Default::default(),
    });
    engine
        .apply(Transaction::new(
            "overwrite",
            EditSource::Human,
            vec![EditCommand::OverwriteClip {
                track_id: "v".into(),
                clip: Box::new(inserted),
            }],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    let spans = track
        .clips
        .iter()
        .map(|clip| (clip.id.clone(), clip.timeline_start, clip.timeline_end()))
        .collect::<Vec<_>>();
    assert_eq!(
        spans,
        vec![
            (ClipId::from("a"), 0, 1_500_000),
            (ClipId::from("new"), 1_500_000, 2_500_000),
            (ClipId::from("b"), 2_500_000, 4_000_000),
        ]
    );
    assert!(track.transitions.is_empty());
    assert!(track.clips[1].audio.crossfade_out.is_none());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn overwrite_preserves_valid_unaffected_transition_and_clears_broken_audio_crossfade() {
    let a = media_clip("a", "v1", 0, 2_000_000, 2_000_000);
    let b = media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000);
    let c = media_clip("c", "v1", 4_000_000, 5_000_000, 2_000_000);
    let mut track = track_with("v", TrackKind::Video, vec![a, b, c]);
    track.transitions.push(Transition {
        id: kerframe_core::TransitionId::from("ab"),
        left_clip_id: ClipId::from("a"),
        right_clip_id: ClipId::from("b"),
        kind: TransitionKind::CrossDissolve,
        duration_us: 1_000_000,
        alignment: TransitionAlignment::Center,
        params: TransitionParams::CrossDissolve,
    });
    let project = project_with_tracks(vec![video_asset("v1", 10_000_000)], vec![track], []);
    project.validate().unwrap();
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(Transaction::new(
            "overwrite b tail",
            EditSource::Human,
            vec![EditCommand::OverwriteClip {
                track_id: "v".into(),
                clip: Box::new(media_clip("new", "v1", 3_000_000, 1_000_000, 900_000)),
            }],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    assert_eq!(track.transitions.len(), 1);
    assert_eq!(track.transitions[0].id.as_str(), "ab");
    assert_eq!(
        track
            .clips
            .iter()
            .map(|clip| (clip.id.as_str(), clip.timeline_start, clip.timeline_end()))
            .collect::<Vec<_>>(),
        vec![
            ("a", 0, 2_000_000),
            ("b", 2_000_000, 3_000_000),
            ("new", 3_000_000, 3_900_000),
            ("b_split_3900000", 3_900_000, 4_000_000),
            ("c", 4_000_000, 6_000_000),
        ]
    );

    // Overwriting the start of B breaks A's crossfade into B and must clear it.
    let mut a = media_clip("a", "a1", 0, 1_000_000, 2_000_000);
    a.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("b"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let mut b = media_clip("b", "a1", 2_000_000, 5_000_000, 2_000_000);
    b.audio.crossfade_out = None;
    let audio = track_with("audio", TrackKind::Audio, vec![a, b]);
    let project = project_with_tracks(vec![audio_asset("a1", 10_000_000)], vec![audio], []);
    project.validate().unwrap();
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(Transaction::new(
            "overwrite b start",
            EditSource::Human,
            vec![EditCommand::OverwriteClip {
                track_id: "audio".into(),
                clip: Box::new(media_clip("new", "a1", 2_000_000, 0, 500_000)),
            }],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    let a = track
        .clips
        .iter()
        .find(|clip| clip.id.as_str() == "a")
        .unwrap();
    assert!(a.audio.crossfade_out.is_none());
    assert_eq!(
        track
            .clips
            .iter()
            .map(|clip| (clip.id.as_str(), clip.timeline_start, clip.timeline_end()))
            .collect::<Vec<_>>(),
        vec![
            ("a", 0, 2_000_000),
            ("new", 2_000_000, 2_500_000),
            ("b", 2_500_000, 4_000_000),
        ]
    );
}

#[test]
fn overwrite_ranges_are_atomic() {
    for (start, duration, expected) in [
        (0, 40, vec![(0, 40)]),
        (0, 15, vec![(0, 15), (15, 30)]),
        (20, 20, vec![(10, 20), (20, 40)]),
        (15, 5, vec![(10, 15), (15, 20), (20, 30)]),
    ] {
        let p = simple_project(text_clip("old", 10, 20), TrackKind::OverlayText, vec![]);
        let mut e = ProjectEngine::new(p.clone()).unwrap();
        e.apply(Transaction::new(
            "paste",
            EditSource::Human,
            vec![EditCommand::OverwriteClip {
                track_id: "t1".into(),
                clip: Box::new(text_clip("new", start, duration)),
            }],
        ))
        .unwrap();
        assert_eq!(
            e.project().timeline.tracks[0]
                .clips
                .iter()
                .map(|c| (c.timeline_start, c.timeline_end()))
                .collect::<Vec<_>>(),
            expected
        );
        e.undo().unwrap();
        assert_eq!(e.project(), &p);
        e.redo().unwrap();
    }
}
