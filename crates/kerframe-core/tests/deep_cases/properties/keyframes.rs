//! Keyframe interpolation, add/remove/undo semantics and animation continuity.

use super::support::*;

fn keyframe_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 2_000_000)),
        set_prop(PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.4,
        }),
    ])
}

fn keyframed_opacity_engine() -> ProjectEngine {
    let mut engine = keyframe_engine();
    for (label, time, value) in [
        ("add kf", 500_000, 0.5),
        ("add later kf", 1_500_000, 0.9),
        ("add earlier kf", 0, 0.1),
    ] {
        apply(
            &mut engine,
            label,
            vec![add_kf(
                "c1",
                AnimatedProperty::Opacity,
                time,
                AnimatedValue::Float(value),
            )],
        );
    }

    engine
}

fn float_key_times(animated: &Animated<f32>) -> Vec<i64> {
    match animated {
        Animated::Keyframed(keys) => keys.iter().map(|key| key.time_us).collect(),
        Animated::Static(_) => Vec::new(),
    }
}

fn effect_keyframe_engine() -> ProjectEngine {
    let mut audio_clip = media_clip("ac", "a1", 0, 0, 4_000_000);
    audio_clip.audio.stream_index = 1;

    engine_with(vec![
        EditCommand::AddAsset {
            asset: audio_asset("a1", 10_000_000, 1),
        },
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("v1", media_clip("c1", "v1", 0, 0, 4_000_000)),
        add_clip("a1", audio_clip),
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: shadow_effect("shadow"),
            index: None,
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("blur"),
            index: None,
        },
    ])
}

fn layer_audio_keyframe_engine() -> ProjectEngine {
    let mut engine = effect_keyframe_engine();
    apply(
        &mut engine,
        "layer and audio keys",
        vec![
            float_kf(
                "c1",
                AnimatedProperty::LayerParam {
                    param: LayerParam::CornerRadius,
                },
                0,
                0.0,
            ),
            float_kf(
                "c1",
                AnimatedProperty::LayerParam {
                    param: LayerParam::CornerRadius,
                },
                4_000_000,
                0.4,
            ),
            float_kf(
                "c1",
                AnimatedProperty::LayerParam {
                    param: LayerParam::BorderWidth,
                },
                0,
                0.1,
            ),
            float_kf("ac", AnimatedProperty::AudioVolume, 0, 0.0),
            float_kf("ac", AnimatedProperty::AudioVolume, 4_000_000, 2.0),
            float_kf("c1", AnimatedProperty::TransformScale, 0, 0.5),
            float_kf("c1", AnimatedProperty::TransformScale, 4_000_000, 2.0),
            float_kf("c1", AnimatedProperty::TransformRotation, 0, 0.0),
            float_kf("c1", AnimatedProperty::TransformRotation, 4_000_000, 90.0),
        ],
    );

    engine
}

fn continuity_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 20_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("t1", media_clip("c1", "v1", 1_000_000, 0, 4_000_000)),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            0,
            Vec2::new(0.0, 0.0),
        ),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            4_000_000,
            Vec2::new(16.0, 8.0),
        ),
        add_clip(
            "txt",
            word_text_clip(
                "sub",
                0,
                2_000_000,
                &[
                    ("aa", 0, 400_000),
                    ("bb", 400_000, 1_200_000),
                    ("cc", 1_200_000, 2_000_000),
                ],
            ),
        ),
        add_vec2_kf(
            "sub",
            AnimatedProperty::TransformPosition,
            0,
            Vec2::new(-1.0, 0.0),
        ),
        add_vec2_kf(
            "sub",
            AnimatedProperty::TransformPosition,
            2_000_000,
            Vec2::new(1.0, 0.0),
        ),
    ])
}

fn moved_continuity_engine() -> ProjectEngine {
    let mut engine = continuity_engine();
    apply(
        &mut engine,
        "move c1",
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("c1"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        }],
    );

    engine
}

