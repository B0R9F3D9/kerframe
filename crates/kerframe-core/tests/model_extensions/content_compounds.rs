use super::support::*;

fn clip_assets() -> Vec<Asset> {
    vec![video_asset("v1", 10_000_000), audio_asset("a1", 10_000_000)]
}

fn compound_assets() -> Vec<Asset> {
    vec![video_asset("v1", 10_000_000)]
}

#[test]
fn clip_content_serde_roundtrip() {
    let adjustment = Clip::new_adjustment(ClipId::from("adj"), 0, 1_000_000);
    let json = serde_json::to_value(&adjustment).unwrap();
    assert_eq!(json["content"]["kind"], "adjustment");
    assert_eq!(serde_json::from_value::<Clip>(json).unwrap(), adjustment);

    let media = media_clip("m", "v1", 0, 0, 1_000_000);
    let json = serde_json::to_value(&media).unwrap();
    assert_eq!(
        json["content"],
        serde_json::json!({"kind": "media", "asset_id": "v1"})
    );
    assert_eq!(serde_json::from_value::<Clip>(json).unwrap(), media);

    let text = text_clip("txt", 0, 1_000_000);
    let json = serde_json::to_value(&text).unwrap();
    assert_eq!(json["content"]["kind"], "text");
    assert_eq!(json["content"]["text"], "hello");
    assert_eq!(serde_json::from_value::<Clip>(json).unwrap(), text);

    let compound = Clip::new_compound(ClipId::from("cmp"), CompoundId::from("c1"), 0, 0, 1_000_000);
    let json = serde_json::to_value(&compound).unwrap();
    assert_eq!(
        json["content"],
        serde_json::json!({"kind": "compound", "compound_id": "c1"})
    );
    assert_eq!(serde_json::from_value::<Clip>(json).unwrap(), compound);
}

#[test]
fn media_clips_match_track_kinds() {
    assert!(
        simple_project(
            media_clip("m", "v1", 0, 0, 1_000_000),
            TrackKind::Video,
            clip_assets()
        )
        .validate()
        .is_ok()
    );
    assert!(
        simple_project(
            media_clip("m", "v1", 0, 0, 1_000_000),
            TrackKind::Audio,
            clip_assets()
        )
        .validate()
        .is_err()
    );
    assert!(
        simple_project(
            media_clip("m", "a1", 0, 0, 1_000_000),
            TrackKind::Audio,
            clip_assets()
        )
        .validate()
        .is_ok()
    );
    assert!(
        simple_project(
            media_clip("m", "a1", 0, 0, 1_000_000),
            TrackKind::Video,
            clip_assets()
        )
        .validate()
        .is_err()
    );
}

#[test]
fn text_and_adjustment_track_compatibility() {
    let adjustment = Clip::new_adjustment(ClipId::from("adj"), 0, 1_000_000);
    assert!(
        simple_project(
            text_clip("txt", 0, 1_000_000),
            TrackKind::OverlayText,
            clip_assets()
        )
        .validate()
        .is_ok()
    );
    assert!(
        simple_project(
            text_clip("txt", 0, 1_000_000),
            TrackKind::Video,
            clip_assets()
        )
        .validate()
        .is_err()
    );
    assert!(
        simple_project(
            text_clip("txt", 0, 1_000_000),
            TrackKind::Audio,
            clip_assets()
        )
        .validate()
        .is_err()
    );
    assert!(
        simple_project(adjustment.clone(), TrackKind::Video, clip_assets())
            .validate()
            .is_ok()
    );
    assert!(
        simple_project(adjustment.clone(), TrackKind::OverlayText, clip_assets())
            .validate()
            .is_ok()
    );
    assert!(
        simple_project(adjustment.clone(), TrackKind::Audio, clip_assets())
            .validate()
            .is_err()
    );
    let mut nonzero_adjustment = adjustment;
    nonzero_adjustment.source_in = 1;
    assert!(
        simple_project(nonzero_adjustment, TrackKind::Video, clip_assets())
            .validate()
            .is_err()
    );
}

