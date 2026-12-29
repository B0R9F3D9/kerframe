//! Typed PropertyChange variants, validation, undo/redo and JSON schema round-trips.

use super::support::*;

fn transform_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
        add_clip("t1", media_clip("c2", "v1", 5_000_000, 0, 2_000_000)),
    ])
}

fn audio_engine() -> ProjectEngine {
    let mut audio_clip = media_clip("ac", "mv", 0, 0, 3_000_000);
    audio_clip.audio.stream_index = 1;

    engine_with(vec![
        EditCommand::AddAsset {
            asset: multi_stream_video_asset("mv", 5_000_000, &[1, 2]),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("a1", audio_clip),
        add_clip("txt", plain_text_clip("sub", "hi", 0, 1_000_000)),
    ])
}

fn effects_engine() -> ProjectEngine {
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
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: shadow_effect("shadow"),
            index: None,
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c2"),
            effect: blur_effect("blur2"),
            index: None,
        },
    ])
}

fn track_metadata_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("v1", media_clip("c1", "v1", 0, 0, 2_000_000)),
        add_clip(
            "txt",
            word_text_clip(
                "sub",
                0,
                2_000_000,
                &[("hello", 0, 400_000), ("world", 400_000, 1_000_000)],
            ),
        ),
    ])
}

fn effect_param_cmd(effect_id: &str, param: EffectParam, value: f32) -> EditCommand {
    set_prop(PropertyChange::EffectParam {
        clip_id: ClipId::from("c1"),
        effect_id: EffectId::from(effect_id),
        param,
        value,
    })
}

fn text_data(text: &str, style: TextStyle, words: Vec<WordTiming>) -> TextClipData {
    TextClipData {
        text: text.to_owned(),
        style,
        words,
    }
}

fn word(text: &str, start_us: i64, end_us: i64) -> WordTiming {
    WordTiming {
        text: text.to_owned(),
        start_us,
        end_us,
    }
}

