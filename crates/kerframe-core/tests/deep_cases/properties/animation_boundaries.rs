use super::support::*;

fn kf_command(
    clip_id: &str,
    property: AnimatedProperty,
    time_us: i64,
    value: AnimatedValue,
    interpolation: Interpolation,
) -> EditCommand {
    EditCommand::AddKeyframe {
        clip_id: ClipId::from(clip_id),
        property,
        keyframe: Keyframe::new(time_us, value, interpolation),
    }
}

fn non_linear_key_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 8_000_000)),
        kf_command(
            "c1",
            AnimatedProperty::TransformScale,
            0,
            AnimatedValue::Float(0.0),
            Interpolation::EaseIn,
        ),
        kf_command(
            "c1",
            AnimatedProperty::TransformScale,
            2_000_000,
            AnimatedValue::Float(10.0),
            Interpolation::EaseOut,
        ),
        kf_command(
            "c1",
            AnimatedProperty::TransformScale,
            4_000_000,
            AnimatedValue::Float(20.0),
            Interpolation::EaseInOut,
        ),
        kf_command(
            "c1",
            AnimatedProperty::TransformScale,
            6_000_000,
            AnimatedValue::Float(30.0),
            Interpolation::CubicBezier {
                x1: 0.1,
                y1: 1.5,
                x2: 0.2,
                y2: 1.0,
            },
        ),
        kf_command(
            "c1",
            AnimatedProperty::TransformScale,
            8_000_000,
            AnimatedValue::Float(40.0),
            Interpolation::Linear,
        ),
    ])
}

#[test]
fn trim_boundary_keys_use_non_linear_interpolation() {
    let mut engine = non_linear_key_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "trim end in ease-in segment",
        vec![trim("c1", TrimEdge::End, 1_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    let keys = match &clip.transform.scale {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed scale, got {other:?}"),
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[1].time_us, 1_000_000);
    assert_close(keys[1].value, 2.5, 1e-4);
    assert_eq!(keys[1].interpolation, Interpolation::EaseIn);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "trim start in ease-out segment",
        vec![trim("c1", TrimEdge::Start, 3_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    let keys = match &clip.transform.scale {
        Animated::Keyframed(keys) => keys.clone(),
        other => panic!("expected keyframed scale, got {other:?}"),
    };
    assert_eq!(keys.len(), 4);
    assert_eq!(keys[0].time_us, 0);
    assert_close(keys[0].value, 17.5, 1e-3);
    assert_eq!(keys[0].interpolation, Interpolation::EaseOut);
    assert_eq!((keys[1].time_us, keys[1].value), (1_000_000, 20.0));
    assert_eq!(keys[1].interpolation, Interpolation::EaseInOut);
    assert_eq!((keys[2].time_us, keys[2].value), (3_000_000, 30.0));
    assert_eq!((keys[3].time_us, keys[3].value), (5_000_000, 40.0));
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn split_ease_in_out_boundary_key_interpolation() {
    let mut engine = non_linear_key_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split in ease-in-out segment",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 5_000_000,
        }],
    );
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_5000000").clone();
    let expected_ease_in_out = 20.0 + 10.0 * Interpolation::EaseInOut.apply(0.5);
    assert_close(expected_ease_in_out, 25.0, 1e-4);
    match &left.transform.scale {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.len(), 4);
            assert_eq!(keys[3].time_us, 5_000_000);
            assert_close(keys[3].value, 25.0, 1e-3);
            assert_eq!(keys[3].interpolation, Interpolation::EaseInOut);
        }
        other => panic!("expected keyframed left, got {other:?}"),
    }
    match &right.transform.scale {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.len(), 3);
            assert_eq!(keys[0].time_us, 0);
            assert_close(keys[0].value, 25.0, 1e-3);
            assert_eq!(keys[0].interpolation, Interpolation::EaseInOut);
            assert_eq!((keys[1].time_us, keys[1].value), (1_000_000, 30.0));
            assert_eq!(
                keys[1].interpolation,
                Interpolation::CubicBezier {
                    x1: 0.1,
                    y1: 1.5,
                    x2: 0.2,
                    y2: 1.0,
                }
            );
            assert_eq!((keys[2].time_us, keys[2].value), (3_000_000, 40.0));
        }
        other => panic!("expected keyframed right, got {other:?}"),
    }
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn split_cubic_bezier_boundary_key_interpolation() {
    let mut engine = non_linear_key_engine();

    apply(
        &mut engine,
        "split in cubic segment",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 7_000_000,
        }],
    );
    let easing = Interpolation::CubicBezier {
        x1: 0.1,
        y1: 1.5,
        x2: 0.2,
        y2: 1.0,
    };
    let expected_cubic = 30.0 + 10.0 * easing.apply(0.5);
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_7000000").clone();
    match &left.transform.scale {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.len(), 5);
            assert_eq!(keys[4].time_us, 7_000_000);
            assert_close(keys[4].value, expected_cubic, 1e-2);
            assert_eq!(keys[4].interpolation, easing);
        }
        other => panic!("expected keyframed cubic left, got {other:?}"),
    }
    match &right.transform.scale {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.len(), 2);
            assert_eq!(keys[0].time_us, 0);
            assert_close(keys[0].value, expected_cubic, 1e-2);
            assert_eq!(keys[0].interpolation, easing);
            assert_eq!((keys[1].time_us, keys[1].value), (1_000_000, 40.0));
        }
        other => panic!("expected keyframed cubic right, got {other:?}"),
    }
}