#[test]
fn compound_track_compatibility_and_missing_reference() {
    let compound_timeline = || {
        (
            CompoundId::from("c1"),
            timeline_with(
                "inner",
                vec![media_clip("inner-clip", "v1", 0, 0, 2_000_000)],
            ),
        )
    };
    let cmp = Clip::new_compound(ClipId::from("cmp"), CompoundId::from("c1"), 0, 0, 2_000_000);
    assert!(
        project_with_tracks(
            clip_assets(),
            vec![track_with("v", TrackKind::Video, vec![cmp.clone()])],
            [compound_timeline()]
        )
        .validate()
        .is_ok()
    );
    assert!(
        project_with_tracks(
            clip_assets(),
            vec![track_with("a", TrackKind::Audio, vec![cmp.clone()])],
            [compound_timeline()]
        )
        .validate()
        .is_ok()
    );
    assert!(
        project_with_tracks(
            clip_assets(),
            vec![track_with("txt", TrackKind::OverlayText, vec![cmp.clone()])],
            [compound_timeline()]
        )
        .validate()
        .is_err()
    );
    assert!(
        project_with_tracks(
            clip_assets(),
            vec![track_with("v", TrackKind::Video, vec![cmp])],
            []
        )
        .validate()
        .is_err()
    );
}

#[test]
fn link_group_and_freeze_frame_validation() {
    // Link groups reject empty identifiers.
    let group = LinkGroupId::from("");
    let mut linked = media_clip("m", "v1", 0, 0, 1_000_000);
    linked.link_group = Some(group);
    assert!(
        simple_project(linked, TrackKind::Video, clip_assets())
            .validate()
            .is_err()
    );
    let mut linked = media_clip("m", "v1", 0, 0, 1_000_000);
    linked.link_group = Some(LinkGroupId::from("g1"));
    let project = simple_project(linked, TrackKind::Video, clip_assets());
    assert!(project.validate().is_ok());
    let json = serde_json::to_value(&project).unwrap();
    assert_eq!(
        json["timeline"]["tracks"][0]["clips"][0]["link_group"],
        "g1"
    );

    // Freeze-frame remapping is limited to media clips.
    let mut frozen_text = text_clip("txt", 0, 1_000_000);
    frozen_text.time_remap = TimeRemap::FreezeFrame { source_time_us: 0 };
    assert!(
        simple_project(frozen_text, TrackKind::OverlayText, clip_assets())
            .validate()
            .is_err()
    );
}

#[test]
fn compound_source_bounds_and_cycles_rejected() {
    let inner = || {
        (
            CompoundId::from("c1"),
            timeline_with(
                "inner",
                vec![media_clip("inner-clip", "v1", 0, 0, 2_000_000)],
            ),
        )
    };
    let top = Clip::new_compound(ClipId::from("cmp"), CompoundId::from("c1"), 0, 0, 2_000_000);
    assert!(
        project_with_tracks(
            compound_assets(),
            vec![track_with("v", TrackKind::Video, vec![top])],
            [inner()]
        )
        .validate()
        .is_ok()
    );

    // The external source range cannot exceed the nested timeline's maximum end.
    let excessive = Clip::new_compound(
        ClipId::from("cmp"),
        CompoundId::from("c1"),
        0,
        500_000,
        2_000_000,
    );
    assert!(
        project_with_tracks(
            compound_assets(),
            vec![track_with("v", TrackKind::Video, vec![excessive])],
            [inner()]
        )
        .validate()
        .is_err()
    );

    // Self and indirect cycles are rejected.
    let self_cycle = Clip::new_compound(
        ClipId::from("self"),
        CompoundId::from("c1"),
        0,
        0,
        1_000_000,
    );
    let project = project_with_tracks(
        compound_assets(),
        vec![],
        [(
            CompoundId::from("c1"),
            timeline_with("inner", vec![self_cycle]),
        )],
    );
    assert!(project.validate().is_err());
    let a_to_b = Clip::new_compound(ClipId::from("a"), CompoundId::from("c2"), 0, 0, 1_000_000);
    let b_to_a = Clip::new_compound(ClipId::from("b"), CompoundId::from("c1"), 0, 0, 1_000_000);
    let project = project_with_tracks(
        compound_assets(),
        vec![],
        [
            (CompoundId::from("c1"), timeline_with("t-c1", vec![a_to_b])),
            (CompoundId::from("c2"), timeline_with("t-c2", vec![b_to_a])),
        ],
    );
    assert!(project.validate().is_err());
}

