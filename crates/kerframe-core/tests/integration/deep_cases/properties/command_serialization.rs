use super::support::*;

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