fn all_animated_properties_engine() -> ProjectEngine {
    let effect_prop = AnimatedProperty::EffectParam {
        effect_id: EffectId::from("grade"),
        param: EffectParam::Exposure,
    };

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
            effect: color_grade_effect("grade"),
            index: None,
        },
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
            Vec2::new(8.0, 4.0),
        ),
        float_kf("c1", AnimatedProperty::TransformScale, 0, 1.0),
        float_kf("c1", AnimatedProperty::TransformScale, 4_000_000, 3.0),
        float_kf("c1", AnimatedProperty::TransformRotation, 0, 0.0),
        float_kf("c1", AnimatedProperty::TransformRotation, 4_000_000, 90.0),
        float_kf("c1", AnimatedProperty::Opacity, 0, 0.0),
        float_kf("c1", AnimatedProperty::Opacity, 4_000_000, 1.0),
        float_kf("c1", AnimatedProperty::AudioVolume, 0, 1.0),
        float_kf("c1", AnimatedProperty::AudioVolume, 4_000_000, 2.0),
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
            0.0,
        ),
        float_kf(
            "c1",
            AnimatedProperty::LayerParam {
                param: LayerParam::BorderWidth,
            },
            4_000_000,
            0.2,
        ),
        float_kf("c1", effect_prop.clone(), 0, -1.0),
        float_kf("c1", effect_prop, 4_000_000, 3.0),
    ])
}

#[test]
fn split_clip_splits_keyframes_for_all_animated_properties() {
    let mut engine = all_animated_properties_engine();
    let original = engine.project().clone();
    apply(
        &mut engine,
        "split all animated properties",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 2_000_000,
        }],
    );
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_2000000").clone();
    assert_eq!(left.duration, 2_000_000);
    assert_eq!(right.duration, 2_000_000);

    assert_eq!(
        left.transform.position.sample(2_000_000),
        Vec2::new(4.0, 2.0)
    );
    assert_eq!(right.transform.position.sample(0), Vec2::new(4.0, 2.0));
    assert_eq!(
        right.transform.position.sample(2_000_000),
        Vec2::new(8.0, 4.0)
    );
    assert_close(left.transform.scale.sample(2_000_000), 2.0, 1e-5);
    assert_close(right.transform.scale.sample(0), 2.0, 1e-5);
    assert_close(right.transform.scale.sample(2_000_000), 3.0, 1e-5);
    assert_close(left.transform.rotation.sample(2_000_000), 45.0, 1e-4);
    assert_close(right.transform.rotation.sample(0), 45.0, 1e-4);
    assert_close(right.transform.rotation.sample(2_000_000), 90.0, 1e-4);
    assert_close(left.transform.opacity.sample(2_000_000), 0.5, 1e-5);
    assert_close(right.transform.opacity.sample(0), 0.5, 1e-5);
    assert_close(left.audio.volume.sample(2_000_000), 1.5, 1e-5);
    assert_close(right.audio.volume.sample(0), 1.5, 1e-5);
    assert_close(left.layer_params.corner_radius.sample(2_000_000), 0.2, 1e-5);
    assert_close(right.layer_params.corner_radius.sample(0), 0.2, 1e-5);
    assert_close(
        right.layer_params.corner_radius.sample(2_000_000),
        0.4,
        1e-5,
    );
    assert_close(left.layer_params.border_width.sample(2_000_000), 0.1, 1e-5);
    assert_close(right.layer_params.border_width.sample(0), 0.1, 1e-5);

    assert_close(
        effect_param(&left, "grade", EffectParam::Exposure).sample(2_000_000),
        1.0,
        1e-5,
    );
    let right_effect_id = right.effects[0].id.to_string();
    assert_eq!(right_effect_id, "grade__c1_split_2000000");
    assert_close(
        effect_param(&right, &right_effect_id, EffectParam::Exposure).sample(0),
        1.0,
        1e-5,
    );
    assert_close(
        effect_param(&right, &right_effect_id, EffectParam::Exposure).sample(2_000_000),
        3.0,
        1e-5,
    );
    for animated_keys in [
        left.transform.scale.is_keyframed(),
        left.transform.rotation.is_keyframed(),
        left.transform.opacity.is_keyframed(),
        left.audio.volume.is_keyframed(),
        left.layer_params.corner_radius.is_keyframed(),
        left.layer_params.border_width.is_keyframed(),
    ] {
        assert!(animated_keys);
    }

    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    engine.redo().unwrap();
    assert_eq!(
        clip_ref(&engine, "c1_split_2000000").id,
        ClipId::from("c1_split_2000000")
    );
    assert_eq!(clip_ref(&engine, "c1").duration, 2_000_000);
}