#[test]
fn clip_enabled_and_transform_position_validation() {
    let mut engine = transform_engine();
    let before = clip_ref(&engine, "c1").clone();

    apply(
        &mut engine,
        "disable",
        vec![set_prop(PropertyChange::ClipEnabled {
            clip_id: ClipId::from("c1"),
            enabled: false,
        })],
    );
    assert!(!clip_ref(&engine, "c1").enabled);
    engine.undo().unwrap();
    assert_eq!(clip_ref(&engine, "c1"), &before);
    engine.redo().unwrap();
    assert!(!clip_ref(&engine, "c1").enabled);
    apply(
        &mut engine,
        "enable",
        vec![set_prop(PropertyChange::ClipEnabled {
            clip_id: ClipId::from("c1"),
            enabled: true,
        })],
    );
    assert!(clip_ref(&engine, "c1").enabled);

    let before = engine.project().clone();
    apply(
        &mut engine,
        "position outside canvas",
        vec![set_prop(PropertyChange::TransformPosition {
            clip_id: ClipId::from("c1"),
            value: Vec2::new(-4.5, 7.25),
        })],
    );
    assert_eq!(
        clip_ref(&engine, "c1").transform.position.sample(0),
        Vec2::new(-4.5, 7.25)
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);

    for bad in [
        Vec2::new(f32::NAN, 0.0),
        Vec2::new(0.0, f32::INFINITY),
        Vec2::new(f32::NEG_INFINITY, 0.0),
    ] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TransformPosition {
                clip_id: ClipId::from("c1"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
}

#[test]
fn transform_anchor_validation() {
    let mut engine = transform_engine();

    for (value, ok) in [
        (Vec2::new(0.0, 1.0), true),
        (Vec2::new(1.0, 0.0), true),
        (Vec2::new(-0.1, 0.5), false),
        (Vec2::new(0.5, 1.1), false),
        (Vec2::new(f32::NAN, 0.5), false),
    ] {
        let cmd = set_prop(PropertyChange::TransformAnchor {
            clip_id: ClipId::from("c1"),
            value,
        });
        if ok {
            apply(&mut engine, "anchor", vec![cmd]);
            assert_eq!(clip_ref(&engine, "c1").transform.anchor, value);
            engine.undo().unwrap();
        } else {
            let error = apply_err(&mut engine, vec![cmd]);
            assert!(matches!(error, CoreError::Validation(_)));
        }
    }
}

#[test]
fn transform_scale_and_rotation_validation() {
    let mut engine = transform_engine();

    apply(
        &mut engine,
        "scale",
        vec![set_prop(PropertyChange::TransformScale {
            clip_id: ClipId::from("c1"),
            value: 2.5,
        })],
    );
    assert_eq!(clip_ref(&engine, "c1").transform.scale.sample(0), 2.5);
    engine.undo().unwrap();
    for bad in [-0.01_f32, f32::NAN, f32::INFINITY] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TransformScale {
                clip_id: ClipId::from("c1"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }

    apply(
        &mut engine,
        "rotation",
        vec![set_prop(PropertyChange::TransformRotation {
            clip_id: ClipId::from("c1"),
            value: -45.0,
        })],
    );
    assert_eq!(clip_ref(&engine, "c1").transform.rotation.sample(0), -45.0);
    for bad in [f32::NAN, f32::INFINITY] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TransformRotation {
                clip_id: ClipId::from("c1"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
}

#[test]
fn opacity_validation() {
    let mut engine = transform_engine();

    for (value, ok) in [
        (0.0_f32, true),
        (1.0, true),
        (0.35, true),
        (-0.01, false),
        (1.01, false),
        (f32::NAN, false),
    ] {
        let cmd = set_prop(PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value,
        });
        if ok {
            apply(&mut engine, "opacity", vec![cmd]);
            assert_eq!(clip_ref(&engine, "c1").transform.opacity.sample(0), value);
            engine.undo().unwrap();
        } else {
            let error = apply_err(&mut engine, vec![cmd]);
            assert!(matches!(error, CoreError::Validation(_)));
        }
    }
}

#[test]
fn crop_and_blend_mode_property_updates() {
    let mut engine = transform_engine();
    let valid_crop = Crop {
        left: 0.2,
        right: 0.3,
        top: 0.1,
        bottom: 0.4,
    };
    let before = engine.project().clone();

    apply(
        &mut engine,
        "crop",
        vec![set_prop(PropertyChange::Crop {
            clip_id: ClipId::from("c1"),
            value: valid_crop,
        })],
    );
    assert_eq!(clip_ref(&engine, "c1").crop, valid_crop);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);

    let bad_crops = [
        Crop {
            left: -0.01,
            right: 0.0,
            top: 0.0,
            bottom: 0.0,
        },
        Crop {
            left: 0.5,
            right: 0.5,
            top: 0.0,
            bottom: 0.0,
        },
        Crop {
            left: 0.6,
            right: 0.5,
            top: 0.0,
            bottom: 0.0,
        },
        Crop {
            left: 0.0,
            right: 0.0,
            top: 0.5,
            bottom: 0.5,
        },
        Crop {
            left: 0.0,
            right: 0.0,
            top: 0.7,
            bottom: 0.4,
        },
        Crop {
            left: f32::NAN,
            right: 0.0,
            top: 0.0,
            bottom: 0.0,
        },
        Crop {
            left: 0.0,
            right: 0.0,
            top: 0.0,
            bottom: f32::INFINITY,
        },
    ];
    for bad_crop in bad_crops {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::Crop {
                clip_id: ClipId::from("c1"),
                value: bad_crop,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }

    for mode in [
        BlendMode::Add,
        BlendMode::Screen,
        BlendMode::Multiply,
        BlendMode::Normal,
    ] {
        apply(
            &mut engine,
            "blend",
            vec![set_prop(PropertyChange::BlendMode {
                clip_id: ClipId::from("c1"),
                value: mode,
            })],
        );
        assert_eq!(clip_ref(&engine, "c1").transform.blend_mode, mode);
    }
}

#[test]
fn layer_params_and_border_color_validation() {
    let mut engine = transform_engine();

    apply(
        &mut engine,
        "layer keyframes",
        vec![
            float_kf(
                "c1",
                AnimatedProperty::LayerParam {
                    param: LayerParam::CornerRadius,
                },
                0,
                0.1,
            ),
            float_kf(
                "c1",
                AnimatedProperty::LayerParam {
                    param: LayerParam::CornerRadius,
                },
                4_000_000,
                0.3,
            ),
            float_kf(
                "c1",
                AnimatedProperty::LayerParam {
                    param: LayerParam::BorderWidth,
                },
                0,
                0.05,
            ),
        ],
    );
    let keyframed_clip = clip_ref(&engine, "c1").clone();
    apply(
        &mut engine,
        "set corner radius static",
        vec![set_prop(PropertyChange::LayerParam {
            clip_id: ClipId::from("c1"),
            param: LayerParam::CornerRadius,
            value: 0.25,
        })],
    );
    assert_eq!(
        clip_ref(&engine, "c1").layer_params.corner_radius,
        Animated::Static(0.25)
    );
    engine.undo().unwrap();
    assert_eq!(clip_ref(&engine, "c1"), &keyframed_clip);
    for bad in [-0.01_f32, 0.5001, f32::NAN] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::LayerParam {
                clip_id: ClipId::from("c1"),
                param: LayerParam::BorderWidth,
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
    apply(
        &mut engine,
        "border width at max",
        vec![set_prop(PropertyChange::LayerParam {
            clip_id: ClipId::from("c1"),
            param: LayerParam::BorderWidth,
            value: 0.5,
        })],
    );
    assert_eq!(
        clip_ref(&engine, "c1").layer_params.border_width,
        Animated::Static(0.5)
    );
}

#[test]
fn layer_border_color_validation() {
    let mut engine = transform_engine();
    let before = engine.project().clone();

    apply(
        &mut engine,
        "border color",
        vec![set_prop(PropertyChange::LayerBorderColor {
            clip_id: ClipId::from("c1"),
            value: Rgba::new(0.25, 0.5, 0.75, 1.0),
        })],
    );
    assert_eq!(
        clip_ref(&engine, "c1").layer_params.border_color,
        Rgba::new(0.25, 0.5, 0.75, 1.0)
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);
    for bad in [
        Rgba::new(1.1, 0.0, 0.0, 1.0),
        Rgba::new(0.0, -0.1, 0.0, 1.0),
        Rgba::new(0.0, 0.0, f32::NAN, 1.0),
        Rgba::new(0.0, 0.0, 0.0, 1.5),
    ] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::LayerBorderColor {
                clip_id: ClipId::from("c1"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
}

#[test]
fn time_remap_speed_bounds_and_unknown_clip() {
    let mut engine = transform_engine();
    let before = engine.project().clone();

    apply(
        &mut engine,
        "speed c2",
        vec![set_prop(PropertyChange::TimeRemap {
            clip_id: ClipId::from("c2"),
            value: TimeRemap::Constant {
                speed: 2.0,
                reverse: false,
            },
        })],
    );
    assert!((clip_ref(&engine, "c2").speed() - 2.0).abs() < f64::EPSILON);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);
    for bad in [0.0_f64, -1.0, f64::NAN, f64::INFINITY, 1000.01] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TimeRemap {
                clip_id: ClipId::from("c1"),
                value: TimeRemap::Constant {
                    speed: bad,
                    reverse: false,
                },
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TimeRemap {
            clip_id: ClipId::from("c2"),
            value: TimeRemap::Constant {
                speed: 5.001,
                reverse: false,
            },
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    apply(
        &mut engine,
        "speed c2 at limit",
        vec![set_prop(PropertyChange::TimeRemap {
            clip_id: ClipId::from("c2"),
            value: TimeRemap::Constant {
                speed: 5.0,
                reverse: false,
            },
        })],
    );
    assert!((clip_ref(&engine, "c2").speed() - 5.0).abs() < f64::EPSILON);

    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::Opacity {
            clip_id: ClipId::from("missing"),
            value: 0.5,
        })],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
}

#[test]
fn audio_volume_keyframes_and_bounds() {
    let mut engine = audio_engine();
    let before_volume = engine.project().clone();

    apply(
        &mut engine,
        "volume keyframes",
        vec![
            float_kf("ac", AnimatedProperty::AudioVolume, 0, 0.5),
            float_kf("ac", AnimatedProperty::AudioVolume, 3_000_000, 1.5),
        ],
    );
    let keyframed = engine.project().clone();
    apply(
        &mut engine,
        "volume static",
        vec![set_prop(PropertyChange::AudioVolume {
            clip_id: ClipId::from("ac"),
            value: 2.0,
        })],
    );
    assert_eq!(clip_ref(&engine, "ac").audio.volume, Animated::Static(2.0));
    engine.undo().unwrap();
    assert_eq!(engine.project(), &keyframed);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_volume);

    for bad in [-0.01_f32, 16.01, f32::NAN, f32::INFINITY] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::AudioVolume {
                clip_id: ClipId::from("ac"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
    for value in [0.0_f32, 16.0, 0.75] {
        apply(
            &mut engine,
            "volume",
            vec![set_prop(PropertyChange::AudioVolume {
                clip_id: ClipId::from("ac"),
                value,
            })],
        );
        assert_eq!(
            clip_ref(&engine, "ac").audio.volume,
            Animated::Static(value)
        );
        engine.undo().unwrap();
    }
}

#[test]
fn audio_pan_and_fade_validation() {
    let mut engine = audio_engine();

    for (value, ok) in [
        (-1.0_f32, true),
        (1.0, true),
        (0.25, true),
        (-1.01, false),
        (1.01, false),
        (f32::NAN, false),
    ] {
        let cmd = set_prop(PropertyChange::AudioPan {
            clip_id: ClipId::from("ac"),
            value,
        });
        if ok {
            apply(&mut engine, "pan", vec![cmd]);
            assert_eq!(clip_ref(&engine, "ac").audio.pan, value);
            engine.undo().unwrap();
        } else {
            let error = apply_err(&mut engine, vec![cmd]);
            assert!(matches!(error, CoreError::Validation(_)));
        }
    }

    apply(
        &mut engine,
        "fades",
        vec![set_prop(PropertyChange::AudioFade {
            clip_id: ClipId::from("ac"),
            fade_in_us: 250_000,
            fade_out_us: 500_000,
        })],
    );
    assert_eq!(
        (
            clip_ref(&engine, "ac").audio.fade_in_us,
            clip_ref(&engine, "ac").audio.fade_out_us
        ),
        (250_000, 500_000)
    );
    engine.undo().unwrap();
    assert_eq!(
        (
            clip_ref(&engine, "ac").audio.fade_in_us,
            clip_ref(&engine, "ac").audio.fade_out_us
        ),
        (0, 0)
    );
    for (fade_in_us, fade_out_us) in [(-1, 0), (0, -1), (-100, -100)] {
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
}

#[test]
fn audio_stream_index_validation() {
    let mut engine = audio_engine();

    apply(
        &mut engine,
        "stream 2",
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("ac"),
            stream_index: 2,
        })],
    );
    assert_eq!(clip_ref(&engine, "ac").audio.stream_index, 2);
    engine.undo().unwrap();
    assert_eq!(clip_ref(&engine, "ac").audio.stream_index, 1);
    engine.redo().unwrap();
    assert_eq!(clip_ref(&engine, "ac").audio.stream_index, 2);
    for bad_stream in [0_u32, 3, u32::MAX] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::AudioStreamIndex {
                clip_id: ClipId::from("ac"),
                stream_index: bad_stream,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("sub"),
            stream_index: 1,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("missing"),
            stream_index: 1,
        })],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
}

#[test]
fn effect_enabled_and_exposure_keyframe_updates() {
    let mut engine = effects_engine();

    apply(
        &mut engine,
        "disable effect",
        vec![set_prop(PropertyChange::EffectEnabled {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("grade"),
            enabled: false,
        })],
    );
    assert!(!clip_ref(&engine, "c1").effects[0].enabled);
    engine.undo().unwrap();
    assert!(clip_ref(&engine, "c1").effects[0].enabled);
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectEnabled {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("blur2"),
            enabled: false,
        })],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));

    apply(
        &mut engine,
        "keyframe exposure",
        vec![
            float_kf(
                "c1",
                AnimatedProperty::EffectParam {
                    effect_id: EffectId::from("grade"),
                    param: EffectParam::Exposure,
                },
                0,
                -1.0,
            ),
            float_kf(
                "c1",
                AnimatedProperty::EffectParam {
                    effect_id: EffectId::from("grade"),
                    param: EffectParam::Exposure,
                },
                4_000_000,
                2.0,
            ),
        ],
    );
    let keyframed = clip_ref(&engine, "c1").clone();
    apply(
        &mut engine,
        "set exposure static",
        vec![effect_param_cmd("grade", EffectParam::Exposure, 0.5)],
    );
    assert_eq!(
        effect_param(clip_ref(&engine, "c1"), "grade", EffectParam::Exposure),
        Animated::Static(0.5)
    );
    engine.undo().unwrap();
    assert_eq!(clip_ref(&engine, "c1"), &keyframed);
}

