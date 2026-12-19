//! Additional regression coverage for `kerframe-core`: non-unit speeds in trim/split, non-linear
//! interpolation boundary keys, keyframes on every animated property, audio fade policy,
//! same-track moves, relink invariant validation, no-op/agent reorder events, effect parameter
//! boundaries, static clip speed, text/word validation, degenerate cubic Bezier solvers,
//! word-boundary cuts and overshoot clamping on constrained properties.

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

#[test]
fn trim_clip_respects_non_unit_speeds() {
    // speed = 2.0: clip [2s, 4s) reads source [2s, 6s) of a 10s asset.
    let mut clip = media_clip("c1", "v1", 2_000_000, 2_000_000, 2_000_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", clip),
    ]);
    let original = engine.project().clone();
    apply(
        &mut engine,
        "speed 2 trim start",
        vec![trim("c1", TrimEdge::Start, 3_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.timeline_start, 3_000_000);
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 4_000_000);
    assert_eq!(clip.source_in + 2_000_000, 6_000_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "speed 2 stretch left",
        vec![trim("c1", TrimEdge::Start, 1_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.timeline_start, 1_000_000);
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 0);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "speed 2 extend exactly to asset end",
        vec![trim("c1", TrimEdge::End, 6_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 4_000_000);
    assert_eq!(clip.timeline_end(), 6_000_000);
    assert_eq!(clip.source_in + 8_000_000, 10_000_000);
    engine.undo().unwrap();
    let error = apply_err(&mut engine, vec![trim("c1", TrimEdge::End, 6_000_001)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);

    // speed = 0.5: clip [0s, 4s) reads source [2s, 4s); max end is 16s.
    let mut clip = media_clip("c1", "v1", 0, 2_000_000, 4_000_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 0.5,
        reverse: false,
    };
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", clip),
    ]);
    let original = engine.project().clone();
    apply(
        &mut engine,
        "speed 0.5 trim start",
        vec![trim("c1", TrimEdge::Start, 2_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 2_000_000);
    assert_eq!(clip.source_in, 3_000_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    apply(
        &mut engine,
        "speed 0.5 extend to asset end",
        vec![trim("c1", TrimEdge::End, 16_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 16_000_000);
    assert_eq!(clip.source_in, 2_000_000);
    engine.undo().unwrap();
    let error = apply_err(&mut engine, vec![trim("c1", TrimEdge::End, 16_000_001)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);

    // speed = 1.5: rounding follows scale_time_us; exact max end is 1s + 5_333_333us.
    let mut clip = media_clip("c1", "v1", 1_000_000, 2_000_000, 2_000_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 1.5,
        reverse: false,
    };
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", clip),
    ]);
    let original = engine.project().clone();
    apply(
        &mut engine,
        "speed 1.5 trim start",
        vec![trim("c1", TrimEdge::Start, 2_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 3_500_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    apply(
        &mut engine,
        "speed 1.5 extend within rounding",
        vec![trim("c1", TrimEdge::End, 6_333_333)],
    );
    assert_eq!(clip_ref(&engine, "c1").duration, 5_333_333);
    engine.undo().unwrap();
    let error = apply_err(&mut engine, vec![trim("c1", TrimEdge::End, 6_333_334)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);

    // speed = 0.333 fractional rounding on Trim Start.
    let mut clip = media_clip("c1", "v1", 0, 2_000_000, 4_000_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 0.333,
        reverse: false,
    };
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", clip),
    ]);
    apply(
        &mut engine,
        "speed 0.333 trim start",
        vec![trim("c1", TrimEdge::Start, 1_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.source_in, 2_333_000);
    assert_eq!(clip.duration, 3_000_000);

    // Audio clips follow the same speed-aware source_in calculation.
    let mut audio = media_clip("ac", "a1", 2_000_000, 0, 4_000_000);
    audio.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    audio.audio.stream_index = 1;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: audio_asset("a1", 10_000_000, 1),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("a1", audio),
    ]);
    apply(
        &mut engine,
        "audio speed trim start",
        vec![trim("ac", TrimEdge::Start, 3_000_000)],
    );
    let clip = clip_ref(&engine, "ac").clone();
    assert_eq!(clip.source_in, 2_000_000);
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.audio.stream_index, 1);
}

#[test]
fn trim_and_split_boundary_keys_use_non_linear_interpolation() {
    let mut engine = engine_with(vec![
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
    ]);
    let original = engine.project().clone();

    // Trim End at 1s inside the EaseIn segment [0, 2s]: 0 -> 10 at progress 0.5 = 2.5.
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

    // Trim Start at 3s inside the EaseOut segment [2s, 4s]: progress 0.5 -> 10 + 10*0.75 = 17.5.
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

    // Split at 5s inside the EaseInOut segment [4s, 6s]: progress 0.5 -> 25.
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

    // Split at 7s inside the CubicBezier segment [6s, 8s]: 30 + 10 * bezier(0.5).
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

#[test]
fn split_clip_splits_keyframes_for_all_animated_properties() {
    let effect_prop = AnimatedProperty::EffectParam {
        effect_id: EffectId::from("grade"),
        param: EffectParam::Exposure,
    };
    let mut engine = engine_with(vec![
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
    ]);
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
fn audio_fades_are_preserved_when_trimmed_or_split_shorter_than_fades() {
    // Policy: core keeps clip-relative fade_in_us/fade_out_us verbatim on TrimClip/SplitClip;
    // values larger than the resulting clip duration stay valid model data and are clamped by the
    // Phase 2 audio mixer/renderer.
    let mut clip = media_clip("ac", "a1", 2_000_000, 0, 4_000_000);
    clip.audio.stream_index = 1;
    clip.audio.fade_in_us = 1_000_000;
    clip.audio.fade_out_us = 1_000_000;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: audio_asset("a1", 10_000_000, 1),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("a1", clip),
    ]);
    let original = engine.project().clone();
    apply(
        &mut engine,
        "trim audio below fade lengths",
        vec![
            trim("ac", TrimEdge::Start, 3_000_000),
            trim("ac", TrimEdge::End, 4_000_000),
        ],
    );
    let clip = clip_ref(&engine, "ac").clone();
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.audio.fade_in_us, 1_000_000);
    assert_eq!(clip.audio.fade_out_us, 1_000_000);
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "split audio below fade lengths",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("ac"),
            at_us: 3_000_000,
        }],
    );
    let left = clip_ref(&engine, "ac").clone();
    let right = clip_ref(&engine, "ac_split_3000000").clone();
    for half in [&left, &right] {
        assert_eq!(half.audio.fade_in_us, 1_000_000);
        assert_eq!(half.audio.fade_out_us, 1_000_000);
        assert_eq!(half.audio.stream_index, 1);
    }
    assert_eq!(left.duration, 1_000_000);
    assert_eq!(right.duration, 3_000_000);
    assert_eq!(right.source_in, 1_000_000);
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn move_clip_within_same_track_handles_self_overlap_sorting_and_bounds() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("t1", media_clip("a", "v1", 1_000_000, 0, 1_000_000)),
        add_clip("t1", media_clip("b", "v1", 3_000_000, 0, 1_000_000)),
        add_clip("t1", media_clip("c", "v1", 5_000_000, 0, 1_000_000)),
    ]);
    let original = engine.project().clone();
    let move_cmd = |clip: &str, target: &str, start: i64| EditCommand::MoveClip {
        clip_id: ClipId::from(clip),
        target_track_id: TrackId::from(target),
        timeline_start: start,
    };
    let order = |engine: &ProjectEngine| {
        engine.project().timeline.tracks[0]
            .clips
            .iter()
            .map(|clip| clip.id.to_string())
            .collect::<Vec<_>>()
    };

    // Partially overlapping its own old position is allowed.
    apply(
        &mut engine,
        "self overlap move",
        vec![move_cmd("a", "t1", 1_500_000)],
    );
    assert_eq!(order(&engine), vec!["a", "b", "c"]);
    let a = clip_ref(&engine, "a").clone();
    assert_eq!(a.timeline_start, 1_500_000);
    assert_eq!(a.duration, 1_000_000);
    assert_eq!(a.source_in, 0);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    // Move to abut b exactly, then move past b, then aborting on overlap with b.
    apply(&mut engine, "abut b", vec![move_cmd("a", "t1", 2_000_000)]);
    assert_eq!(order(&engine), vec!["a", "b", "c"]);
    let error = apply_err(&mut engine, vec![move_cmd("a", "t1", 2_500_001)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(clip_ref(&engine, "a").timeline_start, 2_000_000);

    apply(
        &mut engine,
        "move a past c",
        vec![move_cmd("a", "t1", 7_000_000)],
    );
    assert_eq!(order(&engine), vec!["b", "c", "a"]);
    assert_eq!(clip_ref(&engine, "a").timeline_start, 7_000_000);
    assert_eq!(clip_ref(&engine, "a").duration, 1_000_000);
    assert_eq!(clip_ref(&engine, "a").source_in, 0);

    // Moving `a` from the end (7s) back to 0 genuinely re-sorts the track from [b, c, a] to
    // [a, b, c]; undo/redo restore both orderings.
    apply(
        &mut engine,
        "move a back to zero",
        vec![move_cmd("a", "t1", 0)],
    );
    assert_eq!(order(&engine), vec!["a", "b", "c"]);
    assert_eq!(clip_ref(&engine, "a").timeline_start, 0);
    engine.undo().unwrap();
    assert_eq!(order(&engine), vec!["b", "c", "a"]);
    engine.undo().unwrap();
    assert_eq!(order(&engine), vec!["a", "b", "c"]);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    // Error paths: wrong track compatibility and unknown targets.
    let error = apply_err(&mut engine, vec![move_cmd("a", "a1", 0)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![move_cmd("a", "missing", 0)]);
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(&mut engine, vec![move_cmd("missing", "t1", 0)]);
    assert!(matches!(error, CoreError::UnknownClip(_)));
    assert_eq!(engine.project(), &original);
}

#[test]
fn relink_asset_rejects_clip_invariant_violations() {
    let mut audio_clip = media_clip("ac", "v1", 0, 0, 1_000_000);
    audio_clip.audio.stream_index = 2;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: multi_stream_video_asset("v1", 10_000_000, &[1, 2]),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 2_000_000, 5_000_000)),
        add_clip("a1", audio_clip),
    ]);
    let original = engine.project().clone();
    let relink = |duration_us: i64, streams: &[u32]| EditCommand::RelinkAsset {
        asset_id: AssetId::from("v1"),
        relative_path: "new/v1.mkv".to_owned(),
        fallback_absolute_path: "/new/v1.mkv".to_owned(),
        metadata: multi_stream_video_asset("v1", duration_us, streams).metadata,
    };

    // New asset duration (6s) is shorter than c1's consumed source range (2s + 5s = 7s).
    let error = apply_err(&mut engine, vec![relink(6_000_000, &[1, 2])]);
    assert!(matches!(error, CoreError::Validation(_)));
    // New metadata drops audio stream 2 referenced by the audio clip.
    let error = apply_err(&mut engine, vec![relink(10_000_000, &[1])]);
    assert!(matches!(error, CoreError::Validation(_)));
    // New metadata drops all audio streams.
    let error = apply_err(&mut engine, vec![relink(10_000_000, &[])]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);

    let error = apply_err(
        &mut engine,
        vec![EditCommand::RelinkAsset {
            asset_id: AssetId::from("missing"),
            relative_path: "x.mkv".to_owned(),
            fallback_absolute_path: String::new(),
            metadata: video_metadata(1_000_000),
        }],
    );
    assert!(matches!(error, CoreError::UnknownAsset(_)));

    apply(
        &mut engine,
        "valid relink",
        vec![relink(9_000_000, &[1, 2])],
    );
    let asset = Arc::clone(engine.project().assets.get(&AssetId::from("v1")).unwrap());
    assert_eq!(asset.status, AssetStatus::Online);
    assert_eq!(asset.relative_path, "new/v1.mkv");
    assert_eq!(asset.metadata.duration_us, 9_000_000);
    assert_eq!(asset.metadata.audio_streams.len(), 2);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn reorder_track_noop_agent_source_and_changed_entities() {
    let mut engine = engine_with(vec![
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t3", TrackKind::Video),
        },
    ]);
    let order = |engine: &ProjectEngine| {
        engine
            .project()
            .timeline
            .tracks
            .iter()
            .map(|track| track.id.to_string())
            .collect::<Vec<_>>()
    };
    let tx = |label: &str, commands| Transaction::new(label, EditSource::Agent, commands);

    // No-op reorder still applies/undoes/redoes as a transaction with empty changed entities.
    let outcome = engine
        .apply(tx(
            "noop reorder",
            vec![EditCommand::ReorderTrack {
                track_id: TrackId::from("t2"),
                new_index: 1,
            }],
        ))
        .unwrap();
    assert!(changed_of(&outcome).tracks.is_empty());
    assert_eq!(order(&engine), vec!["t1", "t2", "t3"]);
    let undone = engine.undo().unwrap();
    assert!(matches!(
        &undone.event,
        ProjectEvent::Undone {
            source: EditSource::Agent,
            ..
        }
    ));
    assert!(changed_of(&undone).tracks.is_empty());
    let redone = engine.redo().unwrap();
    assert!(matches!(
        &redone.event,
        ProjectEvent::Redone {
            source: EditSource::Agent,
            ..
        }
    ));
    assert!(changed_of(&redone).tracks.is_empty());
    assert_eq!(order(&engine), vec!["t1", "t2", "t3"]);

    // Real reorder reports the moved track in both apply and undo/redo events.
    let outcome = engine
        .apply(tx(
            "reorder",
            vec![EditCommand::ReorderTrack {
                track_id: TrackId::from("t1"),
                new_index: 2,
            }],
        ))
        .unwrap();
    assert!(changed_of(&outcome).tracks.contains(&TrackId::from("t1")));
    assert_eq!(order(&engine), vec!["t2", "t3", "t1"]);
    let undone = engine.undo().unwrap();
    assert!(matches!(
        &undone.event,
        ProjectEvent::Undone {
            source: EditSource::Agent,
            ..
        }
    ));
    assert!(changed_of(&undone).tracks.contains(&TrackId::from("t1")));
    assert_eq!(order(&engine), vec!["t1", "t2", "t3"]);
    let redone = engine.redo().unwrap();
    assert!(changed_of(&redone).tracks.contains(&TrackId::from("t1")));
    assert_eq!(order(&engine), vec!["t2", "t3", "t1"]);

    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderTrack {
            track_id: TrackId::from("t1"),
            new_index: 3,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
}

