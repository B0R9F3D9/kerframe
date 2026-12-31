use super::support::*;
use kerframe_core::{Mask, MaskKind};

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
fn layer_mask_validates_and_round_trips_through_history() -> Result<(), Box<dyn std::error::Error>>
{
    let mut engine = transform_engine();
    let mask = Mask {
        kind: MaskKind::Ellipse,
        feather: Animated::Static(0.1),
        ..Default::default()
    };
    let change = |value| {
        set_prop(PropertyChange::Mask {
            clip_id: "c1".into(),
            effect_id: None,
            value,
        })
    };

    apply(&mut engine, "Layer mask", vec![change(Some(mask.clone()))]);

    assert_eq!(clip_ref(&engine, "c1").mask.as_ref(), Some(&mask));
    engine.undo()?;
    assert!(clip_ref(&engine, "c1").mask.is_none());
    engine.redo()?;
    assert_eq!(clip_ref(&engine, "c1").mask.as_ref(), Some(&mask));
    let invalid = Mask {
        size: Animated::Static(Vec2::ZERO),
        ..Default::default()
    };
    assert!(matches!(
        apply_err(&mut engine, vec![change(Some(invalid))]),
        CoreError::Validation(_)
    ));
    assert_eq!(clip_ref(&engine, "c1").mask.as_ref(), Some(&mask));
    Ok(())
}