#[test]
fn effect_param_bounds_and_wrong_param_validation() {
    let mut engine = effects_engine();

    apply(
        &mut engine,
        "valid effect params",
        vec![
            effect_param_cmd("shadow", EffectParam::OffsetX, -1024.0),
            effect_param_cmd("shadow", EffectParam::OffsetY, 1024.0),
            effect_param_cmd("shadow", EffectParam::Blur, 256.0),
            effect_param_cmd("shadow", EffectParam::Opacity, 0.25),
            effect_param_cmd("key", EffectParam::Similarity, 1.0),
            effect_param_cmd("key", EffectParam::Smoothness, 0.0),
            effect_param_cmd("key", EffectParam::Spill, 1.0),
            effect_param_cmd("grade", EffectParam::Contrast, 4.0),
            effect_param_cmd("grade", EffectParam::Saturation, 4.0),
            effect_param_cmd("grade", EffectParam::Temperature, -1.0),
        ],
    );
    assert_eq!(
        effect_param(clip_ref(&engine, "c1"), "shadow", EffectParam::OffsetX),
        Animated::Static(-1024.0)
    );
    assert_eq!(
        effect_param(clip_ref(&engine, "c1"), "key", EffectParam::Spill),
        Animated::Static(1.0)
    );

    let invalid_effect_params = vec![
        ("shadow", EffectParam::OffsetX, -1024.1_f32, "keeps effect"),
        ("shadow", EffectParam::OffsetY, 1024.1, "keeps effect"),
        ("shadow", EffectParam::Blur, 256.1, "keeps effect"),
        ("shadow", EffectParam::Opacity, 1.01, "keeps effect"),
        ("shadow", EffectParam::Opacity, -0.01, "keeps effect"),
        ("grade", EffectParam::Exposure, 10.1, "keeps effect"),
        ("grade", EffectParam::Contrast, 4.1, "keeps effect"),
        ("grade", EffectParam::Saturation, -0.1, "keeps effect"),
        ("grade", EffectParam::Temperature, 1.01, "keeps effect"),
        ("key", EffectParam::Similarity, 1.01, "keeps effect"),
        ("key", EffectParam::Smoothness, -0.01, "keeps effect"),
        ("key", EffectParam::Spill, 1.01, "keeps effect"),
        ("shadow", EffectParam::Opacity, f32::NAN, "keeps effect"),
        ("shadow", EffectParam::Radius, 1.0, "wrong param"),
        ("grade", EffectParam::Similarity, 0.5, "wrong param"),
        ("key", EffectParam::Exposure, 0.5, "wrong param"),
    ];
    for (effect_id, param, value, label) in invalid_effect_params {
        let error = apply_err(&mut engine, vec![effect_param_cmd(effect_id, param, value)]);
        assert!(
            matches!(error, CoreError::Validation(_)),
            "{label}: {effect_id} {param:?} {value}"
        );
    }
    let error = apply_err(
        &mut engine,
        vec![effect_param_cmd("missing", EffectParam::Radius, 1.0)],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
}

#[test]
fn effect_lut_and_key_color_validation() {
    let mut engine = effects_engine();

    apply(
        &mut engine,
        "add lut asset",
        vec![EditCommand::AddAsset {
            asset: lut_asset("look_lut"),
        }],
    );
    apply(
        &mut engine,
        "lut",
        vec![set_prop(PropertyChange::EffectLutAssetId {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("grade"),
            asset_id: Some(AssetId::from("look_lut")),
        })],
    );
    assert!(matches!(
        &clip_ref(&engine, "c1").effects[0].kind,
        EffectKind::ColorGrade {
            lut_asset_id: Some(id),
            ..
        } if *id == AssetId::from("look_lut")
    ));
    engine.undo().unwrap();
    assert!(matches!(
        &clip_ref(&engine, "c1").effects[0].kind,
        EffectKind::ColorGrade {
            lut_asset_id: None,
            ..
        }
    ));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectLutAssetId {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("key"),
            asset_id: None,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectLutAssetId {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("missing"),
            asset_id: None,
        })],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));

    let before_color = engine.project().clone();
    apply(
        &mut engine,
        "key color",
        vec![set_prop(PropertyChange::EffectKeyColor {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("key"),
            value: Rgba::new(0.0, 0.0, 1.0, 1.0),
        })],
    );
    assert!(matches!(
        &clip_ref(&engine, "c1").effects[1].kind,
        EffectKind::ChromaKey { key_color, .. } if *key_color == Rgba::new(0.0, 0.0, 1.0, 1.0)
    ));
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_color);
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectKeyColor {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("grade"),
            value: Rgba::new(0.0, 0.0, 1.0, 1.0),
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectKeyColor {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("key"),
            value: Rgba::new(2.0, 0.0, 0.0, 1.0),
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::EffectKeyColor {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("missing"),
            value: Rgba::new(0.0, 0.0, 1.0, 1.0),
        })],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
}