#[test]
fn cubic_bezier_degenerate_and_invalid_control_points() {
    for (x1, x2) in [(0.0, 0.0), (1.0, 1.0)] {
        let easing = Interpolation::CubicBezier {
            x1,
            y1: 1.5,
            x2,
            y2: -0.3,
        };
        assert!(easing.validate().is_ok());
        for step in 0..=20 {
            let progress = step as f32 / 20.0;
            let value = easing.apply(progress);
            assert!(value.is_finite(), "x1={x1} x2={x2} progress={progress}");
            assert!((-2.0..=2.0).contains(&value), "value={value}");
        }
        assert_close(easing.apply(0.0), 0.0, 1e-5);
        assert_close(easing.apply(1.0), 1.0, 1e-5);
    }
    // Negative overshoot is preserved (no clamping into [0, 1]).
    let bounce = Interpolation::CubicBezier {
        x1: 0.1,
        y1: -1.5,
        x2: 0.2,
        y2: 0.5,
    };
    assert!(bounce.validate().is_ok());
    assert!(bounce.apply(0.2375) < 0.0);

    let invalid = [
        Interpolation::CubicBezier {
            x1: 1.01,
            y1: 0.0,
            x2: 0.5,
            y2: 1.0,
        },
        Interpolation::CubicBezier {
            x1: 0.1,
            y1: 0.0,
            x2: -0.01,
            y2: 1.0,
        },
        Interpolation::CubicBezier {
            x1: 0.1,
            y1: 0.0,
            x2: 0.5,
            y2: f32::NAN,
        },
        Interpolation::CubicBezier {
            x1: 0.1,
            y1: 0.0,
            x2: 0.5,
            y2: f32::INFINITY,
        },
        Interpolation::CubicBezier {
            x1: f32::NAN,
            y1: 0.0,
            x2: 0.5,
            y2: 1.0,
        },
    ];
    for easing in invalid {
        assert!(easing.validate().is_err(), "expected invalid {easing:?}");
    }
}

fn overshoot_engine() -> ProjectEngine {
    let overshoot = Interpolation::CubicBezier {
        x1: 0.1,
        y1: 1.5,
        x2: 0.2,
        y2: 1.0,
    };
    let undershoot = Interpolation::CubicBezier {
        x1: 0.1,
        y1: -1.5,
        x2: 0.2,
        y2: 0.5,
    };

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
            effect: shadow_effect("shadow"),
            index: None,
        },
        kf_command(
            "c1",
            AnimatedProperty::Opacity,
            0,
            AnimatedValue::Float(0.0),
            overshoot,
        ),
        kf_command(
            "c1",
            AnimatedProperty::Opacity,
            4_000_000,
            AnimatedValue::Float(1.0),
            Interpolation::Linear,
        ),
        kf_command(
            "c1",
            AnimatedProperty::TransformScale,
            0,
            AnimatedValue::Float(0.0),
            undershoot,
        ),
        kf_command(
            "c1",
            AnimatedProperty::TransformScale,
            4_000_000,
            AnimatedValue::Float(1.0),
            Interpolation::Linear,
        ),
        kf_command(
            "c1",
            AnimatedProperty::LayerParam {
                param: LayerParam::CornerRadius,
            },
            0,
            AnimatedValue::Float(0.0),
            overshoot,
        ),
        kf_command(
            "c1",
            AnimatedProperty::LayerParam {
                param: LayerParam::CornerRadius,
            },
            4_000_000,
            AnimatedValue::Float(0.5),
            Interpolation::Linear,
        ),
        kf_command(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("shadow"),
                param: EffectParam::Opacity,
            },
            0,
            AnimatedValue::Float(0.0),
            overshoot,
        ),
        kf_command(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("shadow"),
                param: EffectParam::Opacity,
            },
            4_000_000,
            AnimatedValue::Float(1.0),
            Interpolation::Linear,
        ),
    ])
}