#[test]
fn compound_depth_bounds_and_duplicate_ids() {
    // Depth 8 is allowed, depth 9 is rejected.
    assert!(chain_project(compound_assets(), 8).validate().is_ok());
    assert!(chain_project(compound_assets(), 9).validate().is_err());

    // Duplicate track/clip/effect IDs across nested timelines are rejected.
    let duplicate_clip = media_clip("dup", "v1", 0, 0, 1_000_000);
    let project = project_with_tracks(
        compound_assets(),
        vec![track_with(
            "v",
            TrackKind::Video,
            vec![duplicate_clip.clone()],
        )],
        [(
            CompoundId::from("c1"),
            timeline_with("inner", vec![duplicate_clip]),
        )],
    );
    assert!(matches!(
        project.validate().unwrap_err(),
        CoreError::DuplicateId { kind: "clip", .. }
    ));
    let mut effect_clip = media_clip("m", "v1", 0, 0, 1_000_000);
    effect_clip
        .effects
        .push(Effect::new(EffectId::from("fx"), EffectKind::color_grade()));
    let mut nested_effect_clip = media_clip("m2", "v1", 0, 0, 1_000_000);
    nested_effect_clip
        .effects
        .push(Effect::new(EffectId::from("fx"), EffectKind::color_grade()));
    let project = project_with_tracks(
        compound_assets(),
        vec![track_with("v", TrackKind::Video, vec![effect_clip])],
        [(
            CompoundId::from("c1"),
            timeline_with("inner", vec![nested_effect_clip]),
        )],
    );
    assert!(matches!(
        project.validate().unwrap_err(),
        CoreError::DuplicateId { kind: "effect", .. }
    ));
}

#[test]
fn compound_asset_reference_and_missing_compound_rejected() {
    let inner = || {
        (
            CompoundId::from("c1"),
            timeline_with(
                "inner",
                vec![media_clip("inner-clip", "v1", 0, 0, 2_000_000)],
            ),
        )
    };

    // RemoveAsset sees references inside compounds.
    let compound_clip =
        Clip::new_compound(ClipId::from("cmp"), CompoundId::from("c1"), 0, 0, 2_000_000);
    let project = project_with_tracks(
        compound_assets(),
        vec![track_with("v", TrackKind::Video, vec![compound_clip])],
        [inner()],
    );
    let mut engine = ProjectEngine::new(project).unwrap();
    let error = engine
        .apply(Transaction::new(
            "remove referenced asset",
            EditSource::Human,
            vec![EditCommand::RemoveAsset {
                asset_id: AssetId::from("v1"),
            }],
        ))
        .unwrap_err();
    assert!(matches!(error, CoreError::Validation(_)));

    // Missing compound references are rejected at load time.
    let project = project_with_tracks(
        compound_assets(),
        vec![track_with(
            "v",
            TrackKind::Video,
            vec![Clip::new_compound(
                ClipId::from("cmp"),
                CompoundId::from("missing"),
                0,
                0,
                1_000_000,
            )],
        )],
        [],
    );
    assert!(project.validate().is_err());
}

#[test]
fn color_grade_defaults_and_legacy_scalar_deserialization() {
    let EffectKind::ColorGrade {
        lift, gamma, gain, ..
    } = EffectKind::color_grade()
    else {
        panic!("expected color grade");
    };
    assert_eq!(lift, Animated::Static([0.0; 3]));
    assert_eq!(gamma, Animated::Static([1.0; 3]));
    assert_eq!(gain, Animated::Static([1.0; 3]));

    let legacy = r#"{
        "type": "color_grade",
        "lift": {"mode": "static", "value": -0.02},
        "gamma": {"mode": "static", "value": 1.05},
        "gain": {"mode": "static", "value": 1.1}
    }"#;
    let parsed: EffectKind = serde_json::from_str(legacy).unwrap();
    let EffectKind::ColorGrade {
        lift, gamma, gain, ..
    } = &parsed
    else {
        panic!("expected color grade");
    };
    assert_eq!(*lift, Animated::Static([-0.02; 3]));
    assert_eq!(*gamma, Animated::Static([1.05; 3]));
    assert_eq!(*gain, Animated::Static([1.1; 3]));
    let json = serde_json::to_value(&parsed).unwrap();
    assert_eq!(
        serde_json::from_value::<[f32; 3]>(json["lift"]["value"].clone()).unwrap(),
        [-0.02; 3]
    );
    assert_eq!(serde_json::from_value::<EffectKind>(json).unwrap(), parsed);

    let legacy_keyframed = r#"{
        "type": "color_grade",
        "lift": {
            "mode": "keyframed",
            "value": [
                {"time_us": 0, "value": 0.0, "interpolation": {"type": "linear"}},
                {"time_us": 500000, "value": 0.2, "interpolation": {"type": "linear"}}
            ]
        }
    }"#;
    let parsed: EffectKind = serde_json::from_str(legacy_keyframed).unwrap();
    let Animated::Keyframed(keys) = parsed.color_param(EffectParam::Lift).unwrap() else {
        panic!("expected keyframed lift");
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[1].value, [0.2; 3]);
}

