use super::support::*;

fn position_key_times(clip: &Clip) -> Vec<i64> {
    match &clip.transform.position {
        Animated::Keyframed(keys) => keys.iter().map(|key| key.time_us).collect(),
        Animated::Static(_) => Vec::new(),
    }
}

fn trim_keyframe_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            1_000_000,
            Vec2::new(1.0, 0.0),
        ),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            3_000_000,
            Vec2::new(3.0, 0.0),
        ),
    ])
}

#[test]
fn trim_start_keyframes_shift_insert_and_drop() {
    let mut engine = trim_keyframe_engine();

    apply(
        &mut engine,
        "start exact key",
        vec![trim("c1", TrimEdge::Start, 3_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    let keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(keys.len(), 1);
    assert_eq!((keys[0].time_us, keys[0].value), (0, Vec2::new(3.0, 0.0)));
    engine.undo().unwrap();

    apply(
        &mut engine,
        "start inside segment",
        vec![trim("c1", TrimEdge::Start, 2_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    let keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(keys.len(), 2);
    assert_eq!((keys[0].time_us, keys[0].value), (0, Vec2::new(2.0, 0.0)));
    assert_eq!(
        (keys[1].time_us, keys[1].value),
        (1_000_000, Vec2::new(3.0, 0.0))
    );
    engine.undo().unwrap();

    apply(
        &mut engine,
        "start past last key",
        vec![trim("c1", TrimEdge::Start, 3_500_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 500_000);
    assert_eq!(
        clip.transform.position,
        Animated::Static(Vec2::new(3.0, 0.0))
    );
    engine.undo().unwrap();
}

#[test]
fn trim_end_keyframes_keep_or_clamp_first_key() {
    let mut engine = trim_keyframe_engine();

    apply(
        &mut engine,
        "end exact key",
        vec![trim("c1", TrimEdge::End, 1_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    let keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(keys.len(), 1);
    assert_eq!(
        (keys[0].time_us, keys[0].value),
        (1_000_000, Vec2::new(1.0, 0.0))
    );
    engine.undo().unwrap();

    apply(
        &mut engine,
        "end before first key",
        vec![trim("c1", TrimEdge::End, 500_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 500_000);
    assert_eq!(
        clip.transform.position,
        Animated::Static(Vec2::new(1.0, 0.0))
    );
    engine.undo().unwrap();
}

#[test]
fn trim_end_keyframes_insert_boundary_stretch_and_noop() {
    let mut engine = trim_keyframe_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "end inside segment",
        vec![trim("c1", TrimEdge::End, 2_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    let keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(
        (keys[1].time_us, keys[1].value),
        (2_000_000, Vec2::new(2.0, 0.0))
    );
    engine.undo().unwrap();

    apply(
        &mut engine,
        "end stretch",
        vec![trim("c1", TrimEdge::End, 6_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 6_000_000);
    assert_eq!(position_key_times(&clip), vec![1_000_000, 3_000_000]);
    assert_eq!(
        clip.transform.position.sample(6_000_000),
        Vec2::new(3.0, 0.0)
    );
    engine.undo().unwrap();

    apply(
        &mut engine,
        "noop trims",
        vec![
            trim("c1", TrimEdge::Start, 0),
            trim("c1", TrimEdge::End, 4_000_000),
        ],
    );
    assert_eq!(engine.project(), &original);
}

fn split_properties_engine() -> ProjectEngine {
    let mut clip = media_clip("c1", "v1", 1_000_000, 1_000_000, 4_000_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    clip.enabled = false;
    clip.transform.anchor = Vec2::new(0.25, 0.75);
    clip.transform.blend_mode = BlendMode::Screen;
    clip.transform.rotation = Animated::Static(15.0);
    clip.transform.opacity = Animated::Static(0.6);
    clip.crop = Crop {
        left: 0.1,
        right: 0.2,
        top: 0.05,
        bottom: 0.1,
    };
    clip.audio.pan = -0.25;
    clip.audio.fade_in_us = 10_000;
    clip.audio.fade_out_us = 20_000;
    clip.audio.stream_index = 1;
    clip.effects.push(blur_effect("fx1"));
    clip.effects.push(shadow_effect("fx2"));

    engine_with(vec![
        EditCommand::AddAsset {
            asset: multi_stream_video_asset("v1", 20_000_000, &[1]),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", clip),
    ])
}

fn assert_split_half_properties(half: &Clip) {
    assert!(!half.enabled);
    assert_eq!(half.transform.anchor, Vec2::new(0.25, 0.75));
    assert_eq!(half.transform.blend_mode, BlendMode::Screen);
    assert_eq!(half.transform.rotation, Animated::Static(15.0));
    assert_eq!(half.transform.opacity, Animated::Static(0.6));
    assert_eq!(
        half.crop,
        Crop {
            left: 0.1,
            right: 0.2,
            top: 0.05,
            bottom: 0.1,
        }
    );
    assert_eq!(half.audio.pan, -0.25);
    assert_eq!(half.audio.fade_in_us, 10_000);
    assert_eq!(half.audio.fade_out_us, 20_000);
    assert_eq!(half.audio.stream_index, 1);
    assert_eq!(half.effects.len(), 2);
}

#[test]
fn split_rejects_invalid_positions_and_unknown_clip() {
    let mut engine = split_properties_engine();
    let original = engine.project().clone();

    for bad_at in [-1, 0, 1_000_000, 5_000_000, 5_000_001, i64::MIN, i64::MAX] {
        let error = apply_err(
            &mut engine,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("c1"),
                at_us: bad_at,
            }],
        );
        assert!(
            matches!(error, CoreError::Validation(_)),
            "split at {bad_at} must be rejected"
        );
    }
    let error = apply_err(
        &mut engine,
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("missing"),
            at_us: 2_000_000,
        }],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
    assert_eq!(engine.project(), &original);
}

#[test]
fn split_preserves_properties_effects_and_source_continuity() {
    let mut engine = split_properties_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split at 3s",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 3_000_000,
        }],
    );
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_3000000").clone();
    assert_eq!(left.timeline_start, 1_000_000);
    assert_eq!(left.duration, 2_000_000);
    assert_eq!(left.source_in, 1_000_000);
    assert!((left.speed() - 2.0).abs() < f64::EPSILON);
    assert_eq!(right.timeline_start, 3_000_000);
    assert_eq!(right.duration, 2_000_000);
    assert_eq!(right.source_in, 5_000_000);
    assert!((right.speed() - 2.0).abs() < f64::EPSILON);
    assert_eq!(left.timeline_end(), right.timeline_start);
    assert_eq!(
        left.source_in + (left.duration as f64 * left.speed()) as i64,
        5_000_000
    );
    assert_eq!(right.source_in, 5_000_000);
    assert_eq!(
        right.source_in + (right.duration as f64 * right.speed()) as i64,
        9_000_000
    );
    for half in [&left, &right] {
        assert_split_half_properties(half);
    }
    assert_eq!(left.effects[0].id, EffectId::from("fx1"));
    assert_eq!(left.effects[1].id, EffectId::from("fx2"));
    assert_eq!(right.effects[0].id, EffectId::from("fx1__c1_split_3000000"));
    assert_eq!(right.effects[1].id, EffectId::from("fx2__c1_split_3000000"));
    assert!(right.effects[0].kind == left.effects[0].kind);
    assert!(right.effects[1].kind == left.effects[1].kind);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    engine.redo().unwrap();
    assert_eq!(
        clip_ref(&engine, "c1_split_3000000").effects[0].id,
        EffectId::from("fx1__c1_split_3000000")
    );
}

fn split_ids_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
        add_clip("t1", media_clip("c2", "v1", 5_000_000, 0, 2_000_000)),
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx1"),
            index: None,
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c2"),
            effect: shadow_effect("fx1__c1_split_1000000"),
            index: None,
        },
    ])
}

#[test]
fn split_repeated_ids_and_effect_uniqueness() {
    let mut engine = split_ids_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split 1",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 1_000_000,
        }],
    );
    let right = clip_ref(&engine, "c1_split_1000000").clone();
    assert_eq!(
        right.effects[0].id,
        EffectId::from("fx1__c1_split_1000000__2")
    );
    let after_split = engine.project().clone();
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    apply(
        &mut engine,
        "split after undo",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 1_000_000,
        }],
    );
    assert_eq!(engine.project(), &after_split);

    apply(
        &mut engine,
        "split right half",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1_split_1000000"),
            at_us: 2_000_000,
        }],
    );
    apply(
        &mut engine,
        "split left half",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 500_000,
        }],
    );
    let mut clip_ids = BTreeSet::new();
    let mut effect_ids_seen = BTreeSet::new();
    let mut effect_count = 0;
    for track in &engine.project().timeline.tracks {
        for clip in &track.clips {
            clip_ids.insert(clip.id.clone());
            for effect in &clip.effects {
                effect_ids_seen.insert(effect.id.clone());
                effect_count += 1;
            }
        }
    }
    assert!(clip_ids.contains(&ClipId::from("c1")));
    assert!(clip_ids.contains(&ClipId::from("c1_split_500000")));
    assert!(clip_ids.contains(&ClipId::from("c1_split_1000000")));
    assert!(clip_ids.contains(&ClipId::from("c1_split_1000000_split_2000000")));
    assert!(clip_ids.contains(&ClipId::from("c2")));
    assert_eq!(clip_ids.len(), 5);
    assert_eq!(effect_ids_seen.len(), effect_count);
    assert_eq!(effect_count, 5);
}