#[test]
fn track_property_and_metadata_updates() {
    let mut engine = track_metadata_engine();
    let before = engine.project().clone();

    apply(
        &mut engine,
        "track props",
        vec![
            set_prop(PropertyChange::TrackMute {
                track_id: TrackId::from("a1"),
                mute: true,
            }),
            set_prop(PropertyChange::TrackSolo {
                track_id: TrackId::from("a1"),
                solo: true,
            }),
            set_prop(PropertyChange::TrackName {
                track_id: TrackId::from("a1"),
                name: "Dialogue".to_owned(),
            }),
        ],
    );
    let audio_track = &engine.project().find_track(&TrackId::from("a1")).unwrap().1;
    assert!(audio_track.mute);
    assert!(audio_track.solo);
    assert_eq!(audio_track.name, "Dialogue");
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);
    engine.redo().unwrap();
    assert_eq!(
        engine
            .project()
            .find_track(&TrackId::from("a1"))
            .unwrap()
            .1
            .name,
        "Dialogue"
    );
    apply(
        &mut engine,
        "unmute",
        vec![set_prop(PropertyChange::TrackMute {
            track_id: TrackId::from("a1"),
            mute: false,
        })],
    );
    assert!(
        !engine
            .project()
            .find_track(&TrackId::from("a1"))
            .unwrap()
            .1
            .mute
    );
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TrackMute {
            track_id: TrackId::from("missing"),
            mute: true,
        })],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TrackSolo {
            track_id: TrackId::from("missing"),
            solo: true,
        })],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TrackName {
            track_id: TrackId::from("missing"),
            name: "x".to_owned(),
        })],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));

    let metadata = ProjectMetadata {
        name: "Deep Project".to_owned(),
        author: Some("Tester".to_owned()),
        description: Some("desc".to_owned()),
    };
    let before_meta = engine.project().metadata.clone();
    apply(
        &mut engine,
        "metadata",
        vec![set_prop(PropertyChange::ProjectMetadata {
            value: metadata.clone(),
        })],
    );
    assert_eq!(engine.project().metadata, metadata);
    engine.undo().unwrap();
    assert_eq!(engine.project().metadata, before_meta);
    engine.redo().unwrap();
    assert_eq!(engine.project().metadata, metadata);
}

