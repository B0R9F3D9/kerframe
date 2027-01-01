use super::support::*;
use kerframe_core::LinkGroupId;
use std::sync::Arc;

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

fn effect_param_cmd(effect_id: &str, param: EffectParam, value: f32) -> EditCommand {
    set_prop(PropertyChange::EffectParam {
        clip_id: ClipId::from("c1"),
        effect_id: EffectId::from(effect_id),
        param,
        value,
    })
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

fn effect_boundary_engine() -> ProjectEngine {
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
    ])
}

#[test]
fn effect_param_boundaries_validate_edges() {
    let mut engine = effect_boundary_engine();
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
}

#[test]
fn effect_param_wrong_pairing_and_blur_radius_update() {
    let mut engine = effect_boundary_engine();
    let original = engine.project().clone();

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
}

#[test]
fn effect_lut_asset_validation_matrix() {
    let mut engine = effect_boundary_engine();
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
fn detach_audio_preserves_timing_links_and_stream_and_replays_id()
-> Result<(), Box<dyn std::error::Error>> {
    let mut video = media_clip("video", "mv", 500_000, 100_000, 1_000_000);
    video.audio.stream_index = 2;
    video.audio.volume = Animated::Static(0.5);
    video.link_group = Some(LinkGroupId::from("linked"));
    video.time_remap = TimeRemap::Constant {
        speed: 1.5,
        reverse: false,
    };
    let mut engine = engine_with(vec![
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
            track: track("a2", TrackKind::Audio),
        },
        add_clip("v1", video.clone()),
    ]);
    let detach = |id: &str| EditCommand::DetachAudio {
        video_clip_id: "video".into(),
        target_audio_track_id: id.into(),
    };
    let before = engine.project().clone();

    apply(&mut engine, "Detach Audio", vec![detach("a1")]);

    assert_eq!(clip_ref(&engine, "video"), &video);
    let voice = Arc::clone(&engine.project().timeline.tracks[1].clips[0]);
    assert_eq!(voice.audio.stream_index, 2);
    assert_eq!(voice.audio.volume, Animated::Static(1.));
    assert!(voice.audio.enabled);
    assert_eq!(voice.timeline_start, video.timeline_start);
    assert_eq!(voice.duration, video.duration);
    assert_eq!(voice.source_in, video.source_in);
    assert_eq!(voice.time_remap, video.time_remap);
    assert_eq!(voice.link_group, video.link_group);
    assert!(matches!(
        apply_err(&mut engine, vec![detach("a2")]),
        CoreError::Validation(_)
    ));
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    engine.redo()?;
    assert_eq!(engine.project().timeline.tracks[1].clips[0], voice);
    Ok(())
}

#[test]
fn detach_uses_first_stream_and_rejects_overlaps_without_mutation() {
    let mut engine = audio_engine();
    let video = media_clip("video", "mv", 3_000_000, 0, 500_000);
    let detach = EditCommand::DetachAudio {
        video_clip_id: "video".into(),
        target_audio_track_id: "a1".into(),
    };

    apply(
        &mut engine,
        "Detach",
        vec![add_clip("v1", video), detach.clone()],
    );

    let audio = &engine.project().timeline.tracks[1].clips[1];
    assert_eq!(audio.audio.stream_index, 1);
    assert!(audio.link_group.is_none());
    let before = engine.project().clone();
    assert!(matches!(
        apply_err(&mut engine, vec![detach]),
        CoreError::Validation(_)
    ));
    assert_eq!(engine.project(), &before);
}

#[test]
fn normalize_volume_preserves_key_times_and_clamps_with_one_undo() -> Result<(), CoreError> {
    let mut engine = audio_engine();
    let key = |t, v| {
        add_kf(
            "ac",
            AnimatedProperty::AudioVolume,
            t,
            AnimatedValue::Float(v),
        )
    };
    apply(
        &mut engine,
        "Envelope",
        vec![key(0, 0.25), key(500_000, 10.0)],
    );
    let before = engine.project().clone();

    apply(
        &mut engine,
        "Normalize Clip Peak",
        vec![set_prop(PropertyChange::ScaleAudioVolume {
            clip_id: "ac".into(),
            multiplier: 2.0,
        })],
    );

    assert_eq!(
        clip_ref(&engine, "ac").audio.volume,
        Animated::Keyframed(vec![
            Keyframe::new(0, 0.5, Interpolation::Linear),
            Keyframe::new(500_000, 16.0, Interpolation::Linear),
        ])
    );
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    Ok(())
}