#[test]
fn keyframe_interpolation_modes_sample_expected_values() {
    let linear = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0_f32, Interpolation::Linear),
        Keyframe::new(1_000_000, 10.0, Interpolation::Linear),
    ]);
    assert_close(linear.sample(250_000), 2.5, 1e-6);
    assert_close(linear.sample(500_000), 5.0, 1e-6);
    assert_eq!(linear.sample(-500), 0.0);
    assert_eq!(linear.sample(5_000_000), 10.0);

    let ease_in = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0_f32, Interpolation::EaseIn),
        Keyframe::new(1_000_000, 10.0, Interpolation::Linear),
    ]);
    assert_close(ease_in.sample(500_000), 2.5, 1e-6);
    assert_close(ease_in.sample(750_000), 5.625, 1e-6);

    let ease_out = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0_f32, Interpolation::EaseOut),
        Keyframe::new(1_000_000, 10.0, Interpolation::Linear),
    ]);
    assert_close(ease_out.sample(500_000), 7.5, 1e-6);
    assert_close(ease_out.sample(750_000), 9.375, 1e-6);

    let ease_in_out = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0_f32, Interpolation::EaseInOut),
        Keyframe::new(1_000_000, 10.0, Interpolation::Linear),
    ]);
    assert_close(ease_in_out.sample(250_000), 1.25, 1e-6);
    assert_close(ease_in_out.sample(500_000), 5.0, 1e-6);
    assert_close(ease_in_out.sample(750_000), 8.75, 1e-6);
}

#[test]
fn cubic_bezier_interpolation_validation_and_overshoot() {
    let identity = Interpolation::CubicBezier {
        x1: 0.0,
        y1: 0.0,
        x2: 1.0,
        y2: 1.0,
    };
    identity.validate().unwrap();
    for progress in [0.0_f32, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
        assert_close(identity.apply(progress), progress, 1e-4);
    }
    let ease = Interpolation::CubicBezier {
        x1: 0.25,
        y1: 0.1,
        x2: 0.25,
        y2: 1.0,
    };
    ease.validate().unwrap();
    assert_close(ease.apply(0.0), 0.0, 1e-6);
    assert_close(ease.apply(1.0), 1.0, 1e-6);
    assert_close(ease.apply(0.5), 0.8024, 1e-3);
    assert!(ease.apply(0.5) > ease.apply(0.25));
    assert_close(ease.apply(1.5), 1.0, 1e-6);
    assert_close(ease.apply(-0.5), 0.0, 1e-6);
    let overshoot = Interpolation::CubicBezier {
        x1: 0.1,
        y1: 1.5,
        x2: 0.2,
        y2: 1.0,
    };
    assert!(overshoot.apply(0.2375) > 1.0);

    let bezier_anim = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0_f32, ease),
        Keyframe::new(1_000_000, 10.0, Interpolation::Linear),
    ]);
    let bezier_mid = bezier_anim.sample(500_000);
    assert_close(bezier_mid, 8.024, 1e-2);
    let bezier_early = bezier_anim.sample(250_000);
    let bezier_late = bezier_anim.sample(750_000);
    assert!(bezier_early > 0.0 && bezier_early < bezier_mid);
    assert!(bezier_late > bezier_mid && bezier_late < 10.0);

    for invalid in [
        Interpolation::CubicBezier {
            x1: -0.01,
            y1: 0.0,
            x2: 0.5,
            y2: 1.0,
        },
        Interpolation::CubicBezier {
            x1: 0.5,
            y1: 0.0,
            x2: 1.01,
            y2: 1.0,
        },
        Interpolation::CubicBezier {
            x1: f32::NAN,
            y1: 0.0,
            x2: 0.5,
            y2: 1.0,
        },
        Interpolation::CubicBezier {
            x1: 0.5,
            y1: f32::INFINITY,
            x2: 0.5,
            y2: 1.0,
        },
    ] {
        assert!(invalid.validate().is_err());
    }
}

#[test]
fn keyframe_boundary_clamping_single_and_vec2() {
    let tail = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0_f32, Interpolation::Linear),
        Keyframe::new(1_000_000, 10.0, Interpolation::EaseIn),
        Keyframe::new(2_000_000, 20.0, Interpolation::EaseInOut),
    ]);
    assert_eq!(tail.sample(2_000_000), 20.0);
    assert_eq!(tail.sample(2_000_001), 20.0);
    assert_eq!(tail.sample(i64::MAX), 20.0);
    assert_eq!(tail.sample(i64::MIN), 0.0);
    assert_close(tail.sample(1_500_000), 12.5, 1e-5);

    let delayed = Animated::Keyframed(vec![
        Keyframe::new(1_000_000, 5.0_f32, Interpolation::EaseIn),
        Keyframe::new(2_000_000, 15.0, Interpolation::Linear),
    ]);
    assert_eq!(delayed.sample(-1), 5.0);
    assert_eq!(delayed.sample(0), 5.0);
    assert_eq!(delayed.sample(999_999), 5.0);
    assert_eq!(delayed.sample(1_000_000), 5.0);
    assert_close(delayed.sample(1_500_000), 7.5, 1e-5);
    assert_eq!(delayed.sample(2_000_000), 15.0);
    assert_eq!(delayed.sample(5_000_000), 15.0);

    let single = Animated::Keyframed(vec![Keyframe::new(
        500_000,
        7.5_f32,
        Interpolation::EaseInOut,
    )]);
    assert_eq!(single.sample(0), 7.5);
    assert_eq!(single.sample(500_000), 7.5);
    assert_eq!(single.sample(9_000_000), 7.5);

    let position = Animated::Keyframed(vec![
        Keyframe::new(0, Vec2::new(-3.0, 2.0), Interpolation::EaseInOut),
        Keyframe::new(1_000_000, Vec2::new(5.0, -2.0), Interpolation::Linear),
    ]);
    assert_eq!(position.sample(-1), Vec2::new(-3.0, 2.0));
    let midpoint = position.sample(500_000);
    assert_close(midpoint.x, 1.0, 1e-5);
    assert_close(midpoint.y, 0.0, 1e-5);
    assert_eq!(position.sample(2_000_000), Vec2::new(5.0, -2.0));
}