#[test]
fn split_after_retire_avoids_reused_clip_and_effect_ids() {
    let mut engine = split_ids_engine();

    apply(
        &mut engine,
        "split before retire",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 1_000_000,
        }],
    );
    apply(
        &mut engine,
        "remove right",
        vec![remove_clip("c1_split_1000000")],
    );
    apply(
        &mut engine,
        "trim left back",
        vec![trim("c1", TrimEdge::End, 4_000_000)],
    );
    apply(
        &mut engine,
        "split again",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 1_000_000,
        }],
    );
    let right2 = clip_ref(&engine, "c1_split_1000000_2").clone();
    assert_ne!(
        right2.effects[0].id,
        EffectId::from("fx1__c1_split_1000000")
    );
    assert_ne!(
        right2.effects[0].id,
        EffectId::from("fx1__c1_split_1000000__2")
    );
    apply(
        &mut engine,
        "remove right2",
        vec![remove_clip("c1_split_1000000_2")],
    );
    apply(
        &mut engine,
        "trim left back again",
        vec![trim("c1", TrimEdge::End, 4_000_000)],
    );
    apply(
        &mut engine,
        "split third time",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 1_000_000,
        }],
    );
    assert_eq!(clip_ref(&engine, "c1_split_1000000_3").source_in, 1_000_000);
}

