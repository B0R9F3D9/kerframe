//! TrimClip and SplitClip invariants, source ranges, words, effects and identifiers.

use super::support::*;

#[test]
fn trim_video_start_end_source_range_and_keyframes() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("prev", "v1", 0, 0, 1_000_000)),
        add_clip("t1", media_clip("v", "v1", 2_000_000, 1_000_000, 4_000_000)),
        add_clip("t1", media_clip("next", "v1", 7_000_000, 0, 1_000_000)),
        EditCommand::AddEffect {
            clip_id: ClipId::from("v"),
            effect: blur_effect("fx"),
            index: None,
        },
        add_vec2_kf(
            "v",
            AnimatedProperty::TransformPosition,
            0,
            Vec2::new(0.0, 0.0),
        ),
        add_vec2_kf(
            "v",
            AnimatedProperty::TransformPosition,
            4_000_000,
            Vec2::new(4.0, 0.0),
        ),
        float_kf(
            "v",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("fx"),
                param: EffectParam::Radius,
            },
            0,
            3.0,
        ),
        float_kf(
            "v",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("fx"),
                param: EffectParam::Radius,
            },
            4_000_000,
            9.0,
        ),
    ]);
    let original = engine.project().clone();

    apply(
        &mut engine,
        "trim start positive",
        vec![trim("v", TrimEdge::Start, 3_000_000)],
    );
    let clip = clip_ref(&engine, "v").clone();
    assert_eq!(clip.timeline_start, 3_000_000);
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 2_000_000);
    assert_eq!(clip.transform.position.sample(0), Vec2::new(1.0, 0.0));
    assert_eq!(
        clip.transform.position.sample(3_000_000),
        Vec2::new(4.0, 0.0)
    );
    let pos_keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(pos_keys.len(), 2);
    assert_eq!(
        (pos_keys[0].time_us, pos_keys[0].value),
        (0, Vec2::new(1.0, 0.0))
    );
    assert_eq!(
        (pos_keys[1].time_us, pos_keys[1].value),
        (3_000_000, Vec2::new(4.0, 0.0))
    );
    let radius = effect_param(&clip, "fx", EffectParam::Radius);
    assert_eq!(radius.sample(0), 4.5);
    assert_eq!(radius.sample(3_000_000), 9.0);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "stretch left",
        vec![trim("v", TrimEdge::Start, 1_500_000)],
    );
    let clip = clip_ref(&engine, "v").clone();
    assert_eq!(clip.timeline_start, 1_500_000);
    assert_eq!(clip.duration, 4_500_000);
    assert_eq!(clip.source_in, 500_000);
    let pos_keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(pos_keys.len(), 2);
    assert_eq!(
        (pos_keys[0].time_us, pos_keys[0].value),
        (500_000, Vec2::new(0.0, 0.0))
    );
    assert_eq!(
        (pos_keys[1].time_us, pos_keys[1].value),
        (4_500_000, Vec2::new(4.0, 0.0))
    );
    assert_eq!(
        effect_param(&clip, "fx", EffectParam::Radius).sample(500_000),
        3.0
    );
    assert_eq!(clip.transform.position.sample(0), Vec2::new(0.0, 0.0));
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    let error = apply_err(&mut engine, vec![trim("v", TrimEdge::Start, 999_999)]);
    assert!(matches!(error, CoreError::Validation(_)));
    for boundary in [-1, 0, 6_000_000, 6_000_001, i64::MIN, i64::MAX] {
        let error = apply_err(&mut engine, vec![trim("v", TrimEdge::Start, boundary)]);
        assert!(
            matches!(error, CoreError::Validation(_)),
            "start boundary {boundary} must be rejected"
        );
    }
    assert_eq!(engine.project(), &original);

    let error = apply_err(&mut engine, vec![trim("v", TrimEdge::End, 7_500_000)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    apply(
        &mut engine,
        "trim end inside segment",
        vec![trim("v", TrimEdge::End, 5_000_000)],
    );
    let clip = clip_ref(&engine, "v").clone();
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 1_000_000);
    assert_eq!(
        clip.transform.position.sample(2_500_000),
        Vec2::new(2.5, 0.0)
    );
    assert_eq!(
        clip.transform.position.sample(3_000_000),
        Vec2::new(3.0, 0.0)
    );
    assert_eq!(
        effect_param(&clip, "fx", EffectParam::Radius).sample(3_000_000),
        7.5
    );
    let pos_keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(pos_keys.len(), 2);
    assert_eq!(pos_keys[1].time_us, 3_000_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "stretch end by one second",
        vec![trim("v", TrimEdge::End, 7_000_000)],
    );
    let clip = clip_ref(&engine, "v").clone();
    assert_eq!(clip.duration, 5_000_000);
    assert_eq!(clip.timeline_end(), 7_000_000);
    let pos_keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(pos_keys.len(), 2);
    assert_eq!(pos_keys[1].time_us, 4_000_000);
    assert_eq!(
        clip.transform.position.sample(5_000_000),
        Vec2::new(4.0, 0.0)
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    for boundary in [0, 1_000_000, 1_999_999, 2_000_000] {
        let error = apply_err(&mut engine, vec![trim("v", TrimEdge::End, boundary)]);
        assert!(
            matches!(error, CoreError::Validation(_)),
            "end boundary {boundary} must be rejected"
        );
    }
    assert_eq!(engine.project(), &original);

    // Asset-duration boundary without neighbouring clips: clip [2s, 6s) reads source [1s, 5s)
    // from a 10s asset, so the exact maximum end is 11s.
    let mut limit_engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("v", "v1", 2_000_000, 1_000_000, 4_000_000)),
    ]);
    let limit_original = limit_engine.project().clone();
    apply(
        &mut limit_engine,
        "stretch end exactly to asset end",
        vec![trim("v", TrimEdge::End, 11_000_000)],
    );
    let clip = clip_ref(&limit_engine, "v").clone();
    assert_eq!(clip.duration, 9_000_000);
    assert_eq!(clip.timeline_end(), 11_000_000);
    assert_eq!(clip.source_in, 1_000_000);
    assert_eq!(clip.source_in + clip.duration, 10_000_000);
    limit_engine.undo().unwrap();
    assert_eq!(limit_engine.project(), &limit_original);
    for boundary in [11_000_001, i64::MAX, i64::MIN] {
        let error = apply_err(&mut limit_engine, vec![trim("v", TrimEdge::End, boundary)]);
        assert!(
            matches!(error, CoreError::Validation(_)),
            "asset-limited end boundary {boundary} must be rejected"
        );
        assert_eq!(limit_engine.project(), &limit_original);
    }
}