#[test]
fn keyframe_add_static_roundtrip_and_sorted_insert() {
    let mut engine = keyframe_engine();

    apply(
        &mut engine,
        "add kf",
        vec![add_kf(
            "c1",
            AnimatedProperty::Opacity,
            500_000,
            AnimatedValue::Float(0.5),
        )],
    );
    assert_eq!(
        clip_ref(&engine, "c1").transform.opacity,
        Animated::Keyframed(vec![Keyframe::new(500_000, 0.5, Interpolation::Linear)])
    );
    engine.undo().unwrap();
    assert_eq!(
        clip_ref(&engine, "c1").transform.opacity,
        Animated::Static(0.4)
    );
    engine.redo().unwrap();
    assert!(clip_ref(&engine, "c1").transform.opacity.is_keyframed());

    apply(
        &mut engine,
        "add later kf",
        vec![add_kf(
            "c1",
            AnimatedProperty::Opacity,
            1_500_000,
            AnimatedValue::Float(0.9),
        )],
    );
    apply(
        &mut engine,
        "add earlier kf",
        vec![add_kf(
            "c1",
            AnimatedProperty::Opacity,
            0,
            AnimatedValue::Float(0.1),
        )],
    );
    assert_eq!(
        float_key_times(&clip_ref(&engine, "c1").transform.opacity),
        vec![0, 500_000, 1_500_000]
    );
}

#[test]
fn keyframe_add_rejects_invalid_times_values_and_targets() {
    let mut engine = keyframed_opacity_engine();
    let before_bad = engine.project().clone();
    let revision = engine.revision();

    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "c1",
            AnimatedProperty::Opacity,
            500_000,
            AnimatedValue::Float(0.2),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    for time in [-1_i64, 2_000_001, i64::MIN, i64::MAX] {
        let error = apply_err(
            &mut engine,
            vec![add_kf(
                "c1",
                AnimatedProperty::Opacity,
                time,
                AnimatedValue::Float(0.2),
            )],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            100,
            AnimatedValue::Float(1.0),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "c1",
            AnimatedProperty::Opacity,
            100,
            AnimatedValue::Vec2(Vec2::ZERO),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::Opacity,
            keyframe: Keyframe::new(
                100,
                AnimatedValue::Float(0.5),
                Interpolation::CubicBezier {
                    x1: 1.5,
                    y1: 0.0,
                    x2: 0.5,
                    y2: 1.0,
                },
            ),
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "c1",
            AnimatedProperty::Opacity,
            100,
            AnimatedValue::Float(1.5),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "missing",
            AnimatedProperty::Opacity,
            0,
            AnimatedValue::Float(0.5),
        )],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
    assert_eq!(engine.project(), &before_bad);
    assert_eq!(engine.revision(), revision);
}

#[test]
fn keyframe_remove_and_static_fallback() {
    let mut engine = keyframed_opacity_engine();

    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::Opacity,
            time_us: 123,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::TransformScale,
            time_us: 0,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let before_remove = engine.project().clone();
    apply(
        &mut engine,
        "remove middle",
        vec![EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::Opacity,
            time_us: 500_000,
        }],
    );
    assert_eq!(
        float_key_times(&clip_ref(&engine, "c1").transform.opacity),
        vec![0, 1_500_000]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_remove);

    apply(
        &mut engine,
        "remove 0",
        vec![EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::Opacity,
            time_us: 0,
        }],
    );
    apply(
        &mut engine,
        "remove 500k",
        vec![EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::Opacity,
            time_us: 500_000,
        }],
    );
    apply(
        &mut engine,
        "remove 1500k",
        vec![EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::Opacity,
            time_us: 1_500_000,
        }],
    );
    assert_eq!(
        clip_ref(&engine, "c1").transform.opacity,
        Animated::Static(0.9)
    );
    engine.undo().unwrap();
    assert!(clip_ref(&engine, "c1").transform.opacity.is_keyframed());
    engine.redo().unwrap();
    assert_eq!(
        clip_ref(&engine, "c1").transform.opacity,
        Animated::Static(0.9)
    );
}