#[test]
fn cubic_bezier_overshoot_samples_exceed_unclamped_ranges() {
    let engine = overshoot_engine();
    let cut_us = 950_000;

    assert!(clip_ref(&engine, "c1").transform.opacity.sample(cut_us) > 1.0);
    assert!(clip_ref(&engine, "c1").transform.scale.sample(cut_us) < 0.0);
    assert!(
        clip_ref(&engine, "c1")
            .layer_params
            .corner_radius
            .sample(cut_us)
            > 0.5
    );
    assert!(
        effect_param(clip_ref(&engine, "c1"), "shadow", EffectParam::Opacity).sample(cut_us) > 1.0
    );
}

#[test]
fn trim_end_clamps_overshoot_boundary_key_values() {
    let mut engine = overshoot_engine();
    let original = engine.project().clone();
    let cut_us = 950_000;

    apply(
        &mut engine,
        "trim end inside overshoot",
        vec![trim("c1", TrimEdge::End, cut_us)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert!(engine.project().validate().is_ok());
    match &clip.transform.opacity {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.last().map(|key| key.time_us), Some(cut_us));
            assert_close(keys.last().map_or(f32::NAN, |key| key.value), 1.0, 1e-6);
        }
        other => panic!("expected keyframed opacity, got {other:?}"),
    }
    match &clip.transform.scale {
        Animated::Keyframed(keys) => {
            assert_close(keys.last().map_or(f32::NAN, |key| key.value), 0.0, 1e-6);
        }
        other => panic!("expected keyframed scale, got {other:?}"),
    }
    match &clip.layer_params.corner_radius {
        Animated::Keyframed(keys) => {
            assert_close(keys.last().map_or(f32::NAN, |key| key.value), 0.5, 1e-6);
        }
        other => panic!("expected keyframed corner radius, got {other:?}"),
    }
    match effect_param(&clip, "shadow", EffectParam::Opacity) {
        Animated::Keyframed(keys) => {
            assert_close(keys.last().map_or(f32::NAN, |key| key.value), 1.0, 1e-6);
        }
        other => panic!("expected keyframed effect opacity, got {other:?}"),
    }
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn split_clamps_overshoot_boundary_keys_on_both_halves() {
    let mut engine = overshoot_engine();
    let original = engine.project().clone();
    let cut_us = 950_000;

    apply(
        &mut engine,
        "split inside overshoot",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: cut_us,
        }],
    );
    let left = clip_ref(&engine, "c1").clone();
    let right = clip_ref(&engine, "c1_split_950000").clone();
    assert!(engine.project().validate().is_ok());
    match &left.transform.opacity {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.last().map(|key| key.time_us), Some(cut_us));
            assert_close(keys.last().map_or(f32::NAN, |key| key.value), 1.0, 1e-6);
        }
        other => panic!("expected keyframed left opacity, got {other:?}"),
    }
    match &right.transform.opacity {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.first().map(|key| key.time_us), Some(0));
            assert_close(keys.first().map_or(f32::NAN, |key| key.value), 1.0, 1e-6);
        }
        other => panic!("expected keyframed right opacity, got {other:?}"),
    }
    match &right.transform.scale {
        Animated::Keyframed(keys) => {
            assert_close(keys.first().map_or(f32::NAN, |key| key.value), 0.0, 1e-6);
        }
        other => panic!("expected keyframed right scale, got {other:?}"),
    }
    match &right.layer_params.corner_radius {
        Animated::Keyframed(keys) => {
            assert_close(keys.first().map_or(f32::NAN, |key| key.value), 0.5, 1e-6);
        }
        other => panic!("expected keyframed right corner radius, got {other:?}"),
    }
    let right_effect_id = right.effects[0].id.to_string();
    assert_eq!(right_effect_id, "shadow__c1_split_950000");
    match effect_param(&right, &right_effect_id, EffectParam::Opacity) {
        Animated::Keyframed(keys) => {
            assert_close(keys.first().map_or(f32::NAN, |key| key.value), 1.0, 1e-6);
        }
        other => panic!("expected keyframed right effect opacity, got {other:?}"),
    }
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}