#[test]
fn color_grade_validation_ranges() {
    let grade = |kind: EffectKind| {
        let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
        clip.effects.push(Effect::new(EffectId::from("fx"), kind));
        simple_project(clip, TrackKind::Video, compound_assets()).validate()
    };
    let with_lift = |lift: Animated<[f32; 3]>| EffectKind::ColorGrade {
        exposure: Animated::Static(0.0),
        contrast: Animated::Static(1.0),
        saturation: Animated::Static(1.0),
        temperature: Animated::Static(0.0),
        tint: Animated::Static(0.0),
        lift,
        gamma: Animated::Static([1.0; 3]),
        gain: Animated::Static([1.0; 3]),
        lut_asset_id: None,
    };
    assert!(grade(with_lift(Animated::Static([-1.0, 0.0, 1.0]))).is_ok());
    assert!(grade(with_lift(Animated::Static([-1.01, 0.0, 0.0]))).is_err());
    assert!(grade(with_lift(Animated::Static([0.0, 1.01, 0.0]))).is_err());
    assert!(grade(with_lift(Animated::Static([0.0, f32::NAN, 0.0]))).is_err());
    let gamma_grade = |value: f32| {
        let mut kind = EffectKind::color_grade();
        if let EffectKind::ColorGrade { gamma, .. } = &mut kind {
            *gamma = Animated::Static([value; 3]);
        }
        kind
    };
    assert!(grade(gamma_grade(0.1)).is_ok());
    assert!(grade(gamma_grade(4.0)).is_ok());
    assert!(grade(gamma_grade(0.09)).is_err());
    assert!(grade(gamma_grade(4.01)).is_err());
    let gain_grade = |value: f32| {
        let mut kind = EffectKind::color_grade();
        if let EffectKind::ColorGrade { gain, .. } = &mut kind {
            *gain = Animated::Static([value; 3]);
        }
        kind
    };
    assert!(grade(gain_grade(0.0)).is_ok());
    assert!(grade(gain_grade(4.0)).is_ok());
    assert!(grade(gain_grade(-0.01)).is_err());
    assert!(grade(gain_grade(4.01)).is_err());
}