#[test]
fn effect_param_boundaries_and_lut_path_validation() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("blur"),
            index: None,
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: shadow_effect("shadow"),
            index: None,
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: color_grade_effect("grade"),
            index: None,
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: chroma_key_effect("key"),
            index: None,
        },
    ]);
    let original = engine.project().clone();
    let cases: &[(&str, EffectParam, &[f32], &[f32])] = &[
        ("blur", EffectParam::Radius, &[0.0, 256.0], &[-0.1, 256.1]),
        (
            "shadow",
            EffectParam::OffsetX,
            &[-1024.0, 1024.0],
            &[-1024.1, 1024.1],
        ),
        (
            "shadow",
            EffectParam::OffsetY,
            &[-1024.0, 1024.0],
            &[-1024.1, 1024.1],
        ),
        ("shadow", EffectParam::Blur, &[0.0, 256.0], &[-0.1, 256.1]),
        ("shadow", EffectParam::Opacity, &[0.0, 1.0], &[-0.01, 1.01]),
        (
            "grade",
            EffectParam::Exposure,
            &[-10.0, 10.0],
            &[-10.1, 10.1],
        ),
        ("grade", EffectParam::Contrast, &[0.0, 4.0], &[-0.1, 4.1]),
        ("grade", EffectParam::Saturation, &[0.0, 4.0], &[-0.1, 4.1]),
        (
            "grade",
            EffectParam::Temperature,
            &[-1.0, 1.0],
            &[-1.01, 1.01],
        ),
        ("key", EffectParam::Similarity, &[0.0, 1.0], &[-0.01, 1.01]),
        ("key", EffectParam::Smoothness, &[0.0, 1.0], &[-0.01, 1.01]),
        ("key", EffectParam::Spill, &[0.0, 1.0], &[-0.01, 1.01]),
    ];
    for (effect_id, param, valid_values, invalid_values) in cases {
        for value in *invalid_values {
            let error = apply_err(
                &mut engine,
                vec![set_prop(PropertyChange::EffectParam {
                    clip_id: ClipId::from("c1"),
                    effect_id: EffectId::from(*effect_id),
                    param: *param,
                    value: *value,
                })],
            );
            assert!(
                matches!(error, CoreError::Validation(_)),
                "{effect_id} {param:?} must reject {value}"
            );
            assert_eq!(engine.project(), &original);
        }
        for value in *valid_values {
            apply(
                &mut engine,
                "set effect param boundary",
                vec![set_prop(PropertyChange::EffectParam {
                    clip_id: ClipId::from("c1"),
                    effect_id: EffectId::from(*effect_id),
                    param: *param,
                    value: *value,
                })],
            );
            let clip = clip_ref(&engine, "c1");
            assert_close(
                effect_param(clip, effect_id, *param).sample(0),
                *value,
                1e-6,
            );
            engine.undo().unwrap();
            assert_eq!(engine.project(), &original);
        }
    }

    // Wrong effect/param pairing is rejected.
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectParam {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("blur"),
            param: EffectParam::Exposure,
            value: 1.618,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));

    // DualKawaseBlur Radius specifically works through SetProperty and Undo.
    apply(
        &mut engine,
        "blur radius update",
        vec![set_prop(PropertyChange::EffectParam {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("blur"),
            param: EffectParam::Radius,
            value: 7.5,
        })],
    );
    assert_close(
        effect_param(clip_ref(&engine, "c1"), "blur", EffectParam::Radius).sample(0),
        7.5,
        1e-6,
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    // ColorGrade LUT asset: add LUT asset, set/reset lut_asset_id, reject empty/unknown/wrong kind.
    apply(
        &mut engine,
        "add lut asset",
        vec![EditCommand::AddAsset {
            asset: lut_asset("lut_film"),
        }],
    );
    let with_lut = engine.project().clone();
    for (asset_id, should_pass) in [
        (Some(AssetId::from("lut_film")), true),
        (None, true),
        (Some(AssetId::from("")), false),
        (Some(AssetId::from("v1")), false),
        (Some(AssetId::from("missing_lut")), false),
    ] {
        let command = set_prop(PropertyChange::EffectLutAssetId {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("grade"),
            asset_id: asset_id.clone(),
        });
        if should_pass {
            apply(&mut engine, "set lut asset id", vec![command]);
            let clip = clip_ref(&engine, "c1");
            match &clip
                .effects
                .iter()
                .find(|effect| effect.id == EffectId::from("grade"))
                .unwrap()
                .kind
            {
                EffectKind::ColorGrade { lut_asset_id, .. } => {
                    assert_eq!(lut_asset_id, &asset_id);
                }
                other => panic!("expected color grade, got {other:?}"),
            }
            engine.undo().unwrap();
            assert_eq!(engine.project(), &with_lut);
        } else {
            let error = apply_err(&mut engine, vec![command]);
            assert!(matches!(
                error,
                CoreError::Validation(_) | CoreError::UnknownAsset(_)
            ));
        }
    }
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectLutAssetId {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("blur"),
            asset_id: Some(AssetId::from("lut_film")),
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectKeyColor {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("key"),
            value: Rgba::new(1.5, 0.0, 0.0, 1.0),
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &with_lut);
}

#[test]
fn clip_speed_on_static_text_and_source_in_bounds() {
    let mut video = media_clip("c1", "v1", 0, 9_000_000, 1_000_000);
    video.time_remap = TimeRemap::Constant {
        speed: 1.0,
        reverse: false,
    };
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddAsset {
            asset: image_asset("img"),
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
        add_clip("t1", video),
        add_clip("t2", media_clip("cimg", "img", 0, 0, 1_000_000)),
        add_clip("txt", plain_text_clip("ctext", "hi", 0, 1_000_000)),
    ]);
    let original = engine.project().clone();

    // Static image and text clips accept positive speeds and keep source_in at 0.
    for clip_id in ["cimg", "ctext"] {
        apply(
            &mut engine,
            "static clip speed",
            vec![set_prop(PropertyChange::TimeRemap {
                clip_id: ClipId::from(clip_id),
                value: TimeRemap::Constant {
                    speed: 2.0,
                    reverse: false,
                },
            })],
        );
        let clip = clip_ref(&engine, clip_id).clone();
        assert_close(clip.speed() as f32, 2.0, 1e-6);
        assert_eq!(clip.source_in, 0);
        engine.undo().unwrap();
        for bad in [0.0, -1.0, 1000.5, f64::NAN] {
            let error = apply_err(
                &mut engine,
                vec![set_prop(PropertyChange::TimeRemap {
                    clip_id: ClipId::from(clip_id),
                    value: TimeRemap::Constant {
                        speed: bad,
                        reverse: false,
                    },
                })],
            );
            assert!(matches!(error, CoreError::Validation(_)));
        }
        assert_eq!(engine.project(), &original);
    }

    // Video clip with source_in = 9s: speed 2.0 overflows the 10s asset, speed 0.5 fits.
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TimeRemap {
            clip_id: ClipId::from("c1"),
            value: TimeRemap::Constant {
                speed: 2.0,
                reverse: false,
            },
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    apply(
        &mut engine,
        "halve video speed at source end",
        vec![set_prop(PropertyChange::TimeRemap {
            clip_id: ClipId::from("c1"),
            value: TimeRemap::Constant {
                speed: 0.5,
                reverse: false,
            },
        })],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_close(clip.speed() as f32, 0.5, 1e-6);
    assert_eq!(clip.source_in, 9_000_000);
    assert_eq!(clip.duration, 1_000_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn audio_stream_index_on_video_tracks_and_long_fades() {
    let mut audio = media_clip("ac", "a1", 0, 0, 1_000_000);
    audio.audio.stream_index = 1;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: multi_stream_video_asset("v1", 10_000_000, &[1, 2]),
        },
        EditCommand::AddAsset {
            asset: video_asset("v0", 10_000_000),
        },
        EditCommand::AddAsset {
            asset: audio_asset("a1", 10_000_000, 1),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t0", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 2_000_000)),
        add_clip("t0", media_clip("c0", "v0", 0, 0, 2_000_000)),
        add_clip("a1", audio),
    ]);
    let original = engine.project().clone();

    // Video clip on a Video track can select a real audio stream of its asset.
    apply(
        &mut engine,
        "video clip stream index",
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("c1"),
            stream_index: 2,
        })],
    );
    assert_eq!(clip_ref(&engine, "c1").audio.stream_index, 2);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("c1"),
            stream_index: 9,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    // Asset without any audio streams rejects stream selection.
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("c0"),
            stream_index: 0,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("ac"),
            stream_index: 2,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);

    // Fades longer than the clip are valid model data (mixer clamps), negatives are rejected.
    apply(
        &mut engine,
        "fades longer than clip",
        vec![set_prop(PropertyChange::AudioFade {
            clip_id: ClipId::from("ac"),
            fade_in_us: 2_000_000,
            fade_out_us: 2_000_000,
        })],
    );
    let clip = clip_ref(&engine, "ac").clone();
    assert_eq!(clip.audio.fade_in_us, 2_000_000);
    assert_eq!(clip.audio.fade_out_us, 2_000_000);
    assert_eq!(clip.duration, 1_000_000);
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    for (fade_in_us, fade_out_us) in [(-1, 0), (0, -1), (-5, -5)] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::AudioFade {
                clip_id: ClipId::from("ac"),
                fade_in_us,
                fade_out_us,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
    assert_eq!(engine.project(), &original);
}