#[test]
fn property_change_clip_id_mapping() {
    assert_eq!(
        PropertyChange::TrackMute {
            track_id: TrackId::from("a1"),
            mute: true,
        }
        .clip_id(),
        None
    );
    assert_eq!(
        PropertyChange::TrackSolo {
            track_id: TrackId::from("a1"),
            solo: true,
        }
        .clip_id(),
        None
    );
    assert_eq!(
        PropertyChange::TrackName {
            track_id: TrackId::from("a1"),
            name: "n".to_owned(),
        }
        .clip_id(),
        None
    );
    assert_eq!(
        PropertyChange::ProjectMetadata {
            value: ProjectMetadata::default(),
        }
        .clip_id(),
        None
    );
    assert_eq!(
        PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.5,
        }
        .clip_id(),
        Some(&ClipId::from("c1"))
    );
}

#[test]
fn text_clip_update_undo_and_kind_validation() {
    let mut engine = track_metadata_engine();
    let new_text = text_data(
        "new words",
        TextStyle {
            font_size: 0.1,
            bold: true,
            outline_width: 0.05,
            color: Rgba::new(1.0, 0.9, 0.8, 1.0),
            ..TextStyle::default()
        },
        vec![word("new", 0, 500_000), word("words", 500_000, 1_500_000)],
    );
    let before_text = clip_ref(&engine, "sub").clone();

    apply(
        &mut engine,
        "text update",
        vec![set_prop(PropertyChange::TextClip {
            clip_id: ClipId::from("sub"),
            value: new_text.clone(),
        })],
    );
    assert_eq!(
        clip_ref(&engine, "sub").text().cloned(),
        Some(new_text.clone())
    );
    engine.undo().unwrap();
    assert_eq!(clip_ref(&engine, "sub"), &before_text);
    engine.redo().unwrap();
    assert_eq!(
        clip_ref(&engine, "sub").text().cloned(),
        Some(new_text.clone())
    );
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TextClip {
            clip_id: ClipId::from("c1"),
            value: new_text.clone(),
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TextClip {
            clip_id: ClipId::from("missing"),
            value: new_text,
        })],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
}