#[test]
fn keyframe_vec2_remove_falls_back_to_static() {
    let mut engine = keyframe_engine();

    apply(
        &mut engine,
        "vec2 kf",
        vec![add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            250_000,
            Vec2::new(1.0, 2.0),
        )],
    );
    apply(
        &mut engine,
        "remove vec2 kf",
        vec![EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::TransformPosition,
            time_us: 250_000,
        }],
    );
    assert_eq!(
        clip_ref(&engine, "c1").transform.position,
        Animated::Static(Vec2::new(1.0, 2.0))
    );
}

#[test]
fn effect_param_keyframes_sample_and_remove_static() {
    let mut engine = effect_keyframe_engine();

    apply(
        &mut engine,
        "effect keyframes",
        vec![
            float_kf(
                "c1",
                AnimatedProperty::EffectParam {
                    effect_id: EffectId::from("shadow"),
                    param: EffectParam::OffsetX,
                },
                0,
                0.0,
            ),
            float_kf(
                "c1",
                AnimatedProperty::EffectParam {
                    effect_id: EffectId::from("shadow"),
                    param: EffectParam::OffsetX,
                },
                2_000_000,
                10.0,
            ),
            float_kf(
                "c1",
                AnimatedProperty::EffectParam {
                    effect_id: EffectId::from("blur"),
                    param: EffectParam::Radius,
                },
                0,
                1.0,
            ),
            float_kf(
                "c1",
                AnimatedProperty::EffectParam {
                    effect_id: EffectId::from("blur"),
                    param: EffectParam::Radius,
                },
                4_000_000,
                5.0,
            ),
        ],
    );
    let offset = effect_param(clip_ref(&engine, "c1"), "shadow", EffectParam::OffsetX);
    assert_close(offset.sample(1_000_000), 5.0, 1e-5);
    let radius = effect_param(clip_ref(&engine, "c1"), "blur", EffectParam::Radius);
    assert_close(radius.sample(1_000_000), 2.0, 1e-5);

    let remove_radius_keys = vec![
        EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::EffectParam {
                effect_id: EffectId::from("blur"),
                param: EffectParam::Radius,
            },
            time_us: 0,
        },
        EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::EffectParam {
                effect_id: EffectId::from("blur"),
                param: EffectParam::Radius,
            },
            time_us: 4_000_000,
        },
    ];
    apply(&mut engine, "remove radius keys", remove_radius_keys);
    assert_eq!(
        effect_param(clip_ref(&engine, "c1"), "blur", EffectParam::Radius),
        Animated::Static(5.0)
    );
    engine.undo().unwrap();
    assert!(effect_param(clip_ref(&engine, "c1"), "blur", EffectParam::Radius).is_keyframed());
    engine.redo().unwrap();
    assert_eq!(
        effect_param(clip_ref(&engine, "c1"), "blur", EffectParam::Radius),
        Animated::Static(5.0)
    );
}

#[test]
fn effect_param_keyframes_reject_invalid_bounds_and_targets() {
    let mut engine = effect_keyframe_engine();

    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("blur"),
                param: EffectParam::OffsetX,
            },
            100,
            AnimatedValue::Float(1.0),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("missing"),
                param: EffectParam::Radius,
            },
            100,
            AnimatedValue::Float(1.0),
        )],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("blur"),
                param: EffectParam::Radius,
            },
            3_000_000,
            AnimatedValue::Float(300.0),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_kf(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("shadow"),
                param: EffectParam::Opacity,
            },
            100,
            AnimatedValue::Float(1.5),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
}

#[test]
fn layer_audio_scale_rotation_keyframes_sample() {
    let engine = layer_audio_keyframe_engine();

    assert_close(
        clip_ref(&engine, "c1")
            .layer_params
            .corner_radius
            .sample(2_000_000),
        0.2,
        1e-5,
    );
    assert_close(
        clip_ref(&engine, "ac").audio.volume.sample(2_000_000),
        1.0,
        1e-5,
    );
    assert_close(
        clip_ref(&engine, "c1").transform.scale.sample(1_000_000),
        0.875,
        1e-5,
    );
    assert_close(
        clip_ref(&engine, "c1").transform.rotation.sample(2_000_000),
        45.0,
        1e-5,
    );
}