#[test]
fn text_style_and_word_timing_edge_validation() {
    let mut engine = engine_with(vec![
        EditCommand::AddTrack {
            track: track("subs", TrackKind::OverlayText),
        },
        add_clip("subs", plain_text_clip("sub", "hello", 0, 2_000_000)),
    ]);
    let original = engine.project().clone();
    let text_payload = |words: Vec<WordTiming>, style: TextStyle| TextClipData {
        text: "payload".to_owned(),
        style,
        words,
    };
    let invalid_texts = vec![
        // Negative / oversized outline width.
        text_payload(
            vec![],
            TextStyle {
                outline_width: -0.01,
                ..TextStyle::default()
            },
        ),
        text_payload(
            vec![],
            TextStyle {
                outline_width: 0.51,
                ..TextStyle::default()
            },
        ),
        // Invalid text colors.
        text_payload(
            vec![],
            TextStyle {
                color: Rgba::new(1.1, 0.0, 0.0, 1.0),
                ..TextStyle::default()
            },
        ),
        text_payload(
            vec![],
            TextStyle {
                background_color: Rgba::new(0.0, -0.1, 0.0, 1.0),
                ..TextStyle::default()
            },
        ),
        text_payload(
            vec![],
            TextStyle {
                background_color: Rgba::new(0.0, 0.0, 0.0, 1.5),
                ..TextStyle::default()
            },
        ),
        // Zero-length word interval.
        text_payload(
            vec![WordTiming {
                text: "zero".to_owned(),
                start_us: 100,
                end_us: 100,
            }],
            TextStyle::default(),
        ),
        // Empty word text.
        text_payload(
            vec![WordTiming {
                text: String::new(),
                start_us: 0,
                end_us: 100,
            }],
            TextStyle::default(),
        ),
        // Whitespace-only word text.
        text_payload(
            vec![WordTiming {
                text: "   ".to_owned(),
                start_us: 0,
                end_us: 100,
            }],
            TextStyle::default(),
        ),
        // Overlapping words and word beyond clip duration.
        text_payload(
            vec![
                WordTiming {
                    text: "a".to_owned(),
                    start_us: 0,
                    end_us: 1_000,
                },
                WordTiming {
                    text: "b".to_owned(),
                    start_us: 900,
                    end_us: 2_000,
                },
            ],
            TextStyle::default(),
        ),
        text_payload(
            vec![WordTiming {
                text: "late".to_owned(),
                start_us: 1_900_000,
                end_us: 2_000_001,
            }],
            TextStyle::default(),
        ),
    ];
    for bad in invalid_texts {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TextClip {
                clip_id: ClipId::from("sub"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
        assert_eq!(engine.project(), &original);
    }

    // Valid rich text payload is accepted and undo restores the original clip.
    let valid = TextClipData {
        text: "hello world".to_owned(),
        style: TextStyle {
            font_family: Some("Geist".to_owned()),
            font_size: 0.08,
            color: Rgba::new(1.0, 0.9, 0.8, 1.0),
            bold: true,
            italic: true,
            outline_width: 0.04,
            background_color: Rgba::new(0.0, 0.0, 0.0, 0.5),
            align: kerframe_core::TextAlign::Right,
        },
        words: vec![
            WordTiming {
                text: "hello".to_owned(),
                start_us: 0,
                end_us: 900_000,
            },
            WordTiming {
                text: "world".to_owned(),
                start_us: 900_000,
                end_us: 1_800_000,
            },
        ],
    };
    apply(
        &mut engine,
        "valid rich text",
        vec![set_prop(PropertyChange::TextClip {
            clip_id: ClipId::from("sub"),
            value: valid.clone(),
        })],
    );
    assert_eq!(clip_ref(&engine, "sub").text().cloned(), Some(valid));
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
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

#[test]
fn split_and_trim_exactly_on_word_boundary_do_not_create_zero_length_words() {
    let mut engine = engine_with(vec![
        EditCommand::AddTrack {
            track: track("subs", TrackKind::OverlayText),
        },
        add_clip(
            "subs",
            word_text_clip(
                "sub",
                0,
                2_000_000,
                &[("a", 0, 400_000), ("b", 400_000, 1_200_000)],
            ),
        ),
    ]);
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split exactly between words",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("sub"),
            at_us: 400_000,
        }],
    );
    let left = clip_ref(&engine, "sub").clone();
    let right = clip_ref(&engine, "sub_split_400000").clone();
    let left_text = left.text().unwrap();
    let right_text = right.text().unwrap();
    assert_eq!(left_text.text, "a");
    assert_eq!(
        left_text.words,
        vec![WordTiming {
            text: "a".to_owned(),
            start_us: 0,
            end_us: 400_000,
        }]
    );
    assert_eq!(right_text.text, "b");
    assert_eq!(
        right_text.words,
        vec![WordTiming {
            text: "b".to_owned(),
            start_us: 0,
            end_us: 800_000,
        }]
    );
    assert!(
        left_text
            .words
            .iter()
            .all(|word| word.start_us < word.end_us)
    );
    assert!(
        right_text
            .words
            .iter()
            .all(|word| word.start_us < word.end_us)
    );
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "trim end exactly before second word",
        vec![trim("sub", TrimEdge::End, 400_000)],
    );
    let clip = clip_ref(&engine, "sub").clone();
    let text = clip.text().unwrap();
    assert_eq!(clip.duration, 400_000);
    assert_eq!(text.text, "a");
    assert_eq!(text.words.len(), 1);
    assert_eq!((text.words[0].start_us, text.words[0].end_us), (0, 400_000));
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "trim start exactly at second word",
        vec![trim("sub", TrimEdge::Start, 400_000)],
    );
    let clip = clip_ref(&engine, "sub").clone();
    let text = clip.text().unwrap();
    assert_eq!(clip.duration, 1_600_000);
    assert_eq!(text.text, "b");
    assert_eq!(text.words.len(), 1);
    assert_eq!((text.words[0].start_us, text.words[0].end_us), (0, 800_000));
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn cubic_bezier_overshoot_on_constrained_properties_clamps_boundary_keys() {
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
    let mut engine = engine_with(vec![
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
    ]);
    let original = engine.project().clone();
    // At 950ms (progress 0.2375) the raw easing values overshoot their property ranges.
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

    // Trim End inside the overshoot segment clamps the inserted boundary key instead of failing.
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

    // Split inside the overshoot segment clamps both boundary keys and keeps the project valid.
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