#[test]
fn text_clip_rejects_invalid_words_and_styles() {
    let mut engine = track_metadata_engine();
    let bad_texts = vec![
        text_data(
            "overlap",
            TextStyle::default(),
            vec![word("a", 0, 600_000), word("b", 500_000, 900_000)],
        ),
        text_data("negative", TextStyle::default(), vec![word("a", -1, 100)]),
        text_data("backwards", TextStyle::default(), vec![word("a", 500, 100)]),
        text_data(
            "too long",
            TextStyle::default(),
            vec![word("a", 1_900_000, 2_100_000)],
        ),
        text_data(
            "font zero",
            TextStyle {
                font_size: 0.0,
                ..TextStyle::default()
            },
            vec![],
        ),
        text_data(
            "font huge",
            TextStyle {
                font_size: 2.1,
                ..TextStyle::default()
            },
            vec![],
        ),
        text_data(
            "outline",
            TextStyle {
                outline_width: 0.51,
                ..TextStyle::default()
            },
            vec![],
        ),
        text_data(
            "color",
            TextStyle {
                color: Rgba::new(2.0, 0.0, 0.0, 1.0),
                ..TextStyle::default()
            },
            vec![],
        ),
    ];

    for bad in bad_texts {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TextClip {
                clip_id: ClipId::from("sub"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
}

#[test]
fn property_change_transform_and_layer_json_roundtrip() {
    let changes = vec![
        PropertyChange::ClipEnabled {
            clip_id: ClipId::from("c1"),
            enabled: false,
        },
        PropertyChange::TimeRemap {
            clip_id: ClipId::from("c1"),
            value: TimeRemap::Constant {
                speed: 1.5,
                reverse: false,
            },
        },
        PropertyChange::TransformPosition {
            clip_id: ClipId::from("c1"),
            value: Vec2::new(-2.5, 3.0),
        },
        PropertyChange::TransformScale {
            clip_id: ClipId::from("c1"),
            value: 1.25,
        },
        PropertyChange::TransformRotation {
            clip_id: ClipId::from("c1"),
            value: 90.0,
        },
        PropertyChange::TransformAnchor {
            clip_id: ClipId::from("c1"),
            value: Vec2::new(0.25, 0.75),
        },
        PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.5,
        },
        PropertyChange::Crop {
            clip_id: ClipId::from("c1"),
            value: Crop {
                left: 0.1,
                right: 0.2,
                top: 0.05,
                bottom: 0.15,
            },
        },
        PropertyChange::BlendMode {
            clip_id: ClipId::from("c1"),
            value: BlendMode::Screen,
        },
        PropertyChange::LayerParam {
            clip_id: ClipId::from("c1"),
            param: LayerParam::BorderWidth,
            value: 0.1,
        },
        PropertyChange::LayerBorderColor {
            clip_id: ClipId::from("c1"),
            value: Rgba::new(0.1, 0.2, 0.3, 1.0),
        },
    ];

    for change in &changes {
        let json = serde_json::to_string(change).unwrap();
        let parsed: PropertyChange = serde_json::from_str(&json).unwrap();
        assert_eq!(&parsed, change, "json: {json}");
    }
    assert!(serde_json::from_str::<PropertyChange>(r#"{"property":"unknown_variant"}"#).is_err());
    assert!(
        serde_json::from_str::<PropertyChange>(r#"{"property":"opacity","clip_id":"c1"}"#).is_err()
    );
    assert!(serde_json::from_str::<PropertyChange>(r#"{"clip_id":"c1","value":0.5}"#).is_err());
}

#[test]
fn property_change_effect_json_roundtrip() {
    let changes = vec![
        PropertyChange::EffectEnabled {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx"),
            enabled: true,
        },
        PropertyChange::EffectParam {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx"),
            param: EffectParam::Radius,
            value: 5.0,
        },
        PropertyChange::EffectLutAssetId {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx"),
            asset_id: Some(AssetId::from("a_lut")),
        },
        PropertyChange::EffectLutAssetId {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx"),
            asset_id: None,
        },
        PropertyChange::EffectKeyColor {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx"),
            value: Rgba::new(0.0, 1.0, 0.0, 1.0),
        },
    ];

    for change in &changes {
        let json = serde_json::to_string(change).unwrap();
        let parsed: PropertyChange = serde_json::from_str(&json).unwrap();
        assert_eq!(&parsed, change, "json: {json}");
    }
}

#[test]
fn property_change_audio_text_and_track_json_roundtrip() {
    let changes = vec![
        PropertyChange::AudioVolume {
            clip_id: ClipId::from("c1"),
            value: 1.0,
        },
        PropertyChange::AudioPan {
            clip_id: ClipId::from("c1"),
            value: -0.5,
        },
        PropertyChange::AudioFade {
            clip_id: ClipId::from("c1"),
            fade_in_us: 100_000,
            fade_out_us: 200_000,
        },
        PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("c1"),
            stream_index: 2,
        },
        PropertyChange::TextClip {
            clip_id: ClipId::from("c1"),
            value: TextClipData::plain("hello"),
        },
        PropertyChange::TrackMute {
            track_id: TrackId::from("t1"),
            mute: true,
        },
        PropertyChange::TrackSolo {
            track_id: TrackId::from("t1"),
            solo: false,
        },
        PropertyChange::TrackName {
            track_id: TrackId::from("t1"),
            name: "Main".to_owned(),
        },
        PropertyChange::ProjectMetadata {
            value: ProjectMetadata {
                name: "P".to_owned(),
                author: Some("A".to_owned()),
                description: None,
            },
        },
    ];

    for change in &changes {
        let json = serde_json::to_string(change).unwrap();
        let parsed: PropertyChange = serde_json::from_str(&json).unwrap();
        assert_eq!(&parsed, change, "json: {json}");
    }
}

#[test]
fn animated_property_json_roundtrip() {
    let animated_properties = vec![
        AnimatedProperty::TransformPosition,
        AnimatedProperty::TransformScale,
        AnimatedProperty::TransformRotation,
        AnimatedProperty::Opacity,
        AnimatedProperty::AudioVolume,
        AnimatedProperty::LayerParam {
            param: LayerParam::CornerRadius,
        },
        AnimatedProperty::LayerParam {
            param: LayerParam::BorderWidth,
        },
        AnimatedProperty::EffectParam {
            effect_id: EffectId::from("fx"),
            param: EffectParam::Spill,
        },
    ];

    for property in &animated_properties {
        let json = serde_json::to_string(property).unwrap();
        let parsed: AnimatedProperty = serde_json::from_str(&json).unwrap();
        assert_eq!(&parsed, property, "json: {json}");
    }
    assert!(
        serde_json::from_str::<AnimatedProperty>(r#"{"property":"transform_position_2"}"#).is_err()
    );
    assert!(serde_json::from_str::<AnimatedProperty>(r#"{"property":"layer_param"}"#).is_err());
    assert!(
        serde_json::from_str::<AnimatedProperty>(
            r#"{"property":"effect_param","effect_id":"fx","param":"bogus"}"#
        )
        .is_err()
    );
}

#[test]
fn animated_value_json_roundtrip_and_validation() {
    let static_anim = Animated::Static(2.5_f32);
    let keyed_anim: Animated<Vec2> = Animated::Keyframed(vec![
        Keyframe::new(0, Vec2::new(-2.0, 3.0), Interpolation::EaseInOut),
        Keyframe::new(
            1_000_000,
            Vec2::new(4.0, -1.5),
            Interpolation::CubicBezier {
                x1: 0.25,
                y1: 0.1,
                x2: 0.25,
                y2: 1.0,
            },
        ),
    ]);

    let parsed_static: Animated<f32> =
        serde_json::from_str(&serde_json::to_string(&static_anim).unwrap()).unwrap();
    assert_eq!(parsed_static, static_anim);
    let parsed_keyed: Animated<Vec2> =
        serde_json::from_str(&serde_json::to_string(&keyed_anim).unwrap()).unwrap();
    assert_eq!(parsed_keyed, keyed_anim);
    assert!(serde_json::from_str::<Animated<f32>>(r#"{"mode":"bogus","value":1.0}"#).is_err());
    let empty: Animated<f32> = serde_json::from_str(r#"{"mode":"keyframed","value":[]}"#).unwrap();
    assert!(empty.validate_with(1_000_000, |_| Ok(())).is_err());
}

#[test]
fn asset_track_and_clip_command_json_roundtrip() {
    let commands = vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 5_000_000),
        },
        EditCommand::RemoveAsset {
            asset_id: AssetId::from("v1"),
        },
        EditCommand::RelinkAsset {
            asset_id: AssetId::from("v1"),
            relative_path: "a.mp4".to_owned(),
            fallback_absolute_path: "/a.mp4".to_owned(),
            metadata: video_metadata(5_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::RemoveTrack {
            track_id: TrackId::from("t1"),
        },
        EditCommand::ReorderTrack {
            track_id: TrackId::from("t1"),
            new_index: 1,
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 1_000_000)),
        EditCommand::RemoveClip {
            clip_id: ClipId::from("c1"),
        },
        EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 500_000,
        },
        trim("c1", TrimEdge::Start, 100_000),
        EditCommand::MoveClip {
            clip_id: ClipId::from("c1"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 500_000,
        },
        EditCommand::SetCanvasSettings { canvas: canvas() },
        set_prop(PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.5,
        }),
    ];

    for command in &commands {
        let json = serde_json::to_string(command).unwrap();
        let parsed: EditCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(&parsed, command, "json: {json}");
    }
}

#[test]
fn effect_keyframe_and_subtitle_command_json_roundtrip() {
    let commands = vec![
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx1"),
            index: Some(0),
        },
        EditCommand::RemoveEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
        },
        EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
            new_index: 0,
        },
        add_kf(
            "c1",
            AnimatedProperty::Opacity,
            0,
            AnimatedValue::Float(0.5),
        ),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            0,
            Vec2::new(1.0, 2.0),
        ),
        EditCommand::RemoveKeyframe {
            clip_id: ClipId::from("c1"),
            property: AnimatedProperty::Opacity,
            time_us: 0,
        },
        EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![plain_text_clip("s1", "hi", 0, 500_000)],
        },
    ];

    for command in &commands {
        let json = serde_json::to_string(command).unwrap();
        let parsed: EditCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(&parsed, command, "json: {json}");
    }
    assert!(serde_json::from_str::<EditCommand>(r#"{"command":"explode"}"#).is_err());
    assert!(serde_json::from_str::<EditCommand>(r#"{"command":"add_track"}"#).is_err());
}

#[test]
fn transaction_json_roundtrip_defaults_source() {
    let command = EditCommand::AddAsset {
        asset: video_asset("v1", 5_000_000),
    };
    let transaction = Transaction::new("tx", EditSource::Agent, vec![command]);
    let json = serde_json::to_string(&transaction).unwrap();

    assert_eq!(
        serde_json::from_str::<Transaction>(&json).unwrap(),
        transaction
    );
    let defaulted: Transaction = serde_json::from_str(
        r#"{"label":"x","commands":[{"command":"remove_clip","clip_id":"c1"}]}"#,
    )
    .unwrap();
    assert_eq!(defaulted.source, EditSource::Human);
}