fn split_keyframe_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 2_000_000, 4_000_000)),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            1_000_000,
            Vec2::new(1.0, 0.0),
        ),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            3_000_000,
            Vec2::new(3.0, 0.0),
        ),
        add_clip(
            "txt",
            word_text_clip(
                "sub",
                1_000_000,
                2_000_000,
                &[
                    ("a", 0, 400_000),
                    ("b", 400_000, 1_200_000),
                    ("c", 1_200_000, 2_000_000),
                ],
            ),
        ),
        add_clip(
            "txt",
            plain_text_clip("plain", "plain text", 5_000_000, 2_000_000),
        ),
        add_clip(
            "txt",
            word_text_clip("tail", 10_000_000, 2_000_000, &[("w", 0, 500_000)]),
        ),
        add_clip(
            "txt",
            word_text_clip(
                "head",
                14_000_000,
                2_000_000,
                &[("w", 1_000_000, 1_500_000)],
            ),
        ),
    ])
}

#[test]
fn split_before_and_after_keyframe_edges() {
    let mut engine = split_keyframe_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split before first key",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 500_000,
        }],
    );
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_500000").clone();
    assert_eq!(left.duration, 500_000);
    assert_eq!(
        left.transform.position,
        Animated::Static(Vec2::new(1.0, 0.0))
    );
    assert_eq!(right.timeline_start, 500_000);
    assert_eq!(right.source_in, 2_500_000);
    assert_eq!(position_key_times(&right), vec![500_000, 2_500_000]);
    assert_eq!(right.transform.position.sample(0), Vec2::new(1.0, 0.0));
    engine.undo().unwrap();

    apply(
        &mut engine,
        "split after last key",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 3_500_000,
        }],
    );
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_3500000").clone();
    assert_eq!(position_key_times(&left).len(), 2);
    assert_eq!(
        right.transform.position,
        Animated::Static(Vec2::new(3.0, 0.0))
    );
    assert_eq!(right.duration, 500_000);
    assert_eq!(right.source_in, 5_500_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn split_exact_keyframe_boundary_keys() {
    let mut engine = split_keyframe_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split on key",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 3_000_000,
        }],
    );
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_3000000").clone();
    let left_keys = match &left.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    let right_keys = match &right.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(left_keys.len(), 2);
    assert_eq!(left_keys[1].time_us, 3_000_000);
    assert_eq!(right_keys.len(), 1);
    assert_eq!(
        (right_keys[0].time_us, right_keys[0].value),
        (0, Vec2::new(3.0, 0.0))
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn split_text_words_crossing_and_plain_text() {
    let mut engine = split_keyframe_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split text crossing word",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("sub"),
            at_us: 1_300_000,
        }],
    );
    let left_sub = clip_ref(&engine, "sub").clone();
    let right_sub = clip_ref(&engine, "sub_split_1300000").clone();
    assert_eq!(left_sub.text().unwrap().text, "a");
    assert_eq!(
        left_sub.text().unwrap().words,
        vec![WordTiming {
            text: "a".to_owned(),
            start_us: 0,
            end_us: 300_000,
        }]
    );
    assert_eq!(right_sub.text().unwrap().text, "a b c");
    assert_eq!(
        right_sub.text().unwrap().words,
        vec![
            WordTiming {
                text: "a".to_owned(),
                start_us: 0,
                end_us: 100_000,
            },
            WordTiming {
                text: "b".to_owned(),
                start_us: 100_000,
                end_us: 900_000,
            },
            WordTiming {
                text: "c".to_owned(),
                start_us: 900_000,
                end_us: 1_700_000,
            },
        ]
    );
    assert_eq!(right_sub.duration, 1_700_000);
    assert_eq!(right_sub.source_in, 0);
    assert_eq!(left_sub.timeline_end(), right_sub.timeline_start);
    engine.undo().unwrap();

    apply(
        &mut engine,
        "split plain text",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("plain"),
            at_us: 6_000_000,
        }],
    );
    let plain_left = clip_ref(&engine, "plain").clone();
    let plain_right = clip_ref(&engine, "plain_split_6000000").clone();
    assert_eq!(plain_left.text().unwrap().text, "plain text");
    assert_eq!(plain_right.text().unwrap().text, "plain text");
    assert!(plain_left.text().unwrap().words.is_empty());
    assert!(plain_right.text().unwrap().words.is_empty());
    assert_eq!(plain_left.source_in, 0);
    assert_eq!(plain_right.source_in, 0);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn split_word_text_before_and_after_words() {
    let mut engine = split_keyframe_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split text before and after words",
        vec![
            EditCommand::SplitClip {
                clip_id: ClipId::from("tail"),
                at_us: 11_000_000,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("head"),
                at_us: 14_500_000,
            },
        ],
    );
    let tail_left = clip_ref(&engine, "tail").clone();
    let tail_right = clip_ref(&engine, "tail_split_11000000").clone();
    assert_eq!(tail_left.text().unwrap().text, "w");
    assert!(tail_right.text().unwrap().words.is_empty());
    assert_eq!(tail_right.text().unwrap().text, "");
    let head_left = clip_ref(&engine, "head").clone();
    let head_right = clip_ref(&engine, "head_split_14500000").clone();
    assert!(head_left.text().unwrap().words.is_empty());
    assert_eq!(head_left.text().unwrap().text, "");
    assert_eq!(head_right.text().unwrap().text, "w");
    assert_eq!(
        head_right.text().unwrap().words,
        vec![WordTiming {
            text: "w".to_owned(),
            start_us: 500_000,
            end_us: 1_000_000,
        }]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}