#[test]
fn trim_audio_and_image_sequence_source_and_animation() {
    let mut audio_clip = media_clip("ac", "a1", 5_000_000, 1_000_000, 2_000_000);
    audio_clip.audio.stream_index = 1;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: audio_asset("a1", 10_000_000, 1),
        },
        EditCommand::AddAsset {
            asset: image_sequence_asset("seq", 5_000_000),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        add_clip("a1", audio_clip),
        add_clip("v1", media_clip("sc", "seq", 2_000_000, 0, 2_000_000)),
        float_kf("ac", AnimatedProperty::AudioVolume, 0, 0.5),
        float_kf("ac", AnimatedProperty::AudioVolume, 2_000_000, 1.5),
    ]);
    let original = engine.project().clone();

    apply(
        &mut engine,
        "trim audio start",
        vec![trim("ac", TrimEdge::Start, 6_000_000)],
    );
    let clip = clip_ref(&engine, "ac").clone();
    assert_eq!(clip.timeline_start, 6_000_000);
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 2_000_000);
    assert_close(clip.audio.volume.sample(0), 1.0, 1e-5);
    assert_close(clip.audio.volume.sample(1_000_000), 1.5, 1e-5);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "trim audio end",
        vec![trim("ac", TrimEdge::End, 6_000_000)],
    );
    let clip = clip_ref(&engine, "ac").clone();
    assert_eq!(clip.timeline_start, 5_000_000);
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 1_000_000);
    assert_close(clip.audio.volume.sample(0), 0.5, 1e-5);
    assert_close(clip.audio.volume.sample(1_000_000), 1.0, 1e-5);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    let error = apply_err(&mut engine, vec![trim("ac", TrimEdge::Start, 3_000_000)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![trim("ac", TrimEdge::End, 15_000_000)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![trim("ac", TrimEdge::Start, i64::MAX)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![trim("ac", TrimEdge::End, i64::MIN)]);
    assert!(matches!(error, CoreError::Validation(_)));

    apply(
        &mut engine,
        "trim sequence start",
        vec![trim("sc", TrimEdge::Start, 2_500_000)],
    );
    let clip = clip_ref(&engine, "sc").clone();
    assert_eq!(clip.timeline_start, 2_500_000);
    assert_eq!(clip.duration, 1_500_000);
    assert_eq!(clip.source_in, 500_000);
    engine.undo().unwrap();
    apply(
        &mut engine,
        "trim sequence end",
        vec![trim("sc", TrimEdge::End, 5_000_000)],
    );
    let clip = clip_ref(&engine, "sc").clone();
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 0);
    let error = apply_err(&mut engine, vec![trim("sc", TrimEdge::End, 7_000_001)]);
    assert!(matches!(error, CoreError::Validation(_)));
    engine.undo().unwrap();
    let error = apply_err(&mut engine, vec![trim("sc", TrimEdge::Start, 1_500_000)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_static_image_and_text_source_in_and_bounds() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: image_asset("img"),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("v1", media_clip("prev", "img", 0, 0, 1_000_000)),
        add_clip("v1", media_clip("still", "img", 2_000_000, 0, 2_000_000)),
        add_clip("v1", media_clip("next", "img", 5_000_000, 0, 1_000_000)),
        add_clip("v1", media_clip("solo", "img", 10_000_000, 0, 1_000_000)),
        add_clip(
            "txt",
            plain_text_clip("plain", "plain subtitle", 2_000_000, 2_000_000),
        ),
    ]);
    let original = engine.project().clone();
    let error = apply_err(
        &mut engine,
        vec![add_clip(
            "v1",
            media_clip("img_bad", "img", 20_000_000, 1, 1_000_000),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let mut bad_text = plain_text_clip("text_bad", "x", 20_000_000, 1_000_000);
    bad_text.source_in = 5;
    let error = apply_err(&mut engine, vec![add_clip("txt", bad_text)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);

    // Static Image keeps source_in == 0 when stretched left.
    apply(
        &mut engine,
        "stretch still left",
        vec![trim("still", TrimEdge::Start, 1_000_000)],
    );
    let clip = clip_ref(&engine, "still").clone();
    assert_eq!(clip.timeline_start, 1_000_000);
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 0);
    // Trimming start backwards into the previous clip is rejected.
    let error = apply_err(&mut engine, vec![trim("still", TrimEdge::Start, 500_000)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    // End trim touching the next clip is allowed; overlapping it is rejected; static clips can
    // stretch beyond their zero metadata duration.
    apply(
        &mut engine,
        "stretch still to next",
        vec![trim("still", TrimEdge::End, 5_000_000)],
    );
    let clip = clip_ref(&engine, "still").clone();
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 0);
    let error = apply_err(&mut engine, vec![trim("still", TrimEdge::End, 5_500_000)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    apply(
        &mut engine,
        "stretch solo image far",
        vec![trim("solo", TrimEdge::End, 20_000_000)],
    );
    let clip = clip_ref(&engine, "solo").clone();
    assert_eq!(clip.duration, 10_000_000);
    assert_eq!(clip.source_in, 0);
    engine.undo().unwrap();
    apply(
        &mut engine,
        "trim still end positive",
        vec![trim("still", TrimEdge::End, 3_000_000)],
    );
    let clip = clip_ref(&engine, "still").clone();
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 0);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    let error = apply_err(&mut engine, vec![trim("still", TrimEdge::Start, 0)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    for boundary in [-1, 4_000_000, 4_000_001, i64::MIN, i64::MAX] {
        let error = apply_err(&mut engine, vec![trim("still", TrimEdge::Start, boundary)]);
        assert!(
            matches!(error, CoreError::Validation(_)),
            "still start boundary {boundary} must be rejected"
        );
    }
    for boundary in [0, 1_000_000, 2_000_000, i64::MIN] {
        let error = apply_err(&mut engine, vec![trim("still", TrimEdge::End, boundary)]);
        assert!(
            matches!(error, CoreError::Validation(_)),
            "still end boundary {boundary} must be rejected"
        );
    }
    assert_eq!(engine.project(), &original);

    // Plain text clip keeps source_in == 0 and its plain text untouched on both edges.
    apply(
        &mut engine,
        "stretch plain left",
        vec![trim("plain", TrimEdge::Start, 1_500_000)],
    );
    let clip = clip_ref(&engine, "plain").clone();
    assert_eq!(clip.timeline_start, 1_500_000);
    assert_eq!(clip.duration, 2_500_000);
    assert_eq!(clip.source_in, 0);
    assert_eq!(clip.text.as_ref().unwrap().text, "plain subtitle");
    assert!(clip.text.as_ref().unwrap().words.is_empty());
    engine.undo().unwrap();
    apply(
        &mut engine,
        "trim plain start",
        vec![trim("plain", TrimEdge::Start, 3_000_000)],
    );
    let clip = clip_ref(&engine, "plain").clone();
    assert_eq!(clip.timeline_start, 3_000_000);
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 0);
    assert_eq!(clip.text.as_ref().unwrap().text, "plain subtitle");
    engine.undo().unwrap();
    apply(
        &mut engine,
        "trim plain end stretch",
        vec![trim("plain", TrimEdge::End, 5_000_000)],
    );
    let clip = clip_ref(&engine, "plain").clone();
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 0);
    assert_eq!(clip.text.as_ref().unwrap().text, "plain subtitle");
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_text_words_rebuild_and_overflow_inputs() {
    let mut engine = engine_with(vec![
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip(
            "txt",
            word_text_clip(
                "sub",
                1_000_000,
                2_000_000,
                &[
                    ("a", 0, 400_000),
                    ("b", 400_000, 1_200_000),
                    ("c", 1_200_000, 1_900_000),
                ],
            ),
        ),
        add_clip(
            "txt",
            plain_text_clip("plain", "plain subtitle", 4_000_000, 2_000_000),
        ),
        add_clip(
            "txt",
            word_text_clip("late", 7_000_000, 1_000_000, &[("late", 400_000, 900_000)]),
        ),
    ]);
    let original = engine.project().clone();

    apply(
        &mut engine,
        "trim sub start crossing word",
        vec![trim("sub", TrimEdge::Start, 1_500_000)],
    );
    let clip = clip_ref(&engine, "sub").clone();
    assert_eq!(clip.timeline_start, 1_500_000);
    assert_eq!(clip.duration, 1_500_000);
    assert_eq!(clip.source_in, 0);
    let text = clip.text.as_ref().unwrap();
    assert_eq!(text.text, "b c");
    assert_eq!(
        text.words,
        vec![
            WordTiming {
                text: "b".to_owned(),
                start_us: 0,
                end_us: 700_000,
            },
            WordTiming {
                text: "c".to_owned(),
                start_us: 700_000,
                end_us: 1_400_000,
            },
        ]
    );
    engine.undo().unwrap();

    apply(
        &mut engine,
        "trim sub end crossing word",
        vec![trim("sub", TrimEdge::End, 2_000_000)],
    );
    let clip = clip_ref(&engine, "sub").clone();
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 0);
    let text = clip.text.as_ref().unwrap();
    assert_eq!(text.text, "a b");
    assert_eq!(
        text.words,
        vec![
            WordTiming {
                text: "a".to_owned(),
                start_us: 0,
                end_us: 400_000,
            },
            WordTiming {
                text: "b".to_owned(),
                start_us: 400_000,
                end_us: 1_000_000,
            },
        ]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    // All words cut on Start -> empty text for a word-timed clip.
    apply(
        &mut engine,
        "trim sub start past words",
        vec![trim("sub", TrimEdge::Start, 2_900_000)],
    );
    let clip = clip_ref(&engine, "sub").clone();
    assert_eq!(clip.duration, 100_000);
    let text = clip.text.as_ref().unwrap();
    assert!(text.words.is_empty());
    assert_eq!(text.text, "");
    engine.undo().unwrap();

    // All words cut on End -> empty text; plain text clip stays untouched.
    apply(
        &mut engine,
        "trim late end before words",
        vec![trim("late", TrimEdge::End, 7_100_000)],
    );
    let clip = clip_ref(&engine, "late").clone();
    let text = clip.text.as_ref().unwrap();
    assert!(text.words.is_empty());
    assert_eq!(text.text, "");
    engine.undo().unwrap();
    apply(
        &mut engine,
        "trim plain both edges",
        vec![
            trim("plain", TrimEdge::Start, 4_500_000),
            trim("plain", TrimEdge::End, 5_000_000),
        ],
    );
    let clip = clip_ref(&engine, "plain").clone();
    assert_eq!(clip.duration, 500_000);
    assert_eq!(clip.source_in, 0);
    let text = clip.text.as_ref().unwrap();
    assert_eq!(text.text, "plain subtitle");
    assert!(text.words.is_empty());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    // Checked arithmetic on extreme boundaries must return errors, never panic.
    for boundary in [i64::MAX, i64::MIN] {
        for clip_id in ["sub", "plain"] {
            let error = apply_err(&mut engine, vec![trim(clip_id, TrimEdge::Start, boundary)]);
            assert!(matches!(error, CoreError::Validation(_)));
        }
    }
    for clip_id in ["sub", "plain"] {
        let error = apply_err(&mut engine, vec![trim(clip_id, TrimEdge::End, i64::MIN)]);
        assert!(matches!(error, CoreError::Validation(_)));
    }
    // Trimming End to i64::MAX overflows into the following clips on the track.
    let error = apply_err(&mut engine, vec![trim("sub", TrimEdge::End, i64::MAX)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(engine.project(), &original);
    // Trimming End to i64::MAX into the next clip overlaps.
    let error = apply_err(&mut engine, vec![trim("plain", TrimEdge::End, i64::MAX)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    // Trim End at i64::MAX on the last static text clip is valid: timeline_start + duration
    // stays exactly at i64::MAX (no checked_add overflow) and no other clip overlaps.
    let outcome = apply(
        &mut engine,
        "max end on text",
        vec![trim("late", TrimEdge::End, i64::MAX)],
    );
    assert!(outcome.snapshot.validate().is_ok());
    let clip = clip_ref(&engine, "late").clone();
    assert_eq!(clip.timeline_start, 7_000_000);
    assert_eq!(clip.duration, i64::MAX - 7_000_000);
    assert_eq!(clip.timeline_end(), i64::MAX);
    let text = clip.text.as_ref().unwrap();
    assert_eq!(text.text, "late");
    assert_eq!(text.words.len(), 1);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_keyframe_drop_clamp_and_boundary_cases() {
    let mut engine = engine_with(vec![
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
    ]);
    let original = engine.project().clone();

    // Start trim exactly on an existing key: key shifts to 0 without a duplicate boundary key.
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

    // Start trim inside a segment inserts an interpolated boundary key at 0.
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

    // Start trim past the last key drops all keys and collapses to the clamped last value.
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

    // End trim exactly on the first key keeps a single key and adds no duplicate.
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

    // End trim before the first key collapses to the clamped first value.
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

    // End trim inside a segment inserts a boundary key at the new end.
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

    // Stretching past the last key adds no boundary key and clamps outside the key range.
    apply(
        &mut engine,
        "end stretch",
        vec![trim("c1", TrimEdge::End, 6_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 6_000_000);
    let keys = match &clip.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(
        clip.transform.position.sample(6_000_000),
        Vec2::new(3.0, 0.0)
    );
    engine.undo().unwrap();

    // No-op trims keep animations untouched.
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

#[test]
fn split_clip_strict_interior_continuity_properties_and_effects() {
    let mut clip = media_clip("c1", "v1", 1_000_000, 1_000_000, 4_000_000);
    clip.speed = 2.0;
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
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: multi_stream_video_asset("v1", 20_000_000, &[1]),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", clip),
    ]);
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
    assert!((left.speed - 2.0).abs() < f64::EPSILON);
    assert_eq!(right.timeline_start, 3_000_000);
    assert_eq!(right.duration, 2_000_000);
    assert_eq!(right.source_in, 5_000_000);
    assert!((right.speed - 2.0).abs() < f64::EPSILON);
    assert_eq!(left.timeline_end(), right.timeline_start);
    // Source range is continuous: left consumes 4s from 1s -> 5s; right consumes 4s from 5s -> 9s.
    assert_eq!(
        left.source_in + (left.duration as f64 * left.speed) as i64,
        5_000_000
    );
    assert_eq!(right.source_in, 5_000_000);
    assert_eq!(
        right.source_in + (right.duration as f64 * right.speed) as i64,
        9_000_000
    );
    for half in [&left, &right] {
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

#[test]
fn split_repeated_ids_retired_and_effect_uniqueness() {
    let mut engine = engine_with(vec![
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
        // A pre-existing effect whose ID collides with the would-be split effect ID.
        EditCommand::AddEffect {
            clip_id: ClipId::from("c2"),
            effect: shadow_effect("fx1__c1_split_1000000"),
            index: None,
        },
    ]);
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
    // Colliding pre-existing effect forces the suffix fallback.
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

    // Repeated splits produce unique clip and effect IDs.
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

    // Split -> remove right -> trim left back -> split must avoid retired clip/effect IDs.
    engine.undo().unwrap();
    engine.undo().unwrap();
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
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

#[test]
fn split_keyframe_edge_cases_text_words_and_plain_text() {
    let mut engine = engine_with(vec![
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
    ]);
    let original = engine.project().clone();

    // Cut before the first keyframe: left collapses to Static(first value), right keeps shifted keys.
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
    let keys = match &right.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(
        keys.iter().map(|key| key.time_us).collect::<Vec<_>>(),
        vec![500_000, 2_500_000]
    );
    assert_eq!(right.transform.position.sample(0), Vec2::new(1.0, 0.0));
    engine.undo().unwrap();

    // Cut after the last keyframe: left keeps its keys, right collapses to Static(last value).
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
    let keys = match &left.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(
        right.transform.position,
        Animated::Static(Vec2::new(3.0, 0.0))
    );
    assert_eq!(right.duration, 500_000);
    assert_eq!(right.source_in, 5_500_000);
    engine.undo().unwrap();

    // Cut exactly on a keyframe keeps boundary keys without duplicates on either half.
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

    // Text word splitting: crossing word belongs to both halves, right timings shift by -cut.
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
    assert_eq!(left_sub.text.as_ref().unwrap().text, "a");
    assert_eq!(
        left_sub.text.as_ref().unwrap().words,
        vec![WordTiming {
            text: "a".to_owned(),
            start_us: 0,
            end_us: 300_000,
        }]
    );
    assert_eq!(right_sub.text.as_ref().unwrap().text, "a b c");
    assert_eq!(
        right_sub.text.as_ref().unwrap().words,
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

    // Plain text has no words: text is inherited unchanged by both halves.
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
    assert_eq!(plain_left.text.as_ref().unwrap().text, "plain text");
    assert_eq!(plain_right.text.as_ref().unwrap().text, "plain text");
    assert!(plain_left.text.as_ref().unwrap().words.is_empty());
    assert!(plain_right.text.as_ref().unwrap().words.is_empty());
    assert_eq!(plain_left.source_in, 0);
    assert_eq!(plain_right.source_in, 0);
    engine.undo().unwrap();

    // Word-timed clips cut before/after all words become empty on the side without words.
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
    assert_eq!(tail_left.text.as_ref().unwrap().text, "w");
    assert!(tail_right.text.as_ref().unwrap().words.is_empty());
    assert_eq!(tail_right.text.as_ref().unwrap().text, "");
    let head_left = clip_ref(&engine, "head").clone();
    let head_right = clip_ref(&engine, "head_split_14500000").clone();
    assert!(head_left.text.as_ref().unwrap().words.is_empty());
    assert_eq!(head_left.text.as_ref().unwrap().text, "");
    assert_eq!(head_right.text.as_ref().unwrap().text, "w");
    assert_eq!(
        head_right.text.as_ref().unwrap().words,
        vec![WordTiming {
            text: "w".to_owned(),
            start_us: 500_000,
            end_us: 1_000_000,
        }]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}