#[test]
fn color_grade_property_change_accepts_triples_and_rejects_invalid() {
    // SetProperty accepts color triples through EffectColorParam and rejects scalar/wrong params.
    let mut property_project = Project::new(CanvasSettings::default());
    property_project.insert_asset(video_asset("v1", 10_000_000));
    let mut property_clip = media_clip("m", "v1", 0, 0, 1_000_000);
    property_clip
        .effects
        .push(Effect::new(EffectId::from("fx"), EffectKind::color_grade()));
    property_project.push_track(track_with("v", TrackKind::Video, vec![property_clip]));
    let mut property_engine = ProjectEngine::new(property_project).unwrap();
    let before_property = property_engine.project().clone();
    property_engine
        .apply(Transaction::new(
            "set lift triple",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::EffectColorParam {
                    clip_id: ClipId::from("m"),
                    effect_id: EffectId::from("fx"),
                    param: EffectParam::Lift,
                    value: [0.1, 0.2, 0.3],
                },
            }],
        ))
        .unwrap();
    let lift = property_engine
        .project()
        .find_clip(&ClipId::from("m"))
        .unwrap()
        .2
        .effects[0]
        .kind
        .color_param(EffectParam::Lift)
        .unwrap();
    assert_eq!(lift, &Animated::Static([0.1, 0.2, 0.3]));
    property_engine.undo().unwrap();
    assert_eq!(property_engine.project(), &before_property);
    for bad_change in [
        PropertyChange::EffectColorParam {
            clip_id: ClipId::from("m"),
            effect_id: EffectId::from("fx"),
            param: EffectParam::Lift,
            value: [1.5, 0.0, 0.0],
        },
        PropertyChange::EffectColorParam {
            clip_id: ClipId::from("m"),
            effect_id: EffectId::from("fx"),
            param: EffectParam::Exposure,
            value: [0.0, 0.0, 0.0],
        },
        PropertyChange::EffectParam {
            clip_id: ClipId::from("m"),
            effect_id: EffectId::from("fx"),
            param: EffectParam::Lift,
            value: 0.2,
        },
    ] {
        assert!(
            property_engine
                .apply(Transaction::new(
                    "bad color property",
                    EditSource::Human,
                    vec![EditCommand::SetProperty { change: bad_change }],
                ))
                .is_err()
        );
    }
    assert_eq!(property_engine.project(), &before_property);
    let roundtrip = PropertyChange::EffectColorParam {
        clip_id: ClipId::from("m"),
        effect_id: EffectId::from("fx"),
        param: EffectParam::Gain,
        value: [0.9, 1.0, 1.1],
    };
    let json = serde_json::to_string(&roundtrip).unwrap();
    assert_eq!(
        serde_json::from_str::<PropertyChange>(&json).unwrap(),
        roundtrip
    );
}

#[test]
fn color_grade_keyframes_add_remove_and_convert_to_static() {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 10_000_000));
    let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
    clip.effects
        .push(Effect::new(EffectId::from("fx"), EffectKind::color_grade()));
    let mut track = track_with("v", TrackKind::Video, vec![clip]);
    track.transitions.clear();
    project.timeline.tracks.push(Arc::new(track));
    let mut engine = ProjectEngine::new(project).unwrap();
    let add = |time_us, value| EditCommand::AddKeyframe {
        clip_id: ClipId::from("m"),
        property: AnimatedProperty::EffectParam {
            effect_id: EffectId::from("fx"),
            param: EffectParam::Lift,
        },
        keyframe: Keyframe::new(time_us, AnimatedValue::Color(value), Interpolation::Linear),
    };
    engine
        .apply(Transaction::new(
            "lift keyframes",
            EditSource::Human,
            vec![add(0, [0.0, 0.1, 0.2]), add(1_000_000, [0.3, 0.4, 0.5])],
        ))
        .unwrap();
    let clip_ref = engine.project().find_clip(&ClipId::from("m")).unwrap().2;
    let Animated::Keyframed(keys) = clip_ref.effects[0]
        .kind
        .color_param(EffectParam::Lift)
        .unwrap()
    else {
        panic!("expected lift keyframes");
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[1].value, [0.3, 0.4, 0.5]);
    assert_eq!(AnimatedValue::Color([1.0; 3]).as_color(), Some([1.0; 3]));
    assert_eq!(AnimatedValue::Float(1.0).as_color(), None);

    let remove = EditCommand::RemoveKeyframe {
        clip_id: ClipId::from("m"),
        property: AnimatedProperty::EffectParam {
            effect_id: EffectId::from("fx"),
            param: EffectParam::Lift,
        },
        time_us: 0,
    };
    engine
        .apply(Transaction::new(
            "drop lift keyframe",
            EditSource::Human,
            vec![remove],
        ))
        .unwrap();
    let clip_ref = engine.project().find_clip(&ClipId::from("m")).unwrap().2;
    assert!(matches!(
        clip_ref.effects[0].kind.color_param(EffectParam::Lift).unwrap(),
        Animated::Keyframed(keys) if keys.len() == 1 && keys[0].value == [0.3, 0.4, 0.5]
    ));
    engine
        .apply(Transaction::new(
            "drop last lift keyframe",
            EditSource::Human,
            vec![EditCommand::RemoveKeyframe {
                clip_id: ClipId::from("m"),
                property: AnimatedProperty::EffectParam {
                    effect_id: EffectId::from("fx"),
                    param: EffectParam::Lift,
                },
                time_us: 1_000_000,
            }],
        ))
        .unwrap();
    let clip_ref = engine.project().find_clip(&ClipId::from("m")).unwrap().2;
    assert_eq!(
        clip_ref.effects[0]
            .kind
            .color_param(EffectParam::Lift)
            .unwrap(),
        &Animated::Static([0.3, 0.4, 0.5])
    );
}