#[test]
fn layer_audio_scale_rotation_reject_invalid_keyframes() {
    let mut engine = layer_audio_keyframe_engine();
    for bad in [
        add_kf(
            "c1",
            AnimatedProperty::LayerParam {
                param: LayerParam::CornerRadius,
            },
            100,
            AnimatedValue::Float(0.6),
        ),
        add_kf(
            "ac",
            AnimatedProperty::AudioVolume,
            100,
            AnimatedValue::Float(17.0),
        ),
        add_kf(
            "c1",
            AnimatedProperty::TransformScale,
            100,
            AnimatedValue::Float(-1.0),
        ),
    ] {
        let error = apply_err(&mut engine, vec![bad]);
        assert!(matches!(error, CoreError::Validation(_)));
    }
}

#[test]
fn keyframes_follow_moved_clip_and_split_continuity() {
    let mut engine = moved_continuity_engine();
    let moved = clip_ref(&engine, "c1").clone();
    assert_eq!(moved.timeline_start, 5_000_000);
    assert_eq!(
        moved.transform.position.sample(1_000_000),
        Vec2::new(4.0, 2.0)
    );
    let keys = match &moved.transform.position {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed, got {other:?}"),
    };
    assert_eq!(keys[0].time_us, 0);
    assert_eq!(keys[1].time_us, 4_000_000);

    apply(
        &mut engine,
        "split moved clip",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 7_000_000,
        }],
    );
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_7000000").clone();
    assert_eq!(left.timeline_start, 5_000_000);
    assert_eq!(left.duration, 2_000_000);
    assert_eq!(right.timeline_start, 7_000_000);
    assert_eq!(right.duration, 2_000_000);
    assert_eq!(left.timeline_end(), right.timeline_start);
    assert_eq!(left.source_in, 0);
    assert_eq!(right.source_in, 2_000_000);
    assert_eq!(left.transform.position.sample(0), Vec2::new(0.0, 0.0));
    assert_eq!(
        left.transform.position.sample(2_000_000),
        Vec2::new(8.0, 4.0)
    );
    assert_eq!(right.transform.position.sample(0), Vec2::new(8.0, 4.0));
    assert_eq!(
        right.transform.position.sample(2_000_000),
        Vec2::new(16.0, 8.0)
    );
    assert_eq!(
        left.transform.position.sample(left.duration),
        right.transform.position.sample(0)
    );
    engine.undo().unwrap();
    let restored = clip_ref(&engine, "c1");
    assert_eq!(restored.duration, 4_000_000);
    assert_eq!(
        restored.transform.position.sample(2_000_000),
        Vec2::new(8.0, 4.0)
    );
    assert!(
        engine
            .project()
            .find_clip(&ClipId::from("c1_split_7000000"))
            .is_none()
    );
    apply(
        &mut engine,
        "split again",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 7_000_000,
        }],
    );
    assert_eq!(clip_ref(&engine, "c1_split_7000000").source_in, 2_000_000);
}

#[test]
fn split_text_clip_word_timings_and_position_continuity() {
    let mut engine = continuity_engine();

    apply(
        &mut engine,
        "split text",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("sub"),
            at_us: 1_000_000,
        }],
    );
    let text_left = clip_ref(&engine, "sub").clone();
    let text_right = clip_ref(&engine, "sub_split_1000000").clone();
    let left_text = text_left.text().unwrap();
    let right_text = text_right.text().unwrap();
    assert_eq!(left_text.text, "aa bb");
    assert_eq!(
        left_text.words,
        vec![
            WordTiming {
                text: "aa".to_owned(),
                start_us: 0,
                end_us: 400_000,
            },
            WordTiming {
                text: "bb".to_owned(),
                start_us: 400_000,
                end_us: 1_000_000,
            },
        ]
    );
    assert_eq!(right_text.text, "bb cc");
    assert_eq!(
        right_text.words,
        vec![
            WordTiming {
                text: "bb".to_owned(),
                start_us: 0,
                end_us: 200_000,
            },
            WordTiming {
                text: "cc".to_owned(),
                start_us: 200_000,
                end_us: 1_000_000,
            },
        ]
    );
    assert_eq!(text_right.source_in, 0);
    assert_eq!(
        text_left.transform.position.sample(1_000_000),
        Vec2::new(0.0, 0.0)
    );
    assert_eq!(text_right.transform.position.sample(0), Vec2::new(0.0, 0.0));
    assert_eq!(
        text_right.transform.position.sample(1_000_000),
        Vec2::new(1.0, 0.0)
    );
}
