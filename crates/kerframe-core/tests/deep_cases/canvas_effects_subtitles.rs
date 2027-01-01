use super::support::*;

fn canvas_settings_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx1"),
            index: None,
        },
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            0,
            Vec2::new(-2.5, 3.25),
        ),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            4_000_000,
            Vec2::new(4.0, -1.75),
        ),
        set_prop(PropertyChange::TransformAnchor {
            clip_id: ClipId::from("c1"),
            value: Vec2::new(0.25, 0.75),
        }),
        set_prop(PropertyChange::Crop {
            clip_id: ClipId::from("c1"),
            value: Crop {
                left: 0.1,
                right: 0.2,
                top: 0.05,
                bottom: 0.15,
            },
        }),
        set_prop(PropertyChange::TransformScale {
            clip_id: ClipId::from("c1"),
            value: 1.75,
        }),
        set_prop(PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.8,
        }),
        set_prop(PropertyChange::TransformRotation {
            clip_id: ClipId::from("c1"),
            value: 33.5,
        }),
        float_kf(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("fx1"),
                param: EffectParam::Radius,
            },
            0,
            1.0,
        ),
        float_kf(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("fx1"),
                param: EffectParam::Radius,
            },
            4_000_000,
            9.0,
        ),
    ])
}

fn portrait_canvas() -> CanvasSettings {
    CanvasSettings {
        width: 1080,
        height: 1920,
        fps: Rational::new(24_000, 1001),
        sample_rate: 44_100,
        color_space: ColorSpace::Bt709,
    }
}

#[test]
fn canvas_settings_update_undo_preserves_clip_values() {
    let mut engine = canvas_settings_engine();
    let clip_before = clip_ref(&engine, "c1").clone();
    let canvas_before = engine.project().canvas.clone();
    let new_canvas = portrait_canvas();

    apply(
        &mut engine,
        "portrait canvas",
        vec![EditCommand::SetCanvasSettings {
            canvas: new_canvas.clone(),
        }],
    );
    assert_eq!(engine.project().canvas, new_canvas);
    assert_eq!(clip_ref(&engine, "c1"), &clip_before);
    engine.undo().unwrap();
    assert_eq!(engine.project().canvas, canvas_before);
    assert_eq!(clip_ref(&engine, "c1"), &clip_before);
    engine.redo().unwrap();
    assert_eq!(engine.project().canvas, new_canvas);
}

#[test]
fn canvas_settings_validation_and_min_canvas() {
    let mut engine = canvas_settings_engine();
    let clip_before = clip_ref(&engine, "c1").clone();
    let new_canvas = portrait_canvas();
    let invalid_canvases = vec![
        CanvasSettings {
            width: 0,
            ..new_canvas
        },
        CanvasSettings {
            height: 0,
            ..new_canvas
        },
        CanvasSettings {
            width: 641,
            ..new_canvas
        },
        CanvasSettings {
            height: 361,
            ..new_canvas
        },
        CanvasSettings {
            fps: Rational::new(0, 1),
            ..new_canvas
        },
        CanvasSettings {
            fps: Rational::new(30, 0),
            ..new_canvas
        },
        CanvasSettings {
            sample_rate: 0,
            ..new_canvas
        },
    ];
    let before_invalid = engine.project().clone();
    let revision = engine.revision();

    for invalid in invalid_canvases {
        let error = apply_err(
            &mut engine,
            vec![EditCommand::SetCanvasSettings { canvas: invalid }],
        );
        assert!(matches!(error, CoreError::Validation(_)));
        assert_eq!(engine.project(), &before_invalid);
        assert_eq!(engine.revision(), revision);
    }
    apply(
        &mut engine,
        "tiny canvas",
        vec![EditCommand::SetCanvasSettings {
            canvas: CanvasSettings {
                width: 2,
                height: 2,
                ..new_canvas
            },
        }],
    );
    assert_eq!(
        (
            engine.project().canvas.width,
            engine.project().canvas.height
        ),
        (2, 2)
    );
    assert_eq!(clip_ref(&engine, "c1"), &clip_before);
}

fn effect_edit_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
        add_clip("t2", media_clip("c2", "v1", 0, 0, 4_000_000)),
    ])
}

fn effects_inserted_engine() -> ProjectEngine {
    let mut engine = effect_edit_engine();
    apply(
        &mut engine,
        "add fx1",
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx1"),
            index: None,
        }],
    );
    apply(
        &mut engine,
        "add fx3",
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: shadow_effect("fx3"),
            index: None,
        }],
    );
    apply(
        &mut engine,
        "insert fx2 at 1",
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: color_grade_effect("fx2"),
            index: Some(1),
        }],
    );

    engine
}