#[test]
fn color_grade_keyframe_rejects_scalar_value() {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 10_000_000));
    let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
    clip.effects
        .push(Effect::new(EffectId::from("fx"), EffectKind::color_grade()));
    let mut track = track_with("v", TrackKind::Video, vec![clip]);
    track.transitions.clear();
    project.timeline.tracks.push(Arc::new(track));
    let mut engine = ProjectEngine::new(project).unwrap();
    let wrong_type = EditCommand::AddKeyframe {
        clip_id: ClipId::from("m"),
        property: AnimatedProperty::EffectParam {
            effect_id: EffectId::from("fx"),
            param: EffectParam::Lift,
        },
        keyframe: Keyframe::new(0, AnimatedValue::Float(0.5), Interpolation::Linear),
    };
    assert!(
        engine
            .apply(Transaction::new("bad", EditSource::Human, vec![wrong_type]))
            .is_err()
    );
}

#[test]
fn export_smart_cut_dtos_and_track_fields_default_and_round_trip() {
    let config = ExportConfig::default();
    assert!(config.smart_cut);
    let mut json = serde_json::to_value(&config).unwrap();
    assert_eq!(json["smart_cut"], true);
    json.as_object_mut().unwrap().remove("smart_cut");
    let decoded: ExportConfig = serde_json::from_value(json).unwrap();
    assert!(decoded.smart_cut);
    let mut disabled = config;
    disabled.smart_cut = false;
    let json = serde_json::to_string(&disabled).unwrap();
    assert!(
        !serde_json::from_str::<ExportConfig>(&json)
            .unwrap()
            .smart_cut
    );

    let status = ExportStatus::default();
    assert_eq!(status.smart_cut, None);
    let mut json = serde_json::to_value(&status).unwrap();
    json.as_object_mut().unwrap().remove("smart_cut");
    let decoded: ExportStatus = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.smart_cut, None);

    let stats = SmartCutStats {
        copied_gops: 3,
        reencoded_gops: 2,
        copied_frames: 90,
        total_frames: 150,
        fallback_reason: Some("open gop".to_owned()),
    };
    let status = ExportStatus {
        smart_cut: Some(stats.clone()),
        ..ExportStatus::default()
    };
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(serde_json::from_str::<ExportStatus>(&json).unwrap(), status);
    let empty: SmartCutStats = serde_json::from_str("{}").unwrap();
    assert_eq!(empty, SmartCutStats::default());
    assert_eq!(SmartCutStats::default().fallback_reason, None);
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["copied_gops"], 3);
    assert_eq!(json["fallback_reason"], "open gop");

    // Track extensions default on load and RippleScope uses stable snake_case names.
    let track = Track::new(TrackId::from("t"), TrackKind::Video, "V1");
    assert!(!track.locked);
    assert!(!track.hidden);
    assert!(track.transitions.is_empty());
    let mut json = serde_json::to_value(&track).unwrap();
    json.as_object_mut().unwrap().remove("locked");
    json.as_object_mut().unwrap().remove("hidden");
    json.as_object_mut().unwrap().remove("transitions");
    let decoded: Track = serde_json::from_value(json).unwrap();
    assert!(!decoded.locked && !decoded.hidden && decoded.transitions.is_empty());

    assert_eq!(RippleScope::default(), RippleScope::AllUnlockedTracks);
    let json = serde_json::to_string(&RippleScope::TrackOnly).unwrap();
    assert_eq!(json, "\"track_only\"");
    assert_eq!(
        serde_json::from_str::<RippleScope>("\"linked_tracks\"").unwrap(),
        RippleScope::LinkedTracks
    );
    assert!(serde_json::from_str::<RippleScope>("\"bogus\"").is_err());

    // Clip time_remap defaults when omitted.
    let clip = Clip::new_media(ClipId::from("c"), AssetId::from("v"), 0, 0, 1_000_000);
    let mut json = serde_json::to_value(&clip).unwrap();
    assert_eq!(json["time_remap"]["kind"], "constant");
    json.as_object_mut().unwrap().remove("time_remap");
    assert_eq!(serde_json::from_value::<Clip>(json).unwrap(), clip);
}

