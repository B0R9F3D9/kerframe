use super::support::*;

fn video_trim_engine() -> ProjectEngine {
    engine_with(vec![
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
    ])
}

#[test]
fn trim_video_start_moves_source_and_keyframes() {
    let mut engine = video_trim_engine();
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
}

#[test]
fn trim_video_start_rejects_invalid_bounds() {
    let mut engine = video_trim_engine();
    let original = engine.project().clone();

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
}

#[test]
fn trim_video_end_contracts_and_stretches_keyframes() {
    let mut engine = video_trim_engine();
    let original = engine.project().clone();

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
}

#[test]
fn trim_video_end_rejects_bounds_and_asset_limit() {
    let mut engine = video_trim_engine();
    let original = engine.project().clone();
    for boundary in [0, 1_000_000, 1_999_999, 2_000_000] {
        let error = apply_err(&mut engine, vec![trim("v", TrimEdge::End, boundary)]);
        assert!(
            matches!(error, CoreError::Validation(_)),
            "end boundary {boundary} must be rejected"
        );
    }
    assert_eq!(engine.project(), &original);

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

fn audio_sequence_trim_engine() -> ProjectEngine {
    let mut audio_clip = media_clip("ac", "a1", 5_000_000, 1_000_000, 2_000_000);
    audio_clip.audio.stream_index = 1;

    engine_with(vec![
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
    ])
}

#[test]
fn trim_audio_start_end_source_and_animation() {
    let mut engine = audio_sequence_trim_engine();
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
}

#[test]
fn trim_image_sequence_source_and_bounds() {
    let mut engine = audio_sequence_trim_engine();
    let original = engine.project().clone();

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

fn static_text_trim_engine() -> ProjectEngine {
    engine_with(vec![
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
    ])
}

#[test]
fn trim_static_image_validation_and_start_bounds() {
    let mut engine = static_text_trim_engine();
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

    apply(
        &mut engine,
        "stretch still left",
        vec![trim("still", TrimEdge::Start, 1_000_000)],
    );
    let clip = clip_ref(&engine, "still").clone();
    assert_eq!(clip.timeline_start, 1_000_000);
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 0);
    let error = apply_err(&mut engine, vec![trim("still", TrimEdge::Start, 500_000)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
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
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_static_image_end_stretch_and_bounds() {
    let mut engine = static_text_trim_engine();
    let original = engine.project().clone();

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

    for boundary in [0, 1_000_000, 2_000_000, i64::MIN] {
        let error = apply_err(&mut engine, vec![trim("still", TrimEdge::End, boundary)]);
        assert!(
            matches!(error, CoreError::Validation(_)),
            "still end boundary {boundary} must be rejected"
        );
    }
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_plain_text_preserves_source_in_and_text() {
    let mut engine = static_text_trim_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "stretch plain left",
        vec![trim("plain", TrimEdge::Start, 1_500_000)],
    );
    let clip = clip_ref(&engine, "plain").clone();
    assert_eq!(clip.timeline_start, 1_500_000);
    assert_eq!(clip.duration, 2_500_000);
    assert_eq!(clip.source_in, 0);
    assert_eq!(clip.text().unwrap().text, "plain subtitle");
    assert!(clip.text().unwrap().words.is_empty());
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
    assert_eq!(clip.text().unwrap().text, "plain subtitle");
    engine.undo().unwrap();

    apply(
        &mut engine,
        "trim plain end stretch",
        vec![trim("plain", TrimEdge::End, 5_000_000)],
    );
    let clip = clip_ref(&engine, "plain").clone();
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 0);
    assert_eq!(clip.text().unwrap().text, "plain subtitle");
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

fn text_words_trim_engine() -> ProjectEngine {
    engine_with(vec![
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
    ])
}

#[test]
fn trim_text_words_start_and_end_crossing() {
    let mut engine = text_words_trim_engine();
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
    let text = clip.text().unwrap();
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
    let text = clip.text().unwrap();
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
}

#[test]
fn trim_text_words_empty_and_plain_edges() {
    let mut engine = text_words_trim_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "trim sub start past words",
        vec![trim("sub", TrimEdge::Start, 2_900_000)],
    );
    let clip = clip_ref(&engine, "sub").clone();
    assert_eq!(clip.duration, 100_000);
    let text = clip.text().unwrap();
    assert!(text.words.is_empty());
    assert_eq!(text.text, "");
    engine.undo().unwrap();

    apply(
        &mut engine,
        "trim late end before words",
        vec![trim("late", TrimEdge::End, 7_100_000)],
    );
    let clip = clip_ref(&engine, "late").clone();
    let text = clip.text().unwrap();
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
    let text = clip.text().unwrap();
    assert_eq!(text.text, "plain subtitle");
    assert!(text.words.is_empty());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_text_words_extreme_boundaries_are_checked() {
    let mut engine = text_words_trim_engine();
    let original = engine.project().clone();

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
    let error = apply_err(&mut engine, vec![trim("sub", TrimEdge::End, i64::MAX)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(engine.project(), &original);
    let error = apply_err(&mut engine, vec![trim("plain", TrimEdge::End, i64::MAX)]);
    assert!(matches!(error, CoreError::Overlap { .. }));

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
    let text = clip.text().unwrap();
    assert_eq!(text.text, "late");
    assert_eq!(text.words.len(), 1);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}