#[test]
fn add_effect_validates_payload_bounds_and_kind() {
    let mut engine = effect_edit_engine();
    let base = engine.project().clone();

    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("nope"),
            effect: blur_effect("fx"),
            index: None,
        }],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx"),
            index: Some(1),
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from(""),
                EffectKind::DualKawaseBlur {
                    radius: Animated::Static(1.0),
                },
            ),
            index: None,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from("bad"),
                EffectKind::DualKawaseBlur {
                    radius: Animated::Static(-1.0),
                },
            ),
            index: None,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let bad_blur = Effect::new(
        EffectId::from("badkf"),
        EffectKind::DualKawaseBlur {
            radius: Animated::Keyframed(vec![Keyframe::new(
                5_000_000,
                1.0_f32,
                Interpolation::Linear,
            )]),
        },
    );
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: bad_blur,
            index: None,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &base);
}

#[test]
fn add_effect_sorted_insert_and_duplicate_rejection() {
    let mut engine = effects_inserted_engine();

    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![
            EffectId::from("fx1"),
            EffectId::from("fx2"),
            EffectId::from("fx3")
        ]
    );
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c2"),
            effect: blur_effect("fx1"),
            index: None,
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "effect", .. }
    ));
}

#[test]
fn remove_effect_validation_and_undo() {
    let mut engine = effects_inserted_engine();

    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("nope"),
        }],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c2"),
            effect_id: EffectId::from("fx1"),
        }],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
    let before_remove = engine.project().clone();
    apply(
        &mut engine,
        "remove middle effect",
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx2"),
        }],
    );
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![EffectId::from("fx1"), EffectId::from("fx3")]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_remove);
    engine.redo().unwrap();
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![EffectId::from("fx1"), EffectId::from("fx3")]
    );
}

#[test]
fn reorder_effect_bounds_and_undo() {
    let mut engine = effects_inserted_engine();

    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
            new_index: 3,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
            new_index: usize::MAX,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("nope"),
            new_index: 0,
        }],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
    let before_reorder = engine.project().clone();
    apply(
        &mut engine,
        "reorder fx1 to end",
        vec![EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
            new_index: 2,
        }],
    );
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![
            EffectId::from("fx2"),
            EffectId::from("fx3"),
            EffectId::from("fx1")
        ]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_reorder);
    engine.redo().unwrap();
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![
            EffectId::from("fx2"),
            EffectId::from("fx3"),
            EffectId::from("fx1")
        ]
    );
}

fn subtitle_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("txt", plain_text_clip("existing", "existing", 0, 1_000_000)),
    ])
}

#[test]
fn import_subtitles_rejects_incompatible_tracks_and_clips() {
    let mut engine = subtitle_engine();
    let base = engine.project().clone();
    let s1 = plain_text_clip("s1", "one", 2_000_000, 1_000_000);

    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("v1"),
            clips: vec![s1.clone()],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("missing"),
            clips: vec![s1],
        }],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![media_clip("m1", "v1", 5_000_000, 0, 500_000)],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let mut both = plain_text_clip("both", "both", 5_000_000, 500_000);
    both.content = ClipContent::Adjustment;
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![both],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let mut bad_source = plain_text_clip("bad_source", "x", 5_000_000, 500_000);
    bad_source.source_in = 100;
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![bad_source],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &base);
    assert_eq!(engine.revision(), 1);
}

#[test]
fn import_subtitles_rejects_duplicates_and_overlaps() {
    let mut engine = subtitle_engine();
    let base = engine.project().clone();
    let s1 = plain_text_clip("s1", "one", 2_000_000, 1_000_000);

    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![s1.clone(), s1],
        }],
    );
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![plain_text_clip("existing", "dup", 5_000_000, 500_000)],
        }],
    );
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![
                plain_text_clip("a", "a", 1_200_000, 1_000_000),
                plain_text_clip("b", "b", 1_500_000, 500_000),
            ],
        }],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![plain_text_clip("c", "c", 500_000, 1_000_000)],
        }],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(engine.project(), &base);
}

#[test]
fn import_subtitles_sorted_insert_and_undo() {
    let mut engine = subtitle_engine();
    let base = engine.project().clone();
    let s1 = plain_text_clip("s1", "one", 2_000_000, 1_000_000);
    let s2 = plain_text_clip("s2", "two", 1_000_000, 500_000);

    apply(
        &mut engine,
        "import",
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![s1, s2],
        }],
    );
    let clips = &engine.project().timeline.tracks[1].clips;
    assert_eq!(
        clips.iter().map(|clip| clip.id.clone()).collect::<Vec<_>>(),
        vec![
            ClipId::from("existing"),
            ClipId::from("s2"),
            ClipId::from("s1")
        ]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &base);
    engine.redo().unwrap();
    assert!(engine.project().find_clip(&ClipId::from("s1")).is_some());
    assert!(engine.project().find_clip(&ClipId::from("s2")).is_some());
}