#[test]
fn timeline_edits_validate_lock_groups_and_range() {
    let mut clips = vec![text_clip("a", 0, 10), text_clip("b", 10, 10)];
    for c in &mut clips {
        c.link_group = Some("pair".into());
    }
    let p = project_with_tracks(
        vec![],
        vec![track_with("t1", TrackKind::OverlayText, clips)],
        [],
    );
    let mut e = ProjectEngine::new(p.clone()).unwrap();
    let tx = |commands| Transaction::new("edit", EditSource::Human, commands);
    let dup = |delta_us| EditCommand::DuplicateClips {
        clip_ids: vec!["a".into(), "b".into()],
        delta_us,
        target_track_offset: 0,
    };
    assert!(e.apply(tx(vec![dup(5)])).is_err());
    assert!(
        e.apply(tx(vec![EditCommand::SetWorkArea {
            range: Some((1, 1))
        }]))
        .is_err()
    );
    e.apply(tx(vec![
        dup(20),
        EditCommand::SetWorkArea {
            range: Some((0, 20)),
        },
        EditCommand::SetProperty {
            change: PropertyChange::TrackHidden {
                track_id: "t1".into(),
                hidden: true,
            },
        },
        EditCommand::SetProperty {
            change: PropertyChange::TrackLocked {
                track_id: "t1".into(),
                locked: true,
            },
        },
    ]))
    .unwrap();
    let cs = &e.project().timeline.tracks[0].clips;
    assert_eq!(cs[2].link_group, cs[3].link_group);
    assert_ne!(cs[0].link_group, cs[2].link_group);
    assert_eq!(
        &serde_json::from_str::<Project>(&serde_json::to_string(e.project()).unwrap()).unwrap(),
        e.project()
    );
    for cmd in [
        dup(40),
        EditCommand::SplitClip {
            clip_id: "a".into(),
            at_us: 5,
        },
        EditCommand::RemoveClip {
            clip_id: "a".into(),
        },
        EditCommand::TrimClip {
            clip_id: "a".into(),
            edge: TrimEdge::End,
            new_boundary: 5,
        },
        EditCommand::MoveClip {
            clip_id: "a".into(),
            target_track_id: "t1".into(),
            timeline_start: 50,
        },
        EditCommand::OverwriteClip {
            track_id: "t1".into(),
            clip: Box::new(text_clip("new", 0, 10)),
        },
    ] {
        assert!(e.apply(tx(vec![cmd])).is_err());
    }
    e.undo().unwrap();
    assert_eq!(e.project(), &p);
}

#[test]
fn track_color_gain_and_work_area_roundtrip_and_validate() {
    let mut project = simple_project(text_clip("a", 0, 1_000), TrackKind::OverlayText, vec![]);
    project.timeline.work_area = Some((100, 900));
    let mut audio = track_with("audio", TrackKind::Audio, vec![]);
    audio.color = Some(TrackColor::Teal);
    audio.gain_db = -6.0;
    project.timeline.tracks.push(Arc::new(audio));
    let json = to_json_string(&project).unwrap();
    let decoded = from_json_str(&json).unwrap();
    assert_eq!(decoded, project);
    assert_eq!(decoded.timeline.tracks[1].color, Some(TrackColor::Teal));
    assert_eq!(decoded.timeline.tracks[1].gain_db, -6.0);
    assert_eq!(decoded.timeline.work_area, Some((100, 900)));

    let mut invalid = decoded.clone();
    Arc::make_mut(&mut invalid.timeline.tracks[1]).gain_db = 24.5;
    assert!(invalid.validate().is_err());
    let mut invalid = decoded.clone();
    Arc::make_mut(&mut invalid.timeline.tracks[1]).gain_db = f32::NAN;
    assert!(invalid.validate().is_err());
    let mut invalid = decoded.clone();
    Arc::make_mut(&mut invalid.timeline.tracks[0]).gain_db = -1.0;
    assert!(invalid.validate().is_err());
    let mut invalid = decoded;
    invalid.timeline.work_area = Some((900, 900));
    assert!(invalid.validate().is_err());

    let mut engine = ProjectEngine::new(project).unwrap();
    let revision = engine.project().clone();
    for gain_db in [25.0, -97.0, f32::NAN] {
        assert!(
            engine
                .apply(Transaction::new(
                    "invalid gain",
                    EditSource::Human,
                    vec![EditCommand::SetProperty {
                        change: PropertyChange::TrackGain {
                            track_id: "audio".into(),
                            gain_db,
                        },
                    }],
                ))
                .is_err()
        );
    }
    assert_eq!(engine.project(), &revision);
    engine
        .apply(Transaction::new(
            "valid gain",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TrackGain {
                    track_id: "audio".into(),
                    gain_db: 24.0,
                },
            }],
        ))
        .unwrap();
    assert_eq!(engine.project().timeline.tracks[1].gain_db, 24.0);
}