#[test]
fn vignette_defaults_animate_and_invalid_values_roll_back() -> Result<(), Box<dyn std::error::Error>>
{
    let mut engine = effects_engine();
    let before = engine.project().clone();
    let kind: EffectKind = serde_json::from_str(r#"{"type":"vignette"}"#)?;
    assert_eq!(kind.param(EffectParam::Feather)?, &Animated::Static(0.5));
    let add = EditCommand::AddEffect {
        clip_id: "c1".into(),
        effect: Effect::new("vig".into(), kind),
        index: None,
    };
    let animate = add_kf(
        "c1",
        AnimatedProperty::EffectParam {
            effect_id: "vig".into(),
            param: EffectParam::Amount,
        },
        100_000,
        AnimatedValue::Float(0.75),
    );

    apply(
        &mut engine,
        "Vignette",
        vec![
            add,
            animate,
            effect_param_cmd("vig", EffectParam::Midpoint, 1.25),
        ],
    );
    let edited = engine.project().clone();
    let effect = clip_ref(&engine, "c1")
        .effects
        .last()
        .ok_or("effect missing")?;
    assert_eq!(
        effect.kind.param(EffectParam::Amount)?.sample(100_000),
        0.75
    );
    assert_eq!(effect.kind.param(EffectParam::Midpoint)?.sample(0), 1.25);

    for (param, value) in [
        (EffectParam::Amount, 1.1),
        (EffectParam::Feather, -0.1),
        (EffectParam::Midpoint, 2.1),
    ] {
        let _ = apply_err(&mut engine, vec![effect_param_cmd("vig", param, value)]);
        assert_eq!(engine.project(), &edited);
    }
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    Ok(())
}

#[test]
fn detach_rejects_locked_tracks_frozen_images_and_missing_streams_atomically() {
    for case in ["video", "audio", "freeze", "silent"] {
        let mut clip = media_clip("source", "asset", 0, 0, 500_000);
        if case == "freeze" {
            clip.time_remap = TimeRemap::FreezeFrame { source_time_us: 0 };
        }
        let asset = if case == "silent" {
            video_asset("asset", 1_000_000)
        } else {
            multi_stream_video_asset("asset", 1_000_000, &[1])
        };
        let mut engine = engine_with(vec![
            EditCommand::AddAsset { asset },
            EditCommand::AddTrack {
                track: track("video", TrackKind::Video),
            },
            EditCommand::AddTrack {
                track: track("audio", TrackKind::Audio),
            },
            add_clip("video", clip),
        ]);
        if matches!(case, "video" | "audio") {
            apply(
                &mut engine,
                "Lock",
                vec![set_prop(PropertyChange::TrackLocked {
                    track_id: case.into(),
                    locked: true,
                })],
            );
        }
        let before = engine.project().clone();

        let _ = apply_err(
            &mut engine,
            vec![EditCommand::DetachAudio {
                video_clip_id: "source".into(),
                target_audio_track_id: "audio".into(),
            }],
        );

        assert_eq!(engine.project(), &before, "{case}");
    }
}

#[test]
fn clip_mute_defaults_to_audible_and_round_trips_through_undo()
-> Result<(), Box<dyn std::error::Error>> {
    let legacy: kerframe_core::AudioParams = serde_json::from_str("{}")?;
    let mut engine = audio_engine();

    apply(
        &mut engine,
        "Mute",
        vec![set_prop(PropertyChange::AudioEnabled {
            clip_id: "ac".into(),
            enabled: false,
        })],
    );
    let muted = &clip_ref(&engine, "ac").audio;
    let loaded: kerframe_core::AudioParams = serde_json::from_str(&serde_json::to_string(muted)?)?;

    assert!(legacy.enabled);
    assert!(!loaded.enabled);
    assert_eq!(&loaded, muted);
    engine.undo()?;
    assert!(clip_ref(&engine, "ac").audio.enabled);
    Ok(())
}