#[test]
fn fresh_identifiers_avoid_project_compounds_and_retired_ids() {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 10_000_000));
    project.push_track(track_with(
        "track_video",
        TrackKind::Video,
        vec![media_clip("paste_0", "v1", 0, 0, 1_000_000)],
    ));
    let mut compound_timeline =
        timeline_with("compound-track", vec![text_clip("compound_clip", 0, 1_000)]);
    Arc::make_mut(&mut compound_timeline.tracks[0]).id = TrackId::from("track_compound");
    Arc::make_mut(&mut compound_timeline.tracks[0]).kind = TrackKind::OverlayText;
    let mut compound_clip = text_clip("in_compound", 0, 1_000);
    compound_clip.effects.push(Effect::new(
        EffectId::from("fx_compound"),
        EffectKind::color_grade(),
    ));
    Arc::make_mut(&mut compound_timeline.tracks[0]).clips = vec![Arc::new(compound_clip)];
    project
        .compounds
        .insert(CompoundId::from("c1"), compound_timeline);
    let mut engine = ProjectEngine::new(project).unwrap();
    assert_eq!(engine.fresh_clip_id("paste_0").as_str(), "paste_0_2");
    assert_eq!(
        engine.fresh_clip_id("in_compound").as_str(),
        "in_compound_2"
    );
    assert_eq!(
        engine.fresh_effect_id("fx_compound").as_str(),
        "fx_compound_2"
    );
    assert_eq!(
        engine.fresh_track_id("track_video").as_str(),
        "track_video_2"
    );
    assert_eq!(
        engine.fresh_track_id("track_compound").as_str(),
        "track_compound_2"
    );

    // Removing an ID retires it: it must not be generated again by fresh helpers.
    let mut clip = media_clip("retired_clip", "v1", 2_000_000, 0, 1_000);
    clip.link_group = Some(LinkGroupId::from("retired_link"));
    engine
        .apply(Transaction::new(
            "add retired clip",
            EditSource::Human,
            vec![EditCommand::AddClip {
                track_id: "track_video".into(),
                clip: Box::new(clip),
            }],
        ))
        .unwrap();
    assert_eq!(
        engine.fresh_link_group_id("retired_link").as_str(),
        "retired_link_2"
    );
    engine
        .apply(Transaction::new(
            "remove retired clip",
            EditSource::Human,
            vec![EditCommand::RemoveClip {
                clip_id: "retired_clip".into(),
            }],
        ))
        .unwrap();
    assert_eq!(
        engine.fresh_clip_id("retired_clip").as_str(),
        "retired_clip_2"
    );
}

#[test]
fn locked_track_allows_track_removal_and_reordering() {
    let mut locked = track_with(
        "locked",
        TrackKind::OverlayText,
        vec![text_clip("a", 0, 1_000)],
    );
    locked.locked = true;
    let other = track_with("other", TrackKind::Audio, vec![]);
    let project = project_with_tracks(vec![], vec![locked, other], []);
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(Transaction::new(
            "reorder locked track",
            EditSource::Human,
            vec![EditCommand::ReorderTrack {
                track_id: "locked".into(),
                new_index: 1,
            }],
        ))
        .unwrap();
    assert_eq!(
        engine
            .project()
            .timeline
            .tracks
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        vec!["other", "locked"]
    );
    engine
        .apply(Transaction::new(
            "remove locked track",
            EditSource::Human,
            vec![EditCommand::RemoveTrack {
                track_id: "locked".into(),
            }],
        ))
        .unwrap();
    assert_eq!(engine.project().timeline.tracks.len(), 1);
}
